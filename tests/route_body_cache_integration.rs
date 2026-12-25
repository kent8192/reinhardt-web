//! End-to-end `#[post]` route-macro and `ServerRouter` integration tests for
//! shared per-request `ParamContext` and unified body caching across `#[inject]`
//! and handler extractors.

// Proc-macro self-resolution uses the package name in the facade's own tests.
extern crate reinhardt as reinhardt_web;

use bytes::Bytes;
use hyper::{Method, StatusCode, header};
use reinhardt::di::params::{Body, Json, ParamError, Path};
use reinhardt::di::{DiError, DiResult, Injectable, InjectionContext, SingletonScope};
use reinhardt::http::{
	Error, ExceptionHandler, Handler, Middleware, MiddlewareChain, Request, Response, ViewResult,
};
use reinhardt::{ServerRouter, get, post};
use rstest::rstest;
use serde::Deserialize;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct AuditEnvelope {
	actor: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct ItemPayload {
	name: String,
	count: u32,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct WrongSchema {
	// Field is consumed by serde::Deserialize to assert deserialization failure
	// on payloads that do not match this schema.
	#[allow(dead_code)]
	missing_required_id: u64,
}

#[derive(Clone, Debug, PartialEq)]
struct OptionalBodyProbe(Option<WrongSchema>);

#[async_trait::async_trait]
impl Injectable for OptionalBodyProbe {
	async fn inject(ctx: &InjectionContext) -> DiResult<Self> {
		match Json::<WrongSchema>::inject(ctx).await {
			Ok(Json(value)) => Ok(Self(Some(value))),
			Err(DiError::ParamExtraction(err))
				if matches!(*err, ParamError::DeserializationError(_)) =>
			{
				Ok(Self(None))
			}
			Err(other) => Err(other),
		}
	}
}

#[post("/di-body-cache/json-and-json", name = "di-body-cache-json-and-json")]
async fn create_with_injected_and_extracted_json(
	#[inject] audit: Json<AuditEnvelope>,
	Json(payload): Json<ItemPayload>,
) -> ViewResult<Response> {
	Ok(Response::ok().with_body(format!(
		"{}:{}:{}",
		audit.actor, payload.name, payload.count
	)))
}

#[post("/di-body-cache/json-and-body", name = "di-body-cache-json-and-body")]
async fn create_with_injected_json_and_raw_body(
	#[inject] audit: Json<AuditEnvelope>,
	Body(raw): Body,
) -> ViewResult<Response> {
	let raw_text = String::from_utf8(raw).expect("request body should be valid UTF-8");
	Ok(Response::ok().with_body(format!("{}|{raw_text}", audit.actor)))
}

#[post(
	"/di-body-cache/probe-and-json/{item_id}",
	name = "di-body-cache-probe-and-json"
)]
async fn create_with_optional_body_probe_path_and_json(
	#[inject] probe: OptionalBodyProbe,
	Path(item_id): Path<i64>,
	Json(payload): Json<ItemPayload>,
) -> ViewResult<Response> {
	Ok(Response::ok().with_body(format!(
		"{}:{}:{}:{}",
		item_id,
		probe.0.is_some(),
		payload.name,
		payload.count
	)))
}

#[post(
	"/di-body-cache/json-and-raw-request",
	name = "di-body-cache-json-and-raw-request"
)]
async fn create_with_injected_json_extracted_json_and_raw_request(
	#[inject] audit: Json<AuditEnvelope>,
	Json(payload): Json<ItemPayload>,
	req: Request,
) -> ViewResult<Response> {
	let content_type = req.get_header("content-type").unwrap_or_default();
	let direct_read_rejected = req.read_body().is_err();
	Ok(Response::ok().with_body(format!(
		"{}:{}:{}:{content_type}:direct_rejected={direct_read_rejected}",
		audit.actor, payload.name, payload.count
	)))
}

struct DirectBodyConsumingMiddleware;

#[async_trait::async_trait]
impl Middleware for DirectBodyConsumingMiddleware {
	async fn process(
		&self,
		request: Request,
		next: Arc<dyn Handler>,
	) -> reinhardt::http::Result<Response> {
		let _ = request.read_body()?;
		next.handle(request).await
	}
}

