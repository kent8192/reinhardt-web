//! Regression tests verifying that `UnifiedRouter`'s `Handler` implementation
//! forwards directly to `ServerRouter::handle` without an extra `Box::pin`
//! allocation while preserving response, error, and lazy-polling behavior.

#![cfg(all(native, not(feature = "client-router")))]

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
use reinhardt_core::endpoint::EndpointInfo;
use reinhardt_http::{Error, Handler, Request, Response, Result};
use reinhardt_urls::routers::UnifiedRouter;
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
		Poll::Pending => panic!("expected test router future to resolve on first poll"),
	}
}

fn create_test_request(method: Method, uri: &str) -> Request {
	Request::builder()
		.method(method)
		.uri(uri)
		.version(Version::HTTP_11)
		.headers(HeaderMap::new())
		.body(Bytes::new())
		.build()
		.unwrap()
}

struct PingEndpoint;

impl EndpointInfo for PingEndpoint {
	fn path() -> &'static str {
		"/ping"
	}

	fn method() -> Method {
		Method::GET
	}

	fn name() -> &'static str {
		"ping"
	}
}

#[async_trait]
impl Handler for PingEndpoint {
	async fn handle(&self, _request: Request) -> Result<Response> {
		Ok(Response::ok()
			.with_header("x-unified-test", "forwarded")
			.with_body("pong"))
	}
}

struct FailingEndpoint;

impl EndpointInfo for FailingEndpoint {
	fn path() -> &'static str {
		"/fail"
	}

	fn method() -> Method {
		Method::GET
	}

	fn name() -> &'static str {
		"fail"
	}
}

#[async_trait]
impl Handler for FailingEndpoint {
	async fn handle(&self, _request: Request) -> Result<Response> {
		Err(Error::Internal("endpoint failure".to_string()))
	}
}

struct CountingEndpoint {
	calls: Arc<AtomicUsize>,
}

impl EndpointInfo for CountingEndpoint {
	fn path() -> &'static str {
		"/counted"
	}

	fn method() -> Method {
		Method::GET
	}

	fn name() -> &'static str {
		"counted"
	}
}

#[async_trait]
impl Handler for CountingEndpoint {
	async fn handle(&self, _request: Request) -> Result<Response> {
		self.calls.fetch_add(1, Ordering::SeqCst);
		Ok(Response::ok().with_body("counted"))
	}
}

#[rstest]
fn unified_router_handle_performs_zero_extra_box_allocations() {
	// Arrange: warm the router so one-time route compilation does not skew counts
	let router = UnifiedRouter::new().server(|s| s.endpoint(|| PingEndpoint));
	let warmup = poll_ready(router.handle(create_test_request(Method::GET, "/ping")));
	assert_eq!(warmup.unwrap().status, StatusCode::OK);
	let req_server = create_test_request(Method::GET, "/ping");
	let req_unified = create_test_request(Method::GET, "/ping");

	// Act
	let (server_res, server_allocs) =
		measure_allocations(|| poll_ready(router.server_ref().handle(req_server)));
	let (unified_res, unified_allocs) =
		measure_allocations(|| poll_ready(router.handle(req_unified)));

	// Assert
	assert_eq!(server_res.unwrap().status, StatusCode::OK);
	assert_eq!(unified_res.unwrap().status, StatusCode::OK);
	assert_ne!(
		server_allocs, 0,
		"CountingAllocator must observe at least the boxed handler future"
	);
	assert_eq!(unified_allocs, server_allocs);
}

#[rstest]
#[tokio::test]
async fn unified_router_handle_forwards_matched_response() {
	// Arrange
	let router = UnifiedRouter::new().server(|s| s.endpoint(|| PingEndpoint));
	let request = create_test_request(Method::GET, "/ping");

	// Act
	let response = router.handle(request).await.unwrap();

	// Assert
	assert_eq!(response.status, StatusCode::OK);
	assert_eq!(
		response
			.headers
			.get("x-unified-test")
			.and_then(|v| v.to_str().ok()),
		Some("forwarded")
	);
	assert_eq!(std::str::from_utf8(&response.body).unwrap(), "pong");
}

#[rstest]
#[tokio::test]
async fn unified_router_handle_preserves_handler_error() {
	// Arrange
	let router = UnifiedRouter::new().server(|s| s.endpoint(|| FailingEndpoint));
	let request = create_test_request(Method::GET, "/fail");

	// Act
	let err = router.handle(request).await.unwrap_err();

	// Assert
	match err {
		Error::Internal(message) => assert_eq!(message, "endpoint failure"),
		other => panic!("expected Error::Internal, got {other:?}"),
	}
}

#[rstest]
#[case(Method::GET, "/missing", true)]
#[case(Method::POST, "/ping", false)]
#[tokio::test]
async fn unified_router_handle_preserves_routing_errors(
	#[case] method: Method,
	#[case] path: &str,
	#[case] expect_not_found: bool,
) {
	// Arrange
	let router = UnifiedRouter::new().server(|s| s.endpoint(|| PingEndpoint));
	let request = create_test_request(method, path);

	// Act
	let err = router.handle(request).await.unwrap_err();

	// Assert
	if expect_not_found {
		assert!(matches!(err, Error::NotFound(_)), "got {err:?}");
	} else {
		assert!(matches!(err, Error::MethodNotAllowed(_)), "got {err:?}");
	}
}

#[rstest]
#[tokio::test]
async fn unified_router_handle_preserves_lazy_polling_semantics() {
	// Arrange
	let calls = Arc::new(AtomicUsize::new(0));
	let calls_for_endpoint = Arc::clone(&calls);
	let router = UnifiedRouter::new().server(move |s| {
		s.endpoint(move || CountingEndpoint {
			calls: calls_for_endpoint,
		})
	});

	// Act: construct and drop future without polling
	let dropped_future = router.handle(create_test_request(Method::GET, "/counted"));
	assert_eq!(calls.load(Ordering::SeqCst), 0);
	drop(dropped_future);

	// Assert: endpoint never executed before polling, executes once when awaited
	assert_eq!(calls.load(Ordering::SeqCst), 0);
	let response = router
		.handle(create_test_request(Method::GET, "/counted"))
		.await
		.unwrap();
	assert_eq!(response.status, StatusCode::OK);
	assert_eq!(std::str::from_utf8(&response.body).unwrap(), "counted");
	assert_eq!(calls.load(Ordering::SeqCst), 1);
}
