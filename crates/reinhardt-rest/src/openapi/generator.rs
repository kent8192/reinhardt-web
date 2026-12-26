//! OpenAPI schema generator with registry integration
//!
//! This module provides the main schema generator that integrates with the schema registry,
//! enum schema builder, and serde attributes support. Paths come from the
//! documented operations of a mounted route topology.

use super::endpoint_inspector::{EndpointInspector, endpoint_operation_id};
use super::registry::SchemaRegistry;
use super::{OpenApiSchema, SchemaError};
use indexmap::IndexMap;
use reinhardt_core::endpoint::{DocumentedOperation, ResolvedEndpoint};
use reinhardt_core::openapi_document::OperationDefaults;
use reinhardt_core::openapi_document::{
	ApiKeyLocation, DocumentServer, DocumentTag, OpenApiDocument,
	SecurityScheme as DeclaredSecurityScheme, SecuritySchemeKind,
};
use std::collections::HashMap;
use std::sync::Arc;
use utoipa::openapi::extensions::Extensions;
use utoipa::openapi::path::PathItemBuilder;
use utoipa::openapi::security::{
	ApiKey, ApiKeyValue, Http, HttpAuthScheme, OpenIdConnect, SecurityScheme,
};
use utoipa::openapi::server::Server;
use utoipa::openapi::tag::Tag;

/// The OpenAPI External Documentation object for `url`.
///
/// utoipa 5.5's `ExternalDocs` serializes a missing description as `null`,
/// which the OpenAPI schema rejects because `description` must be a string.
/// Operations and tags therefore write the object through their extensions
/// map, which is flattened into the serialized object without a key check.
/// Use `ExternalDocs` again once utoipa skips a missing description.
pub(super) fn external_docs_value(url: &str, description: Option<&str>) -> serde_json::Value {
	let mut value = serde_json::json!({ "url": url });
	if let Some(description) = description {
		value["description"] = serde_json::json!(description);
	}
	value
}

/// Schema generator for OpenAPI schemas
///
/// This is a builder for creating OpenAPI 3.0 schemas with support for:
/// - Documented operations of a mounted route topology
/// - Schema registry for component reuse
/// - Advanced enum handling
/// - Serde attributes integration
///
/// # Example
///
/// ```rust
/// use reinhardt_rest::openapi::generator::SchemaGenerator;
/// use reinhardt_rest::openapi::{Schema, SchemaExt};
///
/// let mut generator = SchemaGenerator::new()
///     .title("My API")
///     .version("1.0.0")
///     .description("API documentation");
///
/// // Register schemas
/// generator.registry().register("User", Schema::object_with_properties(
///     vec![
///         ("id", Schema::integer()),
///         ("name", Schema::string()),
///     ],
///     vec!["id", "name"],
/// ));
///
/// // Generate OpenAPI schema
/// let schema = generator.generate().unwrap();
/// ```
pub struct SchemaGenerator {
	title: String,
	version: String,
	description: Option<String>,
	registry: SchemaRegistry,
	inspector: EndpointInspector,
	operations: Vec<DocumentedOperation>,
	require_schemas: bool,
	security_schemes: Vec<(String, SecurityScheme)>,
	security_scheme_names: Vec<String>,
	tags: Vec<DocumentTag>,
	servers: Vec<DocumentServer>,
}

impl SchemaGenerator {
	/// Create a new schema generator
	///
	/// # Example
	///
	/// ```rust
	/// use reinhardt_rest::openapi::generator::SchemaGenerator;
	///
	/// let generator = SchemaGenerator::new();
	/// ```
	pub fn new() -> Self {
		Self {
			title: String::new(),
			version: "1.0.0".to_string(),
			description: None,
			registry: SchemaRegistry::new(),
			inspector: EndpointInspector::new(),
			operations: Vec::new(),
			require_schemas: false,
			security_schemes: Vec::new(),
			security_scheme_names: Vec::new(),
			tags: Vec::new(),
			servers: Vec::new(),
		}
	}

	/// Set the API title
	///
	/// # Example
	///
	/// ```rust
	/// use reinhardt_rest::openapi::generator::SchemaGenerator;
	///
	/// let generator = SchemaGenerator::new()
	///     .title("My API");
	/// ```
	pub fn title(mut self, title: impl Into<String>) -> Self {
		self.title = title.into();
		self
	}

	/// Set the API version
	///
	/// # Example
	///
	/// ```rust
	/// use reinhardt_rest::openapi::generator::SchemaGenerator;
	///
	/// let generator = SchemaGenerator::new()
	///     .version("2.0.0");
	/// ```
	pub fn version(mut self, version: impl Into<String>) -> Self {
		self.version = version.into();
		self
	}

	/// Set the API description
	///
	/// # Example
	///
	/// ```rust
	/// use reinhardt_rest::openapi::generator::SchemaGenerator;
	///
	/// let generator = SchemaGenerator::new()
	///     .description("My awesome API");
	/// ```
	pub fn description(mut self, description: impl Into<String>) -> Self {
		self.description = Some(description.into());
		self
	}

	/// Get a reference to the schema registry
	///
	/// # Example
	///
	/// ```rust
	/// use reinhardt_rest::openapi::generator::SchemaGenerator;
	/// use reinhardt_rest::openapi::{Schema, SchemaExt};
	///
	/// let mut generator = SchemaGenerator::new();
	/// generator.registry().register("User", Schema::object());
	///
	/// assert!(generator.registry().contains("User"));
	/// ```
	pub fn registry(&mut self) -> &mut SchemaRegistry {
		&mut self.registry
	}

	/// Get the schema registry
	///
	/// # Example
	///
	/// ```rust
	/// use reinhardt_rest::openapi::generator::SchemaGenerator;
	///
	/// let generator = SchemaGenerator::new();
	/// let registry = generator.get_registry();
	/// assert!(registry.is_empty());
	/// ```
	pub fn get_registry(&self) -> &SchemaRegistry {
		&self.registry
	}

	/// Register every schema collected by `#[derive(Schema)]` as a component.
	///
	/// # Example
	///
	/// ```rust
	/// use reinhardt_rest::openapi::generator::SchemaGenerator;
	///
	/// let schema = SchemaGenerator::new().with_global_schemas().generate().unwrap();
	/// assert!(schema.components.is_some());
	/// ```
	pub fn with_global_schemas(self) -> Self {
		for (name, schema) in super::registry::get_all_schemas().iter() {
			self.registry.register(*name, schema.clone());
		}
		self
	}

