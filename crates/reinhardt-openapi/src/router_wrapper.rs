//! Router wrapper that adds OpenAPI documentation endpoints
//!
//! This module wraps a router and serves the OpenAPI document of exactly
//! the routes that router mounts, without modifying user code.
//!
//! # Example
//!
//! ```rust
//! use reinhardt_openapi::OpenApiRouter;
//! use reinhardt_urls::routers::ServerRouter;
//!
//! # fn main() -> Result<(), reinhardt_rest::openapi::SchemaError> {
//! // Create your existing router
//! let router = ServerRouter::new();
//!
//! // Wrap with OpenAPI endpoints
//! let wrapped = OpenApiRouter::wrap(router)?;
//!
//! // The wrapped router now serves:
//! // - /api/openapi.json (OpenAPI spec)
//! // - /api/docs (Swagger UI)
//! // - /api/redoc (Redoc UI)
//! # Ok(())
//! # }
//! ```

use reinhardt_http::Handler;
use reinhardt_http::{Request, Response, Result};
use reinhardt_rest::openapi::{RedocUI, SchemaError, SchemaGenerator, SwaggerUI};
use reinhardt_urls::prelude::Route;
use reinhardt_urls::routers::{
	DocumentedTopology, RouteTopologyError, Router, ServerRouter, UnifiedRouter,
};
use std::sync::Arc;

/// A router whose mounted routes can be documented.
///
/// [`OpenApiRouter::wrap`] reads the documented operations and the document
/// configuration through this trait. It is implemented for [`ServerRouter`],
/// [`UnifiedRouter`], and routers shared behind an [`Arc`].
pub trait DocumentedRouter {
	/// Collects the documented operations and the document configuration.
	///
	/// # Errors
	///
	/// Returns an error when the routes cannot be documented, for example
	/// when a mounted router declares an OpenAPI document.
	fn documented_topology(&self) -> std::result::Result<DocumentedTopology, RouteTopologyError>;
}

impl DocumentedRouter for ServerRouter {
	fn documented_topology(&self) -> std::result::Result<DocumentedTopology, RouteTopologyError> {
		ServerRouter::documented_topology(self)
	}
}

impl DocumentedRouter for UnifiedRouter {
	fn documented_topology(&self) -> std::result::Result<DocumentedTopology, RouteTopologyError> {
		UnifiedRouter::documented_topology(self)
	}
}

impl<T: DocumentedRouter + ?Sized> DocumentedRouter for Arc<T> {
	fn documented_topology(&self) -> std::result::Result<DocumentedTopology, RouteTopologyError> {
		(**self).documented_topology()
	}
}

/// Type alias for the authentication guard callback.
///
/// The guard receives a reference to the incoming request and returns
/// `true` if the request is authorized to access documentation endpoints,
/// or `false` to deny access with HTTP 403 Forbidden.
// Fixes #828
pub type AuthGuard = Arc<dyn Fn(&Request) -> bool + Send + Sync>;

/// Router wrapper that adds OpenAPI documentation endpoints
///
/// This wrapper intercepts requests to OpenAPI documentation paths and
/// serves them from memory, delegating all other requests to the wrapped
/// handler.
///
/// The OpenAPI document is generated once at wrap time from the routes the
/// wrapped router mounts, ensuring minimal runtime overhead.
///
/// Access control is supported via the `enabled` flag and an optional
/// authentication guard callback. When `enabled` is `false`, all
/// documentation endpoints return HTTP 404. When an auth guard is set
/// and returns `false`, endpoints return HTTP 403.
pub struct OpenApiRouter<H> {
	/// Base handler to delegate to
	inner: H,
	/// Pre-generated OpenAPI JSON schema
	openapi_json: Arc<String>,
	/// Swagger UI HTML
	swagger_html: Arc<String>,
	/// Redoc UI HTML
	redoc_html: Arc<String>,
	/// Whether documentation endpoints are enabled (default: true)
	// Fixes #828
	enabled: bool,
	/// Optional authentication guard for documentation endpoints
	// Fixes #828
	auth_guard: Option<AuthGuard>,
}