fn router_with_di() -> ServerRouter {
	let di_ctx = Arc::new(InjectionContext::builder(Arc::new(SingletonScope::new())).build());
	ServerRouter::new()
		.with_di_context(di_ctx)
		.endpoint(create_with_injected_and_extracted_json)
		.endpoint(create_with_injected_json_and_raw_body)
		.endpoint(create_with_optional_body_probe_path_and_json)
		.endpoint(create_with_injected_json_extracted_json_and_raw_request)
}

fn json_post_request(uri: &str, body: &'static [u8]) -> Request {
	Request::builder()
		.method(Method::POST)
		.uri(uri)
		.header(header::CONTENT_TYPE, "application/json")
		.body(Bytes::from_static(body))
		.build()
		.expect("test request should be valid")
}

#[rstest]
#[tokio::test]
async fn post_route_shares_body_between_injected_json_and_handler_json() {
	// Arrange
	let router = router_with_di();
	let request = json_post_request(
		"/di-body-cache/json-and-json",
		br#"{"actor":"alice","name":"widget","count":3}"#,
	);

	// Act
	let response = router
		.handle(request)
		.await
		.expect("route with both injected Json and handler Json must succeed");

	// Assert
	assert_eq!(response.status, StatusCode::OK);
	assert_eq!(response.body, Bytes::from_static(b"alice:widget:3"));
}

#[rstest]
#[tokio::test]
async fn post_route_shares_body_between_injected_json_and_handler_body() {
	// Arrange
	let router = router_with_di();
	let payload = br#"{"actor":"bob","name":"gadget","count":5}"#;
	let request = json_post_request("/di-body-cache/json-and-body", payload);

	// Act
	let response = router
		.handle(request)
		.await
		.expect("route with injected Json and handler Body must succeed");

	// Assert
	assert_eq!(response.status, StatusCode::OK);
	assert_eq!(
		response.body,
		Bytes::from(format!(
			"bob|{}",
			std::str::from_utf8(payload).expect("payload is UTF-8")
		))
	);
}

#[rstest]
#[tokio::test]
async fn post_route_preserves_path_and_cached_body_after_optional_body_probe_mismatch() {
	// Arrange
	let router = router_with_di();
	let request = json_post_request(
		"/di-body-cache/probe-and-json/42",
		br#"{"name":"sprocket","count":11}"#,
	);

	// Act
	let response = router
		.handle(request)
		.await
		.expect("route with OptionalBodyProbe, Path, and Json must succeed");

	// Assert
	assert_eq!(response.status, StatusCode::OK);
	assert_eq!(response.body, Bytes::from_static(b"42:false:sprocket:11"));
}

#[rstest]
#[tokio::test]
async fn post_route_supports_injected_json_extracted_json_and_blocks_raw_direct_read() {
	// Arrange
	let router = router_with_di();
	let first_request = json_post_request(
		"/di-body-cache/json-and-raw-request",
		br#"{"actor":"carol","name":"bolt","count":8}"#,
	);
	let second_request = json_post_request(
		"/di-body-cache/json-and-raw-request",
		br#"{"actor":"dave","name":"nut","count":12}"#,
	);

	// Act
	let first_response = router
		.handle(first_request)
		.await
		.expect("route combining #[inject] Json, handler Json, and raw Request must succeed");
	let second_response = router
		.handle(second_request)
		.await
		.expect("subsequent request must have an independent fresh body consumption state");

	// Assert
	assert_eq!(first_response.status, StatusCode::OK);
	assert_eq!(
		first_response.body,
		Bytes::from_static(b"carol:bolt:8:application/json:direct_rejected=true")
	);
	assert_eq!(second_response.status, StatusCode::OK);
	assert_eq!(
		second_response.body,
		Bytes::from_static(b"dave:nut:12:application/json:direct_rejected=true")
	);
}

#[rstest]
#[tokio::test]
async fn middleware_direct_body_read_prevents_di_clone_from_rereading_body() {
	// Arrange
	let router = router_with_di().with_middleware(DirectBodyConsumingMiddleware);
	let request = json_post_request(
		"/di-body-cache/json-and-json",
		br#"{"actor":"eve","name":"washer","count":2}"#,
	);

	// Act
	let result = router.handle(request).await;

	// Assert — `DirectBodyConsumingMiddleware` consumed the inbound body outside
	// `ParamContext`; `clone_for_di()` shares `body_consumed`, so `Json::inject`
	// must reject instead of silently reading a reset copy.
	if let Ok(response) = result {
		assert_ne!(
			response.status,
			StatusCode::OK,
			"DI Json extraction must not succeed after middleware directly consumed the body"
		);
	}
}

