//! Test-client responses checked against the generated OpenAPI document.
//!
//! The router is documented through `OpenApiRouter`, and its responses are
//! received through `APIClient` and checked with `OpenApiContract`.

use hyper::StatusCode;
use reinhardt::{OpenApiRouter, OperationDefaults};
use reinhardt_http::{Handler, Request, Response, ViewResult};
use reinhardt_macros::get;
use reinhardt_test::client::APIClient;
use reinhardt_test::openapi::{ContractViolation, OpenApiContract};
use reinhardt_urls::routers::ServerRouter;
use rstest::rstest;
use serde_json::json;

mod schemas {
	// The `Schema` derive calls `ToSchema` methods unqualified.
	use reinhardt_rest::openapi::ToSchema;

	#[derive(reinhardt_rest::openapi::Schema)]
	pub(super) struct Thread {
		pub(super) title: String,
	}
}

use schemas::Thread;

#[get("/threads/", name = "thread-list", response = Thread)]
async fn thread_list() -> ViewResult<Response> {
	Ok(Response::ok().with_json(&json!({ "title": "Release plan" }))?)
}

#[get("/threads/broken/", name = "thread-broken", response = Thread)]
async fn thread_broken() -> ViewResult<Response> {
	Ok(Response::ok().with_json(&json!({ "title": 7 }))?)
}

#[get("/threads/missing/", name = "thread-missing", response = Thread)]
async fn thread_missing() -> ViewResult<Response> {
	Ok(Response::not_found())
}

#[get("/threads/failing/", name = "thread-failing", response = Thread)]
async fn thread_failing() -> ViewResult<Response> {
	Ok(Response::new(StatusCode::SERVICE_UNAVAILABLE))
}

#[get(
	"/threads/conflict/",
	name = "thread-conflict",
	response = Thread,
	responses((status = 410, description = "Thread archived"))
)]
async fn thread_conflict() -> ViewResult<Response> {
	Ok(Response::new(StatusCode::CONFLICT))
}

#[get("/files/{<path:asset>}", name = "asset-file")]
async fn asset_file() -> ViewResult<Response> {
	Ok(Response::ok().with_header("content-type", "text/plain").with_body("ok"))
}

fn router() -> ServerRouter {
	let threads = ServerRouter::new()
		.openapi_defaults(
			OperationDefaults::new()
				.response(404, "Thread not found")
				.response("5XX", "Server error"),
		)
		.endpoint(thread_list)
		.endpoint(thread_broken)
		.endpoint(thread_missing)
		.endpoint(thread_failing)
		.endpoint(thread_conflict)
		.endpoint(asset_file);
	ServerRouter::new().mount("/api/", threads)
}

async fn contract() -> OpenApiContract {
	let wrapped = OpenApiRouter::wrap(router()).expect("document generation succeeds");
	let request = Request::builder()
		.uri("/api/openapi.json")
		.build()
		.expect("request is valid");
	let response = wrapped.handle(request).await.expect("document is served");
	OpenApiContract::new(serde_json::from_slice(&response.body).expect("document is JSON"))
}

#[rstest]
#[case::success("/api/threads/")]
#[case::router_default_status("/api/threads/missing/")]
#[case::router_default_range("/api/threads/failing/")]
#[case::catch_all("/api/files/images/logo.png")]
#[tokio::test]
async fn declared_responses_pass(#[case] path: &str) {
	// Arrange
	let contract = contract().await.validate_bodies();
	let client = APIClient::from_handler(router());

	// Act
	let response = client.get(path).await.expect("request succeeds");

	// Assert
	response.assert_documented(&contract);
}

#[rstest]
#[tokio::test]
async fn undeclared_status_lists_the_declared_statuses() {
	// Arrange
	let contract = contract().await;
	let client = APIClient::from_handler(router());
	let response = client
		.get("/api/threads/conflict/")
		.await
		.expect("request succeeds");

	// Act
	let violation = contract
		.check(&hyper::Method::GET, "/api/threads/conflict/", &response)
		.unwrap_err();

	// Assert
	assert_eq!(
		violation.to_string(),
		"GET /api/threads/conflict/ (operationId `thread-conflict`) returned status 409, which \
		 it does not declare; declared: 200, 404, 410, 5XX"
	);
}

#[rstest]
#[tokio::test]
#[should_panic(expected = "returned status 409, which it does not declare")]
async fn assert_documented_panics_on_an_undeclared_status() {
	// Arrange
	let contract = contract().await;
	let client = APIClient::from_handler(router());

	// Act
	let response = client
		.get("/api/threads/conflict/")
		.await
		.expect("request succeeds");

	// Assert
	response.assert_documented(&contract);
}

#[rstest]
#[tokio::test]
async fn body_violating_the_declared_schema_fails() {
	// Arrange
	let contract = contract().await.validate_bodies();
	let client = APIClient::from_handler(router());
	let response = client
		.get("/api/threads/broken/")
		.await
		.expect("request succeeds");

	// Act
	let violation = contract
		.check(&hyper::Method::GET, "/api/threads/broken/", &response)
		.unwrap_err();

	// Assert
	assert_eq!(
		violation,
		ContractViolation::InvalidBody {
			operation: "GET /api/threads/broken/ (operationId `thread-broken`)".to_string(),
			status: 200,
			errors: vec![r#"/title: 7 is not of type "string""#.to_string()],
		}
	);
}

#[rstest]
#[tokio::test]
async fn statuses_are_checked_without_opting_into_bodies() {
	// Arrange
	let contract = contract().await;
	let client = APIClient::from_handler(router());

	// Act
	let response = client
		.get("/api/threads/broken/")
		.await
		.expect("request succeeds");

	// Assert
	response.assert_documented(&contract);
}
