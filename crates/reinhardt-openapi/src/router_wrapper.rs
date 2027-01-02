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
use std::collections::HashSet;
use std::sync::Arc;

const DEFAULT_JSON_PATH: &str = "/api/openapi.json";
const DEFAULT_SWAGGER_PATH: &str = "/api/docs";
const DEFAULT_REDOC_PATH: &str = "/api/redoc";

/// Configured HTTP paths for OpenAPI documentation endpoints.
///
/// Defaults match Reinhardt's standard documentation paths:
///
/// - JSON specification: `"/api/openapi.json"`
/// - Swagger UI: `"/api/docs"`
/// - Redoc UI: `"/api/redoc"`
///
/// Paths are validated and normalized when [`OpenApiEndpoints::validate`] or
/// [`OpenApiRouter::wrap_with`] is called.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenApiEndpoints {
	json_path: String,
	swagger_path: String,
	redoc_path: String,
}

impl Default for OpenApiEndpoints {
	fn default() -> Self {
		Self::new()
	}
}

impl OpenApiEndpoints {
	/// Create a new endpoint configuration with the default documentation paths.
	///
	/// # Example
	///
	/// ```rust
	/// use reinhardt_openapi::OpenApiEndpoints;
	///
	/// let endpoints = OpenApiEndpoints::new();
	/// assert_eq!(endpoints.configured_json_path(), "/api/openapi.json");
	/// assert_eq!(endpoints.configured_swagger_path(), "/api/docs");
	/// assert_eq!(endpoints.configured_redoc_path(), "/api/redoc");
	/// ```
	pub fn new() -> Self {
		Self {
			json_path: DEFAULT_JSON_PATH.to_string(),
			swagger_path: DEFAULT_SWAGGER_PATH.to_string(),
			redoc_path: DEFAULT_REDOC_PATH.to_string(),
		}
	}

	/// Set the path where the OpenAPI JSON specification is served.
	pub fn json_path(mut self, path: impl Into<String>) -> Self {
		self.json_path = path.into();
		self
	}

	/// Set the path where Swagger UI is served.
	pub fn swagger_path(mut self, path: impl Into<String>) -> Self {
		self.swagger_path = path.into();
		self
	}

	/// Set the path where Redoc UI is served.
	pub fn redoc_path(mut self, path: impl Into<String>) -> Self {
		self.redoc_path = path.into();
		self
	}

	/// Return the configured OpenAPI JSON specification path.
	pub fn configured_json_path(&self) -> &str {
		&self.json_path
	}

	/// Return the configured Swagger UI path.
	pub fn configured_swagger_path(&self) -> &str {
		&self.swagger_path
	}

	/// Return the configured Redoc UI path.
	pub fn configured_redoc_path(&self) -> &str {
		&self.redoc_path
	}

	/// Validate and normalize all configured documentation endpoint paths.
	///
	/// Each path must be non-empty, start with `'/'`, not be root `"/"`, and
	/// contain no empty segments (`"//"`), dot segments (`"."` or `".."`,
	/// including percent-encoded forms), query (`'?'`), fragment (`'#'`),
	/// brace (`'{'` or `'}'`), whitespace, control characters, or characters /
	/// percent-encodings outside valid RFC 3986 URI path segments. A single
	/// trailing `'/'` is stripped during normalization, and all three
	/// normalized paths must be distinct.
	///
	/// # Errors
	///
	/// Returns [`SchemaError::InvalidEndpointPath`] if any path violates the
	/// path rules, or [`SchemaError::DuplicateEndpointPath`] if two endpoints
	/// normalize to the same path.
	pub fn validate(&self) -> std::result::Result<Self, SchemaError> {
		let json_path = normalize_endpoint_path("json_path", &self.json_path)?;
		let swagger_path = normalize_endpoint_path("swagger_path", &self.swagger_path)?;
		let redoc_path = normalize_endpoint_path("redoc_path", &self.redoc_path)?;

		if json_path == swagger_path {
			return Err(SchemaError::DuplicateEndpointPath {
				first_field: "json_path",
				second_field: "swagger_path",
				path: json_path,
			});
		}
		if json_path == redoc_path {
			return Err(SchemaError::DuplicateEndpointPath {
				first_field: "json_path",
				second_field: "redoc_path",
				path: json_path,
			});
		}
		if swagger_path == redoc_path {
			return Err(SchemaError::DuplicateEndpointPath {
				first_field: "swagger_path",
				second_field: "redoc_path",
				path: swagger_path,
			});
		}

		Ok(Self {
			json_path,
			swagger_path,
			redoc_path,
		})
	}
}