#[derive(Debug)]
struct SnapshotRecord {
	body_len: usize,
	header_value: Option<String>,
	uri_path: String,
	path_param_id: Option<String>,
}

struct RecordingExceptionHandler {
	calls: Arc<AtomicUsize>,
	records: Arc<Mutex<Vec<SnapshotRecord>>>,
}

#[async_trait::async_trait]
impl ExceptionHandler for RecordingExceptionHandler {
	async fn handle_exception(&self, request: &Request, _error: Error) -> Response {
		self.calls.fetch_add(1, Ordering::SeqCst);
		self.records.lock().unwrap().push(SnapshotRecord {
			body_len: request.body().len(),
			header_value: request.get_header("x-trace-id"),
			uri_path: request.uri.path().to_string(),
			path_param_id: request.path_params.get("item_id").map(str::to_string),
		});
		Response::new(StatusCode::IM_A_TEAPOT).with_body("handled-by-exception-handler")
	}
}

struct PassthroughMiddleware;

#[async_trait::async_trait]
impl Middleware for PassthroughMiddleware {
	async fn process(
		&self,
		request: Request,
		next: Arc<dyn Handler>,
	) -> reinhardt::http::Result<Response> {
		next.handle(request).await
	}
}

#[get("/exception-probe/{item_id}", name = "exception-probe")]
async fn failing_exception_probe(Path(_item_id): Path<i64>) -> ViewResult<Response> {
	Err(Error::Internal("boom".to_string()))
}

#[rstest]
#[tokio::test]
async fn bare_chain_late_installed_exception_handler_gets_bodyless_snapshot() {
	// Arrange — insert ExceptionHandler via retained Extensions clone AFTER
	// `chain.handle(request)` returns its future but BEFORE polling.
	let calls = Arc::new(AtomicUsize::new(0));
	let records = Arc::new(Mutex::new(Vec::new()));
	let chain = MiddlewareChain::new(Arc::new(failing_exception_probe()));
	let mut request = Request::builder()
		.method(Method::GET)
		.uri("/exception-probe/77")
		.header("x-trace-id", "trace-bare-late")
		.body(Bytes::from_static(b"sensitive-nonempty-payload"))
		.build()
		.unwrap();
	request.set_path_param("item_id", "77");
	let shared_extensions = request.extensions.clone();

	// Act
	let future = chain.handle(request);
	shared_extensions.insert::<Arc<dyn ExceptionHandler>>(Arc::new(RecordingExceptionHandler {
		calls: Arc::clone(&calls),
		records: Arc::clone(&records),
	}));
	let response = future
		.await
		.expect("late-installed exception handler must convert error");

	// Assert
	assert_eq!(response.status, StatusCode::IM_A_TEAPOT);
	assert_eq!(calls.load(Ordering::SeqCst), 1);
	let recs = records.lock().unwrap();
	assert_eq!(recs.len(), 1);
	assert_eq!(recs[0].body_len, 0, "exception snapshot must omit body");
	assert_eq!(recs[0].header_value.as_deref(), Some("trace-bare-late"));
	assert_eq!(recs[0].uri_path, "/exception-probe/77");
	assert_eq!(recs[0].path_param_id.as_deref(), Some("77"));
}

