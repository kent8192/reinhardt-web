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

mod defaults;
mod security;

pub use defaults::{DefaultResponse, OperationDefaults};
pub use security::{ApiKeyLocation, SecurityScheme, SecuritySchemeKind};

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
#[non_exhaustive]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenApiDocument {
	require_schemas: bool,
	security_schemes: Vec<(String, SecurityScheme)>,
	title: Option<String>,
	version: Option<String>,
	description: Option<String>,
	tags: Vec<DocumentTag>,
	servers: Vec<DocumentServer>,
}

/// A top-level tag of the document, declared with [`OpenApiDocument::tag`].
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentTag {
	/// Tag name, as operations use it.
	pub name: String,
	/// Tag description.
	pub description: Option<String>,
	/// URL of external documentation for the tag.
	pub external_docs_url: Option<String>,
}

/// A server of the document, declared with [`OpenApiDocument::server`].
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentServer {
	/// Server URL.
	pub url: String,
	/// Server description.
	pub description: Option<String>,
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

	/// Set the document title, `info.title`.
	///
	/// Without it the document is titled `API Documentation`.
	pub fn title(mut self, title: impl Into<String>) -> Self {
		self.title = Some(title.into());
		self
	}

	/// Set the API version, `info.version`.
	///
	/// Without it the version is `1.0.0`.
	pub fn version(mut self, version: impl Into<String>) -> Self {
		self.version = Some(version.into());
		self
	}

	/// Set the document description, `info.description`.
	pub fn description(mut self, description: impl Into<String>) -> Self {
		self.description = Some(description.into());
		self
	}

	/// Declared title.
	pub fn declared_title(&self) -> Option<&str> {
		self.title.as_deref()
	}

	/// Declared API version.
	pub fn declared_version(&self) -> Option<&str> {
		self.version.as_deref()
	}

	/// Declared description.
	pub fn declared_description(&self) -> Option<&str> {
		self.description.as_deref()
	}

	/// Describe the tag `name`.
	///
	/// Declared tags are listed at the top level of the document in
	/// declaration order, whether or not an operation uses them. A tag that
	/// operations use without a declaration follows them, without a
	/// description. Declaring a name twice replaces the description and keeps
	/// the position.
	///
	/// ```rust
	/// use reinhardt_core::openapi_document::OpenApiDocument;
	///
	/// let document = OpenApiDocument::new()
	///     .tag("Threads", "Conversation threads")
	///     .tag_external_docs("Threads", "https://docs.example.com/threads");
	/// assert_eq!(document.tags()[0].description.as_deref(), Some("Conversation threads"));
	/// ```
	pub fn tag(mut self, name: impl Into<String>, description: impl Into<String>) -> Self {
		self.tag_entry(name.into()).description = Some(description.into());
		self
	}

	/// Link external documentation to the tag `name`, declaring the tag when
	/// it is not declared yet.
	pub fn tag_external_docs(mut self, name: impl Into<String>, url: impl Into<String>) -> Self {
		self.tag_entry(name.into()).external_docs_url = Some(url.into());
		self
	}

	fn tag_entry(&mut self, name: String) -> &mut DocumentTag {
		let index = match self.tags.iter().position(|tag| tag.name == name) {
			Some(index) => index,
			None => {
				self.tags.push(DocumentTag {
					name,
					description: None,
					external_docs_url: None,
				});
				self.tags.len() - 1
			}
		};
		&mut self.tags[index]
	}

	/// Declared tags, in declaration order.
	pub fn tags(&self) -> &[DocumentTag] {
		&self.tags
	}

	/// Add a server that serves the API, in declaration order.
	///
	/// Servers often differ per environment; build the document from the
	/// settings the routes function reads:
	///
	/// ```rust
	/// use reinhardt_core::openapi_document::OpenApiDocument;
	///
	/// let document = OpenApiDocument::new()
	///     .server("https://api.example.com", "Production")
	///     .server("http://localhost:8000", "Local development");
	/// assert_eq!(document.servers()[1].url, "http://localhost:8000");
	/// ```
	pub fn server(mut self, url: impl Into<String>, description: impl Into<String>) -> Self {
		let description = description.into();
		self.servers.push(DocumentServer {
			url: url.into(),
			description: (!description.is_empty()).then_some(description),
		});
		self
	}

	/// Declared servers, in declaration order.
	pub fn servers(&self) -> &[DocumentServer] {
		&self.servers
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

	#[rstest]
	fn info_values_are_unset_by_default() {
		// Act
		let document = OpenApiDocument::new();

		// Assert
		assert_eq!(document.declared_title(), None);
		assert_eq!(document.declared_version(), None);
		assert_eq!(document.declared_description(), None);
	}

	#[rstest]
	fn redeclared_tag_keeps_its_position() {
		// Arrange
		let document = OpenApiDocument::new()
			.tag("Threads", "Old")
			.tag("Messages", "Messages in a thread");

		// Act
		let document = document
			.tag("Threads", "Conversation threads")
			.tag_external_docs("Threads", "https://docs.example.com/threads")
			.tag_external_docs("Users", "https://docs.example.com/users");

		// Assert
		assert_eq!(
			document.tags(),
			&[
				DocumentTag {
					name: "Threads".to_string(),
					description: Some("Conversation threads".to_string()),
					external_docs_url: Some("https://docs.example.com/threads".to_string()),
				},
				DocumentTag {
					name: "Messages".to_string(),
					description: Some("Messages in a thread".to_string()),
					external_docs_url: None,
				},
				DocumentTag {
					name: "Users".to_string(),
					description: None,
					external_docs_url: Some("https://docs.example.com/users".to_string()),
				},
			]
		);
	}

	#[rstest]
	fn server_with_empty_description_has_none() {
		// Act
		let document = OpenApiDocument::new().server("https://api.example.com", "");

		// Assert
		assert_eq!(
			document.servers(),
			&[DocumentServer {
				url: "https://api.example.com".to_string(),
				description: None,
			}]
		);
	}
}