	/// Replace the inspector that builds each operation.
	///
	/// # Example
	///
	/// ```rust
	/// use reinhardt_rest::openapi::endpoint_inspector::{EndpointInspector, InspectorConfig};
	/// use reinhardt_rest::openapi::generator::SchemaGenerator;
	///
	/// let mut config = InspectorConfig::default();
	/// config.default_tag = "General".to_string();
	/// let generator = SchemaGenerator::new().inspector(EndpointInspector::with_config(config));
	/// ```
	pub fn inspector(mut self, inspector: EndpointInspector) -> Self {
		self.inspector = inspector;
		self
	}

	/// Apply the document configuration declared on the root router.
	///
	/// A title, version, or description declared in the configuration
	/// replaces the value set before; an undeclared one keeps it.
	///
	/// # Example
	///
	/// ```rust
	/// use reinhardt_core::openapi_document::OpenApiDocument;
	/// use reinhardt_rest::openapi::generator::SchemaGenerator;
	///
	/// let generator = SchemaGenerator::new().document(&OpenApiDocument::new().require_schemas());
	/// ```
	pub fn document(mut self, document: &OpenApiDocument) -> Self {
		self.require_schemas = document.requires_schemas();
		self.security_schemes = document
			.security_schemes()
			.iter()
			.map(|(name, scheme)| (name.clone(), security_scheme(scheme)))
			.collect();
		self.security_scheme_names = document
			.security_schemes()
			.iter()
			.map(|(name, _)| name.clone())
			.collect();
		if let Some(title) = document.declared_title() {
			self.title = title.to_string();
		}
		if let Some(version) = document.declared_version() {
			self.version = version.to_string();
		}
		if let Some(description) = document.declared_description() {
			self.description = Some(description.to_string());
		}
		self.tags = document.tags().to_vec();
		self.servers = document.servers().to_vec();
		self
	}

	/// Add documented operations of a mounted route topology.
	///
	/// Pass the operations collected from the router being documented, such
	/// as the `operations` of `ServerRouter::documented_topology()` in
	/// `reinhardt-urls`. Each operation is documented at its mounted path,
	/// merged with the defaults of the routers it is mounted beneath. A bare
	/// `ResolvedEndpoint` is an operation beneath no router defaults.
	///
	/// # Example
	///
	/// ```rust
	/// use reinhardt_core::endpoint::{AuthProtection, EndpointDocs, ResolvedEndpoint};
	/// use reinhardt_rest::openapi::generator::SchemaGenerator;
	///
	/// let health = ResolvedEndpoint {
	///     handler_identity: "app::views::health".to_string(),
	///     method: "GET".to_string(),
	///     resolved_path: "/api/health/".to_string(),
	///     name: Some("api:health".to_string()),
	///     auth_protection: AuthProtection::Public,
	///     guard_description: None,
	///     module_path: "app::views".to_string(),
	///     function_name: "health".to_string(),
	///     docs: Some(&EndpointDocs::EMPTY),
	/// };
	///
	/// let schema = SchemaGenerator::new().add_operations([health]).generate().unwrap();
	/// let operation = schema.paths.paths["/api/health/"].get.as_ref().unwrap();
	/// assert_eq!(operation.operation_id.as_deref(), Some("api:health"));
	/// assert_eq!(operation.summary.as_deref(), Some("Health"));
	/// ```
	pub fn add_operations(
		mut self,
		operations: impl IntoIterator<Item = impl Into<DocumentedOperation>>,
	) -> Self {
		self.operations
			.extend(operations.into_iter().map(Into::into));
		self
	}

	/// Add a single server function endpoint (no-op when pages feature is disabled)
	#[cfg(not(feature = "pages"))]
	pub fn add_server_fn<S>(self, _marker: S) -> Self {
		eprintln!("Warning: add_server_fn() requires 'pages' feature to be enabled");
		self
	}

	/// Generate the OpenAPI schema
	///
	/// This generates an OpenAPI 3.0 schema with all registered components
	/// and documented operations. Request body types without a `ToSchema`
	/// implementation are documented with a placeholder schema and logged in
	/// one warning.
	///
	/// # Errors
	///
	/// - [`SchemaError::DuplicateOperationId`] when two operations share an
	///   `operationId`.
	/// - [`SchemaError::MissingSchemas`] when the document configuration
	///   requires schemas and a request body or parameter type has none.
	/// - [`SchemaError::UndeclaredSecurityScheme`] when an operation or router
	///   defaults name a security scheme that the document does not declare.
	/// - [`SchemaError::InvalidOperationDefaults`] when router defaults declare
	///   an invalid or duplicate response status.
	///
	/// # Example
	///
	/// ```rust
	/// use reinhardt_rest::openapi::generator::SchemaGenerator;
	/// use reinhardt_rest::openapi::{Schema, SchemaExt};
	///
	/// let mut generator = SchemaGenerator::new()
	///     .title("My API")
	///     .version("1.0.0");
	///
	/// generator.registry().register("User", Schema::object());
	///
	/// let schema = generator.generate().unwrap();
	/// assert_eq!(schema.info.title, "My API");
	/// ```
	pub fn generate(&self) -> Result<OpenApiSchema, SchemaError> {
		use utoipa::openapi::{InfoBuilder, OpenApiBuilder};

		let mut info_builder = InfoBuilder::new().title(&self.title).version(&self.version);

		if let Some(desc) = &self.description {
			info_builder = info_builder.description(Some(desc.as_str()));
		}

		let mut components = self.registry.to_components();
		for (name, scheme) in &self.security_schemes {
			components.add_security_scheme(name, scheme.clone());
		}

		let mut builder = OpenApiBuilder::new()
			.info(info_builder.build())
			.components(Some(components));

		let (paths, used_tags) = self.build_paths()?;
		let tags = self.document_tags(used_tags);
		if !tags.is_empty() {
			builder = builder.tags(Some(tags));
		}
		if !self.servers.is_empty() {
			builder = builder.servers(Some(self.servers.iter().map(|declared| {
				let mut server = Server::new(&declared.url);
				server.description = declared.description.clone();
				server
			})));
		}
		if !paths.is_empty() {
			let mut paths_builder = utoipa::openapi::PathsBuilder::new();
			for (path, path_item) in paths {
				paths_builder = paths_builder.path(path, path_item.build());
			}
			builder = builder.paths(paths_builder);
		}

		Ok(builder.build())
	}