#[rstest]
#[tokio::test]
async fn middleware_chain_and_unmatched_route_exception_snapshots_omit_body() {
	// Arrange — (1) middleware-backed failing route, (2) unmatched route on ServerRouter.
	let mw_calls = Arc::new(AtomicUsize::new(0));
	let mw_records = Arc::new(Mutex::new(Vec::new()));
	let mw_router = ServerRouter::new()
		.with_middleware(PassthroughMiddleware)
		.endpoint(failing_exception_probe);
	let mw_req = Request::builder()
		.method(Method::GET)
		.uri("/exception-probe/88")
		.header("x-trace-id", "trace-mw")
		.body(Bytes::from_static(b"middleware-secret-body"))
		.build()
		.unwrap();
	mw_req
		.extensions
		.insert::<Arc<dyn ExceptionHandler>>(Arc::new(RecordingExceptionHandler {
			calls: Arc::clone(&mw_calls),
			records: Arc::clone(&mw_records),
		}));

	let unmatched_calls = Arc::new(AtomicUsize::new(0));
	let unmatched_records = Arc::new(Mutex::new(Vec::new()));
	let unmatched_router = ServerRouter::new().endpoint(failing_exception_probe);
	let unmatched_req = Request::builder()
		.method(Method::POST)
		.uri("/no-such-route")
		.header("x-trace-id", "trace-unmatched")
		.body(Bytes::from_static(b"unmatched-secret-body"))
		.build()
		.unwrap();
	unmatched_req
		.extensions
		.insert::<Arc<dyn ExceptionHandler>>(Arc::new(RecordingExceptionHandler {
			calls: Arc::clone(&unmatched_calls),
			records: Arc::clone(&unmatched_records),
		}));

	// Act
	let mw_resp = mw_router.handle(mw_req).await.unwrap();
	let unmatched_resp = unmatched_router.handle(unmatched_req).await.unwrap();

	// Assert
	assert_eq!(mw_resp.status, StatusCode::IM_A_TEAPOT);
	assert_eq!(mw_calls.load(Ordering::SeqCst), 1);
	{
		let recs = mw_records.lock().unwrap();
		assert_eq!(recs[0].body_len, 0);
		assert_eq!(recs[0].header_value.as_deref(), Some("trace-mw"));
		assert_eq!(recs[0].uri_path, "/exception-probe/88");
		assert_eq!(recs[0].path_param_id.as_deref(), Some("88"));
	}

	assert_eq!(unmatched_resp.status, StatusCode::IM_A_TEAPOT);
	assert_eq!(unmatched_calls.load(Ordering::SeqCst), 1);
	{
		let recs = unmatched_records.lock().unwrap();
		assert_eq!(recs[0].body_len, 0);
		assert_eq!(recs[0].header_value.as_deref(), Some("trace-unmatched"));
		assert_eq!(recs[0].uri_path, "/no-such-route");
		assert_eq!(recs[0].path_param_id, None);
	}
}

mod alloc_probe {
	use std::alloc::{GlobalAlloc, Layout, System};
	use std::cell::Cell;

	pub(super) struct ThreadCountingAlloc;

	thread_local! {
		static STATE: Cell<(bool, usize, usize)> = const { Cell::new((false, 0, 0)) };
	}

	// SAFETY: Delegates directly to `std::alloc::System`, updating only `const`
	// thread-local `Cell` counters when the current thread explicitly enables
	// measurement (without re-entering the allocator or sharing across threads).
	unsafe impl GlobalAlloc for ThreadCountingAlloc {
		unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
			let _ = STATE.try_with(|s| {
				let (enabled, allocs, bytes) = s.get();
				if enabled {
					s.set((true, allocs + 1, bytes + layout.size()));
				}
			});
			// SAFETY: Forwarded unchanged to the system allocator.
			unsafe { System.alloc(layout) }
		}

		unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
			// SAFETY: Forwarded unchanged to the system allocator.
			unsafe { System.dealloc(ptr, layout) }
		}

		unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
			let _ = STATE.try_with(|s| {
				let (enabled, allocs, bytes) = s.get();
				if enabled {
					s.set((true, allocs + 1, bytes + new_size));
				}
			});
			// SAFETY: Forwarded unchanged to the system allocator.
			unsafe { System.realloc(ptr, layout, new_size) }
		}
	}

	pub(super) fn measure<F, R>(f: F) -> (R, usize, usize)
	where
		F: FnOnce() -> R,
	{
		STATE.with(|s| s.set((true, 0, 0)));
		let out = f();
		let (_, allocs, bytes) = STATE.with(|s| {
			let cur = s.get();
			s.set((false, 0, 0));
			cur
		});
		(out, allocs, bytes)
	}
}

#[global_allocator]
static GLOBAL_COUNTING_ALLOC: alloc_probe::ThreadCountingAlloc = alloc_probe::ThreadCountingAlloc;