fn normalize_endpoint_path(
	field: &'static str,
	raw: &str,
) -> std::result::Result<String, SchemaError> {
	if raw.is_empty() {
		return Err(SchemaError::InvalidEndpointPath {
			field,
			path: raw.to_string(),
			reason: "path must not be empty".to_string(),
		});
	}
	if !raw.starts_with('/') {
		return Err(SchemaError::InvalidEndpointPath {
			field,
			path: raw.to_string(),
			reason: "path must start with '/'".to_string(),
		});
	}
	if raw == "/" || raw.bytes().all(|byte| byte == b'/') {
		return Err(SchemaError::InvalidEndpointPath {
			field,
			path: raw.to_string(),
			reason: "path must not be root '/'".to_string(),
		});
	}
	if raw.contains("//") {
		return Err(SchemaError::InvalidEndpointPath {
			field,
			path: raw.to_string(),
			reason: "path must not contain empty segments ('//')".to_string(),
		});
	}
	if raw.contains('?') {
		return Err(SchemaError::InvalidEndpointPath {
			field,
			path: raw.to_string(),
			reason: "path must not contain query characters ('?')".to_string(),
		});
	}
	if raw.contains('#') {
		return Err(SchemaError::InvalidEndpointPath {
			field,
			path: raw.to_string(),
			reason: "path must not contain fragment characters ('#')".to_string(),
		});
	}
	if raw.contains(['{', '}']) {
		return Err(SchemaError::InvalidEndpointPath {
			field,
			path: raw.to_string(),
			reason: "path must not contain parameter braces ('{' or '}')".to_string(),
		});
	}
	if raw.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
		return Err(SchemaError::InvalidEndpointPath {
			field,
			path: raw.to_string(),
			reason: "path must not contain whitespace or control characters".to_string(),
		});
	}
	if has_dot_segment(raw) {
		return Err(SchemaError::InvalidEndpointPath {
			field,
			path: raw.to_string(),
			reason: "path must not contain dot segments ('.' or '..')".to_string(),
		});
	}
	if !has_valid_uri_path_chars(raw) {
		return Err(SchemaError::InvalidEndpointPath {
			field,
			path: raw.to_string(),
			reason: "path contains unsupported URI path characters or invalid percent-encoding"
				.to_string(),
		});
	}

	Ok(raw.strip_suffix('/').unwrap_or(raw).to_string())
}

fn has_valid_uri_path_chars(path: &str) -> bool {
	let bytes = path.as_bytes();
	let mut idx = 0;
	while idx < bytes.len() {
		match bytes[idx] {
			b'/'
			| b'A'..=b'Z'
			| b'a'..=b'z'
			| b'0'..=b'9'
			| b'-'
			| b'.'
			| b'_'
			| b'~'
			| b'!'
			| b'$'
			| b'&'
			| b'\''
			| b'('
			| b')'
			| b'*'
			| b'+'
			| b','
			| b';'
			| b'='
			| b':'
			| b'@' => {
				idx += 1;
			}
			b'%' => {
				if idx + 2 >= bytes.len() {
					return false;
				}
				let (Some(hi), Some(lo)) = (hex_nibble(bytes[idx + 1]), hex_nibble(bytes[idx + 2]))
				else {
					return false;
				};
				let decoded = (hi << 4) | lo;
				if matches!(decoded, 0x00..=0x1F | 0x7F | b'/' | b'\\') {
					return false;
				}
				idx += 3;
			}
			_ => return false,
		}
	}
	true
}

fn hex_nibble(byte: u8) -> Option<u8> {
	match byte {
		b'0'..=b'9' => Some(byte - b'0'),
		b'a'..=b'f' => Some(byte - b'a' + 10),
		b'A'..=b'F' => Some(byte - b'A' + 10),
		_ => None,
	}
}

fn has_dot_segment(path: &str) -> bool {
	let trimmed = path.strip_suffix('/').unwrap_or(path);
	trimmed[1..].split('/').any(is_dot_segment)
}

fn is_dot_segment(segment: &str) -> bool {
	let bytes = segment.as_bytes();
	let mut normalized = Vec::with_capacity(bytes.len());
	let mut idx = 0;
	while idx < bytes.len() {
		if idx + 2 < bytes.len()
			&& bytes[idx] == b'%'
			&& bytes[idx + 1] == b'2'
			&& matches!(bytes[idx + 2], b'e' | b'E')
		{
			normalized.push(b'.');
			idx += 3;
		} else {
			normalized.push(bytes[idx]);
			idx += 1;
		}
	}
	normalized.as_slice() == b"." || normalized.as_slice() == b".."
}

fn normalize_static_literal_path(path: &str) -> Option<String> {
	if path.contains(['{', '}', '<', '>', '*']) {
		return None;
	}
	if path != "/" {
		Some(path.strip_suffix('/').unwrap_or(path).to_string())
	} else {
		Some(path.to_string())
	}
}