	/// The top-level tags: declared tags in declaration order, then tags
	/// that operations use without a declaration, in order of first use.
	fn document_tags(&self, used_tags: Vec<String>) -> Vec<Tag> {
		let declared = self.tags.iter().map(|declared| {
			let mut tag = Tag::new(&declared.name);
			tag.description = declared.description.clone();
			if let Some(url) = &declared.external_docs_url {
				tag.extensions
					.get_or_insert_with(Extensions::default)
					.insert("externalDocs".to_string(), external_docs_value(url, None));
			}
			tag
		});
		let undeclared = used_tags
			.into_iter()
			.filter(|name| !self.tags.iter().any(|declared| declared.name == *name))
			.map(Tag::new);
		declared.chain(undeclared).collect()
	}

	/// Build the path items of the documented operations, with the tags they
	/// use in order of first use.
	fn build_paths(&self) -> Result<(IndexMap<String, PathItemBuilder>, Vec<String>), SchemaError> {
		let mut paths: IndexMap<String, PathItemBuilder> = IndexMap::new();
		let mut used_tags: Vec<String> = Vec::new();
		let mut operation_ids: HashMap<&str, &ResolvedEndpoint> = HashMap::new();
		let mut missing_schemas = Vec::new();
		let mut checked_defaults: Vec<&Arc<OperationDefaults>> = Vec::new();

		let published = self.operations.iter().filter(|operation| {
			operation
				.endpoint
				.docs
				.is_some_and(|docs| docs.include_in_schema)
		});
		for DocumentedOperation {
			endpoint, defaults, ..
		} in published
		{
			for level in defaults {
				if !checked_defaults
					.iter()
					.any(|checked| Arc::ptr_eq(checked, level))
				{
					self.check_defaults(level, endpoint)?;
					checked_defaults.push(level);
				}
			}

			let operation_id = endpoint_operation_id(endpoint);
			if let Some(first) = operation_ids.insert(operation_id, endpoint) {
				return Err(SchemaError::DuplicateOperationId {
					operation_id: operation_id.to_string(),
					first: describe_route(first),
					second: describe_route(endpoint),
				});
			}

			let inspected = self.inspector.inspect(
				endpoint,
				defaults,
				operation_id,
				&self.security_scheme_names,
			)?;
			for type_name in inspected.missing_schemas {
				missing_schemas.push(format!("{}: {type_name}", describe_route(endpoint)));
			}
			for tag in inspected.operation.tags.iter().flatten() {
				if !used_tags.contains(tag) {
					used_tags.push(tag.clone());
				}
			}
			let path_item = paths.entry(inspected.path).or_default();
			*path_item = std::mem::take(path_item).operation(inspected.method, inspected.operation);
		}

		if !missing_schemas.is_empty() {
			if self.require_schemas {
				return Err(SchemaError::MissingSchemas(missing_schemas));
			}
			tracing::warn!(
				"request bodies and parameters documented without a schema because their types do \
				 not implement ToSchema: {}",
				missing_schemas.join("; ")
			);
		}

		Ok((paths, used_tags))
	}

	/// Checks router defaults once, naming the first operation beneath them.
	fn check_defaults(
		&self,
		defaults: &OperationDefaults,
		endpoint: &ResolvedEndpoint,
	) -> Result<(), SchemaError> {
		let invalid = |reason: String| SchemaError::InvalidOperationDefaults {
			route: describe_route(endpoint),
			reason,
		};
		let responses = defaults.declared_responses();
		for (index, response) in responses.iter().enumerate() {
			if !is_response_status(&response.status) {
				return Err(invalid(format!(
					"response status `{}` is not a status code from 100 to 599, a range from \
					 `1XX` to `5XX`, or `default`",
					response.status
				)));
			}
			if responses[..index]
				.iter()
				.any(|earlier| earlier.status == response.status)
			{
				return Err(invalid(format!(
					"response status `{}` is declared twice",
					response.status
				)));
			}
		}
		if let Some(names) = defaults.declared_security() {
			if names.is_empty() {
				return Err(invalid(
					"security must name at least one scheme".to_string(),
				));
			}
			for (index, name) in names.iter().enumerate() {
				if names[..index].iter().any(|earlier| earlier == name) {
					return Err(invalid(format!(
						"security scheme `{name}` is declared twice"
					)));
				}
				if !self.security_scheme_names.contains(name) {
					return Err(SchemaError::UndeclaredSecurityScheme {
						scheme: name.clone(),
						route: format!("router defaults above {}", describe_route(endpoint)),
					});
				}
			}
		}
		Ok(())
	}

	/// Generate OpenAPI schema as JSON string
	///
	/// # Example
	///
	/// ```rust
	/// use reinhardt_rest::openapi::generator::SchemaGenerator;
	///
	/// let generator = SchemaGenerator::new()
	///     .title("My API")
	///     .version("1.0.0");
	///
	/// let json = generator.to_json().unwrap();
	/// assert!(json.contains("\"title\": \"My API\""));
	/// ```
	pub fn to_json(&self) -> Result<String, SchemaError> {
		let schema = self.generate()?;
		serde_json::to_string_pretty(&schema).map_err(SchemaError::from)
	}

	/// Generate OpenAPI schema as YAML string
	///
	/// # Example
	///
	/// ```rust
	/// use reinhardt_rest::openapi::generator::SchemaGenerator;
	///
	/// let generator = SchemaGenerator::new()
	///     .title("My API")
	///     .version("1.0.0");
	///
	/// let yaml = generator.to_yaml().unwrap();
	/// assert!(yaml.contains("title: My API"));
	/// ```
	pub fn to_yaml(&self) -> Result<String, SchemaError> {
		let schema = self.generate()?;
		serde_yaml::to_string(&schema).map_err(|e| SchemaError::SerializationError(e.to_string()))
	}
}

impl Default for SchemaGenerator {
	fn default() -> Self {
		Self::new()
	}
}