impl<H: DocumentedRouter> OpenApiRouter<H> {
	/// Wrap a router with OpenAPI endpoints
	///
	/// This generates the OpenAPI document of the routes the wrapped router
	/// mounts, and pre-renders the Swagger and Redoc UIs. Operations are
	/// documented at their mounted paths. Handlers declared with an HTTP
	/// method macro and the actions of mounted ViewSets are documented; raw
	/// handlers and views are served but left out. Document-level
	/// configuration is read from the router's `openapi_document`.
	///
	/// # Errors
	///
	/// Returns [`SchemaError`] when the document cannot be generated: a
	/// mounted router declares an OpenAPI document, two operations share an
	/// `operationId`, schemas are required and a request body or parameter
	/// type has none, a security scheme is named but not declared, or router
	/// operation defaults declare an invalid or duplicate response status.
	///
	/// # Example
	///
	/// ```rust
	/// use reinhardt_openapi::OpenApiRouter;
	/// use reinhardt_urls::routers::ServerRouter;
	///
	/// let router = ServerRouter::new();
	/// let wrapped = OpenApiRouter::wrap(router)?;
	/// # Ok::<(), reinhardt_rest::openapi::SchemaError>(())
	/// ```
	pub fn wrap(handler: H) -> std::result::Result<Self, SchemaError> {
		let topology = handler
			.documented_topology()
			.map_err(|error| SchemaError::RouteTopology(error.to_string()))?;
		let schema = SchemaGenerator::new()
			.title("API Documentation")
			.version("1.0.0")
			.description("Auto-generated API documentation")
			.with_global_schemas()
			.document(&topology.document)
			.add_operations(topology.operations)
			.generate()?;
		let openapi_json = serde_json::to_string_pretty(&schema)?;

		// Generate Swagger UI HTML
		let swagger_ui = SwaggerUI::new(schema.clone());
		let swagger_html = swagger_ui.render_html()?;

		// Generate Redoc UI HTML
		let redoc_ui = RedocUI::new(schema);
		let redoc_html = redoc_ui.render_html()?;

		Ok(Self {
			inner: handler,
			openapi_json: Arc::new(openapi_json),
			swagger_html: Arc::new(swagger_html),
			redoc_html: Arc::new(redoc_html),
			enabled: true,
			auth_guard: None,
		})
	}
}

impl<H> OpenApiRouter<H> {
	/// Set whether documentation endpoints are enabled
	///
	/// When set to `false`, all documentation endpoints (`/api/openapi.json`,
	/// `/api/docs`, `/api/redoc`) will return HTTP 404 Not Found.
	///
	/// Default is `true`.
	///
	/// # Example
	///
	/// ```rust,ignore
	/// use reinhardt_openapi::OpenApiRouter;
	/// use reinhardt_urls::routers::ServerRouter;
	///
	/// let router = ServerRouter::new();
	/// let wrapped = OpenApiRouter::wrap(router)?.enabled(false);
	/// ```
	// Fixes #828
	pub fn enabled(mut self, enabled: bool) -> Self {
		self.enabled = enabled;
		self
	}

	/// Set an authentication guard for documentation endpoints
	///
	/// The guard function receives a reference to the incoming request and
	/// should return `true` to allow access or `false` to deny with HTTP 403
	/// Forbidden.
	///
	/// The guard is only checked when `enabled` is `true`. When `enabled` is
	/// `false`, endpoints return 404 regardless of the guard.
	///
	/// # Example
	///
	/// ```rust,ignore
	/// use reinhardt_openapi::OpenApiRouter;
	/// use reinhardt_urls::routers::ServerRouter;
	///
	/// let router = ServerRouter::new();
	/// let wrapped = OpenApiRouter::wrap(router)?.auth_guard(|request| {
	///     // Check for API key in header
	///     request.headers().get("X-Api-Key")
	///         .map(|v| v == "secret")
	///         .unwrap_or(false)
	/// });
	/// ```
	// Fixes #828
	pub fn auth_guard(mut self, guard: impl Fn(&Request) -> bool + Send + Sync + 'static) -> Self {
		self.auth_guard = Some(Arc::new(guard));
		self
	}

	/// Get a reference to the wrapped handler
	pub fn inner(&self) -> &H {
		&self.inner
	}

	/// Check access control for documentation endpoints.
	///
	/// Returns `None` if access is allowed, or `Some(Response)` with the
	/// appropriate error status if access is denied.
	// Fixes #828
	fn check_access(&self, request: &Request) -> Option<Response> {
		if !self.enabled {
			return Some(Response::not_found());
		}
		if let Some(ref guard) = self.auth_guard
			&& !guard(request)
		{
			return Some(Response::forbidden());
		}
		None
	}