#[rstest]
fn request_construction_and_exception_snapshot_avoid_shared_flag_heap_allocation() {
	// Arrange — pre-build parts so `from_hyper_parts` measures only `Request`
	// assembly (not URI parsing), and pre-build an empty request for snapshot
	// and DI-clone comparison.
	let uri: hyper::Uri = "/raw/empty".parse().unwrap();
	let headers = hyper::HeaderMap::new();
	let body = Bytes::new();

	// Act 1: `Request::from_hyper_parts` (raw request construction).
	// Pre-clone `uri` outside `measure` so `bytes::Bytes`'s one-time 24-byte
	// `Shared` refcount promotion on the first `Uri::clone()` is not counted
	// against `Request::from_hyper_parts` itself.
	let uri_for_build = uri.clone();
	let headers_for_build = headers.clone();
	let body_for_build = body.clone();
	let (raw_req, build_allocs, build_bytes) = alloc_probe::measure(|| {
		Request::from_hyper_parts(
			Method::GET,
			uri_for_build,
			hyper::Version::HTTP_11,
			headers_for_build,
			body_for_build,
			false,
			None,
		)
	});

	// Act 2: `read_body()` on an inline (non-DI) request.
	let (read_res, inline_read_allocs, inline_read_bytes) =
		alloc_probe::measure(|| raw_req.read_body());

	// Act 3: `clone_for_exception()` on an empty-header, empty-param request.
	let base_for_exc = Request::from_hyper_parts(
		Method::GET,
		uri.clone(),
		hyper::Version::HTTP_11,
		hyper::HeaderMap::new(),
		Bytes::from_static(b"secret"),
		false,
		None,
	);
	let (exc_snapshot, exc_allocs, exc_bytes) =
		alloc_probe::measure(|| base_for_exc.clone_for_exception());

	// Act 4: first `clone_for_di()` promotes inline state to 1 shared `Arc<AtomicBool>`,
	// and a second `clone_for_di()` bumps the existing `Arc` refcount with 0 allocations.
	let base_for_di = Request::from_hyper_parts(
		Method::POST,
		uri,
		hyper::Version::HTTP_11,
		hyper::HeaderMap::new(),
		Bytes::from_static(b"payload"),
		false,
		None,
	);
	let (di_first, di_first_allocs, _di_first_bytes) =
		alloc_probe::measure(|| base_for_di.clone_for_di());
	let (di_second, di_second_allocs, di_second_bytes) =
		alloc_probe::measure(|| base_for_di.clone_for_di());

	// Assert
	assert!(read_res.is_ok());
	assert!(raw_req.read_body().is_err());
	assert_eq!(
		build_allocs, 0,
		"Request::from_hyper_parts must perform 0 heap allocations (bytes={build_bytes})"
	);
	assert_eq!(inline_read_allocs, 0, "bytes={inline_read_bytes}");
	assert_eq!(
		exc_allocs, 0,
		"clone_for_exception on empty headers/params must perform 0 heap allocations (bytes={exc_bytes})"
	);
	assert!(exc_snapshot.body().is_empty());
	assert_eq!(
		di_first_allocs, 1,
		"first clone_for_di allocates only the single shared Arc<AtomicBool>"
	);
	assert_eq!(
		di_second_allocs, 0,
		"subsequent clone_for_di shares the existing Arc with 0 allocations (bytes={di_second_bytes})"
	);
	assert!(di_first.read_body().is_ok());
	assert!(
		di_second.read_body().is_err(),
		"second DI clone must observe consumption"
	);
	assert!(
		base_for_di.read_body().is_err(),
		"original request must observe consumption"
	);
}

#[derive(Clone, Debug)]
struct MatrixLightweightDep(u32);

#[async_trait::async_trait]
impl Injectable for MatrixLightweightDep {
	async fn inject(_ctx: &InjectionContext) -> DiResult<Self> {
		Ok(Self(7))
	}
}

#[get("/matrix/raw-empty", name = "matrix-raw-empty")]
async fn matrix_raw_empty(_req: Request) -> ViewResult<Response> {
	Ok(Response::ok())
}

#[get("/matrix/raw/{org}/{id}", name = "matrix-raw-populated")]
async fn matrix_raw_populated(req: Request) -> ViewResult<Response> {
	let ok = req.path_params.get("org").is_some() && req.path_params.get("id").is_some();
	assert!(ok);
	Ok(Response::ok())
}

