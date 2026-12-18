use super::response_body::{
	ServerResponseBody, into_hyper_response, request_body_too_large_response,
};
use bytes::Bytes;
#[cfg(test)]
use hyper::StatusCode;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{HeaderMap, Method, Uri};
use hyper_util::rt::TokioIo;
use reinhardt_di::InjectionContext;
use reinhardt_http::{
	EnteredRequest, Request, RequestEntry, RequestIdPolicy, RequestSpanHook, Response,
	TrustedUpstreams,
};
use reinhardt_http::{
	ExceptionHandler, ExceptionHandlingHandler, Handler, Middleware, MiddlewareChain,
};
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::timeout;
use tracing::Instrument;

use crate::shutdown::ShutdownCoordinator;

use super::accept::{AcceptErrorHandler, Acceptor, RetryAcceptErrors};
use super::access_logged_body::{AccessLoggedBody, is_bodyless};

use super::body::{RequestBodyPlan, collect_request_body, request_body_plan};
use super::{PreBodyAdmitted, RequestAdmission, RequestHead};

/// A listener-owned WebSocket Upgrade task.
#[doc(hidden)]
pub type UpgradeTask = Pin<Box<dyn Future<Output = ()> + Send + 'static>>;

/// Server-wide request services cloned into every accepted connection.
#[derive(Clone)]
struct ConnectionServices {
	max_body_size: u64,
	handler: Arc<dyn Handler>,
	di_context: Option<Arc<InjectionContext>>,
	request_admission: Option<Arc<dyn RequestAdmission>>,
	request_entry: Arc<RequestEntry>,
}

/// One-shot Hyper Upgrade state attached to a Reinhardt request.
#[doc(hidden)]
#[derive(Clone)]
pub struct HttpUpgradeContext {
	on_upgrade: Arc<Mutex<Option<hyper::upgrade::OnUpgrade>>>,
	tasks: mpsc::UnboundedSender<UpgradeTask>,
}

impl HttpUpgradeContext {
	fn new(
		on_upgrade: hyper::upgrade::OnUpgrade,
		tasks: mpsc::UnboundedSender<UpgradeTask>,
	) -> Self {
		Self {
			on_upgrade: Arc::new(Mutex::new(Some(on_upgrade))),
			tasks,
		}
	}

	/// Takes the one-shot Hyper Upgrade future.
	pub fn take_on_upgrade(&self) -> Option<hyper::upgrade::OnUpgrade> {
		self.on_upgrade
			.lock()
			.unwrap_or_else(|poisoned| poisoned.into_inner())
			.take()
	}

	/// Queues an Upgrade task in the listener-owned task set.
	pub fn spawn(&self, task: UpgradeTask) -> Result<(), UpgradeTask> {
		self.tasks.send(task).map_err(|error| error.0)
	}
}

/// HTTP Server with middleware support
pub struct HttpServer {
	max_body_size: u64,
	handler: Arc<dyn Handler>,
	pub(crate) middlewares: Vec<Arc<dyn Middleware>>,
	di_context: Option<Arc<InjectionContext>>,
	/// Applied instead of the default `Response::from` conversion for failures
	/// that reach the configured handler or middleware chain. Set through
	/// [`HttpServer::with_exception_handler`].
	exception_handler: Option<Arc<dyn ExceptionHandler>>,
	request_admission: Option<Arc<dyn RequestAdmission>>,
	accept_error_handler: Arc<dyn AcceptErrorHandler>,
	request_entry: RequestEntry,
}

