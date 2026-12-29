//! Test-client responses checked against the generated OpenAPI document.
//!
//! The router is documented through `OpenApiRouter`, and its responses are
//! received through `APIClient` and checked with `OpenApiContract`.

use async_trait::async_trait;
use hyper::StatusCode;
use reinhardt::{OpenApiRouter, OperationDefaults};
use reinhardt_core::endpoint::{EndpointDocs, EndpointInfo, TypeSchema};
use reinhardt_http::{ACCESS_LOG_TARGET, Handler, Request, Response, ViewResult};
use reinhardt_macros::get;
use reinhardt_rest::openapi::ToSchema;
use reinhardt_test::client::APIClient;
use reinhardt_test::fixtures::test_server_guard;
use reinhardt_test::openapi::{ContractViolation, OpenApiContract};
use reinhardt_urls::routers::ServerRouter;
use rstest::rstest;
use serde_json::json;
use std::sync::Arc;
use tokio::sync::Notify;

mod schemas {
	// The `Schema` derive calls `ToSchema` methods unqualified.
	use reinhardt_rest::openapi::ToSchema;

	#[derive(reinhardt_rest::openapi::Schema)]
	pub(super) struct Thread {
		pub(super) title: String,
	}

	#[derive(reinhardt_rest::openapi::Schema)]
	pub(super) struct ChildUser {
		pub(super) child_id: String,
	}

	#[derive(reinhardt_rest::openapi::Schema)]
	pub(super) struct RootMe {
		pub(super) root_only: bool,
	}

	#[derive(reinhardt_rest::openapi::Schema)]
	pub(super) struct ExactNoSlash {
		pub(super) without_slash: bool,
	}

	#[derive(reinhardt_rest::openapi::Schema)]
	pub(super) struct ExactWithSlash {
		pub(super) with_slash: bool,
	}
}

use schemas::{ChildUser, ExactNoSlash, ExactWithSlash, RootMe, Thread};

#[get("/threads/", name = "thread-list", response = Thread)]
async fn thread_list() -> ViewResult<Response> {
	Ok(Response::ok().with_json(&json!({ "title": "Release plan" }))?)
}

#[get("/threads/broken/", name = "thread-broken", response = Thread)]
async fn thread_broken() -> ViewResult<Response> {
	Ok(Response::ok().with_json(&json!({ "title": 7 }))?)
}

#[get("/threads/empty/", name = "thread-empty", response = Thread)]
async fn thread_empty() -> ViewResult<Response> {
	Ok(Response::ok().with_header("content-type", "application/json"))
}

#[get("/threads/no-content/", name = "thread-no-content", status_code = 204)]
async fn thread_no_content() -> ViewResult<Response> {
	Ok(Response::new(StatusCode::NO_CONTENT))
}

struct ThreadHead;

fn thread_type_schema() -> Option<Box<dyn std::any::Any>> {
	Some(Box::new(<Thread as ToSchema>::schema()))
}

static THREAD_HEAD_DOCS: EndpointDocs = EndpointDocs::EMPTY.with_response(TypeSchema::new(
	std::any::type_name::<Thread>,
	thread_type_schema,
));

impl EndpointInfo for ThreadHead {
	fn path() -> &'static str {
		"/threads/head/"
	}

	fn method() -> hyper::Method {
		hyper::Method::HEAD
	}

	fn name() -> &'static str {
		"thread-head"
	}

	fn handler_identity() -> &'static str {
		"openapi_response_assertion_tests::thread_head"
	}

	fn docs() -> &'static EndpointDocs {
		&THREAD_HEAD_DOCS
	}
}

#[async_trait]
impl Handler for ThreadHead {
	async fn handle(&self, _req: Request) -> reinhardt_http::Result<Response> {
		Ok(Response::ok().with_header("content-type", "application/json"))
	}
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
	Ok(Response::ok()
		.with_header("content-type", "text/plain")
		.with_body("ok"))
}

