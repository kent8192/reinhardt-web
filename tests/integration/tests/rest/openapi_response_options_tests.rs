//! Response route options on the HTTP method macros.
//!
//! Each handler declares its responses, is mounted on a `ServerRouter`, and
//! its responses are read back from the document served by `OpenApiRouter`.

use reinhardt::OpenApiRouter;
use reinhardt_http::{Handler, Request, Response, ViewResult};
use reinhardt_macros::{delete, get, post};
use reinhardt_urls::routers::ServerRouter;
use rstest::rstest;
use serde_json::json;

mod schemas {
	// The `Schema` derive calls `ToSchema` methods unqualified.
	use reinhardt_rest::openapi::ToSchema;

	#[derive(reinhardt_rest::openapi::Schema)]
	pub(super) struct Message {
		pub(super) body: String,
	}

	#[derive(reinhardt_rest::openapi::Schema)]
	pub(super) struct Problem {
		pub(super) title: String,
	}
}

use schemas::{Message, Problem};

#[post(
	"/messages/",
	name = "message-create",
	status_code = 201,
	response = Message,
	response_description = "The stored message",
	responses(
		(status = 404, description = "Thread not found"),
		(status = 409, description = "Thread is closed", body = Problem,
		 content_type = "application/problem+json", example = { "title": "Closed" }),
		(status = 429, description = "Message limit reached",
		 headers(("Retry-After", description = "Seconds to wait"))),
		(status = 201, headers(("Location", description = "URL of the stored message"))),
	)
)]
async fn message_create() -> ViewResult<Response> {
	Ok(Response::new(hyper::StatusCode::CREATED))
}

#[get(
	"/messages/",
	name = "message-list",
	response = Vec<Message>,
	responses(
		(status = "4XX", description = "Client error",
		 examples(("missing", { "title": "Missing" }), ("closed", { "title": "Closed" }))),
		(status = "default", description = "Unexpected error", body = Problem),
	)
)]
async fn message_list() -> ViewResult<Response> {
	Ok(Response::ok())
}

#[get("/receipts/", name = "receipt-list", status_code = 202)]
async fn receipt_list() -> ViewResult<Response> {
	Ok(Response::ok())
}

#[delete("/messages/{id}/", name = "message-delete")]
async fn message_delete() -> ViewResult<Response> {
	Ok(Response::ok())
}

#[get(
	"/export/",
	name = "message-export",
	responses(
		(status = 200, content_type = "text/plain"),
		(status = 409, description = "Conflict", content_type = "application/problem+json"),
	)
)]
async fn message_export() -> ViewResult<Response> {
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

fn message_router() -> ServerRouter {
	ServerRouter::new()
		.endpoint(message_create)
		.endpoint(message_list)
		.endpoint(message_delete)
}

fn message_schema() -> serde_json::Value {
	json!({
		"type": "object",
		"required": ["body"],
		"properties": { "body": { "type": "string" } }
	})
}

fn problem_schema() -> serde_json::Value {
	json!({
		"type": "object",
		"required": ["title"],
		"properties": { "title": { "type": "string" } }
	})
}

#[rstest]
#[tokio::test]
async fn success_and_additional_responses_are_documented() {
	// Arrange
	let router = message_router();

	// Act
	let document = served_document(router).await;

	// Assert
	assert_eq!(
		document["paths"]["/messages/"]["post"]["responses"],
		json!({
			"201": {
				"description": "The stored message",
				"headers": {
					"Location": {
						"schema": { "type": "string" },
						"description": "URL of the stored message"
					}
				},
				"content": {
					"application/json": { "schema": message_schema() }
				}
			},
			"404": { "description": "Thread not found" },
			"409": {
				"description": "Thread is closed",
				"content": {
					"application/problem+json": {
						"schema": problem_schema(),
						"example": { "title": "Closed" }
					}
				}
			},
			"429": {
				"description": "Message limit reached",
				"headers": {
					"Retry-After": {
						"schema": { "type": "string" },
						"description": "Seconds to wait"
					}
				}
			}
		})
	);
}

#[rstest]
#[tokio::test]
async fn ranges_default_and_named_examples_are_documented() {
	// Arrange
	let router = message_router();

	// Act
	let document = served_document(router).await;

	// Assert
	assert_eq!(
		document["paths"]["/messages/"]["get"]["responses"],
		json!({
			"200": {
				"description": "Successful response",
				"content": {
					"application/json": {
						"schema": { "type": "array", "items": message_schema() }
					}
				}
			},
			"4XX": {
				"description": "Client error",
				"content": {
					"application/json": {
						"examples": {
							"missing": { "value": { "title": "Missing" } },
							"closed": { "value": { "title": "Closed" } }
						}
					}
				}
			},
			"default": {
				"description": "Unexpected error",
				"content": {
					"application/json": { "schema": problem_schema() }
				}
			}
		})
	);
}

#[rstest]
#[tokio::test]
async fn undeclared_responses_default_to_a_successful_200() {
	// Arrange
	let router = message_router();

	// Act
	let document = served_document(router).await;

	// Assert
	assert_eq!(
		document["paths"]["/messages/{id}/"]["delete"]["responses"],
		json!({ "200": { "description": "Successful response" } })
	);
}

#[rstest]
#[tokio::test]
async fn declared_status_code_does_not_change_the_served_response() {
	// Arrange
	let router = ServerRouter::new().endpoint(receipt_list);
	let request = Request::builder()
		.uri("/receipts/")
		.build()
		.expect("request is valid");

	// Act
	let response = router.handle(request).await.expect("route is served");

	// Assert
	assert_eq!(response.status, hyper::StatusCode::OK);
}

#[rstest]
#[tokio::test]
async fn content_type_only_responses_emit_content_without_body_or_examples() {
	// Arrange
	let router = ServerRouter::new().endpoint(message_export);

	// Act
	let document = served_document(router).await;

	// Assert
	assert_eq!(
		document["paths"]["/export/"]["get"]["responses"],
		json!({
			"200": {
				"description": "Successful response",
				"content": { "text/plain": {} }
			},
			"409": {
				"description": "Conflict",
				"content": { "application/problem+json": {} }
			}
		})
	);
}