impl HttpServer {
	/// Create a new server with the given handler
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_server::server::HttpServer;
	/// use reinhardt_http::Handler;
	/// use reinhardt_http::{Request, Response};
	///
	/// struct MyHandler;
	///
	/// #[async_trait::async_trait]
	/// impl Handler for MyHandler {
	///     async fn handle(&self, _req: Request) -> reinhardt_core::exception::Result<Response> {
	///         Ok(Response::ok().with_body("Hello"))
	///     }
	/// }
	///
	/// let server = HttpServer::new(MyHandler);
	/// ```
	pub fn new<H: Handler + 'static>(handler: H) -> Self {
		Self {
			max_body_size: DEFAULT_MAX_BODY_SIZE,
			handler: Arc::new(handler),
			middlewares: Vec::new(),
			di_context: None,
			exception_handler: None,
			request_admission: None,
			accept_error_handler: Arc::new(RetryAcceptErrors::default()),
			request_entry: RequestEntry::default(),
		}
	}

	/// Declare the peers allowed to vouch for forwarded request metadata.
	///
	/// Only requests whose connection comes from a trusted upstream may set
	/// the client address, the forwarded protocol, or an inbound request id.
	/// By default no peer is trusted. The set is attached to every request,
	/// so [`Request::get_client_ip`] uses it too.
	///
	/// # Examples
	///
	/// ```
	/// # use reinhardt_http::{Handler, Request, Response, TrustedUpstreams};
	/// # use reinhardt_server::HttpServer;
	/// # struct App;
	/// # #[async_trait::async_trait]
	/// # impl Handler for App {
	/// # async fn handle(&self, _: Request) -> reinhardt_http::Result<Response> { Ok(Response::ok()) }
	/// # }
	/// let server = HttpServer::new(App)
	///     .with_trusted_upstreams(TrustedUpstreams::parse(["10.0.0.0/8"]).unwrap());
	/// # let _ = server;
	/// ```
	pub fn with_trusted_upstreams(mut self, trusted_upstreams: TrustedUpstreams) -> Self {
		self.request_entry = self.request_entry.with_trusted_upstreams(trusted_upstreams);
		self
	}

	/// Set the request id header and the validator for inbound request ids.
	///
	/// Every response carries the request id header, including responses the
	/// server produces before the middleware chain runs.
	pub fn with_request_id_policy(mut self, policy: RequestIdPolicy) -> Self {
		self.request_entry = self.request_entry.with_request_id_policy(policy);
		self
	}

	/// The entry step configuration this server applies: trusted upstreams,
	/// request id policy and request span hook.
	///
	/// Pass a clone to another listener, such as a gRPC server's
	/// observability layer, so every protocol judges requests the same way.
	pub fn request_entry(&self) -> &RequestEntry {
		&self.request_entry
	}

	/// Run `hook` on every request span before the span is first entered.
	///
	/// The hook receives the W3C trace context accepted from a trusted
	/// upstream, if any. Use it to attach an OpenTelemetry parent:
	///
	/// ```ignore
	/// use tracing_opentelemetry::OpenTelemetrySpanExt;
	///
	/// let server = HttpServer::new(app).with_request_span_hook(RequestSpanHook::new(
	///     |span, trace_context| {
	///         if let Some(context) = trace_context {
	///             let _ = span.set_parent(remote_otel_context(context));
	///         }
	///     },
	/// ));
	/// ```
	pub fn with_request_span_hook(mut self, hook: RequestSpanHook) -> Self {
		self.request_entry = self.request_entry.with_span_hook(hook);
		self
	}

	/// Installs an exception handler for failures that reach the configured
	/// handler or middleware chain.
	///
	/// Covers errors from the wrapped handler and errors raised by middleware
	/// registered with [`HttpServer::with_middleware`]. Request parsing,
	/// request-size, and transport failures that occur before a request enters
	/// that chain retain their server-level behavior. Without one, in-chain
	/// errors are converted by `impl From<Error> for Response`.
	///
	/// # Examples
	///
	/// ```
	/// use async_trait::async_trait;
	/// use hyper::StatusCode;
	/// use reinhardt_http::{Error, ExceptionHandler, Request, Response};
	/// use reinhardt_server::server::HttpServer;
	/// use std::sync::Arc;
	///
	/// struct TeapotErrors;
	///
	/// #[async_trait]
	/// impl ExceptionHandler for TeapotErrors {
	///     async fn handle_exception(&self, _request: &Request, _error: Error) -> Response {
	///         Response::new(StatusCode::IM_A_TEAPOT)
	///     }
	/// }
	///
	/// struct MyHandler;
	///
	/// #[async_trait]
	/// impl reinhardt_http::Handler for MyHandler {
	///     async fn handle(&self, _request: Request) -> reinhardt_core::exception::Result<Response> {
	///         Ok(Response::ok())
	///     }
	/// }
	///
	/// let server = HttpServer::new(MyHandler)
	///     .with_exception_handler(Arc::new(TeapotErrors));
	/// # let _ = server;
	/// ```
	pub fn with_exception_handler(mut self, exception_handler: Arc<dyn ExceptionHandler>) -> Self {
		self.exception_handler = Some(exception_handler);
		self
	}

	/// Sets the request body budget in bytes for this server's listeners.
	///
	/// Defaults to 10 MiB. Zero permits only empty bodies. Requests exceeding
	/// the budget receive HTTP 413 before the handler runs, including bodies
	/// without Content-Length. An installed `RequestAdmission` policy retains
	/// control of its per-request budget and overrides this fallback.
	/// Standalone static connection adapters retain their 10 MiB default.
	///
	/// ```rust
	/// # use reinhardt_http::{Handler, Request, Response};
	/// # use reinhardt_server::HttpServer;
	/// # struct Upload;
	/// # #[async_trait::async_trait]
	/// # impl Handler for Upload {
	/// # async fn handle(&self, _: Request) -> reinhardt_http::Result<Response> { Ok(Response::ok()) }
	/// # }
	/// let server = HttpServer::new(Upload).with_max_body_size(12 * 1024 * 1024);
	/// # let _ = server;
	/// ```
	pub fn with_max_body_size(mut self, max_body_size: u64) -> Self {
		self.max_body_size = max_body_size;
		self
	}

	/// Check headers and acquire an owned admission resource before reading the body.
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

	/// Add a middleware to the server using builder pattern
	///
	/// Middlewares are executed in the order they are added.
	///
	/// # Examples
	///
	/// ```
	/// use std::sync::Arc;
	/// use reinhardt_server::server::HttpServer;
	/// use reinhardt_http::{Handler, Middleware};
	/// use reinhardt_http::{Request, Response};
	///
	/// struct MyHandler;
	/// struct MyMiddleware;
	///
	/// #[async_trait::async_trait]
	/// impl Handler for MyHandler {
	///     async fn handle(&self, _req: Request) -> reinhardt_core::exception::Result<Response> {
	///         Ok(Response::ok())
	///     }
	/// }
	///
	/// #[async_trait::async_trait]
	/// impl Middleware for MyMiddleware {
	///     async fn process(&self, request: Request, next: Arc<dyn Handler>) -> reinhardt_core::exception::Result<Response> {
	///         next.handle(request).await
	///     }
	/// }
	///
	/// let server = HttpServer::new(MyHandler)
	///     .with_middleware(MyMiddleware);
	/// ```
	pub fn with_middleware<M: Middleware + 'static>(mut self, middleware: M) -> Self {
		self.middlewares.push(Arc::new(middleware));
		self
	}

	/// Set the dependency injection context for the server
	///
	/// When set, the DI context will be automatically injected into each request,
	/// making it available for endpoints that use `#[inject]` parameters.
	///
	/// # Examples
	///
	/// ```rust,no_run,ignore
	/// # use reinhardt_di::{InjectionContext, SingletonScope};
	/// # use std::sync::Arc;
	/// # struct Router;
	/// # struct HttpServer { di_context: Option<Arc<InjectionContext>> }
	/// # impl HttpServer {
	/// #     fn new(_router: Router) -> Self { Self { di_context: None } }
	/// #     fn with_di_context(mut self, context: Arc<InjectionContext>) -> Self {
	/// #         self.di_context = Some(context);
	/// #         self
	/// #     }
	/// # }
	/// # let router = Router;
	/// let singleton = Arc::new(SingletonScope::new());
	/// let di_context = Arc::new(InjectionContext::builder(singleton).build());
	///
	/// let server = HttpServer::new(router)
	///     .with_di_context(di_context);
	/// ```
	pub fn with_di_context(mut self, context: Arc<InjectionContext>) -> Self {
		self.di_context = Some(context);
		self
	}

	/// Get a clone of the handler
	///
	/// This is useful for test utilities that need access to the handler.
	pub fn handler(&self) -> Arc<dyn Handler> {
		self.handler.clone()
	}

	/// Build the final handler with middleware chain
	///
	/// This creates a MiddlewareChain that wraps the handler with all configured middlewares.
	fn build_handler(&self) -> Arc<dyn Handler> {
		// Route the wrapped handler's errors through an installed handler. This is
		// what covers the no-middleware case, where no chain exists to convert them.
		let handler: Arc<dyn Handler> = match self.exception_handler.as_ref() {
			Some(exception_handler) => Arc::new(ExceptionHandlingHandler::new(
				self.handler.clone(),
				Arc::clone(exception_handler),
			)),
			None => self.handler.clone(),
		};

		if self.middlewares.is_empty() {
			return handler;
		}

		// The chain converts errors raised by middleware itself, so it needs the
		// handler independently of the adapter above.
		let mut chain = MiddlewareChain::new(handler);
		if let Some(exception_handler) = self.exception_handler.as_ref() {
			chain = chain.with_exception_handler(Arc::clone(exception_handler));
		}
		for middleware in &self.middlewares {
			chain.add_middleware(middleware.clone());
		}

		Arc::new(chain)
	}
	/// Start the server and listen on the given address
	///
	/// This method starts the server and begins accepting connections.
	/// It runs until binding fails or the accept error handler stops the server.
	///
	/// # Examples
	///
	/// ```no_run
	/// use std::net::SocketAddr;
	/// use reinhardt_server::server::HttpServer;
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
	/// let server = HttpServer::new(MyHandler);
	/// let addr: SocketAddr = "127.0.0.1:8080".parse()?;
	/// server.listen(addr).await?;
	/// # Ok(())
	/// # }
	/// ```
	pub async fn listen(self, addr: SocketAddr) -> Result<(), Box<dyn std::error::Error>> {
		let listener = TcpListener::bind(addr).await?;
		self.listen_on_with_shutdown(
			listener,
			ShutdownCoordinator::new(std::time::Duration::from_secs(30)),
		)
		.await
	}

	/// Start the server with graceful shutdown support
	///
	/// This method starts the server and listens for shutdown signals.
	/// When a shutdown signal is received, it stops accepting new connections
	/// and waits for existing connections to complete.
	///
	/// # Examples
	///
	/// ```no_run
	/// use std::net::SocketAddr;
	/// use std::time::Duration;
	/// use reinhardt_server::server::{HttpServer, ShutdownCoordinator};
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
	/// let server = HttpServer::new(MyHandler);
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
		self.listen_on_with_shutdown(listener, coordinator).await
	}

	/// Serves a pre-bound listener and owns every connection and Upgrade task.
	#[doc(hidden)]
	pub async fn listen_on_with_shutdown(
		self,
		listener: TcpListener,
		coordinator: ShutdownCoordinator,
	) -> Result<(), Box<dyn std::error::Error>> {
		// Build the handler with middleware chain
		let services = ConnectionServices {
			max_body_size: self.max_body_size,
			handler: self.build_handler(),
			di_context: self.di_context.clone(),
			request_admission: self.request_admission.clone(),
			request_entry: Arc::new(self.request_entry.clone()),
		};
		let mut shutdown_rx = coordinator.subscribe();
		let (upgrade_tx, mut upgrade_rx) = mpsc::unbounded_channel::<UpgradeTask>();
		let mut tasks = JoinSet::new();
		let mut accept_error = None;
		// While it waits to retry a failed accept, the server keeps serving
		// accepted connections and answering shutdown.
		let mut acceptor = Acceptor::new(Arc::clone(&self.accept_error_handler));

		loop {
			if coordinator.is_shutdown() {
				break;
			}
			tokio::select! {
				result = acceptor.accept(&listener) => {
					let (stream, socket_addr) = match result {
						Ok(connection) => connection,
						Err(error) => {
							accept_error = Some(error);
							coordinator.shutdown();
							break;
						}
					};
					let services = services.clone();
					let conn_shutdown = coordinator.subscribe();
					let shutdown_started = coordinator.is_shutdown();
					let upgrade_tx = upgrade_tx.clone();

					tasks.spawn(async move {
						if let Err(err) = Self::handle_connection_tracked(
							stream,
							socket_addr,
							services,
							upgrade_tx,
							conn_shutdown,
							shutdown_started,
						).await {
							eprintln!("Error handling connection: {:?}", err);
						}
					});
				}
				Some(task) = upgrade_rx.recv() => {
					tasks.spawn(task);
				}
				Some(result) = tasks.join_next(), if !tasks.is_empty() => {
					if let Err(error) = result {
						eprintln!("Server task failed: {error}");
					}
				}
				_ = shutdown_rx.recv() => break,
			}
		}

		drop(upgrade_tx);
		let graceful = async {
			loop {
				while let Ok(task) = upgrade_rx.try_recv() {
					tasks.spawn(task);
				}
				if tasks.is_empty() && upgrade_rx.is_closed() {
					break;
				}
				tokio::select! {
					Some(task) = upgrade_rx.recv() => {
						tasks.spawn(task);
					}
					Some(result) = tasks.join_next(), if !tasks.is_empty() => {
						if let Err(error) = result {
							eprintln!("Server task failed during shutdown: {error}");
						}
					}
				}
			}
		};
		if timeout(coordinator.timeout_duration(), graceful)
			.await
			.is_err()
		{
			tasks.abort_all();
			while tasks.join_next().await.is_some() {}
			upgrade_rx.close();
			while let Ok(task) = upgrade_rx.try_recv() {
				tasks.spawn(task);
			}
			tasks.abort_all();
			while tasks.join_next().await.is_some() {}
		}
		coordinator.notify_shutdown_complete();

		match accept_error {
			Some(error) => Err(error.into()),
			None => Ok(()),
		}
	}
	/// Handle a single TCP connection by processing HTTP requests
	///
	/// This is an internal method used by the server to process individual connections.
	///
	/// # Examples
	///
	/// ```no_run
	/// use std::sync::Arc;
	/// use std::net::SocketAddr;
	/// use tokio::net::TcpStream;
	/// use reinhardt_server::server::HttpServer;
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
	/// let addr: SocketAddr = "127.0.0.1:8080".parse()?;
	/// let stream = TcpStream::connect(addr).await?;
	/// let socket_addr = stream.peer_addr()?;
	/// HttpServer::handle_connection(stream, socket_addr, Arc::new(MyHandler), None).await?;
	/// # Ok(())
	/// # }
	/// ```
	pub async fn handle_connection(
		stream: TcpStream,
		socket_addr: SocketAddr,
		handler: Arc<dyn Handler>,
		di_context: Option<Arc<InjectionContext>>,
	) -> Result<(), Box<dyn std::error::Error>> {
		Self::handle_connection_with(
			stream,
			socket_addr,
			move |request| {
				let handler = Arc::clone(&handler);
				async move { handler.as_ref().handle(request).await }
			},
			di_context,
		)
		.await
	}

	async fn handle_connection_tracked(
		stream: TcpStream,
		socket_addr: SocketAddr,
		services: ConnectionServices,
		upgrade_tasks: mpsc::UnboundedSender<UpgradeTask>,
		mut shutdown: tokio::sync::broadcast::Receiver<()>,
		shutdown_started: bool,
	) -> Result<(), Box<dyn std::error::Error>> {
		let io = TokioIo::new(stream);
		let service = service_fn(move |req| {
			let ConnectionServices {
				max_body_size,
				handler,
				di_context,
				request_admission,
				request_entry,
			} = services.clone();
			let upgrade_tasks = upgrade_tasks.clone();

			handle_request_with(
				req,
				move |request| {
					let handler = Arc::clone(&handler);
					async move { handler.as_ref().handle(request).await }
				},
				socket_addr,
				di_context,
				request_admission,
				request_entry,
				max_body_size,
				Some(upgrade_tasks),
			)
		});

		let connection = http1::Builder::new()
			.serve_connection(io, service)
			.with_upgrades();
		tokio::pin!(connection);
		if shutdown_started {
			connection.as_mut().graceful_shutdown();
		} else {
			tokio::select! {
				result = connection.as_mut() => {
					result?;
					return Ok(());
				}
				_ = shutdown.recv() => {
					connection.as_mut().graceful_shutdown();
				}
			}
		}
		connection.as_mut().await?;
		Ok(())
	}

	/// Handle a single TCP connection with a concrete request handler function.
	///
	/// This lower-level adapter is useful when callers can keep their routing
	/// entry point concrete, avoiding the boxed future required by
	/// `Arc<dyn Handler>`.
	pub async fn handle_connection_with<F, Fut>(
		stream: TcpStream,
		socket_addr: SocketAddr,
		handler: F,
		di_context: Option<Arc<InjectionContext>>,
	) -> Result<(), Box<dyn std::error::Error>>
	where
		F: Fn(Request) -> Fut + Clone + Send + Sync + 'static,
		Fut: Future<Output = reinhardt_http::Result<Response>> + Send + 'static,
	{
		let io = TokioIo::new(stream);
		let (upgrade_tasks, upgrade_rx) = mpsc::unbounded_channel();
		let request_entry = Arc::new(RequestEntry::default());
		let service = service_fn(move |req| {
			let handler = handler.clone();
			let di_context = di_context.clone();
			let upgrade_tasks = upgrade_tasks.clone();

			handle_request_with(
				req,
				handler,
				socket_addr,
				di_context,
				None,
				Arc::clone(&request_entry),
				DEFAULT_MAX_BODY_SIZE,
				Some(upgrade_tasks),
			)
		});

		serve_connection_with_upgrades(
			http1::Builder::new()
				.serve_connection(io, service)
				.with_upgrades(),
			upgrade_rx,
		)
		.await?;

		Ok(())
	}

	/// Handle a single TCP connection with a synchronous request handler.
	///
	/// This is a lower-overhead variant for routes that complete without
	/// awaiting after the request body has been collected.
	pub async fn handle_connection_sync<F>(
		stream: TcpStream,
		socket_addr: SocketAddr,
		handler: F,
		di_context: Option<Arc<InjectionContext>>,
	) -> Result<(), Box<dyn std::error::Error>>
	where
		F: Fn(Request) -> reinhardt_http::Result<Response> + Clone + Send + Sync + 'static,
	{
		Self::handle_connection_sync_with_precheck(
			stream,
			socket_addr,
			|_, _, _| None,
			handler,
			di_context,
		)
		.await
	}

	/// Handle a single TCP connection with a synchronous request handler and a
	/// pre-request fast path.
	///
	/// The precheck runs only after the adapter has verified that the incoming
	/// request has no body. When it returns a response, the adapter skips full
	/// [`Request`] construction.
	pub async fn handle_connection_sync_with_precheck<F, P>(
		stream: TcpStream,
		socket_addr: SocketAddr,
		precheck: P,
		handler: F,
		di_context: Option<Arc<InjectionContext>>,
	) -> Result<(), Box<dyn std::error::Error>>
	where
		F: Fn(Request) -> reinhardt_http::Result<Response> + Clone + Send + Sync + 'static,
		P: Fn(&Method, &Uri, &HeaderMap) -> Option<reinhardt_http::Result<Response>>
			+ Clone
			+ Send
			+ Sync
			+ 'static,
	{
		let io = TokioIo::new(stream);
		let (upgrade_tasks, upgrade_rx) = mpsc::unbounded_channel();
		let request_entry = Arc::new(RequestEntry::default());
		let service = service_fn(move |req| {
			let handler = handler.clone();
			let precheck = precheck.clone();
			let request_entry = Arc::clone(&request_entry);
			let di_context = di_context.clone();
			let upgrade_tasks = upgrade_tasks.clone();

			handle_request_sync_with_precheck(
				req,
				precheck,
				handler,
				socket_addr,
				di_context,
				request_entry,
				DEFAULT_MAX_BODY_SIZE,
				Some(upgrade_tasks),
			)
		});

		serve_connection_with_upgrades(
			http1::Builder::new()
				.serve_connection(io, service)
				.with_upgrades(),
			upgrade_rx,
		)
		.await?;

		Ok(())
	}
}

