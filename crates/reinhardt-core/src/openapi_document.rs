//! Document-level configuration for the generated OpenAPI document.
//!
//! [`OpenApiDocument`](crate::openapi_document::OpenApiDocument) is declared on the root router. Because it travels
//! with the route topology, every entry point that generates the document
//! sees the same configuration: the `runserver` command's automatic
//! documentation, an explicit `OpenApiRouter::wrap`, and the
//! `generateopenapi` command.
//!
//! # API parity
//!
//! P1 (symbol parity). The type is nameable on native and WASM so that
//! cfg-free router configuration compiles on both targets. Only native
//! builds generate a document; on WASM the configuration is inert data with
//! no network, filesystem, or registration side effect.

/// Document-level configuration for the generated OpenAPI document.
///
/// Declare it on the root router. Declaring it on a router that is mounted
/// under another router is reported as an error when the document is
/// generated.
///
/// # Examples
///
/// ```rust
/// use reinhardt_core::openapi_document::OpenApiDocument;
///
/// let document = OpenApiDocument::new().require_schemas();
/// assert!(document.requires_schemas());
/// ```
mod security;

pub use security::{ApiKeyLocation, SecurityScheme, SecuritySchemeKind};

#[non_exhaustive]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenApiDocument {
	require_schemas: bool,
	security_schemes: Vec<(String, SecurityScheme)>,
}

impl OpenApiDocument {
	/// Create a configuration with every option at its default.
	pub fn new() -> Self {
		Self::default()
	}

	/// Fail document generation when a payload type has no schema.
	///
	/// By default, an operation whose request body type does not implement
	/// the OpenAPI schema trait is documented with a placeholder schema, and
	/// generation logs one warning that lists every such operation and type.
	/// With this option, generation fails with that list instead.
	pub fn require_schemas(mut self) -> Self {
		self.require_schemas = true;
		self
	}

	/// Whether generation fails when a payload type has no schema.
	pub fn requires_schemas(&self) -> bool {
		self.require_schemas
	}

	/// Declare a security scheme under `name`.
	///
	/// Declared schemes are published under `components.securitySchemes`.
	/// An operation with `auth = "protected"` or `auth = "optional"` requires
	/// every declared scheme (any one satisfies it) unless its `security`
	/// route option names a subset. Declaring a name twice replaces the
	/// earlier scheme and keeps its position.
	///
	/// ```rust
	/// use reinhardt_core::openapi_document::{OpenApiDocument, SecurityScheme};
	///
	/// let document = OpenApiDocument::new()
	///     .security_scheme("bearer_auth", SecurityScheme::http_bearer().bearer_format("JWT"));
	/// assert_eq!(document.security_schemes()[0].0, "bearer_auth");
	/// ```
	pub fn security_scheme(mut self, name: impl Into<String>, scheme: SecurityScheme) -> Self {
		let name = name.into();
		match self
			.security_schemes
			.iter_mut()
			.find(|(existing, _)| *existing == name)
		{
			Some((_, existing)) => *existing = scheme,
			None => self.security_schemes.push((name, scheme)),
		}
		self
	}

	/// Declared security schemes, in declaration order.
	pub fn security_schemes(&self) -> &[(String, SecurityScheme)] {
		&self.security_schemes
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use rstest::rstest;

	#[rstest]
	fn default_document_does_not_require_schemas() {
		// Arrange
		let document = OpenApiDocument::new();

		// Act
		let required = document.requires_schemas();

		// Assert
		assert!(!required);
	}

	#[rstest]
	fn require_schemas_enables_strict_generation() {
		// Arrange
		let document = OpenApiDocument::new();

		// Act
		let document = document.require_schemas();

		// Assert
		assert!(document.requires_schemas());
	}

	#[rstest]
	fn redeclared_security_scheme_replaces_in_place() {
		// Arrange
		let document = OpenApiDocument::new()
			.security_scheme("bearer_auth", SecurityScheme::http_bearer())
			.security_scheme(
				"cookie_auth",
				SecurityScheme::api_key(ApiKeyLocation::Cookie, "sid"),
			);

		// Act
		let document = document.security_scheme("bearer_auth", SecurityScheme::http_basic());

		// Assert
		let names = document
			.security_schemes()
			.iter()
			.map(|(name, _)| name.as_str())
			.collect::<Vec<_>>();
		assert_eq!(names, vec!["bearer_auth", "cookie_auth"]);
		assert_eq!(
			document.security_schemes()[0].1,
			SecurityScheme::http_basic()
		);
	}
}
