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
	match result {
		Ok(response) => assert_ne!(
			response.status,
			StatusCode::OK,
			"DI Json extraction must not succeed after middleware directly consumed the body"
		),
		Err(_) => {}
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
