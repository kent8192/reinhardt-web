//! Operation parameters documented from handler extractors.
//!
//! Each handler reads its parameters through extractors, is mounted on a
//! `ServerRouter`, and its parameters are read back from the document served
//! by `OpenApiRouter`.

use reinhardt::OpenApiRouter;
use reinhardt_di::params::{
	Authorization, CookieNamed, CookieStruct, HeaderNamed, HeaderStruct, Path, PathStruct, Query,
	SessionId,
};
use reinhardt_http::{Handler, Request, Response, ViewResult};
use reinhardt_macros::get;
use reinhardt_urls::routers::ServerRouter;
use rstest::rstest;
use serde_json::json;

mod schemas {
	// The `Schema` derive calls `ToSchema` methods unqualified.
	use reinhardt_rest::openapi::ToSchema;
	use serde::Deserialize;

	#[derive(Deserialize, reinhardt_rest::openapi::Schema)]
	pub(super) struct Page {
		/// Page number, starting at 1.
		pub(super) page: i64,
		pub(super) search: Option<String>,
	}

	#[derive(Deserialize, reinhardt_rest::openapi::Schema)]
	pub(super) struct ThreadIds {
		pub(super) org: String,
		pub(super) id: i64,
	}

	#[derive(Deserialize, reinhardt_rest::openapi::Schema)]
	pub(super) struct TraceHeaders {
		#[serde(rename = "x-trace-id")]
		pub(super) trace_id: String,
	}

	#[derive(Deserialize, reinhardt_rest::openapi::Schema)]
	pub(super) struct Preferences {
		pub(super) theme: Option<String>,
	}
}

use schemas::{Page, Preferences, ThreadIds, TraceHeaders};

/// No extractor: placeholders are documented from the template.
#[get("/orgs/{org}/threads/{id}/", name = "thread-detail")]
async fn thread_detail() -> ViewResult<Response> {
	Ok(Response::ok())
}

#[get("/threads/{<int:id>}/messages/{message}/", name = "message-detail")]
async fn message_detail(Path((id, message)): Path<(i64, String)>) -> ViewResult<Response> {
	let _ = (id, message);
	Ok(Response::ok())
}

#[get("/posts/{id}/", name = "post-detail")]
async fn post_detail(
	#[param(description = "Post id", example = 42, deprecated)] Path(id): Path<u64>,
	#[param(description = "Bearer token", examples(("user", "Bearer u"), ("admin", "Bearer a")))]
	authorization: HeaderNamed<Authorization, Option<String>>,
	#[param(include_in_schema = false)] session: CookieNamed<SessionId, String>,
) -> ViewResult<Response> {
	let _ = (id, authorization, session);
	Ok(Response::ok())
}

#[get("/orgs/{org}/threads/{id}/", name = "org-thread")]
async fn org_thread(PathStruct(ids): PathStruct<ThreadIds>) -> ViewResult<Response> {
	let _ = ids;
	Ok(Response::ok())
}

#[get("/search/", name = "search")]
async fn search(
	Query(page): Query<Page>,
	HeaderStruct(headers): HeaderStruct<TraceHeaders>,
	CookieStruct(preferences): CookieStruct<Preferences>,
) -> ViewResult<Response> {
	let _ = (page, headers, preferences);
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
async fn plain_placeholder_under_a_mount_prefix_is_documented() {
	// Arrange
	let router = ServerRouter::new().mount("/api/", ServerRouter::new().endpoint(thread_detail));

	// Act
	let document = served_document(router).await;

	// Assert
	assert_eq!(
		document["paths"]["/api/orgs/{org}/threads/{id}/"]["get"]["parameters"],
		json!([
			{"name": "org", "in": "path", "required": true, "schema": {"type": "string"}},
			{"name": "id", "in": "path", "required": true, "schema": {"type": "string"}},
		])
	);
}

#[rstest]
#[tokio::test]
async fn tuple_path_types_follow_placeholder_order() {
	// Arrange
	let router = ServerRouter::new().endpoint(message_detail);

	// Act
	let document = served_document(router).await;

	// Assert
	let parameters = &document["paths"]["/threads/{id}/messages/{message}/"]["get"]["parameters"];
	assert_eq!(parameters[0]["name"], "id");
	assert_eq!(parameters[0]["schema"]["type"], "integer");
	assert_eq!(parameters[1]["name"], "message");
	assert_eq!(parameters[1]["schema"]["type"], "string");
	assert_eq!(parameters.as_array().map(Vec::len), Some(2));
}

#[rstest]
#[tokio::test]
async fn param_attributes_reach_the_document() {
	// Arrange
	let router = ServerRouter::new().endpoint(post_detail);

	// Act
	let document = served_document(router).await;

	// Assert
	let parameters = &document["paths"]["/posts/{id}/"]["get"]["parameters"];
	assert_eq!(parameters.as_array().map(Vec::len), Some(2));
	let id = &parameters[0];
	assert_eq!(id["name"], "id");
	assert_eq!(id["in"], "path");
	assert_eq!(id["description"], "Post id");
	assert_eq!(id["example"], 42);
	assert_eq!(id["deprecated"], true);
	assert_eq!(id["schema"]["type"], "integer");
	assert_eq!(
		parameters[1],
		json!({
			"name": "Authorization",
			"in": "header",
			"required": false,
			"description": "Bearer token",
			"schema": {"type": "string"},
			"examples": {"user": {"value": "Bearer u"}, "admin": {"value": "Bearer a"}},
		})
	);
}

#[rstest]
#[tokio::test]
async fn path_struct_fields_type_the_placeholders() {
	// Arrange
	let router = ServerRouter::new().endpoint(org_thread);

	// Act
	let document = served_document(router).await;

	// Assert
	let parameters = &document["paths"]["/orgs/{org}/threads/{id}/"]["get"]["parameters"];
	assert_eq!(parameters[0]["name"], "org");
	assert_eq!(parameters[0]["schema"]["type"], "string");
	assert_eq!(parameters[1]["name"], "id");
	assert_eq!(parameters[1]["schema"]["type"], "integer");
}

#[rstest]
#[tokio::test]
async fn struct_extractors_document_one_parameter_per_field() {
	// Arrange
	let router = ServerRouter::new().endpoint(search);

	// Act
	let document = served_document(router).await;

	// Assert
	let parameters = document["paths"]["/search/"]["get"]["parameters"]
		.as_array()
		.expect("parameters are documented")
		.iter()
		.map(|parameter| {
			(
				parameter["in"].as_str().unwrap().to_string(),
				parameter["name"].as_str().unwrap().to_string(),
				parameter["required"].as_bool().unwrap(),
				parameter["description"].clone(),
			)
		})
		.collect::<Vec<_>>();
	assert_eq!(
		parameters,
		vec![
			(
				"query".to_string(),
				"page".to_string(),
				true,
				json!("Page number, starting at 1.")
			),
			(
				"query".to_string(),
				"search".to_string(),
				false,
				json!(null)
			),
			(
				"header".to_string(),
				"x-trace-id".to_string(),
				true,
				json!(null)
			),
			(
				"cookie".to_string(),
				"theme".to_string(),
				false,
				json!(null)
			),
		]
	);
}