async fn serve_connection_with_upgrades<F>(
	connection: F,
	mut upgrade_rx: mpsc::UnboundedReceiver<UpgradeTask>,
) -> Result<(), hyper::Error>
where
	F: Future<Output = Result<(), hyper::Error>>,
{
	let mut tasks = JoinSet::new();
	tokio::pin!(connection);
	let result = loop {
		tokio::select! {
			result = connection.as_mut() => break result,
			Some(task) = upgrade_rx.recv() => {
				tasks.spawn(task);
			}
			Some(result) = tasks.join_next(), if !tasks.is_empty() => {
				if let Err(error) = result {
					eprintln!("HTTP upgrade task failed: {error}");
				}
			}
		}
	};
	result?;

	while let Ok(task) = upgrade_rx.try_recv() {
		tasks.spawn(task);
	}
	drop(upgrade_rx);
	while let Some(result) = tasks.join_next().await {
		if let Err(error) = result {
			eprintln!("HTTP upgrade task failed after connection: {error}");
		}
	}

	Ok(())
}

/// Default maximum request body size (10 MB)
const DEFAULT_MAX_BODY_SIZE: u64 = 10 * 1024 * 1024;
type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Run the request entry step, then `serve` inside the request span.
///
/// The entry step assigns the request id before admission, so every
/// response, including ones the server produces itself, carries it.
pub(super) async fn observe_request<Fut>(
	req: hyper::Request<Incoming>,
	remote_addr: SocketAddr,
	request_entry: &RequestEntry,
	serve: impl FnOnce(hyper::Request<Incoming>, EnteredRequest) -> Fut,
) -> Result<hyper::Response<AccessLoggedBody>, BoxError>
where
	Fut: Future<Output = Result<hyper::Response<ServerResponseBody>, BoxError>>,
{
	let (mut parts, body) = req.into_parts();
	let entered = request_entry.enter_http(
		&parts.method,
		parts.uri.path(),
		&mut parts.headers,
		Some(remote_addr.ip()),
	);
	let method = parts.method.clone();
	// Dropped as aborted if serving fails or the connection cancels it.
	let mut access_log = entered.access_log(parts.version);
	let span = entered.span().clone();
	let mut response = serve(hyper::Request::from_parts(parts, body), entered.clone())
		.instrument(span)
		.await?;
	let status = response.status();
	entered.finish_response(status, response.headers_mut());
	access_log.set_status(status);
	Ok(response.map(|body| AccessLoggedBody::new(body, access_log, is_bodyless(&method, status))))
}