#[get("/matrix/typed/{org}/{id}", name = "matrix-typed-populated")]
async fn matrix_typed_populated(Path((_org, _id)): Path<(String, String)>) -> ViewResult<Response> {
	Ok(Response::ok())
}

#[get("/matrix/di-empty", name = "matrix-di-empty")]
async fn matrix_di_empty(#[inject] dep: MatrixLightweightDep) -> ViewResult<Response> {
	assert_eq!(dep.0, 7);
	Ok(Response::ok())
}

#[get("/matrix/di/{org}/{id}", name = "matrix-di-populated")]
async fn matrix_di_populated(#[inject] dep: MatrixLightweightDep) -> ViewResult<Response> {
	assert_eq!(dep.0, 7);
	Ok(Response::ok())
}

#[get("/matrix/fail/{id}", name = "matrix-fail-populated")]
async fn matrix_fail_populated(_req: Request) -> ViewResult<Response> {
	Err(Error::Internal("simulated failure".to_string()))
}

struct SilentMatrixExceptionHandler;

#[async_trait::async_trait]
impl ExceptionHandler for SilentMatrixExceptionHandler {
	async fn handle_exception(&self, snapshot: &Request, _err: Error) -> Response {
		assert!(snapshot.body().is_empty());
		Response::new(StatusCode::INTERNAL_SERVER_ERROR)
	}
}

