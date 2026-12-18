//! Scalar OpenAPI route options on the HTTP method macros.
//!
//! Each handler declares route options, is mounted on a `ServerRouter`, and
//! its operation is read back from the document served by `OpenApiRouter`.

use reinhardt::OpenApiRouter;
use reinhardt_http::{Handler, Request, Response, ViewResult};
use reinhardt_macros::{delete, get, patch, post, put};
use reinhardt_urls::routers::ServerRouter;
use rstest::rstest;
use serde_json::json;

/// Retry policy serialized into an extension value.
#[derive(serde::Serialize)]
struct RetryPolicy {
	attempts: u32,
}

#[get(
	"/threads/",
	name = "thread-list",
	summary = "List threads",
	description = "Returns every thread the caller can read.",
	tags = ["Threads", "Reading"],
	operation_id = "listThreads",
	external_docs(url = "https://docs.example.com/threads", description = "Thread guide"),
	extensions("x-idempotent" = true, "x-limits" = { "page": 50 }, "x-retry" = RetryPolicy { attempts: 3 }),
	auth = "protected",
	guard = "role=reader"
)]
async fn thread_list() -> ViewResult<Response> {
	Ok(Response::ok())
}

/// Create a thread.
///
/// The caller becomes the thread owner.
/// \f
/// Internal: thread creation is rate limited by the gateway.
#[post("/threads/", name = "thread-create", deprecated)]
async fn thread_create() -> ViewResult<Response> {
	Ok(Response::ok())
}

/// Replace a thread.
#[put(
	"/threads/{id}/",
	name = "thread-replace",
	description = "Declared text wins."
)]
async fn thread_replace() -> ViewResult<Response> {
	Ok(Response::ok())
}

#[patch("/threads/{id}/", name = "thread-update", deprecated = false)]
async fn thread_update() -> ViewResult<Response> {
	Ok(Response::ok())
}

/// Delete a thread.
#[delete("/threads/{id}/", name = "thread-delete", include_in_schema = false)]
async fn thread_delete() -> ViewResult<Response> {
	Ok(Response::ok())
}

async fn served_document(router: ServerRouter) -> serde_json::Value {
	let wrapped = OpenApiRouter::wrap(router).expect("document generation succeeds");
	let request = Request::builder()
		.uri("/api/openapi.json")
		.build()
		.expect("request is valid");
	let response = wrapped.handle(request).await.expect("document is served");
	serde_json::from_slice(&response.body).expect("document is JSON")
}

fn thread_router() -> ServerRouter {
	ServerRouter::new()
		.endpoint(thread_list)
		.endpoint(thread_create)
		.endpoint(thread_replace)
		.endpoint(thread_update)
		.endpoint(thread_delete)
}

#[rstest]
#[tokio::test]
async fn declared_route_options_reach_the_operation() {
	// Arrange
	let router = thread_router();

	// Act
	let document = served_document(router).await;

	// Assert
	assert_eq!(
		document["paths"]["/threads/"]["get"],
		json!({
			"tags": ["Threads", "Reading"],
			"summary": "List threads",
			"description": "Returns every thread the caller can read.",
			"operationId": "listThreads",
			"externalDocs": {
				"url": "https://docs.example.com/threads",
				"description": "Thread guide"
			},
			"responses": {
				"200": { "description": "Successful response" }
			},
			"x-idempotent": true,
			"x-limits": { "page": 50 },
			"x-retry": { "attempts": 3 },
			"x-guard": "role=reader"
		})
	);
}

#[rstest]
#[tokio::test]
async fn doc_comment_is_the_default_description_up_to_the_form_feed_line() {
	// Arrange
	let router = thread_router();

	// Act
	let document = served_document(router).await;

	// Assert
	assert_eq!(
		document["paths"]["/threads/"]["post"],
		json!({
			"tags": ["Default"],
			"summary": "Thread Create",
			"description": "Create a thread.\n\nThe caller becomes the thread owner.",
			"operationId": "thread-create",
			"responses": {
				"200": { "description": "Successful response" }
			},
			"deprecated": true
		})
	);
}

#[rstest]
#[case::declared_description_wins("put", Some("Declared text wins."), None)]
#[case::deprecated_false_without_doc_comment("patch", None, None)]
#[tokio::test]
async fn description_and_deprecated_follow_declarations(
	#[case] method: &str,
	#[case] description: Option<&str>,
	#[case] deprecated: Option<bool>,
) {
	// Arrange
	let router = thread_router();

	// Act
	let document = served_document(router).await;

	// Assert
	let operation = &document["paths"]["/threads/{id}/"][method];
	assert_eq!(operation["description"].as_str(), description);
	assert_eq!(operation["deprecated"].as_bool(), deprecated);
}

#[rstest]
#[tokio::test]
async fn include_in_schema_false_omits_the_operation() {
	// Arrange
	let router = thread_router();

	// Act
	let document = served_document(router).await;

	// Assert
	let mut methods = document["paths"]["/threads/{id}/"]
		.as_object()
		.expect("path item")
		.keys()
		.cloned()
		.collect::<Vec<_>>();
	methods.sort();
	assert_eq!(methods, vec!["patch".to_string(), "put".to_string()]);
}

#[rstest]
#[tokio::test]
async fn hidden_operation_is_still_served() {
	// Arrange
	let router = thread_router();
	let request = Request::builder()
		.method(hyper::Method::DELETE)
		.uri("/threads/7/")
		.build()
		.expect("request is valid");

	// Act
	let response = router.handle(request).await.expect("route is served");

	// Assert
	assert_eq!(response.status, hyper::StatusCode::OK);
}
