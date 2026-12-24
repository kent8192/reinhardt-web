//! Regression tests verifying that pass-through `Handler` implementations
//! (`Arc<T>` and bare `MiddlewareChain`) do not introduce a second `Box::pin`
//! allocation while preserving middleware, exception-handler, and lazy-polling
//! semantics.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, Waker};

use async_trait::async_trait;
use bytes::Bytes;
use hyper::{HeaderMap, Method, StatusCode, Version};
use reinhardt_http::{
	Error, ExceptionHandler, Handler, Middleware, MiddlewareChain, Request, Response, Result,
};
use rstest::rstest;

thread_local! {
	static TRACKING_ALLOCS: Cell<bool> = const { Cell::new(false) };
	static THREAD_ALLOC_COUNT: Cell<usize> = const { Cell::new(0) };
}

struct CountingAllocator;

// SAFETY: Delegates every allocation and deallocation directly to `System`
// while updating a `const`-initialized, drop-free thread-local counter so
// parallel test threads cannot interfere with measurements.
unsafe impl GlobalAlloc for CountingAllocator {
	unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
		let _ = TRACKING_ALLOCS.try_with(|tracking| {
			if tracking.get() {
				let _ = THREAD_ALLOC_COUNT.try_with(|count| {
					count.set(count.get() + 1);
				});
			}
		});
		// SAFETY: Forwarding directly to the system allocator with caller's layout.
		unsafe { System.alloc(layout) }
	}

	unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
		// SAFETY: `ptr` was allocated by `System` with the same `layout`.
		unsafe { System.dealloc(ptr, layout) }
	}
}

#[global_allocator]
static GLOBAL: CountingAllocator = CountingAllocator;

/// RAII scope guard that enables per-thread allocation counting and disables it
/// on drop (including unwinds).
struct AllocScope;

impl AllocScope {
	fn start() -> Self {
		THREAD_ALLOC_COUNT.set(0);
		TRACKING_ALLOCS.set(true);
		Self
	}

	fn count(&self) -> usize {
		THREAD_ALLOC_COUNT.get()
	}
}

impl Drop for AllocScope {
	fn drop(&mut self) {
		TRACKING_ALLOCS.set(false);
	}
}

fn measure_allocations<R>(f: impl FnOnce() -> R) -> (R, usize) {
	let scope = AllocScope::start();
	let result = f();
	let count = scope.count();
	(result, count)
}

fn poll_ready<F: Future + ?Sized>(mut fut: Pin<Box<F>>) -> F::Output {
	let waker = Waker::noop();
	let mut cx = Context::from_waker(waker);
	match fut.as_mut().poll(&mut cx) {
		Poll::Ready(output) => output,
		Poll::Pending => panic!("expected test handler future to resolve on first poll"),
	}
}

fn create_test_request() -> Request {
	Request::builder()
		.method(Method::GET)
		.uri("/")
		.version(Version::HTTP_11)
		.headers(HeaderMap::new())
		.body(Bytes::new())
		.build()
		.unwrap()
}

struct ZeroAllocHandler;

#[async_trait]
impl Handler for ZeroAllocHandler {
	async fn handle(&self, _request: Request) -> Result<Response> {
		Ok(Response::ok())
	}
}

struct CountingHandler {
	calls: Arc<AtomicUsize>,
}

#[async_trait]
impl Handler for CountingHandler {
	async fn handle(&self, _request: Request) -> Result<Response> {
		self.calls.fetch_add(1, Ordering::SeqCst);
		Ok(Response::ok().with_body("executed"))
	}
}

struct ErroringHandler;

#[async_trait]
impl Handler for ErroringHandler {
	async fn handle(&self, _request: Request) -> Result<Response> {
		Err(Error::NotFound("missing resource".to_string()))
	}
}

struct TeapotExceptionHandler;

#[async_trait]
impl ExceptionHandler for TeapotExceptionHandler {
	async fn handle_exception(&self, _request: &Request, _error: Error) -> Response {
		Response::new(StatusCode::IM_A_TEAPOT).with_body("teapot")
	}
}

struct HeaderMiddleware {
	name: &'static str,
	value: &'static str,
}

#[async_trait]
impl Middleware for HeaderMiddleware {
	async fn process(&self, request: Request, next: Arc<dyn Handler>) -> Result<Response> {
		let response = next.handle(request).await?;
		Ok(response.with_header(self.name, self.value))
	}
}

#[rstest]
fn arc_handler_performs_zero_extra_box_allocations() {
	// Arrange
	let direct_handler = ZeroAllocHandler;
	let arc_concrete = Arc::new(ZeroAllocHandler);
	let arc_dyn: Arc<dyn Handler> = Arc::new(ZeroAllocHandler);
	let req_direct = create_test_request();
	let req_concrete = create_test_request();
	let req_dyn = create_test_request();

	// Act
	let (direct_res, direct_allocs) =
		measure_allocations(|| poll_ready(direct_handler.handle(req_direct)));
	let (concrete_res, concrete_allocs) = measure_allocations(|| {
		poll_ready(<Arc<ZeroAllocHandler> as Handler>::handle(
			&arc_concrete,
			req_concrete,
		))
	});
	let (dyn_res, dyn_allocs) = measure_allocations(|| {
		poll_ready(<Arc<dyn Handler> as Handler>::handle(&arc_dyn, req_dyn))
	});

	// Assert
	assert_eq!(direct_res.unwrap().status, StatusCode::OK);
	assert_eq!(concrete_res.unwrap().status, StatusCode::OK);
	assert_eq!(dyn_res.unwrap().status, StatusCode::OK);
	assert_eq!(direct_allocs, 1);
	assert_eq!(concrete_allocs, direct_allocs);
	assert_eq!(dyn_allocs, direct_allocs);
}