#[allow(clippy::too_many_arguments)] // Connection services are passed individually so each listener can clone only what it uses.
async fn handle_request_with<F, Fut>(
	req: hyper::Request<Incoming>,
	handler: F,
	remote_addr: SocketAddr,
	di_context: Option<Arc<InjectionContext>>,
	request_admission: Option<Arc<dyn RequestAdmission>>,
	request_entry: Arc<RequestEntry>,
	max_body_size: u64,
	upgrade_tasks: Option<mpsc::UnboundedSender<UpgradeTask>>,
) -> Result<hyper::Response<AccessLoggedBody>, BoxError>
where
	F: Fn(Request) -> Fut + Clone + Send + Sync + 'static,
	Fut: Future<Output = reinhardt_http::Result<Response>> + Send + 'static,
{
	observe_request(req, remote_addr, &request_entry, |req, entered| {
		serve_request_with(
			req,
			handler,
			remote_addr,
			di_context,
			request_admission,
			entered,
			max_body_size,
			upgrade_tasks,
		)
	})
	.await
}

#[allow(clippy::too_many_arguments)] // Mirrors handle_request_with plus the entry step's result.
async fn serve_request_with<F, Fut>(
	mut req: hyper::Request<Incoming>,
	handler: F,
	remote_addr: SocketAddr,
	di_context: Option<Arc<InjectionContext>>,
	request_admission: Option<Arc<dyn RequestAdmission>>,
	entered: EnteredRequest,
	max_body_size: u64,
	upgrade_tasks: Option<mpsc::UnboundedSender<UpgradeTask>>,
) -> Result<hyper::Response<ServerResponseBody>, BoxError>
where
	F: Fn(Request) -> Fut + Clone + Send + Sync + 'static,
	Fut: Future<Output = reinhardt_http::Result<Response>> + Send + 'static,
{
	let upgrade_context =
		upgrade_tasks.map(|tasks| HttpUpgradeContext::new(hyper::upgrade::on(&mut req), tasks));
	let (parts, body) = req.into_parts();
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

	let body_bytes = match request_body_plan(&parts.method, &parts.headers, max_body_size) {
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
			Ok(Err(error)) if error.is_too_large() => return Ok(request_body_too_large_response()),
			Ok(Err(error)) => return Err(error.into_box_error()),
		},
		RequestBodyPlan::RejectTooLarge => return Ok(request_body_too_large_response()),
	};

	// Create reinhardt Request
	let mut request = Request::from_hyper_parts(
		parts.method,
		parts.uri,
		parts.version,
		parts.headers,
		body_bytes,
		false,
		Some(remote_addr),
	);

	entered.attach(&request);

	// Set DI context if available
	if let Some(ctx) = di_context {
		request.set_di_context(ctx);
	}
	if let Some(upgrade_context) = upgrade_context {
		request.extensions.insert(upgrade_context);
	}
	if admission.is_some() {
		request.extensions.insert(PreBodyAdmitted);
	}

	// Handle request.
	// The middleware chain converts handler errors to responses internally
	// (in ConditionalComposedHandler) so that middleware post-processing
	// always runs. This unwrap_or_else is a safety net for errors that
	// escape the chain (e.g., middleware-internal failures without a chain).
	#[cfg(debug_assertions)]
	let request_path_for_warning = {
		let path = request.uri.path();
		if path.contains('.') && !path.ends_with(".json") {
			Some(path.to_string())
		} else {
			None
		}
	};
	let response = handler(request).await.unwrap_or_else(|e| {
		#[cfg(debug_assertions)]
		if let Some(request_path) = request_path_for_warning.as_deref() {
			eprintln!(
				"[reinhardt WARN] Non-API request hit error-to-JSON conversion: path={}, error={}",
				request_path, e
			);
		}
		Response::from(e)
	});

	Ok(into_hyper_response(response))
}

