//! A failed `accept` goes to the server's accept error handler instead of
//! ending the server, for every server that owns a listener. Running out of
//! file descriptors is the real way to get one, and it affects the whole
//! process, so these tests have a binary to themselves and run one at a time.
//! `#[serial]` sits below `#[tokio::test]` so each test holds the lock before
//! its runtime opens descriptors, not only while its body runs.
#![cfg(unix)]

use bytes::Bytes;
use http_body_util::Empty;
use hyper_util::rt::{TokioExecutor, TokioIo};
use reinhardt_http::Handler;
use reinhardt_server::{
	AcceptErrorAction, AcceptErrorHandler, Http2Server, HttpServer, Request, Response,
	ShutdownCoordinator,
};
use rstest::rstest;
use serial_test::serial;
use std::{
	fs::File,
	io,
	net::SocketAddr,
	sync::{
		Arc,
		atomic::{AtomicUsize, Ordering},
	},
	time::Duration,
};
use tokio::{
	io::{AsyncReadExt, AsyncWriteExt},
	net::{TcpListener, TcpSocket, TcpStream},
	task::JoinHandle,
};

/// Low enough that filling the table is quick, and enough to run a server.
const DESCRIPTORS: libc::rlim_t = 256;
/// Several retry delays, so accept fails more than once.
const OUT_OF_DESCRIPTORS: Duration = Duration::from_millis(500);
const RETRY_AFTER: Duration = Duration::from_millis(100);

struct Ok200;

#[async_trait::async_trait]
impl Handler for Ok200 {
	async fn handle(&self, _request: Request) -> reinhardt_http::Result<Response> {
		Ok(Response::ok().with_body("served"))
	}
}

/// Counts what the server reports and answers with a fixed action.
struct Recording {
	action: AcceptErrorAction,
	errors: AtomicUsize,
	out_of_descriptors: AtomicUsize,
	accepted: AtomicUsize,
}

impl Recording {
	fn new(action: AcceptErrorAction) -> Arc<Self> {
		Arc::new(Self {
			action,
			errors: AtomicUsize::new(0),
			out_of_descriptors: AtomicUsize::new(0),
			accepted: AtomicUsize::new(0),
		})
	}
}

impl AcceptErrorHandler for Recording {
	fn on_error(&self, error: &io::Error) -> AcceptErrorAction {
		self.errors.fetch_add(1, Ordering::SeqCst);
		if error.raw_os_error() == Some(libc::EMFILE) {
			self.out_of_descriptors.fetch_add(1, Ordering::SeqCst);
		}
		self.action
	}

	fn on_accepted(&self) {
		self.accepted.fetch_add(1, Ordering::SeqCst);
	}
}

fn lower_descriptor_limit() {
	let mut limit = libc::rlimit {
		rlim_cur: 0,
		rlim_max: 0,
	};
	// SAFETY: both calls only read or write the local struct passed to them.
	unsafe {
		assert_eq!(libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit), 0);
		limit.rlim_cur = DESCRIPTORS.min(limit.rlim_max);
		assert_eq!(libc::setrlimit(libc::RLIMIT_NOFILE, &limit), 0);
	}
}

/// Fill the descriptor table, then fill it again after a pause, so that
/// descriptors the startup exchange frees late are taken as well. A
/// descriptor freed after the table is full would let the next accept succeed.
async fn exhaust_descriptors() -> Vec<File> {
	let mut held = fill_descriptor_table();
	tokio::time::sleep(RETRY_AFTER).await;
	held.extend(fill_descriptor_table());
	held
}

/// Open files until the process may open no more, and hold them.
fn fill_descriptor_table() -> Vec<File> {
	let mut held = Vec::new();
	loop {
		match File::open("/dev/null") {
			Ok(file) => held.push(file),
			Err(error) if error.raw_os_error() == Some(libc::EMFILE) => return held,
			Err(error) => panic!("expected to run out of descriptors: {error}"),
		}
	}
}

#[cfg(feature = "websocket")]
struct Echo;

#[cfg(feature = "websocket")]
#[async_trait::async_trait]
impl reinhardt_server::WebSocketHandler for Echo {
	async fn handle_message(&self, message: String) -> Result<String, String> {
		Ok(message)
	}
}

/// The servers that own a listener and so must survive a failed accept.
#[derive(Debug, Clone, Copy)]
enum Server {
	Http1,
	Http2,
	#[cfg(feature = "websocket")]
	WebSocket,
}

