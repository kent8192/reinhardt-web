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
use reinhardt_views::viewsets::{Action, ViewSet};
use rstest::rstest;
use serde_json::json;

mod schemas {
	use reinhardt_rest::openapi::ToSchema;

	#[derive(reinhardt_rest::openapi::Schema)]
	pub(super) struct ItemSummary {
		pub(super) title: String,
	}
}

use schemas::ItemSummary;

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

#[get("/optional/", name = "optional-items", auth = "optional")]
async fn optional_items() -> ViewResult<Response> {
	Ok(Response::ok())
}

#[get("/bare/", name = "bare-item")]
async fn bare_item() -> ViewResult<Response> {
	Ok(Response::ok())
}

#[get("/typed/", name = "typed-item", response = ItemSummary)]
async fn typed_item() -> ViewResult<Response> {
	Ok(Response::ok())
}

#[get(
	"/explicit-desc/",
	name = "explicit-desc-item",
	response_description = "Explicit operation 200"
)]
async fn explicit_desc_item() -> ViewResult<Response> {
	Ok(Response::ok())
}

#[get("/explicit-status/", name = "explicit-status-item", status_code = 200)]
async fn explicit_status_item() -> ViewResult<Response> {
	Ok(Response::ok())
}

struct SimpleViewSet;

#[async_trait::async_trait]
impl ViewSet for SimpleViewSet {
	fn get_basename(&self) -> &str {
		"widgets"
	}

	async fn dispatch(
		&self,
		_request: Request,
		_action: Action,
	) -> reinhardt_http::Result<Response> {
		Ok(Response::ok())
	}
}

#[rstest]
#[case::protected_endpoint(true)]
#[case::optional_endpoint(false)]
fn empty_inner_default_security_fails_wrap(#[case] use_protected: bool) {
	// Arrange: outer router declares bearer_auth; inner router attempts empty security([]).
	let mut inner =
		ServerRouter::new().openapi_defaults(OperationDefaults::new().security::<[&str; 0], _>([]));
	inner = if use_protected {
		inner.endpoint(thread_list)
	} else {
		inner.endpoint(optional_items)
	};
	let router = ServerRouter::new()
		.openapi_document(document())
		.openapi_defaults(OperationDefaults::new().security(["bearer_auth"]))
		.endpoint(health)
		.mount("/inner/", inner);

	// Act
	let error = OpenApiRouter::wrap(router).err();

	// Assert
	assert!(matches!(
		error,
		Some(SchemaError::InvalidOperationDefaults { ref reason, .. })
			if reason == "security must name at least one scheme"
	));
}

#[rstest]
#[tokio::test]
async fn inferred_200_uses_innermost_router_default_while_explicit_and_viewset_contracts_win() {
	// Arrange
	let inner = ServerRouter::new()
		.openapi_defaults(OperationDefaults::new().response(200, "Inner 200"))
		.endpoint(bare_item)
		.endpoint(typed_item)
		.endpoint(explicit_desc_item)
		.endpoint(explicit_status_item)
		.viewset("widgets", SimpleViewSet);
	let router = ServerRouter::new()
		.openapi_defaults(
			OperationDefaults::new()
				.response(200, "Outer 200")
				.response(201, "Outer 201")
				.response(404, "Outer 404"),
		)
		.mount("/items/", inner);

	// Act
	let served = served_document(router).await;

	// Assert: bare GET and response-only GET inherit innermost router 200 (preserving body schema).
	assert_eq!(
		served["paths"]["/items/bare/"]["get"]["responses"]["200"]["description"],
		"Inner 200"
	);
	assert_eq!(
		served["paths"]["/items/typed/"]["get"]["responses"]["200"]["description"],
		"Inner 200"
	);
	assert!(
		served["paths"]["/items/typed/"]["get"]["responses"]["200"]["content"]
			.get("application/json")
			.is_some()
	);

	// Explicit operation 200 declarations win over the router default.
	assert_eq!(
		served["paths"]["/items/explicit-desc/"]["get"]["responses"]["200"]["description"],
		"Explicit operation 200"
	);
	assert_eq!(
		served["paths"]["/items/explicit-status/"]["get"]["responses"]["200"]["description"],
		"Successful response"
	);

	// Documented ViewSet built-ins retain their conventional explicit contracts.
	assert_eq!(
		served["paths"]["/items/widgets/"]["get"]["responses"]["200"]["description"],
		"Successful response"
	);
	assert_eq!(
		served["paths"]["/items/widgets/"]["post"]["responses"]["201"]["description"],
		"Successful response"
	);
	assert_eq!(
		served["paths"]["/items/widgets/{id}/"]["get"]["responses"]["200"]["description"],
		"Successful response"
	);
	assert_eq!(
		served["paths"]["/items/widgets/{id}/"]["get"]["responses"]["404"]["description"],
		"Not found"
	);
}