/// Which configured OpenAPI documentation endpoint matched an incoming request.
enum MatchedEndpoint {
	Json,
	Swagger,
	Redoc,
}

/// A router whose mounted routes can be documented.
///
/// [`OpenApiRouter::wrap`] and [`OpenApiRouter::wrap_with`] read the documented
/// operations, document configuration, and mounted static paths through this
/// trait. It is implemented for [`ServerRouter`], [`UnifiedRouter`], and
/// routers shared behind an [`Arc`].
pub trait DocumentedRouter {
	/// Collects the documented operations and the document configuration.
	///
	/// # Errors
	///
	/// Returns an error when the routes cannot be documented, for example
	/// when a mounted router declares an OpenAPI document.
	fn documented_topology(&self) -> std::result::Result<DocumentedTopology, RouteTopologyError>;

	/// Collects normalized static literal paths mounted on this router.
	///
	/// Parameterized or wildcard routes containing `{`, `}`, `<`, `>`, or `*`
	/// are omitted. Non-root paths have a single trailing slash stripped.
	fn mounted_static_paths(&self) -> Vec<String> {
		Vec::new()
	}
}

impl DocumentedRouter for ServerRouter {
	fn documented_topology(&self) -> std::result::Result<DocumentedTopology, RouteTopologyError> {
		ServerRouter::documented_topology(self)
	}

	fn mounted_static_paths(&self) -> Vec<String> {
		self.get_all_routes()
			.into_iter()
			.filter_map(|(path, _, _, _)| normalize_static_literal_path(&path))
			.collect()
	}
}

impl DocumentedRouter for UnifiedRouter {
	fn documented_topology(&self) -> std::result::Result<DocumentedTopology, RouteTopologyError> {
		UnifiedRouter::documented_topology(self)
	}

	fn mounted_static_paths(&self) -> Vec<String> {
		DocumentedRouter::mounted_static_paths(self.server_ref())
	}
}

impl<T: DocumentedRouter + ?Sized> DocumentedRouter for Arc<T> {
	fn documented_topology(&self) -> std::result::Result<DocumentedTopology, RouteTopologyError> {
		(**self).documented_topology()
	}

	fn mounted_static_paths(&self) -> Vec<String> {
		(**self).mounted_static_paths()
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
	/// Validated and normalized endpoint paths
	endpoints: OpenApiEndpoints,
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
	/// Wrap a router with OpenAPI endpoints at the default paths.
	///
	/// Equivalent to calling [`OpenApiRouter::wrap_with`] with
	/// [`OpenApiEndpoints::new()`].
	///
	/// # Errors
	///
	/// Returns [`SchemaError`] when the document cannot be generated or when a
	/// default documentation endpoint collides with a mounted static route.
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
		Self::wrap_with(handler, OpenApiEndpoints::new())
	}