#[allow(clippy::too_many_arguments)] // Connection services are passed individually so each listener can clone only what it uses.
async fn handle_request_sync_with_precheck<F, P>(
	req: hyper::Request<Incoming>,
	precheck: P,
	handler: F,
	remote_addr: SocketAddr,
	di_context: Option<Arc<InjectionContext>>,
	request_entry: Arc<RequestEntry>,
	max_body_size: u64,
	upgrade_tasks: Option<mpsc::UnboundedSender<UpgradeTask>>,
) -> Result<hyper::Response<AccessLoggedBody>, BoxError>
where
	F: Fn(Request) -> reinhardt_http::Result<Response> + Clone + Send + Sync + 'static,
	P: Fn(&Method, &Uri, &HeaderMap) -> Option<reinhardt_http::Result<Response>>
		+ Clone
		+ Send
		+ Sync
		+ 'static,
{
	observe_request(req, remote_addr, &request_entry, |req, entered| {
		serve_request_sync_with_precheck(
			req,
			precheck,
			handler,
			remote_addr,
			di_context,
			entered,
			max_body_size,
			upgrade_tasks,
		)
	})
	.await
}

#[allow(clippy::too_many_arguments)] // Mirrors handle_request_sync_with_precheck plus the entry step's result.
async fn serve_request_sync_with_precheck<F, P>(
	mut req: hyper::Request<Incoming>,
	precheck: P,
	handler: F,
	remote_addr: SocketAddr,
	di_context: Option<Arc<InjectionContext>>,
	entered: EnteredRequest,
	max_body_size: u64,
	upgrade_tasks: Option<mpsc::UnboundedSender<UpgradeTask>>,
) -> Result<hyper::Response<ServerResponseBody>, BoxError>
where
	F: Fn(Request) -> reinhardt_http::Result<Response> + Clone + Send + Sync + 'static,
	P: Fn(&Method, &Uri, &HeaderMap) -> Option<reinhardt_http::Result<Response>>
		+ Clone
		+ Send
		+ Sync
		+ 'static,
{
	let upgrade_context =
		upgrade_tasks.map(|tasks| HttpUpgradeContext::new(hyper::upgrade::on(&mut req), tasks));
	let (parts, body) = req.into_parts();

	let body_plan = request_body_plan(&parts.method, &parts.headers, max_body_size);
	if body_plan == RequestBodyPlan::Empty
		&& di_context.is_none()
		&& !is_upgrade_candidate(&parts.headers)
		&& let Some(response) = precheck(&parts.method, &parts.uri, &parts.headers)
	{
		return Ok(into_hyper_response(
			response.unwrap_or_else(reinhardt_http::Response::from),
		));
	}

	let body_bytes = match body_plan {
		RequestBodyPlan::Empty => Bytes::new(),
		RequestBodyPlan::Collect => match collect_request_body(body, max_body_size).await {
			Ok(body) => body,
			Err(error) if error.is_too_large() => return Ok(request_body_too_large_response()),
			Err(error) => return Err(error.into_box_error()),
		},
		RequestBodyPlan::RejectTooLarge => return Ok(request_body_too_large_response()),
	};

	let mut request = Request::from_hyper_parts(
		parts.method,
		parts.uri,
		parts.version,
		parts.headers,
		body_bytes,
		false,
		Some(remote_addr),
	);

	entered.attach(&request);
	if let Some(ctx) = di_context {
		request.set_di_context(ctx);
	}
	if let Some(upgrade_context) = upgrade_context {
		request.extensions.insert(upgrade_context);
	}

	#[cfg(debug_assertions)]
	let request_path_for_warning = {
		let path = request.uri.path();
		if path.contains('.') && !path.ends_with(".json") {
			Some(path.to_string())
		} else {
			None
		}
	};
	let response = handler(request).unwrap_or_else(|e| {
		#[cfg(debug_assertions)]
		if let Some(request_path) = request_path_for_warning.as_deref() {
			eprintln!(
				"[reinhardt WARN] Non-API request hit error-to-JSON conversion: path={}, error={}",
				request_path, e
			);
		}
		Response::from(e)
	});

	Ok(into_hyper_response(response))
}

fn is_upgrade_candidate(headers: &HeaderMap) -> bool {
	headers.contains_key(hyper::header::UPGRADE)
		|| headers
			.get_all(hyper::header::CONNECTION)
			.iter()
			.filter_map(|value| value.to_str().ok())
			.flat_map(|value| value.split(','))
			.any(|token| token.trim().eq_ignore_ascii_case("upgrade"))
}

/// Helper function to create and run a server
///
/// This is a convenience function that creates an `HttpServer` and starts listening.
///
/// # Examples
///
/// ```no_run
/// use std::net::SocketAddr;
/// use reinhardt_server::server::serve;
/// use reinhardt_http::Handler;
/// use reinhardt_http::{Request, Response};
///
/// struct MyHandler;
///
/// #[async_trait::async_trait]
/// impl Handler for MyHandler {
///     async fn handle(&self, _req: Request) -> reinhardt_core::exception::Result<Response> {
///         Ok(Response::ok().with_body("Hello, World!"))
///     }
/// }
///
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// let addr: SocketAddr = "127.0.0.1:3000".parse()?;
/// serve(addr, MyHandler).await?;
/// # Ok(())
/// # }
/// ```
pub async fn serve<H: Handler + 'static>(
	addr: SocketAddr,
	handler: H,
) -> Result<(), Box<dyn std::error::Error>> {
	let server = HttpServer::new(handler);
	server.listen(addr).await
}

/// Helper function to create and run a server with graceful shutdown
///
/// This function sets up a server with shutdown signal handling and graceful shutdown support.
///
/// # Examples
///
/// ```no_run
/// use std::net::SocketAddr;
/// use std::time::Duration;
/// use reinhardt_server::server::{serve_with_shutdown, shutdown_signal, ShutdownCoordinator};
/// use reinhardt_http::Handler;
/// use reinhardt_http::{Request, Response};
///
/// struct MyHandler;
///
/// #[async_trait::async_trait]
/// impl Handler for MyHandler {
///     async fn handle(&self, _req: Request) -> reinhardt_core::exception::Result<Response> {
///         Ok(Response::ok().with_body("Hello, World!"))
///     }
/// }
///
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// let addr: SocketAddr = "127.0.0.1:3000".parse()?;
/// let coordinator = ShutdownCoordinator::new(Duration::from_secs(30));
///
/// tokio::select! {
///     result = serve_with_shutdown(addr, MyHandler, coordinator.clone()) => {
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
pub async fn serve_with_shutdown<H: Handler + 'static>(
	addr: SocketAddr,
	handler: H,
	coordinator: ShutdownCoordinator,
) -> Result<(), Box<dyn std::error::Error>> {
	let server = HttpServer::new(handler);
	server.listen_with_shutdown(addr, coordinator).await
}

