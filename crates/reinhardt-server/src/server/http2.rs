use super::response_body::{
	ServerResponseBody, into_hyper_response, request_body_too_large_response,
};
use bytes::Bytes;
use hyper::body::Incoming;
use hyper::server::conn::http2;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use reinhardt_http::Handler;
use reinhardt_http::{
	EnteredRequest, Request, RequestEntry, RequestIdPolicy, RequestSpanHook, Response,
	TrustedUpstreams,
};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

use crate::shutdown::ShutdownCoordinator;

use super::accept::{AcceptErrorHandler, Acceptor, RetryAcceptErrors};
use super::access_logged_body::AccessLoggedBody;

use super::body::{RequestBodyPlan, collect_request_body, request_body_plan_collecting_unsized};
use super::{PreBodyAdmitted, RequestAdmission, RequestHead};

/// HTTP/2 Server
///
/// Note: HTTP/2 connections currently bypass the DI context and middleware
/// pipeline. The handler is invoked directly without middleware composition
/// or dependency injection integration. Full middleware and DI context
/// integration is tracked separately.
pub struct Http2Server {
	max_body_size: u64,
	handler: Arc<dyn Handler>,
	request_admission: Option<Arc<dyn RequestAdmission>>,
	accept_error_handler: Arc<dyn AcceptErrorHandler>,
	request_entry: Arc<RequestEntry>,
}