#[rstest]
fn bare_middleware_chain_performs_zero_extra_box_allocations() {
	// Arrange
	let direct_handler = ZeroAllocHandler;
	let chain = MiddlewareChain::new(Arc::new(ZeroAllocHandler));
	let req_direct = create_test_request();
	let req_bare = create_test_request();
	let req_with_unrelated_ext = create_test_request();
	req_with_unrelated_ext.extensions.insert(42u32);

	// Act
	let (direct_res, direct_allocs) =
		measure_allocations(|| poll_ready(direct_handler.handle(req_direct)));
	let (bare_res, bare_allocs) = measure_allocations(|| poll_ready(chain.handle(req_bare)));
	let (ext_res, ext_allocs) =
		measure_allocations(|| poll_ready(chain.handle(req_with_unrelated_ext)));

	// Assert
	assert_eq!(direct_res.unwrap().status, StatusCode::OK);
	assert_eq!(bare_res.unwrap().status, StatusCode::OK);
	assert_eq!(ext_res.unwrap().status, StatusCode::OK);
	assert_eq!(direct_allocs, 1);
	assert_eq!(bare_allocs, direct_allocs);
	assert_eq!(ext_allocs, direct_allocs);
}

#[rstest]
#[tokio::test]
async fn bare_middleware_chain_with_installed_exception_handler_converts_error() {
	// Arrange
	let chain = MiddlewareChain::new(Arc::new(ErroringHandler))
		.with_exception_handler(Arc::new(TeapotExceptionHandler));
	let request = create_test_request();

	// Act
	let response = chain.handle(request).await.unwrap();

	// Assert
	assert_eq!(response.status, StatusCode::IM_A_TEAPOT);
	assert_eq!(std::str::from_utf8(&response.body).unwrap(), "teapot");
}

#[rstest]
#[tokio::test]
async fn bare_middleware_chain_with_extension_exception_handler_converts_error() {
	// Arrange
	let chain = MiddlewareChain::new(Arc::new(ErroringHandler));
	let request = create_test_request();
	let exception_handler: Arc<dyn ExceptionHandler> = Arc::new(TeapotExceptionHandler);
	request.extensions.insert(exception_handler);

	// Act
	let response = chain.handle(request).await.unwrap();

	// Assert
	assert_eq!(response.status, StatusCode::IM_A_TEAPOT);
	assert_eq!(std::str::from_utf8(&response.body).unwrap(), "teapot");
}

#[rstest]
#[tokio::test]
async fn middleware_chain_with_middleware_applies_headers_and_converts_errors() {
	// Arrange
	let chain = MiddlewareChain::new(Arc::new(ErroringHandler)).with_middleware(Arc::new(
		HeaderMiddleware {
			name: "x-middleware-applied",
			value: "yes",
		},
	));
	let request = create_test_request();

	// Act
	let response = chain.handle(request).await.unwrap();

	// Assert
	assert_eq!(response.status, StatusCode::NOT_FOUND);
	assert_eq!(
		response
			.headers
			.get("x-middleware-applied")
			.and_then(|v| v.to_str().ok()),
		Some("yes")
	);
}

#[rstest]
#[tokio::test]
async fn arc_dyn_handler_preserves_lazy_polling_semantics() {
	// Arrange
	let calls = Arc::new(AtomicUsize::new(0));
	let handler: Arc<dyn Handler> = Arc::new(CountingHandler {
		calls: Arc::clone(&calls),
	});

	// Act: construct and drop future without polling
	let dropped_future = <Arc<dyn Handler> as Handler>::handle(&handler, create_test_request());
	assert_eq!(calls.load(Ordering::SeqCst), 0);
	drop(dropped_future);

	// Assert: body never executed before polling, executes once when awaited
	assert_eq!(calls.load(Ordering::SeqCst), 0);
	let response = <Arc<dyn Handler> as Handler>::handle(&handler, create_test_request())
		.await
		.unwrap();
	assert_eq!(response.status, StatusCode::OK);
	assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[rstest]
#[tokio::test]
async fn bare_middleware_chain_preserves_lazy_polling_semantics() {
	// Arrange
	let calls = Arc::new(AtomicUsize::new(0));
	let chain = MiddlewareChain::new(Arc::new(CountingHandler {
		calls: Arc::clone(&calls),
	}));

	// Act: construct and drop future without polling
	let dropped_future = chain.handle(create_test_request());
	assert_eq!(calls.load(Ordering::SeqCst), 0);
	drop(dropped_future);

	// Assert: body never executed before polling, executes once when awaited
	assert_eq!(calls.load(Ordering::SeqCst), 0);
	let response = chain.handle(create_test_request()).await.unwrap();
	assert_eq!(response.status, StatusCode::OK);
	assert_eq!(calls.load(Ordering::SeqCst), 1);
}