#[cfg(test)]
mod tests {
	use super::*;
	use rstest::rstest;
	use std::sync::atomic::{AtomicUsize, Ordering};

	struct CountingAdmission(Arc<AtomicUsize>);
	struct AdmissionGuard(Arc<AtomicUsize>);

	impl Drop for AdmissionGuard {
		fn drop(&mut self) {
			self.0.fetch_sub(1, Ordering::SeqCst);
		}
	}

	#[async_trait::async_trait]
	impl RequestAdmission for CountingAdmission {
		async fn admit(
			&self,
			_head: RequestHead<'_>,
		) -> Result<super::super::AdmittedRequest, Response> {
			self.0.fetch_add(1, Ordering::SeqCst);
			Ok(super::super::AdmittedRequest::new(
				3,
				std::time::Duration::from_secs(1),
				AdmissionGuard(self.0.clone()),
			))
		}
	}

	struct AdmittedHandler(Arc<AtomicUsize>);

	#[async_trait::async_trait]
	impl Handler for AdmittedHandler {
		async fn handle(&self, request: Request) -> reinhardt_core::exception::Result<Response> {
			assert!(request.extensions.get::<PreBodyAdmitted>().is_some());
			self.0.fetch_add(1, Ordering::SeqCst);
			Ok(Response::ok())
		}
	}

	#[tokio::test]
	async fn request_admission_rejects_before_handler_and_releases_guard() {
		let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
		let address = listener.local_addr().unwrap();
		let coordinator = ShutdownCoordinator::new(std::time::Duration::from_secs(2));
		let active = Arc::new(AtomicUsize::new(0));
		let handled = Arc::new(AtomicUsize::new(0));
		let server_coordinator = coordinator.clone();
		let server_task = tokio::spawn({
			let active = active.clone();
			let handled = handled.clone();
			async move {
				HttpServer::new(AdmittedHandler(handled))
					.with_max_body_size(1)
					.with_request_admission(Arc::new(CountingAdmission(active)))
					.listen_on_with_shutdown(listener, server_coordinator)
					.await
					.unwrap();
			}
		});
		let client = reqwest::Client::new();
		let url = format!("http://{address}/upload");
		let rejected = client.post(&url).body("four").send().await.unwrap();
		assert_eq!(rejected.status(), StatusCode::PAYLOAD_TOO_LARGE);
		assert_eq!(handled.load(Ordering::SeqCst), 0);
		assert_eq!(active.load(Ordering::SeqCst), 0);
		let accepted = client.post(&url).body("yes").send().await.unwrap();
		assert_eq!(accepted.status(), StatusCode::OK);
		assert_eq!(handled.load(Ordering::SeqCst), 1);
		assert_eq!(active.load(Ordering::SeqCst), 0);
		coordinator.shutdown();
		server_task.await.unwrap();
	}

	struct TestHandler;

	#[async_trait::async_trait]
	impl Handler for TestHandler {
		async fn handle(&self, _request: Request) -> reinhardt_core::exception::Result<Response> {
			Ok(Response::ok().with_body("Hello, World!"))
		}
	}

	#[tokio::test]
	async fn test_http_server_creation() {
		let _server = HttpServer::new(TestHandler);
		// Just verify server can be created without panicking
	}

	#[tokio::test]
	async fn test_http_server_with_middleware() {
		use reinhardt_http::Middleware;

		struct TestMiddleware {
			prefix: String,
		}

		#[async_trait::async_trait]
		impl Middleware for TestMiddleware {
			async fn process(
				&self,
				request: Request,
				next: Arc<dyn Handler>,
			) -> reinhardt_core::exception::Result<Response> {
				let response = next.handle(request).await?;
				let current_body = String::from_utf8(response.body.to_vec()).unwrap_or_default();
				let new_body = format!("{}{}", self.prefix, current_body);
				Ok(Response::ok().with_body(new_body))
			}
		}

		let server = HttpServer::new(TestHandler).with_middleware(TestMiddleware {
			prefix: "Middleware: ".to_string(),
		});

		// Verify middleware is added
		assert_eq!(server.middlewares.len(), 1);
	}

	#[tokio::test]
	async fn test_http_server_multiple_middlewares() {
		use reinhardt_http::Middleware;

		struct PrefixMiddleware {
			prefix: String,
		}

		#[async_trait::async_trait]
		impl Middleware for PrefixMiddleware {
			async fn process(
				&self,
				request: Request,
				next: Arc<dyn Handler>,
			) -> reinhardt_core::exception::Result<Response> {
				let response = next.handle(request).await?;
				let current_body = String::from_utf8(response.body.to_vec()).unwrap_or_default();
				let new_body = format!("{}{}", self.prefix, current_body);
				Ok(Response::ok().with_body(new_body))
			}
		}

		let server = HttpServer::new(TestHandler)
			.with_middleware(PrefixMiddleware {
				prefix: "MW1:".to_string(),
			})
			.with_middleware(PrefixMiddleware {
				prefix: "MW2:".to_string(),
			});

		assert_eq!(server.middlewares.len(), 2);
	}

	#[tokio::test]
	async fn test_middleware_chain_execution() {
		use bytes::Bytes;
		use hyper::{HeaderMap, Method, Version};
		use reinhardt_http::Middleware;

		struct PrefixMiddleware {
			prefix: String,
		}

		#[async_trait::async_trait]
		impl Middleware for PrefixMiddleware {
			async fn process(
				&self,
				request: Request,
				next: Arc<dyn Handler>,
			) -> reinhardt_core::exception::Result<Response> {
				let response = next.handle(request).await?;
				let current_body = String::from_utf8(response.body.to_vec()).unwrap_or_default();
				let new_body = format!("{}{}", self.prefix, current_body);
				Ok(Response::ok().with_body(new_body))
			}
		}

		let server = HttpServer::new(TestHandler)
			.with_middleware(PrefixMiddleware {
				prefix: "First:".to_string(),
			})
			.with_middleware(PrefixMiddleware {
				prefix: "Second:".to_string(),
			});

		// Build the handler with middleware chain
		let handler = server.build_handler();

		// Create a test request
		let request = Request::builder()
			.method(Method::GET)
			.uri("/")
			.version(Version::HTTP_11)
			.headers(HeaderMap::new())
			.body(Bytes::new())
			.build()
			.unwrap();

		// Execute the handler
		let response = handler.handle(request).await.unwrap();
		let body = String::from_utf8(response.body.to_vec()).unwrap();

		// Middlewares should be applied in order: First -> Second -> Handler
		assert_eq!(body, "First:Second:Hello, World!");
	}

	/// Handler that returns a database error containing sensitive internal details
	struct ErrorHandler {
		error_message: String,
		error_kind: reinhardt_core::exception::DatabaseErrorKind,
	}

	#[async_trait::async_trait]
	impl Handler for ErrorHandler {
		async fn handle(&self, _request: Request) -> reinhardt_core::exception::Result<Response> {
			Err(reinhardt_core::exception::DatabaseError::new(
				self.error_kind,
				self.error_message.clone(),
			)
			.into())
		}
	}

