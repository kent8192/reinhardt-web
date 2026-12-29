//! Runtime integration tests verifying that macro-generated HTTP route
//! `Handler` implementations using nested `'static` helpers preserve:
//! - `dyn Handler` dispatch,
//! - helper-name collision safety (a real route named `__reinhardt_handle_future`),
//! - simple routes and mixed `#[inject]` + typed extractor (`Path`, `Json`) routes,
//! - response conversion, error propagation, auth metadata (`EndpointInfo`),
//! - and single boxed future construction (no double `Box::pin`).

extern crate reinhardt as reinhardt_web;

use bytes::Bytes;
use hyper::{Method, StatusCode, header};
use reinhardt::core::endpoint::{AuthProtection, EndpointInfo};
use reinhardt::di::params::{Json, Path};
use reinhardt::di::{DiResult, Injectable, InjectionContext, SingletonScope};
use reinhardt::http::{Error, Handler, Request, Response, ViewResult};
use reinhardt::{ServerRouter, get, post};
use rstest::rstest;
use serde::Deserialize;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::task::{Context, Poll, Waker};

struct ThreadCountingAlloc;

static COUNT_ACTIVE: AtomicBool = AtomicBool::new(false);
static ALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);

thread_local! {
	static COUNT_THIS_THREAD: Cell<bool> = const { Cell::new(false) };
}

// SAFETY: every operation is forwarded unchanged to `System`, and the counters
// neither allocate nor unwind.
unsafe impl GlobalAlloc for ThreadCountingAlloc {
	unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
		if COUNT_ACTIVE.load(Ordering::Relaxed)
			&& COUNT_THIS_THREAD.try_with(Cell::get).unwrap_or(false)
		{
			ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
		}
		// SAFETY: the caller upholds `GlobalAlloc::alloc`'s contract for `layout`.
		unsafe { System.alloc(layout) }
	}

	unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
		// SAFETY: `ptr` was returned by `System.alloc` above with the same `layout`.
		unsafe { System.dealloc(ptr, layout) }
	}
}

#[global_allocator]
static GLOBAL: ThreadCountingAlloc = ThreadCountingAlloc;

fn count_thread_allocs<T>(f: impl FnOnce() -> T) -> (T, usize) {
	struct Guard;
	impl Drop for Guard {
		fn drop(&mut self) {
			COUNT_THIS_THREAD.with(|c| c.set(false));
			COUNT_ACTIVE.store(false, Ordering::SeqCst);
		}
	}
	ALLOC_COUNT.store(0, Ordering::SeqCst);
	COUNT_THIS_THREAD.with(|c| c.set(true));
	COUNT_ACTIVE.store(true, Ordering::SeqCst);
	let _guard = Guard;
	let out = f();
	let count = ALLOC_COUNT.load(Ordering::SeqCst);
	(out, count)
}

#[derive(Clone, Debug)]
struct RequestPrefix(String);

#[async_trait::async_trait]
impl Injectable for RequestPrefix {
	async fn inject(_ctx: &InjectionContext) -> DiResult<Self> {
		Ok(Self("svc".to_string()))
	}
}

#[derive(Clone, Debug, Deserialize)]
struct CreateItemBody {
	title: String,
}

/// Deliberately named identically to the nested helper `__reinhardt_handle_future`
/// generated inside `Handler::handle` to prove zero method/symbol collision.
#[get("/collision", name = "collision-route")]
async fn __reinhardt_handle_future() -> ViewResult<Response> {
	Ok(Response::ok().with_body("no-collision"))
}

#[get(
	"/simple",
	name = "simple-route",
	auth = "protected",
	guard = "role=admin"
)]
async fn simple_protected_route() -> ViewResult<Response> {
	Ok(Response::ok().with_body("simple-ok"))
}

#[get("/fail", name = "failing-route")]
async fn failing_route() -> ViewResult<Response> {
	Err(Error::NotFound("item missing".to_string()))
}

#[get("/single-box", name = "single-box-route")]
async fn single_box_route() -> ViewResult<Response> {
	Ok(Response::new(StatusCode::OK))
}

#[post("/items/{item_id}", name = "mixed-di-extractor-route")]
async fn mixed_di_and_extractor_route(
	#[inject] prefix: RequestPrefix,
	Path(item_id): Path<i64>,
	Json(body): Json<CreateItemBody>,
) -> ViewResult<Response> {
	Ok(Response::ok().with_body(format!("{}:{}:{}", prefix.0, item_id, body.title)))
}

