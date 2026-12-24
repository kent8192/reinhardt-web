//! End-to-end `#[post]` route-macro and `ServerRouter` integration tests for
//! shared per-request `ParamContext` and unified body caching across `#[inject]`
//! and handler extractors.

// Proc-macro self-resolution uses the package name in the facade's own tests.
extern crate reinhardt as reinhardt_web;

use bytes::Bytes;
use hyper::{Method, StatusCode, header};
use reinhardt::di::params::{Body, Json, ParamError, Path};
use reinhardt::di::{DiError, DiResult, Injectable, InjectionContext, SingletonScope};
use reinhardt::http::{Handler, Request, Response, ViewResult};
use reinhardt::{ServerRouter, post};
use rstest::rstest;
use serde::Deserialize;
use std::sync::Arc;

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
	Ok(Response::ok().with_body(format!(
		"{}:{}:{}:{content_type}",
		audit.actor, payload.name, payload.count
	)))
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
async fn post_route_supports_injected_json_extracted_json_and_raw_request() {
	// Arrange
	let router = router_with_di();
	let request = json_post_request(
		"/di-body-cache/json-and-raw-request",
		br#"{"actor":"carol","name":"bolt","count":8}"#,
	);

	// Act
	let response = router
		.handle(request)
		.await
		.expect("route combining #[inject] Json, handler Json, and raw Request must succeed");

	// Assert
	assert_eq!(response.status, StatusCode::OK);
	assert_eq!(
		response.body,
		Bytes::from_static(b"carol:bolt:8:application/json")
	);
}
