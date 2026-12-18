//! OpenAPI documents generated from the mounted route topology.
//!
//! Handlers are declared with the HTTP method macros and mounted on a
//! `ServerRouter`; the document is read back from `OpenApiRouter`.

use reinhardt::{OpenApiDocument, OpenApiRouter};
use reinhardt_di::params::{Form, Json};
use reinhardt_http::{Handler, Request, Response, ViewResult};
use reinhardt_macros::{get, post};
use reinhardt_rest::openapi::{SchemaError, ToSchema};
use reinhardt_urls::routers::ServerRouter;
use rstest::rstest;
use serde::{Deserialize, Serialize};

mod accounts {
	// The `Schema` derive calls `ToSchema` methods unqualified.
	use reinhardt_rest::openapi::ToSchema;
	use serde::{Deserialize, Serialize};

	#[derive(Debug, Deserialize, Serialize, reinhardt_rest::openapi::Schema)]
	pub(super) struct Payload {
		pub(super) username: String,
	}
}

mod billing {
	// The `Schema` derive calls `ToSchema` methods unqualified.
	use reinhardt_rest::openapi::ToSchema;
	use serde::{Deserialize, Serialize};

	#[derive(Debug, Deserialize, Serialize, reinhardt_rest::openapi::Schema)]
	pub(super) struct Payload {
		pub(super) amount: i64,
	}
}

#[derive(Debug, Deserialize, Serialize)]
struct Undocumented {
	note: String,
}

#[post("/accounts/", name = "account-create")]
async fn create_account(Json(_payload): Json<accounts::Payload>) -> ViewResult<Response> {
	Ok(Response::ok())
}

#[post("/invoices/", name = "invoice-create")]
async fn create_invoice(Form(_payload): Form<billing::Payload>) -> ViewResult<Response> {
	Ok(Response::ok())
}

#[post("/notes/", name = "note-create")]
async fn create_note(Json(_payload): Json<Undocumented>) -> ViewResult<Response> {
	Ok(Response::ok())
}

#[get("/channel-messages/")]
async fn channel_message_list() -> ViewResult<Response> {
	Ok(Response::ok())
}

#[get("/unmounted/", name = "unmounted")]
async fn unmounted() -> ViewResult<Response> {
	Ok(Response::ok())
}

struct RawHandler;

#[async_trait::async_trait]
impl Handler for RawHandler {
	async fn handle(&self, _request: Request) -> reinhardt_http::Result<Response> {
		Ok(Response::ok())
	}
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

fn api_router() -> ServerRouter {
	let api = ServerRouter::new()
		.with_namespace("api")
		.endpoint(create_account)
		.endpoint(create_invoice)
		.endpoint(channel_message_list)
		.handler_for_method("/raw/", hyper::Method::GET, RawHandler);
	ServerRouter::new().mount("/api/", api)
}

#[rstest]
#[tokio::test]
async fn mounted_handlers_are_documented_at_mounted_paths() {
	// Arrange
	let router = api_router();
	let _ = unmounted;

	// Act
	let document = served_document(router).await;

	// Assert
	let mut paths = document["paths"]
		.as_object()
		.expect("paths object")
		.keys()
		.cloned()
		.collect::<Vec<_>>();
	paths.sort();
	assert_eq!(
		paths,
		vec![
			"/api/accounts/".to_string(),
			"/api/channel-messages/".to_string(),
			"/api/invoices/".to_string(),
		]
	);
}

#[rstest]
#[case::named("/api/accounts/", "post", "api:account-create", "Account Create")]
#[case::unnamed(
	"/api/channel-messages/",
	"get",
	"api:channel_message_list",
	"Channel Message List"
)]
#[tokio::test]
async fn inferred_operation_id_and_summary_follow_route_names(
	#[case] path: &str,
	#[case] method: &str,
	#[case] operation_id: &str,
	#[case] summary: &str,
) {
	// Arrange
	let router = api_router();

	// Act
	let document = served_document(router).await;

	// Assert
	let operation = &document["paths"][path][method];
	assert_eq!(operation["operationId"], operation_id);
	assert_eq!(operation["summary"], summary);
}

#[rstest]
#[tokio::test]
async fn request_body_schemas_resolve_by_type() {
	// Arrange
	let router = api_router();

	// Act
	let document = served_document(router).await;

	// Assert
	let paths = &document["paths"];
	assert_eq!(
		paths["/api/accounts/"]["post"]["requestBody"]["content"]["application/json"]["schema"],
		serde_json::to_value(accounts::Payload::schema()).unwrap()
	);
	assert_eq!(
		paths["/api/invoices/"]["post"]["requestBody"]["content"]["application/x-www-form-urlencoded"]
			["schema"],
		serde_json::to_value(billing::Payload::schema()).unwrap()
	);
}

#[rstest]
#[tokio::test]
async fn body_without_schema_is_documented_with_placeholder() {
	// Arrange
	let router = ServerRouter::new().endpoint(create_note);

	// Act
	let document = served_document(router).await;

	// Assert
	assert_eq!(
		document["paths"]["/notes/"]["post"]["requestBody"]["content"]["application/json"]["schema"],
		serde_json::json!({
			"type": "object",
			"description": "Request body for Undocumented"
		})
	);
}

#[rstest]
fn required_schemas_fail_for_body_without_schema() {
	// Arrange
	let router = ServerRouter::new()
		.endpoint(create_note)
		.openapi_document(OpenApiDocument::new().require_schemas());

	// Act
	let error = OpenApiRouter::wrap(router).err();

	// Assert
	let expected = vec![format!(
		"POST /notes/ ({module}::create_note): {module}::Undocumented",
		module = module_path!()
	)];
	assert!(matches!(
		error,
		Some(SchemaError::MissingSchemas(ref missing)) if *missing == expected
	));
}