impl Http2Server {
	/// Create a new HTTP/2 server with the given handler
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_server::server::Http2Server;
	/// use reinhardt_http::Handler;
	/// use reinhardt_http::{Request, Response};
	///
	/// struct MyHandler;
	///
	/// #[async_trait::async_trait]
	/// impl Handler for MyHandler {
	///     async fn handle(&self, _req: Request) -> reinhardt_core::exception::Result<Response> {
	///         Ok(Response::ok().with_body("Hello from HTTP/2"))
	///     }
	/// }
	///
	/// let server = Http2Server::new(MyHandler);
	/// ```
	pub fn new<H: Handler + 'static>(handler: H) -> Self {
		Self {
			max_body_size: DEFAULT_MAX_BODY_SIZE,
			handler: Arc::new(handler),
			request_admission: None,
			accept_error_handler: Arc::new(RetryAcceptErrors::default()),
			request_entry: Arc::new(RequestEntry::default()),
		}
	}

	/// Declare the peers allowed to vouch for forwarded request metadata.
	///
	/// See [`HttpServer::with_trusted_upstreams`](crate::server::HttpServer::with_trusted_upstreams).
	pub fn with_trusted_upstreams(mut self, trusted_upstreams: TrustedUpstreams) -> Self {
		self.request_entry = Arc::new(
			RequestEntry::clone(&self.request_entry).with_trusted_upstreams(trusted_upstreams),
		);
		self
	}

	/// Set the request id header and the validator for inbound request ids.
	///
	/// See [`HttpServer::with_request_id_policy`](crate::server::HttpServer::with_request_id_policy).
	pub fn with_request_id_policy(mut self, policy: RequestIdPolicy) -> Self {
		self.request_entry =
			Arc::new(RequestEntry::clone(&self.request_entry).with_request_id_policy(policy));
		self
	}

	/// Run `hook` on every request span before the span is first entered.
	///
	/// See [`HttpServer::with_request_span_hook`](crate::server::HttpServer::with_request_span_hook).
	pub fn with_request_span_hook(mut self, hook: RequestSpanHook) -> Self {
		self.request_entry =
			Arc::new(RequestEntry::clone(&self.request_entry).with_span_hook(hook));
		self
	}

	/// Sets the request body budget in bytes for this server's listeners.
	///
	/// Defaults to 10 MiB. Zero permits only empty bodies. Requests exceeding
	/// the budget receive HTTP 413 before the handler runs, including bodies
	/// without Content-Length. An installed `RequestAdmission` policy retains
	/// control of its per-request budget and overrides this fallback.
	/// Standalone static connection adapters retain their 10 MiB default.
	pub fn with_max_body_size(mut self, max_body_size: u64) -> Self {
		self.max_body_size = max_body_size;
		self
	}

	/// Check request metadata and acquire an owned resource before reading the body.
	pub fn with_request_admission(mut self, policy: Arc<dyn RequestAdmission>) -> Self {
		self.request_admission = Some(policy);
		self
	}

	/// Decide what happens when accepting a connection fails.
	///
	/// By default the server logs a warning and accepts again after one second
	/// ([`RetryAcceptErrors`]), because running out of file descriptors is the
	/// usual cause and ends once connections close. A handler can record the
	/// failures, change the delay, or return
	/// [`AcceptErrorAction::Stop`](super::AcceptErrorAction::Stop) to end the
	/// server with the error.
	pub fn with_accept_error_handler(mut self, handler: Arc<dyn AcceptErrorHandler>) -> Self {
		self.accept_error_handler = handler;
		self
	}

	/// Start the server and listen on the given address
	///
	/// This method starts the HTTP/2 server and begins accepting connections.
	/// It runs until binding fails or the accept error handler stops the server.
	///
	/// # Examples
	///
	/// ```no_run
	/// use std::net::SocketAddr;
	/// use reinhardt_server::server::Http2Server;
	/// use reinhardt_http::Handler;
	/// use reinhardt_http::{Request, Response};
	///
	/// struct MyHandler;
	///
	/// #[async_trait::async_trait]
	/// impl Handler for MyHandler {
	///     async fn handle(&self, _req: Request) -> reinhardt_core::exception::Result<Response> {
	///         Ok(Response::ok())
	///     }
	/// }
	///
	/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
	/// let server = Http2Server::new(MyHandler);
	/// let addr: SocketAddr = "127.0.0.1:8080".parse()?;
	/// server.listen(addr).await?;
	/// # Ok(())
	/// # }
	/// ```
	pub async fn listen(self, addr: SocketAddr) -> Result<(), Box<dyn std::error::Error>> {
		self.listen_with_shutdown(
			addr,
			ShutdownCoordinator::new(std::time::Duration::from_secs(30)),
		)
		.await
	}

	/// Start the server with graceful shutdown support
	///
	/// This method starts the HTTP/2 server and listens for shutdown signals.
	/// When a shutdown signal is received, it stops accepting new connections
	/// and waits for existing connections to complete.
	///
	/// # Examples
	///
	/// ```no_run
	/// use std::net::SocketAddr;
	/// use std::time::Duration;
	/// use reinhardt_server::server::{Http2Server, ShutdownCoordinator};
	/// use reinhardt_http::Handler;
	/// use reinhardt_http::{Request, Response};
	///
	/// struct MyHandler;
	///
	/// #[async_trait::async_trait]
	/// impl Handler for MyHandler {
	///     async fn handle(&self, _req: Request) -> reinhardt_core::exception::Result<Response> {
	///         Ok(Response::ok())
	///     }
	/// }
	///
	/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
	/// let server = Http2Server::new(MyHandler);
	/// let addr: SocketAddr = "127.0.0.1:8080".parse()?;
	/// let coordinator = ShutdownCoordinator::new(Duration::from_secs(30));
	/// server.listen_with_shutdown(addr, coordinator).await?;
	/// # Ok(())
	/// # }
	/// ```
	pub async fn listen_with_shutdown(
		self,
		addr: SocketAddr,
		coordinator: ShutdownCoordinator,
	) -> Result<(), Box<dyn std::error::Error>> {
		let listener = TcpListener::bind(addr).await?;
		println!("HTTP/2 server listening on http://{}", addr);
		self.listen_on_with_shutdown(listener, coordinator).await
	}

	/// Serves a pre-bound listener until shutdown or until the accept error
	/// handler stops the server.
	#[doc(hidden)]
	pub async fn listen_on_with_shutdown(
		self,
		listener: TcpListener,
		coordinator: ShutdownCoordinator,
	) -> Result<(), Box<dyn std::error::Error>> {
		let mut shutdown_rx = coordinator.subscribe();
		let mut acceptor = Acceptor::new(Arc::clone(&self.accept_error_handler));
		let mut accept_error = None;

		loop {
			tokio::select! {
				// Accept new connection
				result = acceptor.accept(&listener) => {
					let (stream, remote_addr) = match result {
						Ok(connection) => connection,
						Err(error) => {
							accept_error = Some(error);
							coordinator.shutdown();
							break;
						}
					};
					let handler = self.handler.clone();
					let request_admission = self.request_admission.clone();
					let request_entry = Arc::clone(&self.request_entry);
					let max_body_size = self.max_body_size;
					let mut conn_shutdown = coordinator.subscribe();

					tokio::task::spawn(async move {
						// Handle connection with shutdown support
						tokio::select! {
							result = Self::handle_connection_admitted(stream, remote_addr, handler, request_admission, request_entry, max_body_size) => {
								if let Err(err) = result {
									eprintln!("Error handling HTTP/2 connection: {:?}", err);
								}
							}
							_ = conn_shutdown.recv() => {
								// Connection interrupted by shutdown
							}
						}
					});
				}
				// Shutdown signal received
				_ = shutdown_rx.recv() => {
					println!("Shutdown signal received, stopping HTTP/2 server...");
					break;
				}
			}
		}

		// Notify that server has stopped accepting connections
		coordinator.notify_shutdown_complete();

		match accept_error {
			Some(error) => Err(error.into()),
			None => Ok(()),
		}
	}

	/// Handle a single TCP connection by processing HTTP/2 requests
	///
	/// This is an internal method used by the server to process individual connections.
	/// Every request on the connection carries the peer address of `stream` as its
	/// `remote_addr`, as with [`HttpServer`](crate::server::HttpServer). The connection
	/// is not served if its peer address cannot be read.
	///
	/// # Examples
	///
	/// ```no_run
	/// use std::sync::Arc;
	/// use std::net::SocketAddr;
	/// use tokio::net::TcpStream;
	/// use reinhardt_server::server::Http2Server;
	/// use reinhardt_http::Handler;
	/// use reinhardt_http::{Request, Response};
	///
	/// struct MyHandler;
	///
	/// #[async_trait::async_trait]
	/// impl Handler for MyHandler {
	///     async fn handle(&self, _req: Request) -> reinhardt_core::exception::Result<Response> {
	///         Ok(Response::ok())
	///     }
	/// }
	///
	/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
	/// let handler = Arc::new(MyHandler);
	/// let addr: SocketAddr = "127.0.0.1:8080".parse()?;
	/// let stream = TcpStream::connect(addr).await?;
	/// Http2Server::handle_connection(stream, handler).await?;
	/// # Ok(())
	/// # }
	/// ```
	pub async fn handle_connection(
		stream: TcpStream,
		handler: Arc<dyn Handler>,
	) -> Result<(), Box<dyn std::error::Error>> {
		let remote_addr = stream.peer_addr()?;
		Self::handle_connection_admitted(
			stream,
			remote_addr,
			handler,
			None,
			Arc::new(RequestEntry::default()),
			DEFAULT_MAX_BODY_SIZE,
		)
		.await
	}

	/// Serve HTTP/2 requests on `stream`, attributing each one to `remote_addr`.
	///
	/// The listen loops pass the address returned by `accept`, so admission and
	/// per-peer controls such as [`RateLimitHandler`](crate::server::RateLimitHandler)
	/// see the same client identity as over HTTP/1.1.
	async fn handle_connection_admitted(
		stream: TcpStream,
		remote_addr: SocketAddr,
		handler: Arc<dyn Handler>,
		request_admission: Option<Arc<dyn RequestAdmission>>,
		request_entry: Arc<RequestEntry>,
		max_body_size: u64,
	) -> Result<(), Box<dyn std::error::Error>> {
		let io = TokioIo::new(stream);
		let service = service_fn(move |req| {
			let handler = handler.clone();
			let request_admission = request_admission.clone();
			let request_entry = Arc::clone(&request_entry);

			observe_and_handle_request(
				req,
				handler,
				request_admission,
				request_entry,
				remote_addr,
				max_body_size,
			)
		});

		http2::Builder::new(hyper_util::rt::TokioExecutor::new())
			.serve_connection(io, service)
			.await?;

		Ok(())
	}
}