/// Converts a declared security scheme to its OpenAPI form.
fn security_scheme(scheme: &DeclaredSecurityScheme) -> SecurityScheme {
	let mut converted = match scheme.kind() {
		SecuritySchemeKind::Http {
			scheme: http_scheme,
			bearer_format,
		} => {
			let mut http = Http::new(match http_scheme.as_str() {
				"bearer" => HttpAuthScheme::Bearer,
				"basic" => HttpAuthScheme::Basic,
				"digest" => HttpAuthScheme::Digest,
				_ => HttpAuthScheme::Bearer,
			});
			http.bearer_format = bearer_format.clone();
			SecurityScheme::Http(http)
		}
		SecuritySchemeKind::ApiKey { location, name } => {
			let value = ApiKeyValue::new(name);
			SecurityScheme::ApiKey(match location {
				ApiKeyLocation::Query => ApiKey::Query(value),
				ApiKeyLocation::Cookie => ApiKey::Cookie(value),
				_ => ApiKey::Header(value),
			})
		}
		SecuritySchemeKind::OpenIdConnect { url } => {
			SecurityScheme::OpenIdConnect(OpenIdConnect::new(url))
		}
		_ => SecurityScheme::Http(Http::new(HttpAuthScheme::Bearer)),
	};
	if let Some(description) = scheme.description_text() {
		set_security_scheme_description(&mut converted, description);
	}
	converted
}

fn set_security_scheme_description(scheme: &mut SecurityScheme, description: &str) {
	let description = Some(description.to_string());
	match scheme {
		SecurityScheme::Http(http) => http.description = description,
		SecurityScheme::OpenIdConnect(open_id) => open_id.description = description,
		SecurityScheme::ApiKey(
			ApiKey::Header(value) | ApiKey::Query(value) | ApiKey::Cookie(value),
		) => {
			value.description = description;
		}
		_ => {}
	}
}

/// Whether `status` is an OpenAPI response key: a status code from 100 to
/// 599, a range from `1XX` to `5XX`, or `default`.
fn is_response_status(status: &str) -> bool {
	if status == "default" {
		return true;
	}
	matches!(
		status.as_bytes(),
		[b'1'..=b'5', b'X', b'X'] | [b'1'..=b'5', b'0'..=b'9', b'0'..=b'9']
	)
}