#[get("/threads/{id}/", name = "thread-detail", response = Thread)]
async fn thread_detail() -> ViewResult<Response> {
	Ok(Response::ok().with_json(&json!({ "title": "Detail" }))?)
}

#[get("/exact", name = "exact-no-slash", status_code = 200, response = ExactNoSlash)]
async fn exact_no_slash() -> ViewResult<Response> {
	Ok(Response::ok().with_json(&json!({ "without_slash": true }))?)
}

#[get("/exact/", name = "exact-with-slash", status_code = 201, response = ExactWithSlash)]
async fn exact_with_slash() -> ViewResult<Response> {
	Ok(Response::new(StatusCode::CREATED).with_json(&json!({ "with_slash": true }))?)
}

#[get("/{id}/", name = "child-user-detail", status_code = 200, response = ChildUser)]
async fn child_user_detail() -> ViewResult<Response> {
	Ok(Response::ok().with_json(&json!({ "child_id": "me" }))?)
}

#[get("/{id}/", name = "child-user-detail", status_code = 200, response = ChildUser)]
async fn child_user_detail_returning_root_contract() -> ViewResult<Response> {
	Ok(Response::new(StatusCode::CREATED).with_json(&json!({ "root_only": true }))?)
}

#[get("/users/me/", name = "root-user-me", status_code = 201, response = RootMe)]
async fn root_user_me() -> ViewResult<Response> {
	Ok(Response::new(StatusCode::CREATED).with_json(&json!({ "root_only": true }))?)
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
		.endpoint(thread_empty)
		.endpoint(thread_no_content)
		.endpoint(|| ThreadHead)
		.endpoint(thread_missing)
		.endpoint(thread_failing)
		.endpoint(thread_conflict)
		.endpoint(thread_detail)
		.endpoint(exact_no_slash)
		.endpoint(exact_with_slash)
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

#[rstest]
#[tokio::test]
async fn mounted_child_priority_is_preserved_over_root_literal_route() {
	// Arrange: ServerRouter dispatches mounted child `/users/{id}/` ahead of root `/users/me/`.
	let build_router = || {
		let users_child = ServerRouter::new().endpoint(child_user_detail);
		ServerRouter::new()
			.mount("/users/", users_child)
			.endpoint(root_user_me)
	};
	let wrapped = OpenApiRouter::wrap(build_router()).expect("document generation succeeds");
	let doc_request = Request::builder()
		.uri("/api/openapi.json")
		.build()
		.expect("request is valid");
	let doc_response = wrapped.handle(doc_request).await.expect("document served");
	let contract =
		OpenApiContract::new(serde_json::from_slice(&doc_response.body).expect("document is JSON"))
			.validate_bodies();
	let client = APIClient::from_handler(build_router());

	// Act: `/users/me/` is served by the mounted child handler (200 + ChildUser).
	let response = client.get("/users/me/").await.expect("request succeeds");

	// Assert: both `assert_documented` and `contract.check` validate against child `/users/{id}/`.
	assert_eq!(response.status_code(), 200);
	response.assert_documented(&contract);
	assert_eq!(
		contract.check(&hyper::Method::GET, "/users/me/", &response),
		Ok(())
	);

	// A mounted child returning the root route's 201/RootMe response must still fail
	// against the child's `/users/{id}/` contract rather than silently matching `/users/me/`.
	let misbehaving_router = ServerRouter::new()
		.mount(
			"/users/",
			ServerRouter::new().endpoint(child_user_detail_returning_root_contract),
		)
		.endpoint(root_user_me);
	let misbehaving_client = APIClient::from_handler(misbehaving_router);
	let wrong_response = misbehaving_client
		.get("/users/me/")
		.await
		.expect("request succeeds");
	let violation = contract
		.check(&hyper::Method::GET, "/users/me/", &wrong_response)
		.unwrap_err();
	assert_eq!(
		violation,
		ContractViolation::UndeclaredStatus {
			operation: "GET /users/{id}/ (operationId `child-user-detail`)".to_string(),
			status: 201,
			declared: vec!["200".to_string()],
		}
	);
}

#[rstest]
#[tokio::test]
async fn trailing_slash_fallback_and_distinct_exact_routes_match_router() {
	// Arrange
	let contract = contract().await.validate_bodies();
	let client = APIClient::from_handler(router());

	// Act: both slash forms hit the single `/api/threads/{id}/` route, while distinct exact routes
	// keep their own contracts.
	let without_slash = client
		.get("/api/threads/7")
		.await
		.expect("request succeeds");
	let with_slash = client
		.get("/api/threads/7/")
		.await
		.expect("request succeeds");
	let exact_plain = client.get("/api/exact").await.expect("request succeeds");
	let exact_trailing = client.get("/api/exact/").await.expect("request succeeds");

	// Assert
	without_slash.assert_documented(&contract);
	with_slash.assert_documented(&contract);
	assert_eq!(exact_plain.status_code(), 200);
	exact_plain.assert_documented(&contract);
	assert_eq!(exact_trailing.status_code(), 201);
	exact_trailing.assert_documented(&contract);
}

struct GateRedirectHandler {
	post_entered: Arc<Notify>,
}

#[async_trait]
impl Handler for GateRedirectHandler {
	async fn handle(&self, _req: Request) -> reinhardt_http::Result<Response> {
		self.post_entered.notified().await;
		Ok(Response::new(StatusCode::FOUND).with_header("Location", "/done/"))
	}
}

struct NotifyDoneHandler {
	redirect_done: Arc<Notify>,
}

#[async_trait]
impl Handler for NotifyDoneHandler {
	async fn handle(&self, _req: Request) -> reinhardt_http::Result<Response> {
		self.redirect_done.notify_one();
		Ok(Response::ok())
	}
}

struct SlowPostHandler {
	post_entered: Arc<Notify>,
	redirect_done: Arc<Notify>,
}

#[async_trait]
impl Handler for SlowPostHandler {
	async fn handle(&self, _req: Request) -> reinhardt_http::Result<Response> {
		self.post_entered.notify_one();
		self.redirect_done.notified().await;
		Ok(Response::new(StatusCode::CREATED))
	}
}

struct SelfRedirectPostHandler;

#[async_trait]
impl Handler for SelfRedirectPostHandler {
	async fn handle(&self, req: Request) -> reinhardt_http::Result<Response> {
		if req.method == hyper::Method::POST {
			Ok(Response::new(StatusCode::FOUND).with_header("Location", "/loop/"))
		} else {
			Ok(Response::ok())
		}
	}
}

#[rstest]
#[tokio::test]
async fn concurrent_network_redirect_does_not_taint_in_flight_post() {
	// Arrange
	let post_entered = Arc::new(Notify::new());
	let redirect_done = Arc::new(Notify::new());
	let net_router = ServerRouter::new()
		.handler(
			"/redirect/",
			GateRedirectHandler {
				post_entered: Arc::clone(&post_entered),
			},
		)
		.handler(
			"/done/",
			NotifyDoneHandler {
				redirect_done: Arc::clone(&redirect_done),
			},
		)
		.handler(
			"/slow/",
			SlowPostHandler {
				post_entered,
				redirect_done,
			},
		);
	let server = test_server_guard(net_router).await;
	let client = APIClient::builder().base_url(&server.url).build();
	let contract = OpenApiContract::new(json!({
		"openapi": "3.1.0",
		"paths": {
			"/slow/": {
				"post": { "responses": { "201": { "description": "Created" } } }
			},
			"/done/": {
				"get": { "responses": { "200": { "description": "OK" } } }
			}
		}
	}));

	// Act: run a non-redirecting POST concurrently with a redirecting GET on the same client.
	let payload = json!({});
	let (post_res, get_res) = tokio::join!(
		client.post("/slow/", &payload, "json"),
		client.get("/redirect/"),
	);

	// Assert
	post_res
		.expect("POST succeeds")
		.assert_documented(&contract);
	get_res.expect("GET succeeds").assert_documented(&contract);
}

#[rstest]
#[tokio::test]
#[should_panic(expected = "non-GET/HEAD")]
async fn self_redirecting_post_is_rejected_by_assert_documented() {
	// Arrange
	let net_router = ServerRouter::new().handler("/loop/", SelfRedirectPostHandler);
	let server = test_server_guard(net_router).await;
	let client = APIClient::builder().base_url(&server.url).build();
	let contract = OpenApiContract::new(json!({
		"openapi": "3.1.0",
		"paths": {
			"/loop/": {
				"post": { "responses": { "200": { "description": "OK" } } },
				"get": { "responses": { "200": { "description": "OK" } } }
			}
		}
	}));

	// Act
	let response = client
		.post("/loop/", &json!({}), "json")
		.await
		.expect("POST succeeds");

	// Assert
	response.assert_documented(&contract);
}

#[rstest]
#[tokio::test]
async fn empty_json_200_fails_while_valid_json_and_bodyless_head_and_204_pass() {
	// Arrange
	let contract = contract().await.validate_bodies();
	let client = APIClient::from_handler(router());

	// Act
	let valid_200 = client
		.get("/api/threads/")
		.await
		.expect("valid GET succeeds");
	let empty_json_200 = client
		.get("/api/threads/empty/")
		.await
		.expect("empty GET succeeds");
	let bodyless_204 = client
		.get("/api/threads/no-content/")
		.await
		.expect("204 GET succeeds");
	let bodyless_head = client
		.head("/api/threads/head/")
		.await
		.expect("HEAD succeeds");

	// Assert
	valid_200.assert_documented(&contract);
	bodyless_204.assert_documented(&contract);
	bodyless_head.assert_documented(&contract);
	let violation = contract
		.check(&hyper::Method::GET, "/api/threads/empty/", &empty_json_200)
		.unwrap_err();
	assert!(matches!(
		violation,
		ContractViolation::InvalidBody {
			status: 200,
			ref operation,
			..
		} if operation == "GET /api/threads/empty/ (operationId `thread-empty`)"
	));
}

#[derive(Clone, Default)]
struct AccessLogRouteCapture {
	events: Arc<std::sync::Mutex<Vec<std::collections::BTreeMap<String, String>>>>,
}

struct EventFieldMap<'a>(&'a mut std::collections::BTreeMap<String, String>);