/// Default maximum request body size (10 MB)
const DEFAULT_MAX_BODY_SIZE: u64 = 10 * 1024 * 1024;
type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Run the shared request entry step around [`handle_request`].
///
/// A named `async fn` (rather than an `async` block in the service closure)
/// keeps the error type's trait-object lifetime concrete, which the spawned
/// connection future needs to prove `Send`.
async fn observe_and_handle_request(
	req: hyper::Request<Incoming>,
	handler: Arc<dyn Handler>,
	request_admission: Option<Arc<dyn RequestAdmission>>,
	request_entry: Arc<RequestEntry>,
	remote_addr: SocketAddr,
	max_body_size: u64,
) -> Result<hyper::Response<AccessLoggedBody>, BoxError> {
	super::http::observe_request(req, remote_addr, &request_entry, |req, entered| {
		handle_request(
			req,
			handler,
			request_admission,
			entered,
			remote_addr,
			max_body_size,
		)
	})
	.await
}

async fn handle_request(
	req: hyper::Request<Incoming>,
	handler: Arc<dyn Handler>,
	request_admission: Option<Arc<dyn RequestAdmission>>,
	entered: EnteredRequest,
	remote_addr: SocketAddr,
	max_body_size: u64,
) -> Result<hyper::Response<ServerResponseBody>, BoxError> {
	// Extract request parts
	let (parts, body) = req.into_parts();
	let is_head = parts.method == hyper::Method::HEAD;
	let admission = match request_admission {
		Some(policy) => match policy
			.admit(RequestHead {
				method: &parts.method,
				uri: &parts.uri,
				headers: &parts.headers,
				remote_addr: Some(remote_addr),
			})
			.await
		{
			Ok(admission) => Some(admission),
			Err(response) => return Ok(into_hyper_response(response)),
		},
		None => None,
	};
	let max_body_size = admission
		.as_ref()
		.map_or(max_body_size, |admission| admission.max_body_size);
	let receive_timeout = admission
		.as_ref()
		.map(|admission| admission.receive_timeout);

	let body_bytes =
		match request_body_plan_collecting_unsized(&parts.method, &parts.headers, max_body_size) {
			RequestBodyPlan::Empty => Bytes::new(),
			RequestBodyPlan::Collect => match async {
				if let Some(receive_timeout) = receive_timeout {
					timeout(receive_timeout, collect_request_body(body, max_body_size))
						.await
						.map_err(|_| ())
				} else {
					Ok(collect_request_body(body, max_body_size).await)
				}
			}
			.await
			{
				Err(()) => {
					return Ok(into_hyper_response(Response::new(
						hyper::StatusCode::REQUEST_TIMEOUT,
					)));
				}
				Ok(Ok(body)) => body,
				Ok(Err(error)) if error.is_too_large() => {
					return Ok(request_body_too_large_response());
				}
				Ok(Err(error)) => return Err(error.into_box_error()),
			},
			RequestBodyPlan::RejectTooLarge => return Ok(request_body_too_large_response()),
		};

	// Create reinhardt Request
	let request = Request::from_hyper_parts(
		parts.method,
		parts.uri,
		parts.version,
		parts.headers,
		body_bytes,
		false,
		Some(remote_addr),
	);
	entered.attach(&request);
	if admission.is_some() {
		request.extensions.insert(PreBodyAdmitted);
	}

	// Handle request
	let response = handler
		.as_ref()
		.handle(request)
		.await
		.unwrap_or_else(Response::from);

	let mut response = into_hyper_response(response);
	if is_head {
		// HTTP/2 does not suppress a pending body for HEAD automatically. Drop
		// the transferred producer now while preserving representation headers.
		*response.body_mut() = ServerResponseBody::Buffered(Bytes::new());
	}
	Ok(response)
}