/// Describes a route for generation errors and warnings.
pub(crate) fn describe_route(endpoint: &ResolvedEndpoint) -> String {
	format!(
		"{} {} ({})",
		endpoint.method, endpoint.resolved_path, endpoint.handler_identity
	)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::openapi::Schema;
	use crate::openapi::SchemaExt;

	#[test]
	fn test_new_generator() {
		let generator = SchemaGenerator::new();
		assert_eq!(generator.version, "1.0.0");
		assert!(generator.title.is_empty());
		assert!(generator.description.is_none());
	}

	#[test]
	fn test_builder_pattern() {
		let generator = SchemaGenerator::new()
			.title("Test API")
			.version("2.0.0")
			.description("Test description");

		assert_eq!(generator.title, "Test API");
		assert_eq!(generator.version, "2.0.0");
		assert_eq!(generator.description, Some("Test description".to_string()));
	}

	#[test]
	fn test_generate_basic_schema() {
		let generator = SchemaGenerator::new()
			.title("My API")
			.version("1.0.0")
			.description("Test API");

		let schema = generator.generate().unwrap();
		assert_eq!(schema.info.title, "My API");
		assert_eq!(schema.info.version, "1.0.0");
		assert_eq!(schema.info.description, Some("Test API".to_string()));
	}

	#[test]
	fn test_registry_integration() {
		let mut generator = SchemaGenerator::new();

		generator.registry().register("User", Schema::object());
		generator.registry().register("Post", Schema::object());

		assert!(generator.registry().contains("User"));
		assert!(generator.registry().contains("Post"));

		let schema = generator.generate().unwrap();
		assert!(schema.components.is_some());

		let components = schema.components.unwrap();
		assert_eq!(components.schemas.len(), 2);
		assert!(components.schemas.contains_key("User"));
		assert!(components.schemas.contains_key("Post"));
	}

	#[test]
	fn test_to_json() {
		let generator = SchemaGenerator::new().title("My API").version("1.0.0");

		let json = generator.to_json().unwrap();

		// Parse JSON to verify structure
		let parsed: serde_json::Value = serde_json::from_str(&json).expect("Invalid JSON");

		// Verify OpenAPI version
		assert_eq!(
			parsed["openapi"].as_str(),
			Some("3.1.0"),
			"OpenAPI version should be 3.1.0"
		);

		// Verify info object
		assert!(parsed["info"].is_object(), "info should be an object");
		assert_eq!(
			parsed["info"]["title"].as_str(),
			Some("My API"),
			"title should match"
		);
		assert_eq!(
			parsed["info"]["version"].as_str(),
			Some("1.0.0"),
			"version should match"
		);

		// Verify paths object exists
		assert!(
			parsed["paths"].is_object(),
			"paths should be an object (can be empty)"
		);

		// Verify components object exists
		assert!(
			parsed["components"].is_object(),
			"components should be an object"
		);
	}

	#[test]
	fn test_to_yaml() {
		let generator = SchemaGenerator::new().title("My API").version("1.0.0");

		let yaml = generator.to_yaml().unwrap();
		assert!(yaml.contains("title: My API"));
		assert!(yaml.contains("version: 1.0.0"));
	}

	#[test]
	fn test_get_registry() {
		let mut generator = SchemaGenerator::new();
		generator.registry().register("User", Schema::object());

		let registry = generator.get_registry();
		assert!(registry.contains("User"));
	}

	#[test]
	fn test_registry_with_nested_schemas() {
		let mut generator = SchemaGenerator::new();

		// Register User schema
		generator.registry().register(
			"User",
			Schema::object_with_properties(
				vec![("id", Schema::integer()), ("name", Schema::string())],
				vec!["id", "name"],
			),
		);

		// Register Post schema with reference to User
		// In practice, you'd build the schema differently to include refs
		generator.registry().register(
			"Post",
			Schema::object_with_properties(
				vec![("id", Schema::integer()), ("title", Schema::string())],
				vec!["id", "title"],
			),
		);

		let schema = generator.generate().unwrap();
		let components = schema.components.unwrap();

		assert_eq!(components.schemas.len(), 2);
		assert!(components.schemas.contains_key("User"));
		assert!(components.schemas.contains_key("Post"));

		// Verify get_ref returns a reference
		let user_ref = generator.registry().get_ref("User");
		assert!(user_ref.is_some());
		match user_ref.unwrap() {
			utoipa::openapi::RefOr::Ref(_) => {
				// Successfully got a reference
			}
			_ => panic!("Expected Ref variant"),
		}
	}

	#[test]
	fn test_empty_registry() {
		let generator = SchemaGenerator::new().title("Empty API").version("1.0.0");

		let schema = generator.generate().unwrap();
		assert!(schema.components.is_some());

		let components = schema.components.unwrap();
		assert_eq!(components.schemas.len(), 0);
	}

	#[test]
	fn test_to_json_with_schemas() {
		let mut generator = SchemaGenerator::new()
			.title("Test API")
			.version("1.0.0")
			.description("API with schemas");

		// Register schemas
		generator.registry().register(
			"User",
			Schema::object_with_properties(
				vec![("id", Schema::integer()), ("name", Schema::string())],
				vec!["id", "name"],
			),
		);

		generator.registry().register(
			"Post",
			Schema::object_with_properties(
				vec![("id", Schema::integer()), ("title", Schema::string())],
				vec!["id"],
			),
		);

		let json = generator.to_json().unwrap();
		let parsed: serde_json::Value = serde_json::from_str(&json).expect("Invalid JSON");

		// Verify OpenAPI structure
		assert_eq!(parsed["openapi"].as_str(), Some("3.1.0"));

		// Verify info
		assert_eq!(parsed["info"]["title"].as_str(), Some("Test API"));
		assert_eq!(parsed["info"]["version"].as_str(), Some("1.0.0"));
		assert_eq!(
			parsed["info"]["description"].as_str(),
			Some("API with schemas")
		);

		// Verify components/schemas
		let components = &parsed["components"];
		assert!(components.is_object(), "components should be an object");

		let schemas = &components["schemas"];
		assert!(schemas.is_object(), "schemas should be an object");

		// Verify User schema
		let user_schema = &schemas["User"];
		assert!(user_schema.is_object(), "User schema should be an object");
		assert_eq!(user_schema["type"].as_str(), Some("object"));

		let user_props = &user_schema["properties"];
		assert!(
			user_props.is_object(),
			"User properties should be an object"
		);
		assert!(user_props["id"].is_object(), "id property should exist");
		assert!(user_props["name"].is_object(), "name property should exist");

		let user_required = &user_schema["required"];
		assert!(user_required.is_array(), "required should be an array");
		assert_eq!(user_required.as_array().unwrap().len(), 2);

		// Verify Post schema
		let post_schema = &schemas["Post"];
		assert!(post_schema.is_object(), "Post schema should be an object");
		assert_eq!(post_schema["type"].as_str(), Some("object"));

		let post_props = &post_schema["properties"];
		assert!(
			post_props.is_object(),
			"Post properties should be an object"
		);
		assert!(post_props["id"].is_object(), "id property should exist");
		assert!(
			post_props["title"].is_object(),
			"title property should exist"
		);
	}

	#[test]
	fn test_json_schema_validation() {
		let mut generator = SchemaGenerator::new()
			.title("Validation Test")
			.version("2.0.0");

		generator.registry().register(
			"Product",
			Schema::object_with_properties(
				vec![
					("id", Schema::integer()),
					("name", Schema::string()),
					("price", Schema::number()),
					("in_stock", Schema::boolean()),
				],
				vec!["id", "name", "price"],
			),
		);

		let json = generator.to_json().unwrap();
		let parsed: serde_json::Value = serde_json::from_str(&json).expect("Invalid JSON");

		// Validate Product schema structure
		let product = &parsed["components"]["schemas"]["Product"];
		assert_eq!(product["type"].as_str(), Some("object"));

		// Validate all properties exist
		let props = &product["properties"];
		assert!(props["id"].is_object());
		assert!(props["name"].is_object());
		assert!(props["price"].is_object());
		assert!(props["in_stock"].is_object());

		// Validate property types
		assert_eq!(props["id"]["type"].as_str(), Some("integer"));
		assert_eq!(props["name"]["type"].as_str(), Some("string"));
		assert_eq!(props["price"]["type"].as_str(), Some("number"));
		assert_eq!(props["in_stock"]["type"].as_str(), Some("boolean"));

		// Validate required fields
		let required = product["required"].as_array().unwrap();
		assert_eq!(required.len(), 3);
		assert!(required.contains(&serde_json::Value::String("id".to_string())));
		assert!(required.contains(&serde_json::Value::String("name".to_string())));
		assert!(required.contains(&serde_json::Value::String("price".to_string())));
		assert!(!required.contains(&serde_json::Value::String("in_stock".to_string())));
	}

	mod documented_operations {
		use super::super::SchemaGenerator;
		use crate::openapi::SchemaError;
		use reinhardt_core::endpoint::{
			AuthProtection, EndpointDocs, RequestBodyDocs, ResolvedEndpoint,
		};
		use reinhardt_core::openapi_document::OpenApiDocument;
		use rstest::rstest;

		struct Undocumented;

		static UNDOCUMENTED_BODY: EndpointDocs =
			EndpointDocs::EMPTY.with_request_body(RequestBodyDocs::new(
				"application/json",
				Some(crate::__reinhardt_endpoint_schema!(Undocumented)),
			));

		fn endpoint(
			method: &str,
			path: &str,
			name: Option<&str>,
			docs: &'static EndpointDocs,
		) -> ResolvedEndpoint {
			ResolvedEndpoint {
				handler_identity: format!("app::views::handler_{}", method.to_lowercase()),
				method: method.to_string(),
				resolved_path: path.to_string(),
				name: name.map(str::to_string),
				auth_protection: AuthProtection::Public,
				guard_description: None,
				module_path: "app::views".to_string(),
				function_name: format!("handler_{}", method.to_lowercase()),
				docs: Some(docs),
			}
		}

		static THREADS_TAG: EndpointDocs = EndpointDocs::EMPTY.with_tags(&["Threads"]);
		static USERS_AND_THREADS_TAGS: EndpointDocs =
			EndpointDocs::EMPTY.with_tags(&["Users", "Threads", "Audit"]);

		#[rstest]
		fn declared_metadata_replaces_earlier_values() {
			// Arrange
			let generator = SchemaGenerator::new()
				.title("API Documentation")
				.version("1.0.0")
				.description("Auto-generated API documentation")
				.document(
					&OpenApiDocument::new()
						.title("Threads API")
						.version("2.0.0")
						.description("Conversation threads")
						.server("https://api.example.com", "Production")
						.server("http://localhost:8000", ""),
				);

			// Act
			let json = serde_json::to_value(generator.generate().unwrap()).unwrap();

			// Assert
			assert_eq!(
				json["info"],
				serde_json::json!({
					"title": "Threads API",
					"version": "2.0.0",
					"description": "Conversation threads",
				})
			);
			assert_eq!(
				json["servers"],
				serde_json::json!([
					{"url": "https://api.example.com", "description": "Production"},
					{"url": "http://localhost:8000"},
				])
			);
		}

		#[rstest]
		fn undeclared_metadata_keeps_earlier_values() {
			// Arrange
			let generator = SchemaGenerator::new()
				.title("API Documentation")
				.version("1.0.0")
				.document(&OpenApiDocument::new());

			// Act
			let json = serde_json::to_value(generator.generate().unwrap()).unwrap();

			// Assert
			assert_eq!(json["info"]["title"], "API Documentation");
			assert_eq!(json["info"]["version"], "1.0.0");
			assert_eq!(json.get("servers"), None);
			assert_eq!(json.get("tags"), None);
		}

		#[rstest]
		fn declared_tags_come_first_and_used_tags_follow() {
			// Arrange
			let generator = SchemaGenerator::new()
				.document(
					&OpenApiDocument::new()
						.tag("Threads", "Conversation threads")
						.tag("Unused", "Declared but unused")
						.tag_external_docs("Threads", "https://docs.example.com/threads"),
				)
				.add_operations([
					endpoint("GET", "/threads/", Some("thread-list"), &THREADS_TAG),
					endpoint(
						"POST",
						"/users/",
						Some("user-create"),
						&USERS_AND_THREADS_TAGS,
					),
				]);

			// Act
			let json = serde_json::to_value(generator.generate().unwrap()).unwrap();

			// Assert
			assert_eq!(
				json["tags"],
				serde_json::json!([
					{
						"name": "Threads",
						"description": "Conversation threads",
						"externalDocs": {"url": "https://docs.example.com/threads"},
					},
					{"name": "Unused", "description": "Declared but unused"},
					{"name": "Users"},
					{"name": "Audit"},
				])
			);
		}

		mod router_defaults {
			use super::super::super::SchemaGenerator;
			use super::endpoint;
			use crate::openapi::SchemaError;
			use reinhardt_core::endpoint::{
				AuthProtection, DocumentedOperation, EndpointDocs, ResponseDocs,
			};
			use reinhardt_core::openapi_document::{
				OpenApiDocument, OperationDefaults, SecurityScheme,
			};
			use rstest::rstest;
			use std::sync::Arc;

			static THREADS_AND_ROOT_TAGS: EndpointDocs =
				EndpointDocs::EMPTY.with_tags(&["Threads", "Root"]);
			static OPERATION_UNAUTHORIZED: EndpointDocs = EndpointDocs::EMPTY.with_responses(&[
				ResponseDocs::new("401").with_description("Operation unauthorized"),
			]);
			static API_KEY_SECURITY: EndpointDocs = EndpointDocs::EMPTY.with_security(&["api_key"]);

			fn operation(
				docs: &'static EndpointDocs,
				defaults: Vec<OperationDefaults>,
			) -> DocumentedOperation {
				DocumentedOperation::new(endpoint("GET", "/threads/", Some("thread-list"), docs))
					.with_defaults(defaults.into_iter().map(Arc::new).collect())
			}

			fn protected(operation: DocumentedOperation) -> DocumentedOperation {
				let mut endpoint = operation.endpoint;
				endpoint.auth_protection = AuthProtection::Protected;
				DocumentedOperation::new(endpoint).with_defaults(operation.defaults)
			}

			fn generate(
				document: &OpenApiDocument,
				operation: DocumentedOperation,
			) -> Result<serde_json::Value, SchemaError> {
				let schema = SchemaGenerator::new()
					.document(document)
					.add_operations([operation])
					.generate()?;
				Ok(serde_json::to_value(schema).unwrap()["paths"]["/threads/"]["get"].clone())
			}

			fn with_schemes() -> OpenApiDocument {
				OpenApiDocument::new()
					.security_scheme("bearer_auth", SecurityScheme::http_bearer())
					.security_scheme(
						"api_key",
						SecurityScheme::api_key(
							reinhardt_core::openapi_document::ApiKeyLocation::Header,
							"X-API-Key",
						),
					)
			}

			#[rstest]
			fn tags_concatenate_outermost_first_without_duplicates() {
				// Arrange
				let operation = operation(
					&THREADS_AND_ROOT_TAGS,
					vec![
						OperationDefaults::new().tags(["Root", "Shared"]),
						OperationDefaults::new().tags(["Inner", "Shared"]),
					],
				);

				// Act
				let json = generate(&OpenApiDocument::new(), operation).unwrap();

				// Assert
				assert_eq!(
					json["tags"],
					serde_json::json!(["Root", "Shared", "Inner", "Threads"])
				);
			}

			#[rstest]
			#[case::router_tags(vec![OperationDefaults::new().tags(["Root"])], serde_json::json!(["Root"]))]
			#[case::no_tags(vec![OperationDefaults::new().deprecated()], serde_json::json!(["Default"]))]
			fn tags_are_inferred_only_when_no_level_declares_any(
				#[case] defaults: Vec<OperationDefaults>,
				#[case] expected: serde_json::Value,
			) {
				// Arrange
				let operation = operation(&EndpointDocs::EMPTY, defaults);

				// Act
				let json = generate(&OpenApiDocument::new(), operation).unwrap();

				// Assert
				assert_eq!(json["tags"], expected);
			}

			#[rstest]
			fn responses_merge_by_status_with_inner_levels_winning() {
				// Arrange
				let operation = operation(
					&OPERATION_UNAUTHORIZED,
					vec![
						OperationDefaults::new()
							.response(404, "Outer not found")
							.response("5XX", "Server error")
							.response(401, "Outer unauthorized"),
						OperationDefaults::new()
							.response(404, "Inner not found")
							.response("default", "Unexpected error"),
					],
				);

				// Act
				let json = generate(&OpenApiDocument::new(), operation).unwrap();

				// Assert
				let descriptions: serde_json::Map<String, serde_json::Value> = json["responses"]
					.as_object()
					.unwrap()
					.iter()
					.map(|(status, response)| (status.clone(), response["description"].clone()))
					.collect();
				assert_eq!(
					serde_json::Value::Object(descriptions),
					serde_json::json!({
						"200": "Successful response",
						"401": "Operation unauthorized",
						"404": "Inner not found",
						"5XX": "Server error",
						"default": "Unexpected error",
					})
				);
			}

			#[rstest]
			#[case::router_deprecates(vec![OperationDefaults::new(), OperationDefaults::new().deprecated()], Some(true))]
			#[case::nobody_deprecates(vec![OperationDefaults::new().tags(["Root"])], None)]
			fn any_deprecated_level_deprecates_the_operation(
				#[case] defaults: Vec<OperationDefaults>,
				#[case] expected: Option<bool>,
			) {
				// Arrange
				let operation = operation(&EndpointDocs::EMPTY, defaults);

				// Act
				let json = generate(&OpenApiDocument::new(), operation).unwrap();

				// Assert
				assert_eq!(json["deprecated"].as_bool(), expected);
			}

			#[rstest]
			#[case::inner_router_wins(
				&EndpointDocs::EMPTY,
				vec![
					OperationDefaults::new().security(["api_key"]),
					OperationDefaults::new().security(["bearer_auth"]),
				],
				serde_json::json!([{"bearer_auth": []}])
			)]
			#[case::outer_router_applies(
				&EndpointDocs::EMPTY,
				vec![OperationDefaults::new().security(["api_key"]), OperationDefaults::new()],
				serde_json::json!([{"api_key": []}])
			)]
			#[case::operation_wins(
				&API_KEY_SECURITY,
				vec![OperationDefaults::new().security(["bearer_auth"])],
				serde_json::json!([{"api_key": []}])
			)]
			#[case::no_declaration(
				&EndpointDocs::EMPTY,
				vec![OperationDefaults::new()],
				serde_json::json!([{"bearer_auth": []}, {"api_key": []}])
			)]
			fn the_innermost_security_declaration_wins(
				#[case] docs: &'static EndpointDocs,
				#[case] defaults: Vec<OperationDefaults>,
				#[case] expected: serde_json::Value,
			) {
				// Arrange
				let operation = protected(operation(docs, defaults));

				// Act
				let json = generate(&with_schemes(), operation).unwrap();

				// Assert
				assert_eq!(json["security"], expected);
			}

			#[rstest]
			fn router_security_does_not_document_public_operations() {
				// Arrange
				let operation = operation(
					&EndpointDocs::EMPTY,
					vec![OperationDefaults::new().security(["bearer_auth"])],
				);

				// Act
				let json = generate(&with_schemes(), operation).unwrap();

				// Assert
				assert_eq!(json["security"], serde_json::json!([{}]));
			}

			#[rstest]
			#[case::out_of_range("600")]
			#[case::lowercase_range("4xx")]
			#[case::not_a_status("not-found")]
			#[case::informational_range_too_low("0XX")]
			fn invalid_default_status_fails_generation(#[case] status: &str) {
				// Arrange
				let operation = operation(
					&EndpointDocs::EMPTY,
					vec![OperationDefaults::new().response(status, "Broken")],
				);

				// Act
				let error = generate(&OpenApiDocument::new(), operation).unwrap_err();

				// Assert
				assert_eq!(
					error.to_string(),
					format!(
						"operation defaults of the router mounting GET /threads/ \
						 (app::views::handler_get) are invalid: response status `{status}` is not \
						 a status code from 100 to 599, a range from `1XX` to `5XX`, or `default`"
					)
				);
			}

			#[rstest]
			fn duplicate_default_status_fails_generation() {
				// Arrange
				let operation = operation(
					&EndpointDocs::EMPTY,
					vec![
						OperationDefaults::new()
							.response(404, "Not found")
							.response("404", "Missing"),
					],
				);

				// Act
				let error = generate(&OpenApiDocument::new(), operation).unwrap_err();

				// Assert
				assert!(matches!(
					error,
					SchemaError::InvalidOperationDefaults { ref reason, .. }
						if reason == "response status `404` is declared twice"
				));
			}

			#[rstest]
			fn undeclared_default_security_scheme_fails_generation() {
				// Arrange
				let operation = operation(
					&API_KEY_SECURITY,
					vec![OperationDefaults::new().security(["oauth"])],
				);

				// Act
				let error = generate(&with_schemes(), operation).unwrap_err();

				// Assert
				assert!(matches!(
					error,
					SchemaError::UndeclaredSecurityScheme { ref scheme, .. } if scheme == "oauth"
				));
			}

			#[rstest]
			fn empty_default_security_fails_generation() {
				// Arrange
				let operation = protected(operation(
					&EndpointDocs::EMPTY,
					vec![
						OperationDefaults::new().security(["bearer_auth"]),
						OperationDefaults::new().security::<[&str; 0], _>([]),
					],
				));

				// Act
				let error = generate(&with_schemes(), operation).unwrap_err();

				// Assert
				assert!(matches!(
					error,
					SchemaError::InvalidOperationDefaults { ref reason, .. }
						if reason == "security must name at least one scheme"
				));
			}

			#[rstest]
			fn duplicate_default_security_scheme_fails_generation() {
				// Arrange
				let operation = protected(operation(
					&EndpointDocs::EMPTY,
					vec![OperationDefaults::new().security(["bearer_auth", "bearer_auth"])],
				));

				// Act
				let error = generate(&with_schemes(), operation).unwrap_err();

				// Assert
				assert!(matches!(
					error,
					SchemaError::InvalidOperationDefaults { ref reason, .. }
						if reason == "security scheme `bearer_auth` is declared twice"
				));
			}

			#[rstest]
			fn inferred_success_response_inherits_innermost_router_default() {
				// Arrange
				let operation = operation(
					&EndpointDocs::EMPTY,
					vec![
						OperationDefaults::new().response(200, "Outer 200"),
						OperationDefaults::new().response(200, "Inner 200"),
					],
				);

				// Act
				let json = generate(&OpenApiDocument::new(), operation).unwrap();

				// Assert
				assert_eq!(json["responses"]["200"]["description"], "Inner 200");
			}

			#[rstest]
			fn explicit_operation_success_response_beats_router_default() {
				// Arrange
				static EXPLICIT_DESC: EndpointDocs =
					EndpointDocs::EMPTY.with_response_description("Operation 200");
				static EXPLICIT_STATUS: EndpointDocs = EndpointDocs::EMPTY.with_status_code(200);
				let defaults = vec![OperationDefaults::new().response(200, "Router 200")];

				// Act
				let with_desc = generate(
					&OpenApiDocument::new(),
					operation(&EXPLICIT_DESC, defaults.clone()),
				)
				.unwrap();
				let with_status = generate(
					&OpenApiDocument::new(),
					operation(&EXPLICIT_STATUS, defaults),
				)
				.unwrap();

				// Assert
				assert_eq!(
					with_desc["responses"]["200"]["description"],
					"Operation 200"
				);
				assert_eq!(
					with_status["responses"]["200"]["description"],
					"Successful response"
				);
			}

			#[rstest]
			#[case::boundaries(&["100", "599", "1XX", "5XX", "default"])]
			fn valid_default_statuses_generate(#[case] statuses: &[&str]) {
				// Arrange
				let defaults = statuses
					.iter()
					.fold(OperationDefaults::new(), |defaults, status| {
						defaults.response(status, "Declared")
					});
				let operation = operation(&EndpointDocs::EMPTY, vec![defaults]);

				// Act
				let json = generate(&OpenApiDocument::new(), operation).unwrap();

				// Assert
				for status in statuses {
					assert_eq!(json["responses"][status]["description"], "Declared");
				}
			}
		}

		#[rstest]
		fn operations_on_one_path_share_a_path_item() {
			// Arrange
			let generator = SchemaGenerator::new().add_operations([
				endpoint(
					"GET",
					"/api/items/",
					Some("api:item-list"),
					&EndpointDocs::EMPTY,
				),
				endpoint(
					"POST",
					"/api/items/",
					Some("api:item-create"),
					&EndpointDocs::EMPTY,
				),
			]);

			// Act
			let json = serde_json::to_value(generator.generate().unwrap()).unwrap();

			// Assert
			let item = &json["paths"]["/api/items/"];
			assert_eq!(item["get"]["operationId"], "api:item-list");
			assert_eq!(item["post"]["operationId"], "api:item-create");
			assert_eq!(item["get"]["summary"], "Item List");
		}

		#[rstest]
		fn duplicate_operation_id_names_both_routes() {
			// Arrange
			let generator = SchemaGenerator::new().add_operations([
				endpoint("GET", "/v1/items/", Some("item-list"), &EndpointDocs::EMPTY),
				endpoint(
					"POST",
					"/v2/items/",
					Some("item-list"),
					&EndpointDocs::EMPTY,
				),
			]);

			// Act
			let error = generator.generate().err();

			// Assert
			assert!(matches!(
				error,
				Some(SchemaError::DuplicateOperationId { ref operation_id, ref first, ref second })
					if operation_id == "item-list"
						&& first == "GET /v1/items/ (app::views::handler_get)"
						&& second == "POST /v2/items/ (app::views::handler_post)"
			));
		}

		static HIDDEN: EndpointDocs = EndpointDocs::EMPTY.with_include_in_schema(false);
		static DECLARED_ID: EndpointDocs = EndpointDocs::EMPTY.with_operation_id("item-list");

		#[rstest]
		fn hidden_operations_are_omitted_before_the_collision_check() {
			// Arrange
			let generator = SchemaGenerator::new().add_operations([
				endpoint("GET", "/v1/items/", Some("item-list"), &HIDDEN),
				endpoint(
					"POST",
					"/v2/items/",
					Some("item-list"),
					&EndpointDocs::EMPTY,
				),
			]);

			// Act
			let json = serde_json::to_value(generator.generate().unwrap()).unwrap();

			// Assert
			let paths = json["paths"].as_object().expect("paths object");
			assert_eq!(paths.keys().collect::<Vec<_>>(), vec!["/v2/items/"]);
		}

		#[rstest]
		fn declared_operation_id_takes_part_in_the_collision_check() {
			// Arrange
			let generator = SchemaGenerator::new().add_operations([
				endpoint("GET", "/v1/items/", Some("item-list"), &EndpointDocs::EMPTY),
				endpoint("POST", "/v2/items/", Some("item-create"), &DECLARED_ID),
			]);

			// Act
			let error = generator.generate().err();

			// Assert
			assert!(matches!(
				error,
				Some(SchemaError::DuplicateOperationId { ref operation_id, .. })
					if operation_id == "item-list"
			));
		}

		#[rstest]
		fn missing_schema_is_documented_with_placeholder() {
			// Arrange
			let generator = SchemaGenerator::new().add_operations([endpoint(
				"POST",
				"/api/notes/",
				None,
				&UNDOCUMENTED_BODY,
			)]);

			// Act
			let json = serde_json::to_value(generator.generate().unwrap()).unwrap();

			// Assert
			assert_eq!(
				json["paths"]["/api/notes/"]["post"]["requestBody"]["content"]["application/json"]
					["schema"],
				serde_json::json!({
					"description": "Request body for Undocumented"
				})
			);
		}

		#[rstest]
		fn required_schemas_fail_with_every_missing_type() {
			// Arrange
			let generator = SchemaGenerator::new()
				.document(&OpenApiDocument::new().require_schemas())
				.add_operations([
					endpoint("POST", "/api/notes/", None, &UNDOCUMENTED_BODY),
					endpoint("PUT", "/api/notes/", None, &UNDOCUMENTED_BODY),
				]);

			// Act
			let error = generator.generate().err();

			// Assert
			let type_name = std::any::type_name::<Undocumented>();
			let expected = vec![
				format!("POST /api/notes/ (app::views::handler_post): {type_name}"),
				format!("PUT /api/notes/ (app::views::handler_put): {type_name}"),
			];
			assert!(matches!(
				error,
				Some(SchemaError::MissingSchemas(ref missing)) if *missing == expected
			));
		}
	}
}