#[rstest]
#[tokio::test]
async fn route_named_like_internal_helper_compiles_and_executes_via_dyn_handler() {
	// Arrange
	let view: Arc<dyn Handler> = Arc::new(__reinhardt_handle_future());
	let request = Request::builder()
		.method(Method::GET)
		.uri("/collision")
		.build()
		.unwrap();

	// Act
	let response = view.handle(request).await.unwrap();

	// Assert
	assert_eq!(response.status, StatusCode::OK);
	assert_eq!(response.body, Bytes::from_static(b"no-collision"));
}

#[rstest]
#[tokio::test]
async fn simple_and_failing_routes_preserve_conversion_errors_and_auth_metadata() {
	// Arrange
	let ok_view = simple_protected_route();
	let err_view: Arc<dyn Handler> = Arc::new(failing_route());
	let ok_handler: Arc<dyn Handler> = Arc::new(ok_view);

	// Assert EndpointInfo auth metadata
	assert_eq!(
		<SimpleProtectedRouteView as EndpointInfo>::auth_protection(),
		AuthProtection::Protected
	);
	assert_eq!(
		<SimpleProtectedRouteView as EndpointInfo>::guard_description(),
		Some("role=admin")
	);

	// Act
	let ok_resp = ok_handler
		.handle(
			Request::builder()
				.method(Method::GET)
				.uri("/simple")
				.build()
				.unwrap(),
		)
		.await
		.unwrap();
	let err = err_view
		.handle(
			Request::builder()
				.method(Method::GET)
				.uri("/fail")
				.build()
				.unwrap(),
		)
		.await
		.expect_err("failing route must propagate Error::NotFound");

	// Assert
	assert_eq!(ok_resp.status, StatusCode::OK);
	assert_eq!(ok_resp.body, Bytes::from_static(b"simple-ok"));
	assert!(matches!(err, Error::NotFound(_)));
}

#[rstest]
#[tokio::test]
async fn mixed_di_path_and_json_route_executes_through_server_router() {
	// Arrange
	let di_ctx = Arc::new(InjectionContext::builder(Arc::new(SingletonScope::new())).build());
	let router: Arc<dyn Handler> = Arc::new(
		ServerRouter::new()
			.with_di_context(di_ctx)
			.endpoint(__reinhardt_handle_future)
			.endpoint(simple_protected_route)
			.endpoint(mixed_di_and_extractor_route),
	);
	let request = Request::builder()
		.method(Method::POST)
		.uri("/items/99")
		.header(header::CONTENT_TYPE, "application/json")
		.body(Bytes::from_static(br#"{"title":"widget"}"#))
		.build()
		.unwrap();

	// Act
	let response = router.handle(request).await.unwrap();

	// Assert
	assert_eq!(response.status, StatusCode::OK);
	assert_eq!(response.body, Bytes::from_static(b"svc:99:widget"));
}

#[rstest]
fn generated_handler_allocates_single_boxed_future_without_inner_box_on_poll() {
	// Arrange — invoke through `&dyn Handler` directly so we measure the
	// generated View's own `Handler::handle` without `Arc<T>`'s outer wrapper.
	let concrete_view = single_box_route();
	let view: &dyn Handler = &concrete_view;
	let request = Request::builder()
		.method(Method::GET)
		.uri("/single-box")
		.build()
		.unwrap();
	let mut cx = Context::from_waker(Waker::noop());

	// Act — construct future (must be exactly 1 `Box::pin`) and poll synchronously
	// (must allocate 0 additional boxes for a zero-alloc response).
	let (mut fut, construct_allocs) = count_thread_allocs(|| view.handle(request));
	let (poll_result, poll_allocs) = count_thread_allocs(|| fut.as_mut().poll(&mut cx));

	// Assert
	assert_eq!(
		construct_allocs, 1,
		"generated Handler::handle must perform exactly 1 Box::pin allocation"
	);
	assert_eq!(
		poll_allocs, 0,
		"polling the generated single-boxed future must not allocate an inner boxed future"
	);
	match poll_result {
		Poll::Ready(Ok(resp)) => assert_eq!(resp.status, StatusCode::OK),
		Poll::Ready(Err(err)) => panic!("unexpected handler error: {err}"),
		Poll::Pending => panic!("sync-ready handler unexpectedly returned Pending"),
	}
}
