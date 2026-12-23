//! Document metadata declared in the root router's `OpenApiDocument`.
//!
//! The router is wrapped by `OpenApiRouter`, and the metadata is read back
//! from the served document.

use reinhardt::{OpenApiDocument, OpenApiRouter};
use reinhardt_http::{Handler, Request, Response, ViewResult};
use reinhardt_macros::get;
use reinhardt_urls::routers::ServerRouter;
use rstest::rstest;
use serde_json::json;

#[get("/threads/", name = "thread-list", tags = ["Threads"])]
async fn thread_list() -> ViewResult<Response> {
	Ok(Response::ok())
}

#[get("/audit/", name = "audit-list", tags = ["Audit", "Threads"])]
async fn audit_list() -> ViewResult<Response> {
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

#[rstest]
#[tokio::test]
async fn declared_metadata_reaches_the_served_document() {
	// Arrange
	let router = ServerRouter::new()
		.openapi_document(
			OpenApiDocument::new()
				.title("Messaging API")
				.version("2.3.0")
				.description("Threads and messages")
				.tag("Messages", "Messages in a thread")
				.tag("Threads", "Conversation threads")
				.tag_external_docs("Threads", "https://docs.example.com/threads")
				.server("https://api.example.com", "Production")
				.server("http://localhost:8000", "Local development"),
		)
		.endpoint(thread_list)
		.endpoint(audit_list);

	// Act
	let document = served_document(router).await;

	// Assert
	assert_eq!(
		document["info"],
		json!({
			"title": "Messaging API",
			"version": "2.3.0",
			"description": "Threads and messages",
		})
	);
	assert_eq!(
		document["tags"],
		json!([
			{"name": "Messages", "description": "Messages in a thread"},
			{
				"name": "Threads",
				"description": "Conversation threads",
				"externalDocs": {"url": "https://docs.example.com/threads"},
			},
			{"name": "Audit"},
		])
	);
	assert_eq!(
		document["servers"],
		json!([
			{"url": "https://api.example.com", "description": "Production"},
			{"url": "http://localhost:8000", "description": "Local development"},
		])
	);
}

#[rstest]
#[tokio::test]
async fn undeclared_metadata_uses_the_defaults() {
	// Arrange
	let router = ServerRouter::new().endpoint(thread_list);

	// Act
	let document = served_document(router).await;

	// Assert
	assert_eq!(
		document["info"],
		json!({
			"title": "API Documentation",
			"version": "1.0.0",
			"description": "Auto-generated API documentation",
		})
	);
	assert_eq!(document["tags"], json!([{"name": "Threads"}]));
	assert_eq!(document.get("servers"), None);
}