	/// Try to serve an OpenAPI documentation endpoint.
	///
	/// Returns `Some(Ok(Response))` if the request path matches an OpenAPI
	/// endpoint and access control checks pass, `Some(Ok(denied))` if access
	/// is denied, or `None` if the path does not match any documentation
	/// endpoint.
	///
	/// Fixes #831: Deduplicate route handling between Handler and Router.
	fn try_serve_openapi(&self, request: &Request) -> Option<Result<Response>> {
		match request.uri.path() {
			"/api/openapi.json" | "/api/docs" | "/api/redoc" => {
				if let Some(denied) = self.check_access(request) {
					return Some(Ok(denied));
				}
				let response = match request.uri.path() {
					"/api/openapi.json" => {
						let json = (*self.openapi_json).clone();
						Response::ok()
							.with_header("Content-Type", "application/json; charset=utf-8")
							.with_body(json)
					}
					"/api/docs" => {
						let html = (*self.swagger_html).clone();
						Response::ok()
							.with_header("Content-Type", "text/html; charset=utf-8")
							.with_body(html)
					}
					"/api/redoc" => {
						let html = (*self.redoc_html).clone();
						Response::ok()
							.with_header("Content-Type", "text/html; charset=utf-8")
							.with_body(html)
					}
					_ => unreachable!(),
				};
				Some(Ok(Self::apply_security_headers(response)))
			}
			_ => None,
		}
	}

	/// Apply security headers to documentation endpoint responses.
	///
	/// Adds Content-Security-Policy, X-Frame-Options, X-Content-Type-Options,
	/// and Cache-Control headers to prevent clickjacking, MIME sniffing,
	/// and stale cache attacks on documentation pages.
	// Fixes #830
	fn apply_security_headers(response: Response) -> Response {
		response
			.with_header(
				"Content-Security-Policy",
				"default-src 'none'; \
				 script-src 'unsafe-inline' https://unpkg.com https://cdn.redoc.ly; \
				 style-src 'unsafe-inline' https://unpkg.com; \
				 img-src 'self' data:; \
				 connect-src 'self'; \
				 font-src https://fonts.gstatic.com; \
				 frame-ancestors 'none'",
			)
			.with_header("X-Frame-Options", "DENY")
			.with_header("X-Content-Type-Options", "nosniff")
			.with_header("Cache-Control", "no-store")
	}
}

impl<H: Handler> Handler for OpenApiRouter<H> {
	/// Handle requests, intercepting OpenAPI documentation paths
	///
	/// Requests to `/api/openapi.json`, `/api/docs`, or `/api/redoc`
	/// are served from memory if access control checks pass. All other
	/// requests are delegated lazily to the wrapped handler on poll.
	///
	/// Access control is enforced via the `enabled` flag and optional
	/// auth guard. Disabled endpoints return 404, unauthorized requests
	/// return 403.
	#[allow(clippy::needless_lifetimes, clippy::type_complexity)] // Matches async_trait's expanded Handler::handle signature while preserving lazy delegation for arbitrary generic H.
	fn handle<'life0, 'async_trait>(
		&'life0 self,
		request: Request,
	) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Response>> + Send + 'async_trait>>
	where
		'life0: 'async_trait,
		Self: 'async_trait,
	{
		// Fixes #831: Keep delegation inside the returned future so an
		// arbitrary hand-written `H::handle` with a synchronous prologue is
		// never invoked before first poll (or when dropped unpolled).
		Box::pin(async move {
			if let Some(response) = self.try_serve_openapi(&request) {
				return response;
			}
			self.inner.handle(request).await
		})
	}
}