/// Helper function to create and run an HTTP/2 server
///
/// This is a convenience function that creates an `Http2Server` and starts listening.
///
/// # Examples
///
/// ```no_run
/// use std::net::SocketAddr;
/// use reinhardt_server::server::serve_http2;
/// use reinhardt_http::Handler;
/// use reinhardt_http::{Request, Response};
///
/// struct MyHandler;
///
/// #[async_trait::async_trait]
/// impl Handler for MyHandler {
///     async fn handle(&self, _req: Request) -> reinhardt_core::exception::Result<Response> {
///         Ok(Response::ok().with_body("Hello from HTTP/2!"))
///     }
/// }
///
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// let addr: SocketAddr = "127.0.0.1:3000".parse()?;
/// serve_http2(addr, MyHandler).await?;
/// # Ok(())
/// # }
/// ```
pub async fn serve_http2<H: Handler + 'static>(
	addr: SocketAddr,
	handler: H,
) -> Result<(), Box<dyn std::error::Error>> {
	let server = Http2Server::new(handler);
	server.listen(addr).await
}

/// Helper function to create and run an HTTP/2 server with graceful shutdown
///
/// This function sets up an HTTP/2 server with shutdown signal handling and graceful shutdown support.
///
/// # Examples
///
/// ```no_run
/// use std::net::SocketAddr;
/// use std::time::Duration;
/// use reinhardt_server::server::{serve_http2_with_shutdown, shutdown_signal, ShutdownCoordinator};
/// use reinhardt_http::Handler;
/// use reinhardt_http::{Request, Response};
///
/// struct MyHandler;
///
/// #[async_trait::async_trait]
/// impl Handler for MyHandler {
///     async fn handle(&self, _req: Request) -> reinhardt_core::exception::Result<Response> {
///         Ok(Response::ok().with_body("Hello from HTTP/2!"))
///     }
/// }
///
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// let addr: SocketAddr = "127.0.0.1:3000".parse()?;
/// let coordinator = ShutdownCoordinator::new(Duration::from_secs(30));
///
/// tokio::select! {
///     result = serve_http2_with_shutdown(addr, MyHandler, coordinator.clone()) => {
///         result?;
///     }
///     _ = shutdown_signal() => {
///         coordinator.shutdown();
///         coordinator.wait_for_shutdown().await;
///     }
/// }
/// # Ok(())
/// # }
/// ```
pub async fn serve_http2_with_shutdown<H: Handler + 'static>(
	addr: SocketAddr,
	handler: H,
	coordinator: ShutdownCoordinator,
) -> Result<(), Box<dyn std::error::Error>> {
	let server = Http2Server::new(handler);
	server.listen_with_shutdown(addr, coordinator).await
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::server::{RateLimitSettings, create_rate_limit_handler_from_settings};
	use http_body_util::Empty;
	use hyper::StatusCode;
	use hyper_util::rt::TokioExecutor;
	use rstest::rstest;
	use std::sync::Mutex;
	use std::sync::atomic::{AtomicUsize, Ordering};
	use tokio::task::JoinHandle;

	struct TestHandler;

	#[async_trait::async_trait]
	impl Handler for TestHandler {
		async fn handle(&self, _request: Request) -> reinhardt_core::exception::Result<Response> {
			Ok(Response::ok().with_body("Hello from HTTP/2!"))
		}
	}

	#[tokio::test]
	async fn test_http2_server_creation() {
		let _server = Http2Server::new(TestHandler);
		// Just verify server can be created without panicking
	}

	struct ThreeByteAdmission;

	#[async_trait::async_trait]
	impl RequestAdmission for ThreeByteAdmission {
		async fn admit(
			&self,
			_head: RequestHead<'_>,
		) -> Result<super::super::AdmittedRequest, Response> {
			Ok(super::super::AdmittedRequest::new(
				3,
				std::time::Duration::from_secs(1),
				(),
			))
		}
	}

	struct CountedHandler(Arc<AtomicUsize>);

	#[async_trait::async_trait]
	impl Handler for CountedHandler {
		async fn handle(&self, request: Request) -> reinhardt_core::exception::Result<Response> {
			assert!(request.extensions.get::<PreBodyAdmitted>().is_some());
			self.0.fetch_add(1, Ordering::SeqCst);
			Ok(Response::ok())
		}
	}

	#[tokio::test]
	async fn http2_request_admission_limits_body_before_handler() {
		let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
		let address = listener.local_addr().unwrap();
		let handled = Arc::new(AtomicUsize::new(0));
		let server_task = tokio::spawn({
			let handled = handled.clone();
			async move {
				let (stream, remote_addr) = listener.accept().await.unwrap();
				Http2Server::handle_connection_admitted(
					stream,
					remote_addr,
					Arc::new(CountedHandler(handled)),
					Some(Arc::new(ThreeByteAdmission)),
					Arc::new(RequestEntry::default()),
					1,
				)
				.await
				.unwrap();
			}
		});
		let client = reqwest::Client::builder()
			.http2_prior_knowledge()
			.build()
			.unwrap();
		let url = format!("http://{address}/upload");
		let rejected = client.post(&url).body("four").send().await.unwrap();
		assert_eq!(rejected.status(), hyper::StatusCode::PAYLOAD_TOO_LARGE);
		assert_eq!(handled.load(Ordering::SeqCst), 0);
		let accepted = client.post(&url).body("yes").send().await.unwrap();
		assert_eq!(accepted.status(), hyper::StatusCode::OK);
		assert_eq!(handled.load(Ordering::SeqCst), 1);
		server_task.abort();
		let _ = server_task.await;
	}

	/// Records the `remote_addr` of every request it handles.
	struct PeerRecordingHandler(Arc<Mutex<Vec<Option<SocketAddr>>>>);

	#[async_trait::async_trait]
	impl Handler for PeerRecordingHandler {
		async fn handle(&self, request: Request) -> reinhardt_core::exception::Result<Response> {
			self.0.lock().unwrap().push(request.remote_addr);
			Ok(Response::ok())
		}
	}

	/// How the test server hands an accepted connection to `Http2Server`.
	#[derive(Clone, Copy, Debug)]
	enum Entry {
		/// As the `listen` loops do: with the address returned by `accept`.
		AcceptedAddress,
		/// Through the public `handle_connection`, which reads the stream's peer.
		HandleConnection,
	}

	/// Aborts the accept loop when dropped, including when an assertion fails.
	struct ServerTask(JoinHandle<()>);

	impl Drop for ServerTask {
		fn drop(&mut self) {
			self.0.abort();
		}
	}

	/// Serves every connection accepted on an ephemeral loopback port.
	async fn spawn_server(entry: Entry, handler: Arc<dyn Handler>) -> (SocketAddr, ServerTask) {
		let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
		let address = listener.local_addr().unwrap();
		let task = tokio::spawn(async move {
			loop {
				let (stream, accepted) = listener.accept().await.unwrap();
				let handler = handler.clone();
				tokio::spawn(async move {
					let _ = match entry {
						Entry::AcceptedAddress => {
							Http2Server::handle_connection_admitted(
								stream,
								accepted,
								handler,
								None,
								Arc::new(RequestEntry::default()),
								DEFAULT_MAX_BODY_SIZE,
							)
							.await
						}
						Entry::HandleConnection => {
							Http2Server::handle_connection(stream, handler).await
						}
					};
				});
			}
		});
		(address, ServerTask(task))
	}

	/// Sends `GET /` over a new HTTP/2 connection whose client-IP headers claim
	/// `claimed_ip`, returning the client's local address and the response status.
	async fn get_over_new_connection(
		server: SocketAddr,
		claimed_ip: &str,
	) -> (SocketAddr, StatusCode) {
		let stream = TcpStream::connect(server).await.unwrap();
		let local_addr = stream.local_addr().unwrap();
		let (mut sender, connection) =
			hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(stream))
				.await
				.unwrap();
		let connection = tokio::spawn(connection);
		let request = hyper::Request::builder()
			.uri(format!("http://{server}/"))
			.header("x-forwarded-for", claimed_ip)
			.header("x-real-ip", claimed_ip)
			.body(Empty::<Bytes>::new())
			.unwrap();
		let status = sender.send_request(request).await.unwrap().status();
		connection.abort();
		(local_addr, status)
	}

	#[rstest]
	#[case::accepted_address(Entry::AcceptedAddress)]
	#[case::handle_connection(Entry::HandleConnection)]
	#[tokio::test]
	async fn request_remote_addr_is_the_connection_peer(#[case] entry: Entry) {
		// Arrange
		let seen = Arc::new(Mutex::new(Vec::new()));
		let (server, _task) =
			spawn_server(entry, Arc::new(PeerRecordingHandler(seen.clone()))).await;

		// Act
		let (first_client, first_status) = get_over_new_connection(server, "203.0.113.7").await;
		let (second_client, second_status) = get_over_new_connection(server, "203.0.113.7").await;

		// Assert
		assert_eq!(first_status, StatusCode::OK);
		assert_eq!(second_status, StatusCode::OK);
		// Each direct client keeps its own socket identity, and the claimed
		// client-IP headers do not replace it.
		assert_ne!(first_client, second_client);
		assert_eq!(
			*seen.lock().unwrap(),
			vec![Some(first_client), Some(second_client)]
		);
	}

	#[rstest]
	#[tokio::test]
	async fn per_ip_rate_limit_keys_on_the_connection_peer() {
		// Arrange
		// The loopback peer is a trusted proxy, so each claimed client IP gets its
		// own bucket. Without the peer address every request would fall back to
		// one shared bucket and the second client would be rejected.
		let settings = RateLimitSettings {
			max_requests: 1,
			trusted_proxies: vec!["127.0.0.1".to_string()],
			..RateLimitSettings::default()
		};
		let limiter = create_rate_limit_handler_from_settings(Arc::new(TestHandler), &settings);
		let (server, _task) = spawn_server(Entry::AcceptedAddress, Arc::new(limiter)).await;

		// Act
		let (_, first) = get_over_new_connection(server, "198.51.100.1").await;
		let (_, other_client) = get_over_new_connection(server, "198.51.100.2").await;
		let (_, repeated) = get_over_new_connection(server, "198.51.100.1").await;

		// Assert
		assert_eq!(first, StatusCode::OK);
		assert_eq!(other_client, StatusCode::OK);
		assert_eq!(repeated, StatusCode::TOO_MANY_REQUESTS);
	}

	#[rstest]
	#[tokio::test]
	async fn head_request_suppresses_body_while_preserving_headers() {
		// Arrange
		struct BodyHandler;
		#[async_trait::async_trait]
		impl Handler for BodyHandler {
			async fn handle(
				&self,
				_request: Request,
			) -> reinhardt_core::exception::Result<Response> {
				Ok(Response::ok()
					.with_header("x-representation", "preserved")
					.with_body("payload-should-not-be-sent"))
			}
		}

		let (server, _task) = spawn_server(Entry::HandleConnection, Arc::new(BodyHandler)).await;
		let stream = TcpStream::connect(server).await.unwrap();
		let (mut sender, connection) =
			hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(stream))
				.await
				.unwrap();
		let _client_connection = ServerTask(tokio::spawn(async move {
			let _ = connection.await;
		}));
		let request = hyper::Request::builder()
			.method(hyper::Method::HEAD)
			.uri(format!("http://{server}/"))
			.body(Empty::<Bytes>::new())
			.unwrap();

		// Act
		let response = sender.send_request(request).await.unwrap();
		let status = response.status();
		let preserved = response
			.headers()
			.get("x-representation")
			.and_then(|v| v.to_str().ok())
			.map(str::to_owned);
		let body = http_body_util::BodyExt::collect(response.into_body())
			.await
			.unwrap()
			.to_bytes();

		// Assert
		assert_eq!(status, StatusCode::OK);
		assert_eq!(preserved.as_deref(), Some("preserved"));
		assert!(body.is_empty());
	}
}