#[rstest]
#[tokio::test(flavor = "current_thread")]
async fn item6_route_allocation_and_request_size_matrix_probe() {
	// Arrange — single-threaded runtime ensures `router.handle(req).await` stays
	// on the counting thread, measuring `Request::from_hyper_parts` + full route
	// dispatch across raw, typed, DI-only, empty/populated paths, and failures.
	let di_ctx = Arc::new(InjectionContext::builder(Arc::new(SingletonScope::new())).build());
	let plain_router = ServerRouter::new()
		.with_di_context(Arc::clone(&di_ctx))
		.endpoint(matrix_raw_empty)
		.endpoint(matrix_raw_populated)
		.endpoint(matrix_typed_populated)
		.endpoint(matrix_di_empty)
		.endpoint(matrix_di_populated)
		.endpoint(matrix_fail_populated);
	let exc_router = ServerRouter::new()
		.with_di_context(di_ctx)
		.with_exception_handler(Arc::new(SilentMatrixExceptionHandler))
		.endpoint(matrix_fail_populated);

	let uri_raw_empty: hyper::Uri = "/matrix/raw-empty".parse().unwrap();
	let uri_raw_pop: hyper::Uri = "/matrix/raw/acme/550e8400-e29b-41d4-a716-446655440000"
		.parse()
		.unwrap();
	let uri_typed_pop: hyper::Uri = "/matrix/typed/acme/550e8400-e29b-41d4-a716-446655440000"
		.parse()
		.unwrap();
	let uri_di_empty: hyper::Uri = "/matrix/di-empty".parse().unwrap();
	let uri_di_pop: hyper::Uri = "/matrix/di/acme/550e8400-e29b-41d4-a716-446655440000"
		.parse()
		.unwrap();
	let uri_fail_pop: hyper::Uri = "/matrix/fail/550e8400-e29b-41d4-a716-446655440000"
		.parse()
		.unwrap();

	let cases: [(&str, &ServerRouter, &hyper::Uri, Option<StatusCode>); 7] = [
		(
			"raw_empty",
			&plain_router,
			&uri_raw_empty,
			Some(StatusCode::OK),
		),
		(
			"raw_populated",
			&plain_router,
			&uri_raw_pop,
			Some(StatusCode::OK),
		),
		(
			"typed_populated",
			&plain_router,
			&uri_typed_pop,
			Some(StatusCode::OK),
		),
		(
			"di_empty",
			&plain_router,
			&uri_di_empty,
			Some(StatusCode::OK),
		),
		(
			"di_populated",
			&plain_router,
			&uri_di_pop,
			Some(StatusCode::OK),
		),
		("fail_no_exc_handler", &plain_router, &uri_fail_pop, None),
		(
			"fail_with_exc_snapshot",
			&exc_router,
			&uri_fail_pop,
			Some(StatusCode::INTERNAL_SERVER_ERROR),
		),
	];

	println!(
		"ITEM6_MATRIX size_of::<Request>() = {} bytes",
		std::mem::size_of::<Request>()
	);

	// Warm up once per route so one-time lazy statics do not pollute steady-state counts.
	for (_label, router, uri, expected_status) in cases {
		let req = Request::from_hyper_parts(
			Method::GET,
			uri.clone(),
			hyper::Version::HTTP_11,
			hyper::HeaderMap::new(),
			Bytes::new(),
			false,
			None,
		);
		let outcome = router.handle(req).await;
		match expected_status {
			Some(status) => assert_eq!(outcome.unwrap().status, status),
			None => assert!(outcome.is_err()),
		}
	}

	for (label, router, uri, expected_status) in cases {
		let mut samples_ns = Vec::with_capacity(31);
		let mut last_allocs = 0;
		let mut last_bytes = 0;
		for _ in 0..31 {
			let uri_cloned = uri.clone();
			let t0 = std::time::Instant::now();
			let fut = async {
				let req = Request::from_hyper_parts(
					Method::GET,
					uri_cloned,
					hyper::Version::HTTP_11,
					hyper::HeaderMap::new(),
					Bytes::new(),
					false,
					None,
				);
				router.handle(req).await
			};
			let ((outcome, allocs, bytes), elapsed) = {
				struct CountingFuture<F> {
					inner: std::pin::Pin<Box<F>>,
					allocs: usize,
					bytes: usize,
				}
				impl<F: std::future::Future> std::future::Future for CountingFuture<F> {
					type Output = (F::Output, usize, usize);
					fn poll(
						mut self: std::pin::Pin<&mut Self>,
						cx: &mut std::task::Context<'_>,
					) -> std::task::Poll<Self::Output> {
						let (res, a, b) = alloc_probe::measure(|| self.inner.as_mut().poll(cx));
						self.allocs += a;
						self.bytes += b;
						match res {
							std::task::Poll::Ready(out) => {
								std::task::Poll::Ready((out, self.allocs, self.bytes))
							}
							std::task::Poll::Pending => std::task::Poll::Pending,
						}
					}
				}
				let counted = CountingFuture {
					inner: Box::pin(fut),
					allocs: 0,
					bytes: 0,
				};
				(counted.await, t0.elapsed())
			};
			match expected_status {
				Some(status) => assert_eq!(outcome.unwrap().status, status),
				None => assert!(outcome.is_err()),
			}
			last_allocs = allocs;
			last_bytes = bytes;
			samples_ns.push(elapsed.as_nanos());
		}
		samples_ns.sort_unstable();
		let median_ns = samples_ns[samples_ns.len() / 2];
		println!(
			"ITEM6_MATRIX {label}: allocs={last_allocs} bytes={last_bytes} median_ns={median_ns}"
		);
	}
}

#[cfg(feature = "pages")]
mod generated_server_fn_tests {
	use super::*;
	use reinhardt::core::parsers::UploadedFile;
	use reinhardt::di::params::{ParamContext, Query};
	use reinhardt::pages::server_fn::{
		MultipartArguments, ServerFnBody, ServerFnError, ServerFnRouterExt, server_fn,
	};

	#[derive(Clone, Debug, Deserialize)]
	struct SfTagQuery {
		tag: String,
	}

	#[server_fn]
	async fn sf_json_with_di_and_extractors(
		greeting: String,
		Query(q): Query<SfTagQuery>,
		body_ext: Body,
		#[inject] raw: ServerFnBody,
	) -> Result<String, ServerFnError> {
		assert_eq!(raw.0.as_bytes(), body_ext.0.as_slice());
		let parsed: serde_json::Value = serde_json::from_str(&raw.0).unwrap();
		assert_eq!(parsed["greeting"], greeting);
		Ok(format!("{greeting}:{}:{}", q.tag, raw.0.len()))
	}

	#[server_fn]
	async fn sf_multipart_with_di_and_query(
		note: String,
		document: UploadedFile,
		Query(q): Query<SfTagQuery>,
		#[inject] raw: ServerFnBody,
	) -> Result<(String, usize, String, usize), ServerFnError> {
		assert!(raw.0.contains("note.txt"));
		Ok((note, document.size, q.tag, raw.0.len()))
	}

