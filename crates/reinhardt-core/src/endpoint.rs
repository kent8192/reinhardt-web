#![cfg(native)]

//! Endpoint metadata trait for HTTP Method Macros
//!
//! This module provides the `EndpointInfo` trait that HTTP Method Macros
//! (`#[get]`, `#[post]`, etc.) implement to provide route metadata.

pub mod auth_protection;
pub mod docs;

#[doc(hidden)]
pub use docs::__private;
pub use docs::{
	EndpointDocs, ExamplesFn, ExtensionsFn, ExternalDocs, HeaderDocs, ParameterDocs,
	ParameterLocation, ParameterShape, RequestBodyDocs, ResponseDocs, TypeSchema,
};

pub use auth_protection::{
	AuthProtection, EndpointSecurityViolation, collect_endpoint_security_violations,
	validate_endpoint_security,
};

use hyper::Method;

/// Endpoint metadata declared by an HTTP method macro.
///
/// This struct is automatically submitted to the global inventory
/// by HTTP method decorator macros (`#[get]`, `#[post]`, etc.) at compile time.
/// It can be collected at runtime using `inventory::iter::<EndpointMetadata>()`.
///
/// The inventory lists every compiled handler, whether or not it is mounted.
/// The API document is generated from mounted routes instead, through
/// [`EndpointInfo::docs`] and the router's route contracts.
///
/// # Example
///
/// ```rust,no_run
/// use reinhardt_core::endpoint::EndpointMetadata;
///
/// // Collect all registered endpoints
/// for metadata in inventory::iter::<EndpointMetadata>() {
///     println!("{} {}", metadata.method, metadata.path);
/// }
/// ```
// NOTE: #[non_exhaustive] is intentionally omitted in the pre-1.0 phase.
// EndpointMetadata is constructed via struct literals in both proc-macro codegen
// (reinhardt-core-macros) and test code across multiple crates. Adding
// #[non_exhaustive] would require a builder or constructor, which adds complexity
// without benefit before the public API stabilizes at 1.0.
#[derive(Debug, Clone)]
pub struct EndpointMetadata {
	/// URL path pattern for this endpoint (e.g., "/users/{id}/").
	pub path: &'static str,
	/// HTTP method name (e.g., "GET", "POST").
	pub method: &'static str,
	/// Optional route name for URL reversal.
	pub name: Option<&'static str>,
	/// Name of the handler function.
	pub function_name: &'static str,
	/// Module path where the handler is defined.
	pub module_path: &'static str,

	/// Authentication protection level declared by route metadata.
	pub auth_protection: AuthProtection,

	/// Human-readable description of the guard expression (if any).
	pub guard_description: Option<&'static str>,
}

/// An endpoint after route mounting has resolved its final path.
#[derive(Clone, Debug)]
pub struct ResolvedEndpoint {
	/// Stable identity of the executable handler.
	pub handler_identity: String,
	/// HTTP method dispatched by the endpoint.
	pub method: String,
	/// Fully resolved mounted path.
	pub resolved_path: String,
	/// Fully resolved route name, including mounted namespaces.
	pub name: Option<String>,
	/// Authentication protection retained by the route registration.
	pub auth_protection: AuthProtection,
	/// Human-readable guard description retained by the route registration.
	pub guard_description: Option<String>,
	/// Module containing the handler, or a stable route fallback for erased handlers.
	pub module_path: String,
	/// Handler function name, or a stable route fallback for erased handlers.
	pub function_name: String,
	/// Operation documentation of an HTTP method macro handler, or the
	/// conventional documentation of a built-in ViewSet action.
	///
	/// `None` for routes registered from raw handlers, closures, and views,
	/// which are served but not documented.
	pub docs: Option<&'static EndpointDocs>,
}

/// A documented operation of a mounted route topology.
///
/// Pairs an endpoint with the [`OperationDefaults`] of the routers it is
/// mounted beneath, which document generation merges into the operation.
///
/// [`OperationDefaults`]: crate::openapi_document::OperationDefaults
#[non_exhaustive]
#[derive(Clone, Debug)]
pub struct DocumentedOperation {
	/// The endpoint at its mounted path.
	pub endpoint: ResolvedEndpoint,
	/// Defaults of the routers the endpoint is mounted beneath, outermost
	/// first.
	pub defaults: Vec<std::sync::Arc<crate::openapi_document::OperationDefaults>>,
}

impl DocumentedOperation {
	/// An operation mounted beneath no router defaults.
	pub fn new(endpoint: ResolvedEndpoint) -> Self {
		Self {
			endpoint,
			defaults: Vec::new(),
		}
	}

	/// Set the defaults of the routers the endpoint is mounted beneath,
	/// outermost first.
	pub fn with_defaults(
		mut self,
		defaults: Vec<std::sync::Arc<crate::openapi_document::OperationDefaults>>,
	) -> Self {
		self.defaults = defaults;
		self
	}
}

impl From<ResolvedEndpoint> for DocumentedOperation {
	fn from(endpoint: ResolvedEndpoint) -> Self {
		Self::new(endpoint)
	}
}

// Register EndpointMetadata as a collectible type with inventory
inventory::collect!(EndpointMetadata);

/// Trait for endpoint metadata used by HTTP Method Macros
///
/// This trait is automatically implemented by HTTP Method Macros (`#[get]`, `#[post]`, etc.)
/// for the generated View types. It provides the route path, HTTP method, and name
/// for URL reversal.
///
/// # Examples
///
/// The HTTP Method Macro generates a View type that implements this trait:
///
/// ```rust,ignore
/// # use reinhardt_core_macros::get;
/// # use reinhardt_http::Response;
/// # use reinhardt_core::endpoint::EndpointInfo;
/// # use hyper::Method;
/// #[get("/users/{id}/", name = "get_user")]
/// pub async fn get_user(id: i64) -> Result<Response, Box<dyn std::error::Error>> {
///     Ok(Response::ok())
/// }
///
/// // Generates:
/// // pub struct GetUserView;
/// //
/// // impl EndpointInfo for GetUserView {
/// //     fn path() -> &'static str { "/users/{id}/" }
/// //     fn method() -> Method { Method::GET }
/// //     fn name() -> &'static str { "get_user" }
/// // }
/// ```
pub trait EndpointInfo: Send + Sync {
	/// Returns the route path pattern
	///
	/// Example: "/users/{id}/"
	fn path() -> &'static str;

	/// Returns the HTTP method for this endpoint
	///
	/// Example: Method::GET
	fn method() -> Method;

	/// Returns the route name for URL reversal
	///
	/// Example: "get_user"
	fn name() -> &'static str;

	/// Returns the concrete handler identity for contract export.
	fn handler_identity() -> &'static str {
		Self::name()
	}

	/// Returns the authentication requirement declared by the endpoint.
	fn auth_protection() -> AuthProtection {
		AuthProtection::None
	}

	/// Returns the endpoint guard description when one is declared.
	fn guard_description() -> Option<&'static str> {
		None
	}

	/// Returns the operation documentation for the API document.
	///
	/// HTTP method macros generate this from the handler signature. Route
	/// registration copies it into the route contract, so only mounted
	/// handlers are documented.
	fn docs() -> &'static EndpointDocs {
		&EndpointDocs::EMPTY
	}
}