	/// Wrap a router with OpenAPI endpoints at custom configured paths.
	///
	/// This validates and normalizes `endpoints`, checks for collisions against
	/// mounted static literal routes on `handler`, generates the OpenAPI
	/// document for the mounted routes, and pre-renders Swagger UI and Redoc UI
	/// pointing at the configured JSON specification path.
	///
	/// # Errors
	///
	/// Returns [`SchemaError`] when `endpoints` is invalid or has duplicates,
	/// when a documentation endpoint collides with a mounted static literal
	/// route, or when the OpenAPI document cannot be generated.
	///
	/// # Example
	///
	/// ```rust
	/// use reinhardt_openapi::{OpenApiEndpoints, OpenApiRouter};
	/// use reinhardt_urls::routers::ServerRouter;
	///
	/// let router = ServerRouter::new();
	/// let endpoints = OpenApiEndpoints::new()
	///     .json_path("/docs/openapi.json")
	///     .swagger_path("/docs")
	///     .redoc_path("/docs/redoc");
	/// let wrapped = OpenApiRouter::wrap_with(router, endpoints)?;
	/// assert_eq!(wrapped.json_path(), "/docs/openapi.json");
	/// assert_eq!(wrapped.swagger_path(), "/docs");
	/// assert_eq!(wrapped.redoc_path(), "/docs/redoc");
	/// # Ok::<(), reinhardt_rest::openapi::SchemaError>(())
	/// ```
	pub fn wrap_with(
		handler: H,
		endpoints: OpenApiEndpoints,
	) -> std::result::Result<Self, SchemaError> {
		let endpoints = endpoints.validate()?;
		let topology = handler
			.documented_topology()
			.map_err(|error| SchemaError::RouteTopology(error.to_string()))?;

		let mut static_paths = HashSet::new();
		for path in handler.mounted_static_paths() {
			if let Some(normalized) = normalize_static_literal_path(&path) {
				static_paths.insert(normalized);
			}
		}
		for operation in &topology.operations {
			if let Some(normalized) =
				normalize_static_literal_path(&operation.endpoint.resolved_path)
			{
				static_paths.insert(normalized);
			}
		}

		for (endpoint_field, endpoint_path) in [
			("json_path", endpoints.configured_json_path()),
			("swagger_path", endpoints.configured_swagger_path()),
			("redoc_path", endpoints.configured_redoc_path()),
		] {
			if static_paths.contains(endpoint_path) {
				return Err(SchemaError::EndpointRouteCollision {
					endpoint_field,
					path: endpoint_path.to_string(),
				});
			}
		}

		let schema = SchemaGenerator::new()
			.title("API Documentation")
			.version("1.0.0")
			.description("Auto-generated API documentation")
			.with_global_schemas()
			.document(&topology.document)
			.add_operations(topology.operations)
			.generate()?;
		let openapi_json = serde_json::to_string_pretty(&schema)?;

		// Generate Swagger UI HTML pointing to the configured OpenAPI JSON path
		let swagger_ui =
			SwaggerUI::new(schema.clone()).with_spec_url(endpoints.configured_json_path());
		let swagger_html = swagger_ui.render_html()?;

		// Generate Redoc UI HTML pointing to the configured OpenAPI JSON path
		let redoc_ui = RedocUI::new(schema).with_spec_url(endpoints.configured_json_path());
		let redoc_html = redoc_ui.render_html()?;

		Ok(Self {
			inner: handler,
			endpoints,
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
	/// When set to `false`, all configured documentation endpoints return
	/// HTTP 404 Not Found.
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

	/// Return the validated endpoint configuration for this router.
	pub fn endpoints(&self) -> &OpenApiEndpoints {
		&self.endpoints
	}

	/// Return the normalized OpenAPI JSON specification path.
	pub fn json_path(&self) -> &str {
		self.endpoints.configured_json_path()
	}

	/// Return the normalized Swagger UI path.
	pub fn swagger_path(&self) -> &str {
		self.endpoints.configured_swagger_path()
	}

	/// Return the normalized Redoc UI path.
	pub fn redoc_path(&self) -> &str {
		self.endpoints.configured_redoc_path()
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
	/// Returns `Some(Ok(Response))` if the request path matches a configured
	/// OpenAPI endpoint and access control checks pass, `Some(Ok(denied))` if
	/// access is denied, or `None` if the path does not match any
	/// documentation endpoint.
	///
	/// Fixes #831: Deduplicate route handling between Handler and Router.
	fn try_serve_openapi(&self, request: &Request) -> Option<Result<Response>> {
		let raw_path = request.uri.path();
		let path = if raw_path != "/" {
			raw_path.strip_suffix('/').unwrap_or(raw_path)
		} else {
			raw_path
		};

		let matched = if path == self.endpoints.configured_json_path() {
			Some(MatchedEndpoint::Json)
		} else if path == self.endpoints.configured_swagger_path() {
			Some(MatchedEndpoint::Swagger)
		} else if path == self.endpoints.configured_redoc_path() {
			Some(MatchedEndpoint::Redoc)
		} else {
			None
		}?;

		if let Some(denied) = self.check_access(request) {
			return Some(Ok(denied));
		}

		let response = match matched {
			MatchedEndpoint::Json => {
				let json = (*self.openapi_json).clone();
				Response::ok()
					.with_header("Content-Type", "application/json; charset=utf-8")
					.with_body(json)
			}
			MatchedEndpoint::Swagger => {
				let html = (*self.swagger_html).clone();
				Response::ok()
					.with_header("Content-Type", "text/html; charset=utf-8")
					.with_body(html)
			}
			MatchedEndpoint::Redoc => {
				let html = (*self.redoc_html).clone();
				Response::ok()
					.with_header("Content-Type", "text/html; charset=utf-8")
					.with_body(html)
			}
		};

		Some(Ok(Self::apply_security_headers(response)))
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
	/// Requests matching the configured OpenAPI JSON, Swagger UI, or Redoc UI
	/// paths are served from memory if access control checks pass. All other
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
	/// Configured OpenAPI documentation endpoints are handled directly if
	/// access control checks pass. All other requests are delegated to the
	/// wrapped router's `route()` method.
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

	/// Documented endpoint mounted at `/custom-docs/` for collision tests.
	struct DocsEndpoint;

	impl EndpointInfo for DocsEndpoint {
		fn path() -> &'static str {
			"/custom-docs/"
		}

		fn method() -> hyper::Method {
			hyper::Method::GET
		}

		fn name() -> &'static str {
			"custom-docs"
		}

		fn handler_identity() -> &'static str {
			"app::views::custom_docs"
		}

		fn auth_protection() -> AuthProtection {
			AuthProtection::Public
		}
	}

	#[async_trait]
	impl Handler for DocsEndpoint {
		async fn handle(&self, _request: Request) -> Result<Response> {
			Ok(Response::ok().with_body("app docs endpoint"))
		}
	}

	#[rstest]
	#[tokio::test]
	async fn test_wrap_with_custom_endpoints_serves_and_embeds_spec_url() {
		// Arrange
		let endpoints = OpenApiEndpoints::new()
			.json_path("/custom/schema.json")
			.swagger_path("/custom/swagger")
			.redoc_path("/custom/redoc");
		let wrapped = OpenApiRouter::wrap_with(DummyHandler, endpoints).unwrap();

		// Act
		let json_resp = wrapped
			.handle(
				Request::builder()
					.uri("/custom/schema.json")
					.build()
					.unwrap(),
			)
			.await
			.unwrap();
		let swagger_resp = wrapped
			.handle(Request::builder().uri("/custom/swagger").build().unwrap())
			.await
			.unwrap();
		let redoc_resp = wrapped
			.handle(Request::builder().uri("/custom/redoc").build().unwrap())
			.await
			.unwrap();
		let default_docs_resp = wrapped
			.handle(Request::builder().uri("/api/docs").build().unwrap())
			.await
			.unwrap();

		// Assert
		assert_eq!(wrapped.json_path(), "/custom/schema.json");
		assert_eq!(wrapped.swagger_path(), "/custom/swagger");
		assert_eq!(wrapped.redoc_path(), "/custom/redoc");
		assert_eq!(
			wrapped.endpoints().configured_json_path(),
			"/custom/schema.json"
		);

		assert_eq!(json_resp.status, StatusCode::OK);
		let parsed_json: serde_json::Value = serde_json::from_slice(&json_resp.body).unwrap();
		assert!(parsed_json["openapi"].as_str().unwrap().starts_with("3."));
		assert_eq!(
			json_resp
				.headers
				.get("X-Frame-Options")
				.and_then(|v| v.to_str().ok()),
			Some("DENY")
		);

		assert_eq!(swagger_resp.status, StatusCode::OK);
		let swagger_html = String::from_utf8(swagger_resp.body.to_vec()).unwrap();
		assert!(swagger_html.contains(r#"url: "/custom/schema.json""#));
		assert!(!swagger_html.contains("/api/openapi.json"));
		assert_eq!(
			swagger_resp
				.headers
				.get("X-Content-Type-Options")
				.and_then(|v| v.to_str().ok()),
			Some("nosniff")
		);

		assert_eq!(redoc_resp.status, StatusCode::OK);
		let redoc_html = String::from_utf8(redoc_resp.body.to_vec()).unwrap();
		assert!(redoc_html.contains(r#"<redoc spec-url="/custom/schema.json"></redoc>"#));
		assert!(!redoc_html.contains("/api/openapi.json"));

		assert_eq!(default_docs_resp.status, StatusCode::OK);
		assert_eq!(
			String::from_utf8(default_docs_resp.body.to_vec()).unwrap(),
			"Hello from inner handler"
		);
	}

	#[rstest]
	#[tokio::test]
	async fn test_wrap_with_subdelim_json_path_escapes_swagger_js_and_redoc_html() {
		// Arrange
		let raw_json_path = "/docs/v1&v2/o'reilly.json";
		let endpoints = OpenApiEndpoints::new()
			.json_path(raw_json_path)
			.swagger_path("/docs/swagger")
			.redoc_path("/docs/redoc");
		let wrapped = OpenApiRouter::wrap_with(DummyHandler, endpoints).unwrap();

		// Act
		let json_resp = wrapped
			.handle(Request::builder().uri(raw_json_path).build().unwrap())
			.await
			.unwrap();
		let swagger_resp = wrapped
			.handle(Request::builder().uri("/docs/swagger").build().unwrap())
			.await
			.unwrap();
		let redoc_resp = wrapped
			.handle(Request::builder().uri("/docs/redoc").build().unwrap())
			.await
			.unwrap();

		// Assert
		assert_eq!(json_resp.status, StatusCode::OK);
		assert_eq!(swagger_resp.status, StatusCode::OK);
		let swagger_html = String::from_utf8(swagger_resp.body.to_vec()).unwrap();
		let url_line = swagger_html
			.lines()
			.find_map(|line| line.trim().strip_prefix("url: "))
			.and_then(|rest| rest.strip_suffix(','))
			.expect("Swagger UI HTML must contain `url: ...,` initializer line");
		assert_eq!(url_line, r#""/docs/v1\u0026v2/o\u0027reilly.json""#);
		let decoded: String = serde_json::from_str(url_line).unwrap();
		assert_eq!(decoded, raw_json_path);

		assert_eq!(redoc_resp.status, StatusCode::OK);
		let redoc_html = String::from_utf8(redoc_resp.body.to_vec()).unwrap();
		assert!(
			redoc_html.contains(r#"<redoc spec-url="/docs/v1&amp;v2/o&#x27;reilly.json"></redoc>"#),
			"Redoc spec-url should HTML-escape `&` and `'`, got:\n{redoc_html}"
		);
	}

	#[rstest]
	#[tokio::test]
	async fn test_trailing_slash_normalization_on_config_and_requests() {
		// Arrange
		let endpoints = OpenApiEndpoints::new()
			.json_path("/docs/openapi.json/")
			.swagger_path("/docs/swagger/")
			.redoc_path("/docs/redoc/");
		let wrapped = OpenApiRouter::wrap_with(DummyHandler, endpoints).unwrap();

		// Act
		let exact_resp = wrapped
			.handle(Request::builder().uri("/docs/swagger").build().unwrap())
			.await
			.unwrap();
		let single_slash_resp = wrapped
			.handle(Request::builder().uri("/docs/swagger/").build().unwrap())
			.await
			.unwrap();
		let double_slash_resp = wrapped
			.handle(Request::builder().uri("/docs/swagger//").build().unwrap())
			.await
			.unwrap();

		// Assert
		assert_eq!(wrapped.json_path(), "/docs/openapi.json");
		assert_eq!(wrapped.swagger_path(), "/docs/swagger");
		assert_eq!(wrapped.redoc_path(), "/docs/redoc");
		assert_eq!(exact_resp.status, StatusCode::OK);
		assert!(
			String::from_utf8(exact_resp.body.to_vec())
				.unwrap()
				.contains(r#"url: "/docs/openapi.json""#)
		);
		assert_eq!(single_slash_resp.status, StatusCode::OK);
		assert!(
			String::from_utf8(single_slash_resp.body.to_vec())
				.unwrap()
				.contains(r#"url: "/docs/openapi.json""#)
		);
		assert_eq!(double_slash_resp.status, StatusCode::OK);
		assert_eq!(
			String::from_utf8(double_slash_resp.body.to_vec()).unwrap(),
			"Hello from inner handler"
		);
	}

	#[rstest]
	#[tokio::test]
	async fn test_parent_and_child_documentation_paths_coexist() {
		// Arrange
		let endpoints = OpenApiEndpoints::new()
			.swagger_path("/docs")
			.redoc_path("/docs/redoc")
			.json_path("/docs/openapi.json");
		let wrapped = OpenApiRouter::wrap_with(DummyHandler, endpoints).unwrap();

		// Act
		let swagger_resp = wrapped
			.handle(Request::builder().uri("/docs").build().unwrap())
			.await
			.unwrap();
		let redoc_resp = wrapped
			.handle(Request::builder().uri("/docs/redoc").build().unwrap())
			.await
			.unwrap();
		let json_resp = wrapped
			.handle(
				Request::builder()
					.uri("/docs/openapi.json")
					.build()
					.unwrap(),
			)
			.await
			.unwrap();

		// Assert
		assert_eq!(swagger_resp.status, StatusCode::OK);
		assert!(
			String::from_utf8(swagger_resp.body.to_vec())
				.unwrap()
				.contains(r#"url: "/docs/openapi.json""#)
		);
		assert_eq!(redoc_resp.status, StatusCode::OK);
		assert!(
			String::from_utf8(redoc_resp.body.to_vec())
				.unwrap()
				.contains(r#"<redoc spec-url="/docs/openapi.json"></redoc>"#)
		);
		assert_eq!(json_resp.status, StatusCode::OK);
		let parsed: serde_json::Value = serde_json::from_slice(&json_resp.body).unwrap();
		assert!(parsed["openapi"].as_str().unwrap().starts_with("3."));
	}

	#[rstest]
	#[case("")]
	#[case("api/docs")]
	#[case("/")]
	#[case("//")]
	#[case("///")]
	#[case("/api//docs")]
	#[case("/api/docs//")]
	#[case("/docs/../openapi.json")]
	#[case("/./docs")]
	#[case("/docs/.")]
	#[case("/docs/..")]
	#[case("/docs/%2e%2e/openapi.json")]
	#[case("/docs/%2E/openapi.json")]
	#[case("/docs/.%2e/openapi.json")]
	#[case("/docs/%2e./openapi.json")]
	#[case("/api/docs?version=1")]
	#[case("/api/docs#section")]
	#[case("/api/{docs}")]
	#[case("/api/docs}")]
	#[case("/api/my docs")]
	#[case("/api/docs\t")]
	#[case("/api/docs\n")]
	#[case("/api/docs\0")]
	#[case("/docs/a\"b.json")]
	#[case("/docs/a<b.json")]
	#[case("/docs/a>b.json")]
	#[case("/docs/a\\b.json")]
	#[case("/docs/100%.json")]
	#[case("/docs/%2g.json")]
	#[case("/docs%2fopenapi.json")]
	#[case("/docs%5copenapi.json")]
	#[case("/docs%00openapi.json")]
	#[case("/docs/仕様.json")]
	fn test_endpoints_validate_rejects_invalid_paths(#[case] invalid: &str) {
		// Arrange
		let endpoints = OpenApiEndpoints::new().swagger_path(invalid);

		// Act
		let err = endpoints.validate().unwrap_err();

		// Assert
		assert!(
			matches!(
				err,
				SchemaError::InvalidEndpointPath {
					field: "swagger_path",
					ref path,
					..
				} if path == invalid
			),
			"expected InvalidEndpointPath for swagger_path `{invalid}`, got: {err:?}"
		);
	}

	#[rstest]
	fn test_endpoints_validate_reports_invalid_field_names() {
		// Arrange
		let bad_json = OpenApiEndpoints::new().json_path("no-leading-slash");
		let bad_redoc = OpenApiEndpoints::new().redoc_path("/");

		// Act
		let json_err = bad_json.validate().unwrap_err();
		let redoc_err = bad_redoc.validate().unwrap_err();

		// Assert
		assert!(matches!(
			json_err,
			SchemaError::InvalidEndpointPath {
				field: "json_path",
				..
			}
		));
		assert!(matches!(
			redoc_err,
			SchemaError::InvalidEndpointPath {
				field: "redoc_path",
				..
			}
		));
	}

	#[rstest]
	#[case("/docs", "/docs", "/redoc", "json_path", "swagger_path", "/docs")]
	#[case("/docs/", "/docs", "/redoc", "json_path", "swagger_path", "/docs")]
	#[case("/spec", "/docs", "/spec/", "json_path", "redoc_path", "/spec")]
	#[case("/spec", "/ui", "/ui/", "swagger_path", "redoc_path", "/ui")]
	fn test_endpoints_validate_rejects_duplicate_paths(
		#[case] json: &str,
		#[case] swagger: &str,
		#[case] redoc: &str,
		#[case] expected_first: &'static str,
		#[case] expected_second: &'static str,
		#[case] expected_path: &str,
	) {
		// Arrange
		let endpoints = OpenApiEndpoints::new()
			.json_path(json)
			.swagger_path(swagger)
			.redoc_path(redoc);

		// Act
		let err = endpoints.validate().unwrap_err();

		// Assert
		assert!(
			matches!(
				err,
				SchemaError::DuplicateEndpointPath {
					first_field,
					second_field,
					ref path,
				} if first_field == expected_first
					&& second_field == expected_second
					&& path == expected_path
			),
			"unexpected error: {err:?}"
		);
	}

	#[rstest]
	fn test_wrap_with_rejects_collision_with_documented_server_router_endpoint() {
		// Arrange: DocsEndpoint is mounted at `/custom-docs/` (trailing slash)
		let router = ServerRouter::new().endpoint(|| DocsEndpoint);
		let endpoints = OpenApiEndpoints::new().swagger_path("/custom-docs");

		// Act
		let err = OpenApiRouter::wrap_with(router, endpoints)
			.err()
			.expect("collision should fail");

		// Assert
		assert!(
			matches!(
				err,
				SchemaError::EndpointRouteCollision {
					endpoint_field: "swagger_path",
					ref path,
				} if path == "/custom-docs"
			),
			"unexpected error: {err:?}"
		);
	}

	#[rstest]
	fn test_wrap_with_rejects_collision_with_raw_handler_for_method_on_server_router() {
		// Arrange
		let router = ServerRouter::new().handler_for_method(
			"/docs/openapi.json/",
			hyper::Method::GET,
			DummyHandler,
		);
		let endpoints = OpenApiEndpoints::new().json_path("/docs/openapi.json");

		// Act
		let err = OpenApiRouter::wrap_with(Arc::new(router), endpoints)
			.err()
			.expect("collision should fail");

		// Assert
		assert!(
			matches!(
				err,
				SchemaError::EndpointRouteCollision {
					endpoint_field: "json_path",
					ref path,
				} if path == "/docs/openapi.json"
			),
			"unexpected error: {err:?}"
		);
	}

	#[rstest]
	fn test_wrap_with_rejects_collision_on_unified_router() {
		// Arrange
		let router = UnifiedRouter::new().server(|server| {
			server.endpoint(|| DocsEndpoint).handler_for_method(
				"/manual-redoc",
				hyper::Method::GET,
				DummyHandler,
			)
		});
		let documented_collision = OpenApiEndpoints::new().swagger_path("/custom-docs");
		let raw_collision = OpenApiEndpoints::new().redoc_path("/manual-redoc/");

		// Act
		let doc_err = OpenApiRouter::wrap_with(router, documented_collision)
			.err()
			.expect("documented collision should fail");
		let router2 = UnifiedRouter::new().server(|server| {
			server.handler_for_method("/manual-redoc", hyper::Method::GET, DummyHandler)
		});
		let raw_err = OpenApiRouter::wrap_with(router2, raw_collision)
			.err()
			.expect("raw collision should fail");

		// Assert
		assert!(matches!(
			doc_err,
			SchemaError::EndpointRouteCollision {
				endpoint_field: "swagger_path",
				ref path,
			} if path == "/custom-docs"
		));
		assert!(matches!(
			raw_err,
			SchemaError::EndpointRouteCollision {
				endpoint_field: "redoc_path",
				ref path,
			} if path == "/manual-redoc"
		));
	}

	#[rstest]
	#[tokio::test]
	async fn test_wrap_with_allows_parameterized_routes_and_prioritizes_docs() {
		// Arrange
		let router = ServerRouter::new()
			.handler_for_method("/{slug}", hyper::Method::GET, DummyHandler)
			.handler_for_method("/api/{resource}", hyper::Method::GET, DummyHandler);
		let endpoints = OpenApiEndpoints::new()
			.json_path("/api/schema.json")
			.swagger_path("/docs")
			.redoc_path("/api/reference");
		let wrapped = OpenApiRouter::wrap_with(router, endpoints).unwrap();

		// Act
		let swagger_resp = wrapped
			.handle(Request::builder().uri("/docs").build().unwrap())
			.await
			.unwrap();
		let redoc_resp = wrapped
			.handle(Request::builder().uri("/api/reference").build().unwrap())
			.await
			.unwrap();
		let other_resp = wrapped
			.handle(Request::builder().uri("/api/other").build().unwrap())
			.await
			.unwrap();

		// Assert
		assert_eq!(swagger_resp.status, StatusCode::OK);
		assert!(
			String::from_utf8(swagger_resp.body.to_vec())
				.unwrap()
				.contains(r#"url: "/api/schema.json""#)
		);
		assert_eq!(redoc_resp.status, StatusCode::OK);
		assert!(
			String::from_utf8(redoc_resp.body.to_vec())
				.unwrap()
				.contains(r#"<redoc spec-url="/api/schema.json"></redoc>"#)
		);
		assert_eq!(other_resp.status, StatusCode::OK);
		assert_eq!(
			String::from_utf8(other_resp.body.to_vec()).unwrap(),
			"Hello from inner handler"
		);
	}

	#[rstest]
	#[case("/docs/openapi.json")]
	#[case("/docs")]
	#[case("/docs/redoc")]
	#[tokio::test]
	async fn test_disabled_and_auth_guard_apply_to_custom_paths(#[case] path: &str) {
		// Arrange
		let endpoints = OpenApiEndpoints::new()
			.json_path("/docs/openapi.json")
			.swagger_path("/docs")
			.redoc_path("/docs/redoc");
		let disabled = OpenApiRouter::wrap_with(DummyHandler, endpoints.clone())
			.unwrap()
			.enabled(false);
		let guarded = OpenApiRouter::wrap_with(DummyHandler, endpoints)
			.unwrap()
			.auth_guard(|req| {
				req.headers
					.get("X-Docs-Token")
					.and_then(|v| v.to_str().ok())
					== Some("ok")
			});

		// Act
		let disabled_resp = disabled
			.handle(Request::builder().uri(path).build().unwrap())
			.await
			.unwrap();
		let disabled_default_resp = disabled
			.handle(Request::builder().uri("/api/docs").build().unwrap())
			.await
			.unwrap();
		let denied_resp = guarded
			.handle(Request::builder().uri(path).build().unwrap())
			.await
			.unwrap();
		let allowed_resp = guarded
			.handle(
				Request::builder()
					.uri(path)
					.header("X-Docs-Token", "ok")
					.build()
					.unwrap(),
			)
			.await
			.unwrap();

		// Assert
		assert_eq!(disabled_resp.status, StatusCode::NOT_FOUND);
		assert_eq!(disabled_default_resp.status, StatusCode::OK);
		assert_eq!(
			String::from_utf8(disabled_default_resp.body.to_vec()).unwrap(),
			"Hello from inner handler"
		);
		assert_eq!(denied_resp.status, StatusCode::FORBIDDEN);
		assert_eq!(allowed_resp.status, StatusCode::OK);
	}
}