	#[rstest]
	#[tokio::test]
	async fn generated_json_and_multipart_server_fns_share_body_cache_with_di_and_extractors() {
		// Arrange
		let di_ctx = Arc::new(InjectionContext::builder(Arc::new(SingletonScope::new())).build());
		let router = ServerRouter::new()
			.with_di_context(di_ctx)
			.server_fn(sf_json_with_di_and_extractors::marker)
			.server_fn(sf_multipart_with_di_and_query::marker);

		// Act & Assert 1: generated JSON `#[server_fn]` with regular arg + `Query` + `Body` + `#[inject] ServerFnBody`
		let json_payload = br#"{"greeting":"hello"}"#;
		let json_req = Request::builder()
			.method(Method::POST)
			.uri("/api/server_fn/sf_json_with_di_and_extractors?tag=json-ok")
			.header(header::CONTENT_TYPE, "application/json")
			.body(Bytes::from_static(json_payload))
			.build()
			.unwrap();
		let json_resp = router.handle(json_req).await.unwrap();
		assert_eq!(json_resp.status, StatusCode::OK);
		let decoded_json: String = serde_json::from_slice(&json_resp.body).unwrap();
		assert_eq!(
			decoded_json,
			format!("hello:json-ok:{}", json_payload.len())
		);

		// Act & Assert 2: generated multipart `#[server_fn]` with regular scalar + `UploadedFile` + `Query` + `#[inject] ServerFnBody`
		let mp_payload = concat!(
			"--mpbound\r\n",
			"Content-Disposition: form-data; name=\"note\"\r\n\r\n",
			"\"memo\"\r\n",
			"--mpbound\r\n",
			"Content-Disposition: form-data; name=\"document\"; filename=\"note.txt\"\r\n",
			"Content-Type: text/plain\r\n\r\n",
			"hello-file\r\n",
			"--mpbound--\r\n",
		);
		let mp_req = Request::builder()
			.method(Method::POST)
			.uri("/api/server_fn/sf_multipart_with_di_and_query?tag=mp-ok")
			.header(
				header::CONTENT_TYPE,
				"multipart/form-data; boundary=mpbound",
			)
			.body(Bytes::from(mp_payload.as_bytes().to_vec()))
			.build()
			.unwrap();
		let mp_resp = router.handle(mp_req).await.unwrap();
		assert_eq!(mp_resp.status, StatusCode::OK);
		let decoded_mp: (String, usize, String, usize) =
			serde_json::from_slice(&mp_resp.body).unwrap();
		assert_eq!(
			decoded_mp,
			(
				"memo".to_string(),
				10,
				"mp-ok".to_string(),
				mp_payload.len()
			)
		);

		// Act & Assert 3: rejected `MultipartArguments` metadata probes leave both direct
		// `Request::read_body()` and `ParamContext::read_body_cached()` unconsumed.
		for ct in [
			None,
			Some("bad;;;type"),
			Some("application/json"),
			Some("multipart/form-data"),
		] {
			let mut b1 = Request::builder()
				.method(Method::POST)
				.uri("/api/server_fn/sf_multipart_with_di_and_query")
				.body(Bytes::from_static(b"keep-me"));
			let mut b2 = Request::builder()
				.method(Method::POST)
				.uri("/api/server_fn/sf_multipart_with_di_and_query")
				.body(Bytes::from_static(b"keep-me-cached"));
			if let Some(ct_val) = ct {
				b1 = b1.header(header::CONTENT_TYPE, ct_val);
				b2 = b2.header(header::CONTENT_TYPE, ct_val);
			}
			let r1 = b1.build().unwrap();
			let r2 = b2.build().unwrap();
			let pctx = ParamContext::new();

			assert!(MultipartArguments::from_request(&r1).await.is_err());
			assert_eq!(r1.read_body().unwrap(), Bytes::from_static(b"keep-me"));

			assert!(
				MultipartArguments::from_request_with(&r2, |req| pctx.read_body_cached(req))
					.await
					.is_err()
			);
			assert_eq!(
				r2.read_body().unwrap(),
				Bytes::from_static(b"keep-me-cached")
			);
		}
	}
}