	#[rstest]
	#[case::database_connection_string(
		"postgres://admin:s3cret@10.0.0.5/prod_db: connection refused",
		"postgres",
		reinhardt_core::exception::DatabaseErrorKind::Connection,
		StatusCode::SERVICE_UNAVAILABLE
	)]
	#[case::internal_file_path(
		"/opt/app/config/secrets.yml: file not found",
		"/opt/app",
		reinhardt_core::exception::DatabaseErrorKind::Configuration,
		StatusCode::INTERNAL_SERVER_ERROR
	)]
	#[case::sql_query_details(
		"SELECT * FROM users WHERE password = 'hash123': syntax error",
		"SELECT",
		reinhardt_core::exception::DatabaseErrorKind::Query,
		StatusCode::INTERNAL_SERVER_ERROR
	)]
	#[case::serialization_details(
		"failed to serialize field `password_hash`",
		"password_hash",
		reinhardt_core::exception::DatabaseErrorKind::Serialization,
		StatusCode::INTERNAL_SERVER_ERROR
	)]
	#[tokio::test]
	async fn test_error_handler_does_not_leak_internal_details(
		#[case] sensitive_message: &str,
		#[case] leaked_fragment: &str,
		#[case] error_kind: reinhardt_core::exception::DatabaseErrorKind,
		#[case] expected_status: StatusCode,
	) {
		// Arrange
		let server = HttpServer::new(ErrorHandler {
			error_message: sensitive_message.to_string(),
			error_kind,
		});
		let handler = server.build_handler();
		let request = Request::builder()
			.method(hyper::Method::GET)
			.uri("/")
			.version(hyper::Version::HTTP_11)
			.headers(hyper::HeaderMap::new())
			.body(Bytes::new())
			.build()
			.unwrap();

		// Act
		let response = handler.handle(request).await.unwrap_or_else(Response::from);
		let body = String::from_utf8(response.body.to_vec()).unwrap();

		// Assert
		assert_eq!(response.status, expected_status);
		assert!(
			!body.contains(leaked_fragment),
			"Response body must not contain internal details '{leaked_fragment}', but got: {body}"
		);
	}

	struct TrackedUpgradeTaskHandler {
		started: Arc<tokio::sync::Notify>,
		release: Arc<tokio::sync::Notify>,
	}

	#[async_trait::async_trait]
	impl Handler for TrackedUpgradeTaskHandler {
		async fn handle(&self, request: Request) -> reinhardt_core::exception::Result<Response> {
			let upgrade = request.extensions.get::<HttpUpgradeContext>().unwrap();
			let started = Arc::clone(&self.started);
			let release = Arc::clone(&self.release);
			let queued = upgrade.spawn(Box::pin(async move {
				started.notify_one();
				release.notified().await;
			}));
			assert!(queued.is_ok());
			Ok(Response::ok().with_body("tracked"))
		}
	}

	#[tokio::test]
	async fn listen_on_waits_for_queued_upgrade_tasks() {
		let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
		let address = listener.local_addr().unwrap();
		let coordinator = ShutdownCoordinator::new(std::time::Duration::from_secs(2));
		let started = Arc::new(tokio::sync::Notify::new());
		let release = Arc::new(tokio::sync::Notify::new());
		let handler = TrackedUpgradeTaskHandler {
			started: Arc::clone(&started),
			release: Arc::clone(&release),
		};
		let server_coordinator = coordinator.clone();
		let server_task = tokio::spawn(async move {
			HttpServer::new(handler)
				.listen_on_with_shutdown(listener, server_coordinator)
				.await
				.unwrap();
		});

		let response = reqwest::get(format!("http://{address}/")).await.unwrap();
		assert_eq!(response.status(), StatusCode::OK);
		assert_eq!(response.text().await.unwrap(), "tracked");
		started.notified().await;
		coordinator.shutdown();
		tokio::time::sleep(std::time::Duration::from_millis(25)).await;
		assert!(!server_task.is_finished());
		release.notify_one();
		tokio::time::timeout(std::time::Duration::from_secs(1), server_task)
			.await
			.unwrap()
			.unwrap();
	}

	#[tokio::test]
	async fn handle_connection_with_runs_queued_upgrade_tasks() {
		use tokio::io::{AsyncReadExt, AsyncWriteExt};

		let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
		let address = listener.local_addr().unwrap();
		let started = Arc::new(tokio::sync::Notify::new());
		let release = Arc::new(tokio::sync::Notify::new());
		let server_task = tokio::spawn({
			let started = Arc::clone(&started);
			let release = Arc::clone(&release);
			async move {
				let (stream, socket_addr) = listener.accept().await.unwrap();
				HttpServer::handle_connection_with(
					stream,
					socket_addr,
					move |request| {
						let started = Arc::clone(&started);
						let release = Arc::clone(&release);
						async move {
							let upgrade = request.extensions.get::<HttpUpgradeContext>().unwrap();
							let queued = upgrade.spawn(Box::pin(async move {
								started.notify_one();
								release.notified().await;
							}));
							assert!(queued.is_ok());
							Ok(Response::ok().with_body("adapter"))
						}
					},
					None,
				)
				.await
				.unwrap();
			}
		});

		let mut client = TcpStream::connect(address).await.unwrap();
		client
			.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
			.await
			.unwrap();
		let mut response = [0u8; 256];
		let bytes = client.read(&mut response).await.unwrap();
		assert!(String::from_utf8_lossy(&response[..bytes]).contains("adapter"));
		started.notified().await;
		assert!(!server_task.is_finished());

		release.notify_one();
		tokio::time::timeout(std::time::Duration::from_secs(1), server_task)
			.await
			.unwrap()
			.unwrap();
	}

	struct InFlightHandler {
		entered: Arc<tokio::sync::Notify>,
		release: Arc<tokio::sync::Notify>,
	}

	#[async_trait::async_trait]
	impl Handler for InFlightHandler {
		async fn handle(&self, _request: Request) -> reinhardt_core::exception::Result<Response> {
			self.entered.notify_one();
			self.release.notified().await;
			Ok(Response::ok().with_body("finished"))
		}
	}

	#[tokio::test]
	async fn shutdown_gracefully_finishes_in_flight_http_response() {
		let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
		let address = listener.local_addr().unwrap();
		let coordinator = ShutdownCoordinator::new(std::time::Duration::from_secs(2));
		let entered = Arc::new(tokio::sync::Notify::new());
		let release = Arc::new(tokio::sync::Notify::new());
		let handler = InFlightHandler {
			entered: Arc::clone(&entered),
			release: Arc::clone(&release),
		};
		let server_coordinator = coordinator.clone();
		let server_task = tokio::spawn(async move {
			HttpServer::new(handler)
				.listen_on_with_shutdown(listener, server_coordinator)
				.await
				.unwrap();
		});
		let client_task =
			tokio::spawn(async move { reqwest::get(format!("http://{address}/")).await.unwrap() });

		entered.notified().await;
		coordinator.shutdown();
		tokio::time::sleep(std::time::Duration::from_millis(25)).await;
		assert!(!server_task.is_finished());
		release.notify_one();
		let response = tokio::time::timeout(std::time::Duration::from_secs(1), client_task)
			.await
			.unwrap()
			.unwrap();
		assert_eq!(response.status(), StatusCode::OK);
		assert_eq!(response.text().await.unwrap(), "finished");
		tokio::time::timeout(std::time::Duration::from_secs(1), server_task)
			.await
			.unwrap()
			.unwrap();
	}

	struct SignalOnDrop {
		started: Arc<tokio::sync::Notify>,
		release: Arc<std::sync::Barrier>,
	}

	impl Drop for SignalOnDrop {
		fn drop(&mut self) {
			self.started.notify_one();
			self.release.wait();
		}
	}

	struct EnqueueOnDrop {
		tasks: mpsc::UnboundedSender<UpgradeTask>,
		late_drop_started: Arc<tokio::sync::Notify>,
		late_drop_release: Arc<std::sync::Barrier>,
	}

	impl Drop for EnqueueOnDrop {
		fn drop(&mut self) {
			let drop_guard = SignalOnDrop {
				started: Arc::clone(&self.late_drop_started),
				release: Arc::clone(&self.late_drop_release),
			};
			let task = Box::pin(async move {
				let _drop_guard = drop_guard;
				std::future::pending::<()>().await;
			});
			let _ = self.tasks.send(task);
		}
	}

	struct TimeoutRaceHandler {
		context: Arc<Mutex<Option<HttpUpgradeContext>>>,
		queued: Arc<tokio::sync::Notify>,
		late_drop_started: Arc<tokio::sync::Notify>,
		late_drop_release: Arc<std::sync::Barrier>,
	}

	#[async_trait::async_trait]
	impl Handler for TimeoutRaceHandler {
		async fn handle(&self, request: Request) -> reinhardt_core::exception::Result<Response> {
			let upgrade = request
				.extensions
				.get::<HttpUpgradeContext>()
				.unwrap()
				.clone();
			*self.context.lock().unwrap() = Some(upgrade.clone());
			let enqueue_on_drop = EnqueueOnDrop {
				tasks: upgrade.tasks.clone(),
				late_drop_started: Arc::clone(&self.late_drop_started),
				late_drop_release: Arc::clone(&self.late_drop_release),
			};
			let queued = upgrade.spawn(Box::pin(async move {
				let _enqueue_on_drop = enqueue_on_drop;
				std::future::pending::<()>().await;
			}));
			assert!(queued.is_ok());
			self.queued.notify_one();
			Ok(Response::ok().with_body("queued"))
		}
	}

	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn timeout_closes_upgrade_queue_before_final_join() {
		let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
		let address = listener.local_addr().unwrap();
		let coordinator = ShutdownCoordinator::new(std::time::Duration::from_millis(25));
		let context = Arc::new(Mutex::new(None));
		let queued = Arc::new(tokio::sync::Notify::new());
		let late_drop_started = Arc::new(tokio::sync::Notify::new());
		let late_drop_release = Arc::new(std::sync::Barrier::new(2));
		let handler = TimeoutRaceHandler {
			context: Arc::clone(&context),
			queued: Arc::clone(&queued),
			late_drop_started: Arc::clone(&late_drop_started),
			late_drop_release: Arc::clone(&late_drop_release),
		};
		let server_coordinator = coordinator.clone();
		let server_task = tokio::spawn(async move {
			HttpServer::new(handler)
				.listen_on_with_shutdown(listener, server_coordinator)
				.await
				.unwrap();
		});

		let response = reqwest::get(format!("http://{address}/")).await.unwrap();
		assert_eq!(response.status(), StatusCode::OK);
		queued.notified().await;
		coordinator.shutdown();
		tokio::time::timeout(
			std::time::Duration::from_secs(1),
			late_drop_started.notified(),
		)
		.await
		.unwrap();
		let upgrade = context.lock().unwrap().clone().unwrap();
		let late_enqueue = upgrade.spawn(Box::pin(async {}));
		late_drop_release.wait();
		assert!(late_enqueue.is_err());
		tokio::time::timeout(std::time::Duration::from_secs(1), server_task)
			.await
			.unwrap()
			.unwrap();
	}

	// ==========================================================================
	// Exception handler installation (Issue #6294)
	// ==========================================================================

	use reinhardt_http::Middleware;

	/// Exception handler producing a body identifiable in assertions.
	struct TeapotErrors;

	#[async_trait::async_trait]
	impl ExceptionHandler for TeapotErrors {
		async fn handle_exception(
			&self,
			_request: &Request,
			_error: reinhardt_core::exception::Error,
		) -> Response {
			Response::new(StatusCode::IM_A_TEAPOT).with_body("teapot")
		}
	}

	/// Middleware that always fails before reaching the next handler.
	struct FailingMiddleware;

	#[async_trait::async_trait]
	impl Middleware for FailingMiddleware {
		async fn process(
			&self,
			_request: Request,
			_next: Arc<dyn Handler>,
		) -> reinhardt_core::exception::Result<Response> {
			Err(reinhardt_core::exception::Error::Internal(
				"middleware failed".to_string(),
			))
		}
	}

	fn build_request() -> Request {
		Request::builder()
			.method(hyper::Method::GET)
			.uri("/")
			.version(hyper::Version::HTTP_11)
			.headers(hyper::HeaderMap::new())
			.body(Bytes::new())
			.build()
			.unwrap()
	}

	#[rstest]
	#[tokio::test]
	async fn test_server_exception_handler_converts_handler_error() {
		// Arrange
		let server = HttpServer::new(ErrorHandler {
			error_message: "database unavailable".to_string(),
			error_kind: reinhardt_core::exception::DatabaseErrorKind::Connection,
		})
		.with_exception_handler(Arc::new(TeapotErrors));
		let handler = server.build_handler();

		// Act
		let response = handler
			.handle(build_request())
			.await
			.unwrap_or_else(Response::from);

		// Assert
		assert_eq!(response.status, StatusCode::IM_A_TEAPOT);
		assert_eq!(String::from_utf8(response.body.to_vec()).unwrap(), "teapot");
	}

	#[rstest]
	#[tokio::test]
	async fn test_server_exception_handler_converts_middleware_error() {
		// Arrange: a succeeding handler behind a failing middleware, so a 418 can
		// only come from the chain converting the middleware's error
		let server = HttpServer::new(TestHandler)
			.with_middleware(FailingMiddleware)
			.with_exception_handler(Arc::new(TeapotErrors));
		let handler = server.build_handler();

		// Act
		let response = handler
			.handle(build_request())
			.await
			.unwrap_or_else(Response::from);

		// Assert
		assert_eq!(response.status, StatusCode::IM_A_TEAPOT);
		assert_eq!(String::from_utf8(response.body.to_vec()).unwrap(), "teapot");
	}

	#[rstest]
	#[tokio::test]
	async fn test_server_exception_handler_reaches_nested_middleware_chain() {
		// Arrange a chain that would otherwise consume the error before the server.
		let inner = MiddlewareChain::new(Arc::new(TestHandler))
			.with_middleware(Arc::new(FailingMiddleware));
		let server = HttpServer::new(inner).with_exception_handler(Arc::new(TeapotErrors));
		// Act
		let response = server
			.build_handler()
			.handle(build_request())
			.await
			.unwrap();
		// Assert
		assert_eq!(response.status, StatusCode::IM_A_TEAPOT);
		assert_eq!(response.body, Bytes::from_static(b"teapot"));
	}

	#[rstest]
	#[tokio::test]
	async fn test_server_without_exception_handler_keeps_default_conversion() {
		// Arrange
		let server = HttpServer::new(ErrorHandler {
			error_message: "database unavailable".to_string(),
			error_kind: reinhardt_core::exception::DatabaseErrorKind::Connection,
		});
		let handler = server.build_handler();

		// Act
		let response = handler
			.handle(build_request())
			.await
			.unwrap_or_else(Response::from);

		// Assert: the default conversion keeps the development-line connection error status.
		assert_eq!(response.status, StatusCode::SERVICE_UNAVAILABLE);
	}
}