/// Router trait implementation for OpenApiRouter
///
/// This implementation allows OpenApiRouter to be used where Router trait
/// is required. However, routes cannot be modified after wrapping - use
/// `add_route()` and `include()` on the base router before wrapping.
impl<H> Router for OpenApiRouter<H>
where
	H: Handler + Router,
{
	/// Add a route to the router
	///
	/// # Panics
	///
	/// This method always panics. Routes must be added to the base router
	/// before wrapping with `OpenApiRouter::wrap()`.
	fn add_route(&mut self, _route: Route) {
		panic!(
			"Cannot add routes to OpenApiRouter after wrapping. \
             Add routes to the base router before calling OpenApiRouter::wrap()."
		);
	}

	/// Include routes with a prefix
	///
	/// # Panics
	///
	/// This method always panics. Routes must be mounted in the base router
	/// before wrapping with `OpenApiRouter::wrap()`.
	fn mount(&mut self, _prefix: &str, _routes: Vec<Route>, _namespace: Option<String>) {
		panic!(
			"Cannot mount routes in OpenApiRouter after wrapping. \
             Mount routes in the base router before calling OpenApiRouter::wrap()."
		);
	}

	/// Route a request through the OpenAPI wrapper
	///
	/// OpenAPI documentation endpoints (`/api/openapi.json`, `/api/docs`,
	/// `/api/redoc`) are handled directly if access control checks pass.
	/// All other requests are delegated to the wrapped router's `route()`
	/// method.
	///
	/// Access control is enforced via the `enabled` flag and optional
	/// auth guard. Disabled endpoints return 404, unauthorized requests
	/// return 403.
	async fn route(&self, request: Request) -> Result<Response> {
		// Fixes #831: Use shared OpenAPI serving logic
		if let Some(response) = self.try_serve_openapi(&request) {
			return response;
		}
		self.inner.route(request).await
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use async_trait::async_trait;
	use hyper::StatusCode;
	use rstest::rstest;

	use reinhardt_core::endpoint::{AuthProtection, EndpointInfo};
	use reinhardt_core::openapi_document::OpenApiDocument;

	struct DummyHandler;

	#[async_trait]
	impl Handler for DummyHandler {
		async fn handle(&self, _request: Request) -> Result<Response> {
			Ok(Response::new(StatusCode::OK).with_body("Hello from inner handler"))
		}
	}

	impl DocumentedRouter for DummyHandler {
		fn documented_topology(
			&self,
		) -> std::result::Result<DocumentedTopology, RouteTopologyError> {
			ServerRouter::new().documented_topology()
		}
	}

	/// Endpoint registered the way an HTTP method macro handler is.
	struct ListItems;

	impl EndpointInfo for ListItems {
		fn path() -> &'static str {
			"/items/"
		}

		fn method() -> hyper::Method {
			hyper::Method::GET
		}

		fn name() -> &'static str {
			"list-items"
		}

		fn handler_identity() -> &'static str {
			"app::views::list_items"
		}

		fn auth_protection() -> AuthProtection {
			AuthProtection::Public
		}
	}

	#[async_trait]
	impl Handler for ListItems {
		async fn handle(&self, _request: Request) -> Result<Response> {
			Ok(Response::ok())
		}
	}

	/// Endpoint that belongs to a router that is never wrapped.
	struct Unmounted;

	impl EndpointInfo for Unmounted {
		fn path() -> &'static str {
			"/unmounted/"
		}

		fn method() -> hyper::Method {
			hyper::Method::GET
		}

		fn name() -> &'static str {
			"unmounted"
		}

		fn handler_identity() -> &'static str {
			"app::views::unmounted"
		}

		fn auth_protection() -> AuthProtection {
			AuthProtection::Public
		}
	}

	#[async_trait]
	impl Handler for Unmounted {
		async fn handle(&self, _request: Request) -> Result<Response> {
			Ok(Response::ok())
		}
	}

	fn served_document<H: DocumentedRouter>(router: H) -> serde_json::Value {
		let wrapped = OpenApiRouter::wrap(router).unwrap();
		let request = Request::builder().uri("/api/openapi.json").build().unwrap();
		let response = wrapped.try_serve_openapi(&request).unwrap().unwrap();
		serde_json::from_slice(&response.body).unwrap()
	}

	#[rstest]
	fn wrap_documents_mounted_endpoints_of_the_wrapped_router() {
		// Arrange
		let api = ServerRouter::new()
			.with_namespace("api")
			.endpoint(|| ListItems)
			.handler_for_method("/raw/", hyper::Method::GET, DummyHandler);
		let router = ServerRouter::new().mount("/api/", api);
		let _unwrapped = ServerRouter::new().endpoint(|| Unmounted);

		// Act
		let document = served_document(Arc::new(router));

		// Assert
		let paths = document["paths"].as_object().unwrap();
		assert_eq!(paths.keys().collect::<Vec<_>>(), vec!["/api/items/"]);
		let operation = &paths["/api/items/"]["get"];
		assert_eq!(operation["operationId"], "api:list-items");
		assert_eq!(operation["summary"], "List Items");
	}

	#[rstest]
	fn wrap_documents_unified_router() {
		// Arrange
		let router = UnifiedRouter::new().server(|server| server.endpoint(|| ListItems));

		// Act
		let document = served_document(router);

		// Assert
		assert_eq!(
			document["paths"]["/items/"]["get"]["operationId"],
			"list-items"
		);
	}

	#[rstest]
	fn wrap_rejects_document_declared_on_mounted_router() {
		// Arrange
		let child = ServerRouter::new()
			.endpoint(|| ListItems)
			.openapi_document(OpenApiDocument::new());
		let router = ServerRouter::new().mount("/v1/", child);

		// Act
		let error = OpenApiRouter::wrap(router)
			.err()
			.map(|error| error.to_string());

		// Assert
		assert_eq!(
			error.as_deref(),
			Some(
				"route topology cannot be documented: the router mounted at `/v1/` declares an \
				 OpenAPI document; declare it on the root router"
			)
		);
	}

	#[rstest]
	fn wrap_rejects_duplicate_operation_ids() {
		// Arrange
		let router = ServerRouter::new()
			.mount("/v1/", ServerRouter::new().endpoint(|| ListItems))
			.mount("/v2/", ServerRouter::new().endpoint(|| ListItems));

		// Act
		let error = OpenApiRouter::wrap(router)
			.err()
			.map(|error| error.to_string());

		// Assert
		assert_eq!(
			error.as_deref(),
			Some(
				"operationId `list-items` is used by both GET /v1/items/ (app::views::list_items) \
				 and GET /v2/items/ (app::views::list_items)"
			)
		);
	}

	#[rstest]
	#[tokio::test]
	async fn test_openapi_json_endpoint() {
		// Arrange
		let handler = DummyHandler;
		let wrapped = OpenApiRouter::wrap(handler).unwrap();

		// Act
		let request = Request::builder().uri("/api/openapi.json").build().unwrap();
		let response = wrapped.handle(request).await.unwrap();

		// Assert
		assert_eq!(response.status, StatusCode::OK);
		let body_str = String::from_utf8(response.body.to_vec()).unwrap();
		assert!(body_str.contains("openapi"));
		assert!(body_str.contains("3.")); // OpenAPI version (3.0 or 3.1)
	}

	#[rstest]
	#[tokio::test]
	async fn test_swagger_docs_endpoint() {
		// Arrange
		let handler = DummyHandler;
		let wrapped = OpenApiRouter::wrap(handler).unwrap();

		// Act
		let request = Request::builder().uri("/api/docs").build().unwrap();
		let response = wrapped.handle(request).await.unwrap();

		// Assert
		assert_eq!(response.status, StatusCode::OK);
		let body_str = String::from_utf8(response.body.to_vec()).unwrap();
		assert!(body_str.contains("swagger-ui"));
	}

	#[rstest]
	#[tokio::test]
	async fn test_redoc_docs_endpoint() {
		// Arrange
		let handler = DummyHandler;
		let wrapped = OpenApiRouter::wrap(handler).unwrap();

		// Act
		let request = Request::builder().uri("/api/redoc").build().unwrap();
		let response = wrapped.handle(request).await.unwrap();

		// Assert
		assert_eq!(response.status, StatusCode::OK);
		let body_str = String::from_utf8(response.body.to_vec()).unwrap();
		assert!(body_str.contains("redoc"));
	}

	#[rstest]
	#[tokio::test]
	async fn test_delegation_to_inner_handler() {
		// Arrange
		let handler = DummyHandler;
		let wrapped = OpenApiRouter::wrap(handler).unwrap();

		// Act
		let request = Request::builder().uri("/some/other/path").build().unwrap();
		let response = wrapped.handle(request).await.unwrap();

		// Assert
		assert_eq!(response.status, StatusCode::OK);
		let body_str = String::from_utf8(response.body.to_vec()).unwrap();
		assert_eq!(body_str, "Hello from inner handler");
	}

	// Fixes #828: Access control tests

	#[rstest]
	#[case("/api/openapi.json")]
	#[case("/api/docs")]
	#[case("/api/redoc")]
	#[tokio::test]
	async fn test_disabled_endpoints_return_404(#[case] path: &str) {
		// Arrange
		let handler = DummyHandler;
		let wrapped = OpenApiRouter::wrap(handler).unwrap().enabled(false);

		// Act
		let request = Request::builder().uri(path).build().unwrap();
		let response = wrapped.handle(request).await.unwrap();

		// Assert
		assert_eq!(response.status, StatusCode::NOT_FOUND);
	}

	#[rstest]
	#[tokio::test]
	async fn test_disabled_does_not_affect_other_routes() {
		// Arrange
		let handler = DummyHandler;
		let wrapped = OpenApiRouter::wrap(handler).unwrap().enabled(false);

		// Act
		let request = Request::builder().uri("/some/other/path").build().unwrap();
		let response = wrapped.handle(request).await.unwrap();

		// Assert
		assert_eq!(response.status, StatusCode::OK);
		let body_str = String::from_utf8(response.body.to_vec()).unwrap();
		assert_eq!(body_str, "Hello from inner handler");
	}

	#[rstest]
	#[case("/api/openapi.json")]
	#[case("/api/docs")]
	#[case("/api/redoc")]
	#[tokio::test]
	async fn test_auth_guard_rejects_unauthorized(#[case] path: &str) {
		// Arrange
		let handler = DummyHandler;
		let wrapped = OpenApiRouter::wrap(handler)
			.unwrap()
			.auth_guard(|_request| false);

		// Act
		let request = Request::builder().uri(path).build().unwrap();
		let response = wrapped.handle(request).await.unwrap();

		// Assert
		assert_eq!(response.status, StatusCode::FORBIDDEN);
	}

	#[rstest]
	#[case("/api/openapi.json")]
	#[case("/api/docs")]
	#[case("/api/redoc")]
	#[tokio::test]
	async fn test_auth_guard_allows_authorized(#[case] path: &str) {
		// Arrange
		let handler = DummyHandler;
		let wrapped = OpenApiRouter::wrap(handler)
			.unwrap()
			.auth_guard(|_request| true);

		// Act
		let request = Request::builder().uri(path).build().unwrap();
		let response = wrapped.handle(request).await.unwrap();

		// Assert
		assert_eq!(response.status, StatusCode::OK);
	}

	#[rstest]
	#[tokio::test]
	async fn test_auth_guard_does_not_affect_other_routes() {
		// Arrange
		let handler = DummyHandler;
		let wrapped = OpenApiRouter::wrap(handler)
			.unwrap()
			.auth_guard(|_request| false);

		// Act
		let request = Request::builder().uri("/some/other/path").build().unwrap();
		let response = wrapped.handle(request).await.unwrap();

		// Assert
		assert_eq!(response.status, StatusCode::OK);
		let body_str = String::from_utf8(response.body.to_vec()).unwrap();
		assert_eq!(body_str, "Hello from inner handler");
	}

	#[rstest]
	#[case("/api/openapi.json")]
	#[case("/api/docs")]
	#[case("/api/redoc")]
	#[tokio::test]
	async fn test_disabled_takes_precedence_over_auth_guard(#[case] path: &str) {
		// Arrange: enabled=false should return 404 even with a passing auth guard
		let handler = DummyHandler;
		let wrapped = OpenApiRouter::wrap(handler)
			.unwrap()
			.enabled(false)
			.auth_guard(|_request| true);

		// Act
		let request = Request::builder().uri(path).build().unwrap();
		let response = wrapped.handle(request).await.unwrap();

		// Assert: Should be 404 (disabled), not 200 (auth passed)
		assert_eq!(response.status, StatusCode::NOT_FOUND);
	}

	#[rstest]
	#[tokio::test]
	async fn test_openapi_json_response_body_is_valid_openapi_json() {
		// Arrange
		let handler = DummyHandler;
		let wrapped = OpenApiRouter::wrap(handler).unwrap();

		// Act
		let request = Request::builder().uri("/api/openapi.json").build().unwrap();
		let response = wrapped.handle(request).await.unwrap();

		// Assert: body is valid JSON with an openapi version field starting with "3."
		assert_eq!(response.status, StatusCode::OK);
		let body_bytes = response.body.to_vec();
		let json: serde_json::Value =
			serde_json::from_slice(&body_bytes).expect("Response body should be valid JSON");
		let openapi_version = json["openapi"]
			.as_str()
			.expect("JSON should have an 'openapi' string field");
		assert!(
			openapi_version.starts_with("3."),
			"openapi field should start with '3.', got: {}",
			openapi_version
		);
	}

	#[rstest]
	#[tokio::test]
	async fn test_openapi_json_response_content_type_header() {
		// Arrange
		let handler = DummyHandler;
		let wrapped = OpenApiRouter::wrap(handler).unwrap();

		// Act
		let request = Request::builder().uri("/api/openapi.json").build().unwrap();
		let response = wrapped.handle(request).await.unwrap();

		// Assert: Content-Type header contains application/json
		assert_eq!(response.status, StatusCode::OK);
		let content_type = response
			.headers
			.get("Content-Type")
			.and_then(|v| v.to_str().ok())
			.unwrap_or("");
		assert!(
			content_type.contains("application/json"),
			"Content-Type should contain 'application/json', got: {}",
			content_type
		);
	}

	#[rstest]
	#[tokio::test]
	async fn test_swagger_docs_response_body_contains_swagger_ui_marker() {
		// Arrange
		let handler = DummyHandler;
		let wrapped = OpenApiRouter::wrap(handler).unwrap();

		// Act
		let request = Request::builder().uri("/api/docs").build().unwrap();
		let response = wrapped.handle(request).await.unwrap();

		// Assert: HTML body contains the swagger-ui marker
		assert_eq!(response.status, StatusCode::OK);
		let body_str = String::from_utf8(response.body.to_vec()).unwrap();
		assert!(
			body_str.contains("swagger-ui"),
			"Swagger docs HTML should contain 'swagger-ui'"
		);
	}

	#[rstest]
	#[tokio::test]
	async fn test_redoc_docs_response_body_contains_redoc_marker() {
		// Arrange
		let handler = DummyHandler;
		let wrapped = OpenApiRouter::wrap(handler).unwrap();

		// Act
		let request = Request::builder().uri("/api/redoc").build().unwrap();
		let response = wrapped.handle(request).await.unwrap();

		// Assert: HTML body contains the redoc marker (case-insensitive)
		assert_eq!(response.status, StatusCode::OK);
		let body_str = String::from_utf8(response.body.to_vec())
			.unwrap()
			.to_lowercase();
		assert!(
			body_str.contains("redoc"),
			"Redoc docs HTML should contain 'redoc' (case-insensitive)"
		);
	}

	#[rstest]
	#[tokio::test]
	async fn test_auth_guard_inspects_request_headers() {
		// Arrange: Guard checks for a specific header value
		let handler = DummyHandler;
		let wrapped = OpenApiRouter::wrap(handler).unwrap().auth_guard(|request| {
			request
				.headers
				.get("X-Docs-Token")
				.and_then(|v| v.to_str().ok())
				.map(|v| v == "valid-token")
				.unwrap_or(false)
		});

		// Act: Request without token
		let request_no_token = Request::builder().uri("/api/docs").build().unwrap();
		let response_no_token = wrapped.handle(request_no_token).await.unwrap();

		// Assert: Should be forbidden
		assert_eq!(response_no_token.status, StatusCode::FORBIDDEN);

		// Act: Request with valid token
		let request_valid = Request::builder()
			.uri("/api/docs")
			.header("X-Docs-Token", "valid-token")
			.build()
			.unwrap();
		let response_valid = wrapped.handle(request_valid).await.unwrap();

		// Assert: Should be OK
		assert_eq!(response_valid.status, StatusCode::OK);

		// Act: Request with invalid token
		let request_invalid = Request::builder()
			.uri("/api/docs")
			.header("X-Docs-Token", "wrong-token")
			.build()
			.unwrap();
		let response_invalid = wrapped.handle(request_invalid).await.unwrap();

		// Assert: Should be forbidden
		assert_eq!(response_invalid.status, StatusCode::FORBIDDEN);
	}

	/// Hand-written `Handler` (without `#[async_trait]`) that increments an entry
	/// counter synchronously before returning its boxed future, verifying that
	/// `OpenApiRouter::handle` does not invoke `inner.handle` before first poll.
	struct EagerPrologueInnerHandler {
		entry_calls: Arc<std::sync::atomic::AtomicUsize>,
		poll_calls: Arc<std::sync::atomic::AtomicUsize>,
	}

	impl Handler for EagerPrologueInnerHandler {
		#[allow(clippy::needless_lifetimes, clippy::type_complexity)] // A manual impl is required because async_trait would defer the prologue.
		fn handle<'life0, 'async_trait>(
			&'life0 self,
			_request: Request,
		) -> std::pin::Pin<
			Box<dyn std::future::Future<Output = Result<Response>> + Send + 'async_trait>,
		>
		where
			'life0: 'async_trait,
			Self: 'async_trait,
		{
			self.entry_calls
				.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
			let poll_calls = Arc::clone(&self.poll_calls);
			Box::pin(async move {
				poll_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
				Ok(Response::ok().with_body("inner"))
			})
		}
	}

	impl DocumentedRouter for EagerPrologueInnerHandler {
		fn documented_topology(
			&self,
		) -> std::result::Result<DocumentedTopology, RouteTopologyError> {
			ServerRouter::new().documented_topology()
		}
	}

	#[rstest]
	#[tokio::test]
	async fn test_openapi_router_preserves_lazy_delegation_and_lazy_auth_guard() {
		use std::sync::atomic::{AtomicUsize, Ordering};

		// Arrange
		let entry_calls = Arc::new(AtomicUsize::new(0));
		let poll_calls = Arc::new(AtomicUsize::new(0));
		let guard_calls = Arc::new(AtomicUsize::new(0));
		let guard_calls_clone = Arc::clone(&guard_calls);

		let wrapped = OpenApiRouter::wrap(EagerPrologueInnerHandler {
			entry_calls: Arc::clone(&entry_calls),
			poll_calls: Arc::clone(&poll_calls),
		})
		.unwrap()
		.auth_guard(move |req| {
			guard_calls_clone.fetch_add(1, Ordering::SeqCst);
			req.headers
				.get("X-Docs-Token")
				.and_then(|v| v.to_str().ok())
				== Some("allow")
		});

		// Act 1: ordinary path dropped unpolled must not execute inner's prologue
		let dropped = wrapped.handle(Request::builder().uri("/api/items").build().unwrap());
		assert_eq!(entry_calls.load(Ordering::SeqCst), 0);
		assert_eq!(poll_calls.load(Ordering::SeqCst), 0);
		drop(dropped);
		assert_eq!(entry_calls.load(Ordering::SeqCst), 0);

		// Act 2: polling ordinary path invokes inner exactly once
		let ok_resp = wrapped
			.handle(Request::builder().uri("/api/items").build().unwrap())
			.await
			.unwrap();
		assert_eq!(ok_resp.status, StatusCode::OK);
		assert_eq!(entry_calls.load(Ordering::SeqCst), 1);
		assert_eq!(poll_calls.load(Ordering::SeqCst), 1);

		// Act 3: doc path dropped unpolled must not run auth_guard or inner
		let dropped_doc = wrapped.handle(Request::builder().uri("/api/docs").build().unwrap());
		assert_eq!(guard_calls.load(Ordering::SeqCst), 0);
		drop(dropped_doc);

		// Act 4: polling doc path runs auth_guard once (403 denied), never touches inner
		let denied = wrapped
			.handle(Request::builder().uri("/api/docs").build().unwrap())
			.await
			.unwrap();
		assert_eq!(denied.status, StatusCode::FORBIDDEN);
		assert_eq!(guard_calls.load(Ordering::SeqCst), 1);
		assert_eq!(entry_calls.load(Ordering::SeqCst), 1);

		// Act 5: authorized doc path returns 200 and still does not call inner
		let allowed = wrapped
			.handle(
				Request::builder()
					.uri("/api/docs")
					.header("X-Docs-Token", "allow")
					.build()
					.unwrap(),
			)
			.await
			.unwrap();
		assert_eq!(allowed.status, StatusCode::OK);
		assert_eq!(guard_calls.load(Ordering::SeqCst), 2);
		assert_eq!(entry_calls.load(Ordering::SeqCst), 1);

		// Act 6: disabled doc path returns 404 without invoking auth_guard or inner
		let disabled = wrapped.enabled(false);
		let not_found = disabled
			.handle(Request::builder().uri("/api/openapi.json").build().unwrap())
			.await
			.unwrap();
		assert_eq!(not_found.status, StatusCode::NOT_FOUND);
		assert_eq!(guard_calls.load(Ordering::SeqCst), 2);
		assert_eq!(entry_calls.load(Ordering::SeqCst), 1);
	}
}