impl tracing::field::Visit for EventFieldMap<'_> {
	fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
		self.0.insert(field.name().to_owned(), value.to_owned());
	}

	fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
		self.0.insert(field.name().to_owned(), format!("{value:?}"));
	}
}

impl<S> tracing_subscriber::Layer<S> for AccessLogRouteCapture
where
	S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
{
	fn enabled(
		&self,
		metadata: &tracing::Metadata<'_>,
		_ctx: tracing_subscriber::layer::Context<'_, S>,
	) -> bool {
		metadata.target() == ACCESS_LOG_TARGET
	}

	fn on_event(
		&self,
		event: &tracing::Event<'_>,
		_ctx: tracing_subscriber::layer::Context<'_, S>,
	) {
		if event.metadata().target() == ACCESS_LOG_TARGET {
			let mut map = std::collections::BTreeMap::new();
			event.record(&mut EventFieldMap(&mut map));
			self.events.lock().unwrap().push(map);
		}
	}
}

#[rstest]
#[tokio::test]
async fn canonical_route_identity_matches_between_openapi_contract_and_access_log() {
	use tracing::instrument::WithSubscriber;
	use tracing_subscriber::layer::SubscriberExt;

	// Arrange: child `/users/{id}/` takes precedence over root `/users/me/`.
	let build_router = || {
		let users_child = ServerRouter::new().endpoint(child_user_detail);
		ServerRouter::new()
			.mount("/users/", users_child)
			.endpoint(root_user_me)
	};
	let wrapped = OpenApiRouter::wrap(build_router()).expect("document generation succeeds");
	let doc_request = Request::builder()
		.uri("/api/openapi.json")
		.build()
		.expect("request is valid");
	let doc_response = wrapped.handle(doc_request).await.expect("document served");
	let contract =
		OpenApiContract::new(serde_json::from_slice(&doc_response.body).expect("document is JSON"))
			.validate_bodies();
	let client = APIClient::from_handler(build_router());
	let capture = AccessLogRouteCapture::default();
	let subscriber = tracing_subscriber::registry().with(capture.clone());

	// Act: serve a matched mounted-child request and an unmatched request while spans are filtered.
	let (matched_response, unmatched_response) = async {
		let matched = client
			.get("/users/me/")
			.await
			.expect("matched request succeeds");
		let unmatched = client
			.get("/does-not-exist/")
			.await
			.expect("unmatched request returns 404");
		(matched, unmatched)
	}
	.with_subscriber(subscriber)
	.await;

	// Assert: both OpenAPI assertion and access log see identical `/users/{id}/`, and unmatched leaves both absent.
	assert_eq!(matched_response.status_code(), 200);
	matched_response.assert_documented(&contract);
	assert_eq!(unmatched_response.status_code(), 404);
	assert!(matches!(
		contract.check(&hyper::Method::GET, "/does-not-exist/", &unmatched_response),
		Err(ContractViolation::UndocumentedOperation { .. })
	));

	let events = capture.events.lock().unwrap().clone();
	let matched_event = events
		.iter()
		.find(|event| event.get("url.path").map(String::as_str) == Some("/users/me/"))
		.expect("matched request emits access log");
	assert_eq!(
		matched_event.get("http.route").map(String::as_str),
		Some("/users/{id}/")
	);
	let unmatched_event = events
		.iter()
		.find(|event| event.get("url.path").map(String::as_str) == Some("/does-not-exist/"))
		.expect("unmatched request emits access log");
	assert_eq!(unmatched_event.get("http.route"), None);
}