impl Server {
	/// What [`Server::exchange`] returns when the server served the request.
	fn served(self) -> &'static str {
		match self {
			Self::Http1 => "HTTP/1.1 200 OK",
			Self::Http2 => "200 OK",
			#[cfg(feature = "websocket")]
			Self::WebSocket => "ping",
		}
	}

	fn spawn(
		self,
		listener: TcpListener,
		coordinator: ShutdownCoordinator,
		handler: Arc<Recording>,
	) -> JoinHandle<Result<(), String>> {
		match self {
			Self::Http1 => {
				let server = HttpServer::new(Ok200).with_accept_error_handler(handler);
				tokio::spawn(async move {
					server
						.listen_on_with_shutdown(listener, coordinator)
						.await
						.map_err(|error| error.to_string())
				})
			}
			Self::Http2 => {
				let server = Http2Server::new(Ok200).with_accept_error_handler(handler);
				tokio::spawn(async move {
					server
						.listen_on_with_shutdown(listener, coordinator)
						.await
						.map_err(|error| error.to_string())
				})
			}
			#[cfg(feature = "websocket")]
			Self::WebSocket => {
				let server =
					reinhardt_server::WebSocketServer::new(Echo).with_accept_error_handler(handler);
				tokio::spawn(async move {
					server
						.listen_on_with_shutdown(listener, coordinator)
						.await
						.map_err(|error| error.to_string())
				})
			}
		}
	}

	/// Make one request over `stream` and summarize the answer: the status
	/// line for HTTP/1.1, the status for HTTP/2, the echo for WebSocket.
	async fn exchange(self, stream: TcpStream) -> String {
		let exchange = async move {
			match self {
				Self::Http1 => http1_status_line(stream).await,
				Self::Http2 => http2_status(stream).await,
				#[cfg(feature = "websocket")]
				Self::WebSocket => websocket_echo(stream).await,
			}
		};
		tokio::time::timeout(Duration::from_secs(10), exchange)
			.await
			.expect("the server should answer")
	}
}

async fn http1_status_line(mut stream: TcpStream) -> String {
	stream
		.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
		.await
		.unwrap();
	let mut response = Vec::new();
	stream.read_to_end(&mut response).await.unwrap();
	let response = String::from_utf8_lossy(&response);
	response.lines().next().unwrap_or_default().to_owned()
}

async fn http2_status(stream: TcpStream) -> String {
	let (mut sender, connection) =
		hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(stream))
			.await
			.unwrap();
	let connection = tokio::spawn(connection);
	let request = http::Request::get("http://localhost/")
		.body(Empty::<Bytes>::new())
		.unwrap();
	let status = sender.send_request(request).await.unwrap().status();
	// Dropping the sender closes the connection; waiting for it releases the
	// client socket before the caller fills the descriptor table.
	drop(sender);
	let _ = connection.await;
	status.to_string()
}

#[cfg(feature = "websocket")]
async fn websocket_echo(stream: TcpStream) -> String {
	use futures_util::{SinkExt, StreamExt};
	use tokio_tungstenite::tungstenite::Message;

	let (mut socket, _) = tokio_tungstenite::client_async("ws://localhost/", stream)
		.await
		.unwrap();
	socket.send(Message::Text("ping".into())).await.unwrap();
	let reply = socket
		.next()
		.await
		.expect("the server should reply")
		.unwrap();
	// Finish the close handshake so both ends release their sockets.
	let _ = socket.close(None).await;
	while let Some(Ok(_)) = socket.next().await {}
	reply.into_text().unwrap().to_string()
}

/// Stops the server if a test ends before it does.
struct Serving {
	address: SocketAddr,
	coordinator: ShutdownCoordinator,
	task: Option<JoinHandle<Result<(), String>>>,
}

impl Serving {
	fn is_finished(&self) -> bool {
		self.task.as_ref().is_some_and(JoinHandle::is_finished)
	}

	/// Wait for the server to return.
	async fn finished(&mut self) -> Result<(), String> {
		self.task
			.take()
			.expect("the server task is owned")
			.await
			.unwrap()
	}
}

impl Drop for Serving {
	fn drop(&mut self) {
		self.coordinator.shutdown();
		if let Some(task) = &self.task {
			task.abort();
		}
	}
}

async fn serve(server: Server, handler: Arc<Recording>) -> Serving {
	let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
	let address = listener.local_addr().unwrap();
	let coordinator = ShutdownCoordinator::new(Duration::from_secs(1));
	let task = server.spawn(listener, coordinator.clone(), handler);
	// An answer means the server has opened all it opens at startup.
	let first = TcpStream::connect(address).await.unwrap();
	assert_eq!(server.exchange(first).await, server.served());
	Serving {
		address,
		coordinator,
		task: Some(task),
	}
}

