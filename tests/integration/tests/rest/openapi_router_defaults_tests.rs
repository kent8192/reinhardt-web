//! Operation defaults declared on nested routers with `openapi_defaults`.
//!
//! Routers are nested three levels deep and the merged operations are read
//! back from the document served by `OpenApiRouter`.

use reinhardt::{
	ApiKeyLocation, OpenApiDocument, OpenApiRouter, OperationDefaults, SecurityScheme,
};
use reinhardt_http::{Handler, Request, Response, ViewResult};
use reinhardt_macros::get;
use reinhardt_rest::openapi::SchemaError;
use reinhardt_urls::routers::ServerRouter;
use rstest::rstest;
use serde_json::json;

#[get("/health/", name = "health", auth = "public")]
async fn health() -> ViewResult<Response> {
	Ok(Response::ok())
}

#[get("/items/", name = "thread-list", auth = "protected")]
async fn thread_list() -> ViewResult<Response> {
	Ok(Response::ok())
}

#[get(
	"/items/",
	name = "message-list",
	auth = "protected",
	tags = ["Reading", "Threads"],
	responses((status = 409, description = "Thread is closed"))
)]
async fn message_list() -> ViewResult<Response> {
	Ok(Response::ok())
}

#[get(
	"/items/{id}/",
	name = "message-detail",
	auth = "optional",
	security = ["api_key"],
	responses((status = 404, description = "No such message"))
)]
async fn message_detail() -> ViewResult<Response> {
	Ok(Response::ok())
}

#[get("/items/", name = "legacy-list", auth = "protected")]
async fn legacy_list() -> ViewResult<Response> {
	Ok(Response::ok())
}

fn document() -> OpenApiDocument {
	OpenApiDocument::new()
		.security_scheme("bearer_auth", SecurityScheme::http_bearer())
		.security_scheme(
			"api_key",
			SecurityScheme::api_key(ApiKeyLocation::Header, "X-API-Key"),
		)
}

fn nested_router(root_defaults: OperationDefaults) -> ServerRouter {
	let messages = ServerRouter::new()
		.openapi_defaults(
			OperationDefaults::new()
				.tags(["Messages"])
				.response(404, "Message not found"),
		)
		.endpoint(message_list)
		.endpoint(message_detail);
	let threads = ServerRouter::new()
		.openapi_defaults(
			OperationDefaults::new()
				.tags(["Threads"])
				.response(404, "Thread not found")
				.security(["bearer_auth"]),
		)
		.endpoint(thread_list)
		.mount("/messages/", messages);
	let legacy = ServerRouter::new()
		.openapi_defaults(OperationDefaults::new().deprecated())
		.endpoint(legacy_list);
	ServerRouter::new()
		.openapi_document(document())
		.openapi_defaults(root_defaults)
		.endpoint(health)
		.mount("/threads/", threads)
		.mount("/legacy/", legacy)
}

fn root_defaults() -> OperationDefaults {
	OperationDefaults::new()
		.tags(["Api"])
		.response("5XX", "Server error")
		.security(["api_key"])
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

/// Response descriptions of an operation, keyed by status.
fn response_descriptions(operation: &serde_json::Value) -> serde_json::Value {
	operation["responses"]
		.as_object()
		.expect("operation has responses")
		.iter()
		.map(|(status, response)| (status.clone(), response["description"].clone()))
		.collect::<serde_json::Map<_, _>>()
		.into()
}

#[rstest]
#[case::root("/health/", json!(["Api"]))]
#[case::one_level("/threads/items/", json!(["Api", "Threads"]))]
#[case::two_levels("/threads/messages/items/", json!(["Api", "Threads", "Messages", "Reading"]))]
#[case::sibling("/legacy/items/", json!(["Api"]))]
#[tokio::test]
async fn tags_concatenate_from_the_outer_router_to_the_operation(
	#[case] path: &str,
	#[case] expected: serde_json::Value,
) {
	// Arrange
	let router = nested_router(root_defaults());

	// Act
	let served = served_document(router).await;

	// Assert
	assert_eq!(served["paths"][path]["get"]["tags"], expected);
}

#[rstest]
#[case::root(
	"/health/",
	json!({"200": "Successful response", "5XX": "Server error"})
)]
#[case::one_level(
	"/threads/items/",
	json!({"200": "Successful response", "404": "Thread not found", "5XX": "Server error"})
)]
#[case::inner_router_overrides(
	"/threads/messages/items/",
	json!({
		"200": "Successful response",
		"404": "Message not found",
		"409": "Thread is closed",
		"5XX": "Server error"
	})
)]
#[case::operation_overrides(
	"/threads/messages/items/{id}/",
	json!({"200": "Successful response", "404": "No such message", "5XX": "Server error"})
)]
#[tokio::test]
async fn responses_merge_by_status(#[case] path: &str, #[case] expected: serde_json::Value) {
	// Arrange
	let router = nested_router(root_defaults());

	// Act
	let served = served_document(router).await;

	// Assert
	assert_eq!(
		response_descriptions(&served["paths"][path]["get"]),
		expected
	);
}

#[rstest]
#[case::deprecated_router("/legacy/items/", Some(true))]
#[case::sibling_router("/threads/items/", None)]
#[case::root("/health/", None)]
#[tokio::test]
async fn deprecation_applies_only_beneath_the_declaring_router(
	#[case] path: &str,
	#[case] expected: Option<bool>,
) {
	// Arrange
	let router = nested_router(root_defaults());

	// Act
	let served = served_document(router).await;

	// Assert
	assert_eq!(
		served["paths"][path]["get"]["deprecated"].as_bool(),
		expected
	);
}

#[rstest]
#[case::public_operation("/health/", json!([{}]))]
#[case::root_router("/legacy/items/", json!([{ "api_key": [] }]))]
#[case::inner_router("/threads/items/", json!([{ "bearer_auth": [] }]))]
#[case::inherited_from_outer("/threads/messages/items/", json!([{ "bearer_auth": [] }]))]
#[case::operation("/threads/messages/items/{id}/", json!([{ "api_key": [] }, {}]))]
#[tokio::test]
async fn the_innermost_security_declaration_wins(
	#[case] path: &str,
	#[case] expected: serde_json::Value,
) {
	// Arrange
	let router = nested_router(root_defaults());

	// Act
	let served = served_document(router).await;

	// Assert
	assert_eq!(served["paths"][path]["get"]["security"], expected);
}

#[rstest]
#[case::invalid_status(OperationDefaults::new().response(600, "Broken"))]
#[case::duplicate_status(
	OperationDefaults::new()
		.response(404, "Not found")
		.response("404", "Missing")
)]
fn invalid_default_responses_fail_wrap(#[case] defaults: OperationDefaults) {
	// Arrange
	let router = nested_router(defaults);

	// Act
	let error = OpenApiRouter::wrap(router).err();

	// Assert
	assert!(matches!(
		error,
		Some(SchemaError::InvalidOperationDefaults { .. })
	));
}

#[rstest]
fn undeclared_default_security_scheme_fails_wrap() {
	// Arrange
	let router = nested_router(OperationDefaults::new().security(["oauth"]));

	// Act
	let error = OpenApiRouter::wrap(router).err();

	// Assert
	assert!(matches!(
		error,
		Some(SchemaError::UndeclaredSecurityScheme { ref scheme, .. }) if scheme == "oauth"
	));
}