#[rstest]
#[tokio::test]
async fn mounted_child_priority_is_preserved_over_network_apiclient() {
	// Arrange: same mounted child `/users/{id}/` vs root `/users/me/` topology over real TCP.
	let build_router = || {
		let users_child = ServerRouter::new().endpoint(child_user_detail);
		ServerRouter::new()
			.mount("/users/", users_child)
			.endpoint(root_user_me)
	};
	let wrapped = OpenApiRouter::wrap(build_router()).expect("document generation succeeds");
	let doc_request = Request::builder()
		.uri("/api/openapi.json")
		.build()
		.expect("request is valid");
	let doc_response = wrapped.handle(doc_request).await.expect("document served");
	let contract =
		OpenApiContract::new(serde_json::from_slice(&doc_response.body).expect("document is JSON"))
			.validate_bodies();

	let server = test_server_guard(build_router()).await;
	let client = APIClient::builder().base_url(&server.url).build();

	// Act: valid mounted child response over TCP passes against `/users/{id}/`.
	let response = client.get("/users/me/").await.expect("request succeeds");

	// Assert
	assert_eq!(response.status_code(), 200);
	response.assert_documented(&contract);
	assert_eq!(
		contract.check(&hyper::Method::GET, "/users/me/", &response),
		Ok(())
	);

	// Misbehaving child returning root's 201/RootMe must fail over TCP too.
	let misbehaving_router = ServerRouter::new()
		.mount(
			"/users/",
			ServerRouter::new().endpoint(child_user_detail_returning_root_contract),
		)
		.endpoint(root_user_me);
	let misbehaving_server = test_server_guard(misbehaving_router).await;
	let misbehaving_client = APIClient::builder()
		.base_url(&misbehaving_server.url)
		.build();
	let wrong_response = misbehaving_client
		.get("/users/me/")
		.await
		.expect("request succeeds");
	let violation = contract
		.check(&hyper::Method::GET, "/users/me/", &wrong_response)
		.unwrap_err();
	assert_eq!(
		violation,
		ContractViolation::UndeclaredStatus {
			operation: "GET /users/{id}/ (operationId `child-user-detail`)".to_string(),
			status: 201,
			declared: vec!["200".to_string()],
		}
	);
}