#[rstest]
#[case::http1(Server::Http1)]
#[case::http2(Server::Http2)]
#[cfg_attr(feature = "websocket", case::websocket(Server::WebSocket))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial(descriptors)]
async fn retrying_outlives_running_out_of_descriptors(#[case] server: Server) {
	// Arrange
	lower_descriptor_limit();
	let handler = Recording::new(AcceptErrorAction::RetryAfter(RETRY_AFTER));
	let mut serving = serve(server, Arc::clone(&handler)).await;
	// A socket made now can connect later without needing a new descriptor.
	let socket = TcpSocket::new_v4().unwrap();
	let held = exhaust_descriptors().await;

	// Act
	let waiting = socket.connect(serving.address).await.unwrap();
	tokio::time::sleep(OUT_OF_DESCRIPTORS).await;

	// Assert: it kept going, and answers again once descriptors are free.
	if serving.is_finished() {
		panic!(
			"the server stopped on a failed accept: {:?}",
			serving.finished().await
		);
	}
	drop(held);
	assert!(handler.out_of_descriptors.load(Ordering::SeqCst) >= 1);
	assert_eq!(
		handler.errors.load(Ordering::SeqCst),
		handler.out_of_descriptors.load(Ordering::SeqCst)
	);
	// A failed accept leaves the connection queued on Linux; macOS drops it.
	if cfg!(target_os = "linux") {
		assert_eq!(server.exchange(waiting).await, server.served());
	}
	let accepted_before = handler.accepted.load(Ordering::SeqCst);
	let after = TcpStream::connect(serving.address).await.unwrap();
	assert_eq!(server.exchange(after).await, server.served());
	assert!(handler.accepted.load(Ordering::SeqCst) > accepted_before);
	serving.coordinator.shutdown();
	assert_eq!(serving.finished().await, Ok(()));
}

#[rstest]
#[case::http1(Server::Http1)]
#[case::http2(Server::Http2)]
#[cfg_attr(feature = "websocket", case::websocket(Server::WebSocket))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial(descriptors)]
async fn stopping_returns_the_accept_error(#[case] server: Server) {
	// Arrange
	lower_descriptor_limit();
	let handler = Recording::new(AcceptErrorAction::Stop);
	let mut serving = serve(server, Arc::clone(&handler)).await;
	let socket = TcpSocket::new_v4().unwrap();
	let held = exhaust_descriptors().await;

	// Act
	// The connection only has to reach the queue to make accept fail. Once the
	// server stops it closes the listener, and Linux resets queued connections,
	// so the client may see the reset before it sees the handshake complete.
	let _waiting = match socket.connect(serving.address).await {
		Ok(stream) => Some(stream),
		Err(error) if error.kind() == io::ErrorKind::ConnectionReset => None,
		Err(error) => panic!("unexpected connect error: {error}"),
	};
	let result = tokio::time::timeout(Duration::from_secs(5), serving.finished())
		.await
		.expect("the server should stop on the first failed accept");
	drop(held);

	// Assert
	let error = result.expect_err("the server should return the accept error");
	assert!(
		error.contains("Too many open files"),
		"unexpected error: {error}"
	);
	assert_eq!(handler.errors.load(Ordering::SeqCst), 1);
	assert_eq!(handler.out_of_descriptors.load(Ordering::SeqCst), 1);
}

#[rstest]
#[case::http1(Server::Http1)]
#[case::http2(Server::Http2)]
#[cfg_attr(feature = "websocket", case::websocket(Server::WebSocket))]
#[tokio::test(flavor = "current_thread")]
#[serial(descriptors)]
async fn shutdown_ends_immediate_retries(#[case] server: Server) {
	// Arrange: retrying at once while descriptors stay exhausted fails every
	// accept, so the listener never waits on a timer.
	lower_descriptor_limit();
	let handler = Recording::new(AcceptErrorAction::RetryAfter(Duration::ZERO));
	let mut serving = serve(server, Arc::clone(&handler)).await;
	let socket = TcpSocket::new_v4().unwrap();
	// On one thread, the startup request's connections close only once this
	// task yields; exhausting waits, so it takes those descriptors as well.
	let held = exhaust_descriptors().await;
	let _waiting = socket.connect(serving.address).await;
	// On one thread, this sleep only ends if the retrying listener yields.
	tokio::time::sleep(OUT_OF_DESCRIPTORS).await;

	// Act
	serving.coordinator.shutdown();
	let result = tokio::time::timeout(Duration::from_secs(5), serving.finished()).await;
	drop(held);

	// Assert
	assert_eq!(
		result.expect("shutdown should end a server that keeps retrying"),
		Ok(())
	);
	assert!(handler.out_of_descriptors.load(Ordering::SeqCst) >= 1);
}
