//! Security schemes and the `security` route option.
//!
//! Schemes are declared in the root router's `OpenApiDocument`; `auth`
//! decides whether an operation requires authentication and `security`
//! narrows which declared schemes apply.

use reinhardt::{ApiKeyLocation, OpenApiDocument, OpenApiRouter, SecurityScheme};
use reinhardt_http::{Handler, Request, Response, ViewResult};
use reinhardt_macros::get;
use reinhardt_rest::openapi::SchemaError;
use reinhardt_urls::routers::ServerRouter;
use rstest::rstest;
use serde_json::json;

#[get("/public/", name = "public", auth = "public")]
async fn public() -> ViewResult<Response> {
	Ok(Response::ok())
}

#[get("/protected/", name = "protected", auth = "protected")]
async fn protected() -> ViewResult<Response> {
	Ok(Response::ok())
}

#[get("/protected-bearer/", name = "protected-bearer", auth = "protected", security = ["bearer_auth"])]
async fn protected_bearer() -> ViewResult<Response> {
	Ok(Response::ok())
}

#[get("/optional/", name = "optional", auth = "optional")]
async fn optional() -> ViewResult<Response> {
	Ok(Response::ok())
}

#[get("/optional-key/", name = "optional-key", auth = "optional", security = ["api_key"])]
async fn optional_key() -> ViewResult<Response> {
	Ok(Response::ok())
}

#[get("/undeclared/", name = "undeclared")]
async fn undeclared_auth() -> ViewResult<Response> {
	Ok(Response::ok())
}

#[get("/oauth/", name = "oauth", auth = "protected", security = ["oauth"])]
async fn oauth() -> ViewResult<Response> {
	Ok(Response::ok())
}

fn document() -> OpenApiDocument {
	OpenApiDocument::new()
		.security_scheme(
			"bearer_auth",
			SecurityScheme::http_bearer()
				.bearer_format("JWT")
				.description("Access token"),
		)
		.security_scheme(
			"api_key",
			SecurityScheme::api_key(ApiKeyLocation::Header, "X-API-Key"),
		)
}

fn secured_router(document: OpenApiDocument) -> ServerRouter {
	ServerRouter::new()
		.openapi_document(document)
		.endpoint(public)
		.endpoint(protected)
		.endpoint(protected_bearer)
		.endpoint(optional)
		.endpoint(optional_key)
		.endpoint(undeclared_auth)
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
async fn declared_schemes_are_published_as_components() {
	// Arrange
	let router = secured_router(document());

	// Act
	let served = served_document(router).await;

	// Assert
	assert_eq!(
		served["components"]["securitySchemes"],
		json!({
			"bearer_auth": {
				"type": "http",
				"scheme": "bearer",
				"bearerFormat": "JWT",
				"description": "Access token"
			},
			"api_key": { "type": "apiKey", "name": "X-API-Key", "in": "header" }
		})
	);
}

#[rstest]
#[case::public("/public/", json!([{}]))]
#[case::protected_all("/protected/", json!([{ "bearer_auth": [] }, { "api_key": [] }]))]
#[case::protected_named("/protected-bearer/", json!([{ "bearer_auth": [] }]))]
#[case::optional_all("/optional/", json!([{ "bearer_auth": [] }, { "api_key": [] }, {}]))]
#[case::optional_named("/optional-key/", json!([{ "api_key": [] }, {}]))]
#[case::auth_absent("/undeclared/", serde_json::Value::Null)]
#[tokio::test]
async fn security_follows_auth_and_declared_schemes(
	#[case] path: &str,
	#[case] expected: serde_json::Value,
) {
	// Arrange
	let router = secured_router(document());

	// Act
	let served = served_document(router).await;

	// Assert
	assert_eq!(served["paths"][path]["get"]["security"], expected);
}

#[rstest]
#[case::protected("/protected/")]
#[case::optional("/optional/")]
#[tokio::test]
async fn without_declared_schemes_security_is_omitted(#[case] path: &str) {
	// Arrange
	let router = ServerRouter::new().endpoint(protected).endpoint(optional);

	// Act
	let served = served_document(router).await;

	// Assert
	assert_eq!(
		served["paths"][path]["get"]["security"],
		serde_json::Value::Null
	);
}

#[rstest]
fn undeclared_scheme_fails_wrap() {
	// Arrange
	let router = ServerRouter::new()
		.openapi_document(document())
		.endpoint(oauth);

	// Act
	let error = OpenApiRouter::wrap(router).err();

	// Assert
	assert!(matches!(
		error,
		Some(SchemaError::UndeclaredSecurityScheme { ref scheme, .. }) if scheme == "oauth"
	));
}
