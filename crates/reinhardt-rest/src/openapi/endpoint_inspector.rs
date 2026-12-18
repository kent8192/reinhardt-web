//! Operation builder for documented endpoints.
//!
//! Builds the OpenAPI operation of each documented endpoint of a mounted
//! route topology. [`SchemaGenerator`](super::SchemaGenerator) passes the
//! endpoints in; see [`SchemaGenerator::add_operations`](super::SchemaGenerator::add_operations).

use super::SchemaError;
use regex::Regex;
use reinhardt_core::endpoint::{
	AuthProtection, EndpointDocs, RequestBodyDocs, ResolvedEndpoint, ResponseDocs,
};
use std::sync::LazyLock;
use utoipa::openapi::{
	Deprecated, HttpMethod, Response, ResponseBuilder,
	content::ContentBuilder,
	example::ExampleBuilder,
	extensions::Extensions,
	external_docs::ExternalDocs,
	header::HeaderBuilder,
	path::{Operation, OperationBuilder, Parameter, ParameterBuilder, ParameterIn},
	request_body::{RequestBody, RequestBodyBuilder},
	schema::{ObjectBuilder, Schema, SchemaFormat, Type},
	security::SecurityRequirement,
};

/// Matches Django-style path parameters such as `{<int:id>}`.
static DJANGO_PATH_PARAMETER: LazyLock<Regex> = LazyLock::new(|| {
	Regex::new(r"\{<([^:]+):([^>]+)>\}").expect("path parameter pattern is valid")
});

/// Matches the module path in front of each type in a type name.
static MODULE_PATH: LazyLock<Regex> =
	LazyLock::new(|| Regex::new(r"(?:\w+::)+").expect("module path pattern is valid"));

/// Configuration for endpoint inspection
#[non_exhaustive]
#[derive(Debug, Clone)]
pub struct InspectorConfig {
	/// Default tag when module path inference fails
	pub default_tag: String,
}

impl Default for InspectorConfig {
	fn default() -> Self {
		Self {
			default_tag: "Default".to_string(),
		}
	}
}

/// Builds OpenAPI operations for documented endpoints.
///
/// Pass a configured inspector to
/// [`SchemaGenerator::inspector`](super::SchemaGenerator::inspector).
pub struct EndpointInspector {
	config: InspectorConfig,
}

/// The operation built for one documented endpoint.
pub(crate) struct InspectedOperation {
	/// Mounted path in OpenAPI template syntax.
	pub(crate) path: String,
	/// HTTP method of the operation.
	pub(crate) method: HttpMethod,
	/// The OpenAPI operation.
	pub(crate) operation: Operation,
	/// Request body type documented with a placeholder schema.
	pub(crate) missing_schema: Option<&'static str>,
}

impl EndpointInspector {
	/// Create a new endpoint inspector with default configuration
	pub fn new() -> Self {
		Self {
			config: InspectorConfig::default(),
		}
	}

	/// Create a new endpoint inspector with custom configuration
	pub fn with_config(config: InspectorConfig) -> Self {
		Self { config }
	}

	/// Builds the operation of a documented endpoint.
	pub(crate) fn inspect(
		&self,
		endpoint: &ResolvedEndpoint,
		operation_id: &str,
		security_schemes: &[String],
	) -> Result<InspectedOperation, SchemaError> {
		let method = http_method(&endpoint.method)?;
		let (request_body, missing_schema) = self.create_request_body(endpoint);

		let docs = endpoint.docs.unwrap_or(&EndpointDocs::EMPTY);
		let summary = docs
			.summary
			.map_or_else(|| inferred_summary(endpoint), str::to_string);
		let tags = if docs.tags.is_empty() {
			self.infer_tags(&endpoint.module_path)
		} else {
			docs.tags.iter().map(|tag| tag.to_string()).collect()
		};
		let mut builder = OperationBuilder::new()
			.operation_id(Some(operation_id))
			.summary(Some(summary))
			.description(docs.description)
			.tags(Some(tags));
		if docs.deprecated {
			builder = builder.deprecated(Some(Deprecated::True));
		}
		for parameter in self.extract_path_parameters(&endpoint.resolved_path) {
			builder = builder.parameter(parameter);
		}
		if let Some(request_body) = request_body {
			builder = builder.request_body(Some(request_body));
		}
		for (status, response) in build_responses(docs) {
			builder = builder.response(status, response);
		}
		builder = add_security(builder, endpoint, docs, security_schemes)?;
		let mut extensions = Extensions::default();
		if let Some(declared) = docs.extensions {
			for (key, value) in declared() {
				extensions.insert(key.to_string(), value);
			}
		}
		if let Some(guard) = &endpoint.guard_description {
			extensions.insert("x-guard".to_string(), serde_json::json!(guard));
		}
		if !extensions.is_empty() {
			builder = builder.extensions(Some(extensions));
		}

		let mut operation = builder.build();
		// `OperationBuilder` has no external docs setter.
		operation.external_docs = docs.external_docs.map(|external_docs| {
			let mut built = ExternalDocs::new(external_docs.url);
			built.description = external_docs.description.map(str::to_string);
			built
		});

		Ok(InspectedOperation {
			path: self.normalize_path(&endpoint.resolved_path),
			method,
			operation,
			missing_schema,
		})
	}

	/// Normalize Django-style path to OpenAPI format
	///
	/// Converts patterns like:
	/// - `{<uuid:user_id>}` → `{user_id}`
	/// - `{<int:id>}` → `{id}`
	/// - `{<str:slug>}` → `{slug}`
	fn normalize_path(&self, path: &str) -> String {
		DJANGO_PATH_PARAMETER.replace_all(path, "{$2}").into_owned()
	}

	/// Create the request body of a `POST`, `PUT`, or `PATCH` endpoint.
	///
	/// The schema comes from the payload type's `ToSchema` implementation.
	/// A payload without one is documented with a placeholder schema, and its
	/// type name is returned as missing.
	fn create_request_body(
		&self,
		endpoint: &ResolvedEndpoint,
	) -> (Option<RequestBody>, Option<&'static str>) {
		if !matches!(endpoint.method.as_str(), "POST" | "PUT" | "PATCH") {
			return (None, None);
		}
		let Some(RequestBodyDocs {
			content_type,
			schema,
			..
		}) = endpoint.docs.and_then(|docs| docs.request_body)
		else {
			return (None, None);
		};

		let mut missing_schema = None;
		let mut content = ContentBuilder::new();
		if let Some(type_schema) = schema {
			let resolved = type_schema
				.schema()
				.and_then(|schema| schema.downcast::<Schema>().ok());
			let schema = match resolved {
				Some(schema) => *schema,
				None => {
					missing_schema = Some(type_schema.type_name());
					placeholder_schema("Request body", type_schema.type_name())
				}
			};
			content = content.schema(Some(schema));
		}

		let request_body = RequestBodyBuilder::new()
			.required(Some(utoipa::openapi::Required::True))
			.content(content_type, content.build())
			.build();
		(Some(request_body), missing_schema)
	}

	/// Extract path parameters from a path pattern
	///
	/// Parses Django-style path parameters and converts them to OpenAPI parameters.
	///
	/// Supported patterns:
	/// - `{<uuid:user_id>}` → name="user_id", type="string", format="uuid"
	/// - `{<int:id>}` → name="id", type="integer"
	/// - `{<str:slug>}` → name="slug", type="string"
	fn extract_path_parameters(&self, path: &str) -> Vec<Parameter> {
		DJANGO_PATH_PARAMETER
			.captures_iter(path)
			.map(|captures| {
				let (schema_type, format) = self.django_type_to_openapi(&captures[1]);
				let mut schema = ObjectBuilder::new().schema_type(schema_type);
				if let Some(format) = format {
					schema = schema.format(Some(format));
				}
				ParameterBuilder::new()
					.name(&captures[2])
					.parameter_in(ParameterIn::Path)
					.required(utoipa::openapi::Required::True)
					.schema(Some(Schema::Object(schema.build())))
					.build()
			})
			.collect()
	}

	/// Convert Django type specifier to OpenAPI type and format
	///
	/// Mappings:
	/// - `uuid` → (string, uuid)
	/// - `int` → (integer, None)
	/// - `str` → (string, None)
	/// - `slug` → (string, None)
	/// - `path` → (string, None)
	fn django_type_to_openapi(&self, django_type: &str) -> (Type, Option<SchemaFormat>) {
		match django_type {
			"uuid" => (Type::String, Some(SchemaFormat::Custom("uuid".to_string()))),
			"int" => (Type::Integer, None),
			_ => (Type::String, None),
		}
	}

	/// Infer tags from module path
	///
	/// Examples:
	/// - `my_project::apps::auth::views::register` → ["Auth"]
	/// - `my_project::apps::profile::views::fetch_profile` → ["Profile"]
	/// - `my_project::apps::dm::views::messages` → ["Dm"]
	fn infer_tags(&self, module_path: &str) -> Vec<String> {
		let parts: Vec<&str> = module_path.split("::").collect();
		for (index, part) in parts.iter().enumerate() {
			if *part == "apps"
				&& let Some(app_name) = parts.get(index + 1)
			{
				return vec![capitalize_first(app_name)];
			}
		}
		vec![self.config.default_tag.clone()]
	}
}

impl Default for EndpointInspector {
	fn default() -> Self {
		Self::new()
	}
}

/// Returns the `operationId` of an endpoint.
///
/// This is the declared `operation_id` when there is one. Otherwise it is the
/// fully resolved route name, including mounted namespaces, or the handler
/// function name for an unnamed route.
pub(crate) fn endpoint_operation_id(endpoint: &ResolvedEndpoint) -> &str {
	endpoint
		.docs
		.and_then(|docs| docs.operation_id)
		.or(endpoint.name.as_deref())
		.unwrap_or(&endpoint.function_name)
}

/// Returns the inferred summary of an endpoint.
///
/// Takes the route name without its namespaces, or the function name, splits
/// it on `_` and `-`, and uppercases the first letter of each word. The rest
/// of each word is kept, so acronyms survive: `get_HTTP_status` becomes
/// `Get HTTP Status`.
fn inferred_summary(endpoint: &ResolvedEndpoint) -> String {
	let source = endpoint
		.name
		.as_deref()
		.and_then(|name| name.rsplit(':').next())
		.unwrap_or(&endpoint.function_name);
	source
		.split(['_', '-'])
		.filter(|word| !word.is_empty())
		.map(capitalize_first)
		.collect::<Vec<_>>()
		.join(" ")
}

fn capitalize_first(word: &str) -> String {
	let mut chars = word.chars();
	match chars.next() {
		Some(first) => first.to_uppercase().chain(chars).collect(),
		None => String::new(),
	}
}

fn http_method(method: &str) -> Result<HttpMethod, SchemaError> {
	match method {
		"GET" => Ok(HttpMethod::Get),
		"POST" => Ok(HttpMethod::Post),
		"PUT" => Ok(HttpMethod::Put),
		"PATCH" => Ok(HttpMethod::Patch),
		"DELETE" => Ok(HttpMethod::Delete),
		"HEAD" => Ok(HttpMethod::Head),
		"OPTIONS" => Ok(HttpMethod::Options),
		"TRACE" => Ok(HttpMethod::Trace),
		_ => Err(SchemaError::InspectorError(format!(
			"Unsupported HTTP method: {method}"
		))),
	}
}

/// Adds the security requirements of an operation.
///
/// `auth` decides whether authentication is required; the `security` route
/// option only narrows which declared schemes apply:
///
/// - Public: `security: [{}]`.
/// - Protected: one requirement per applicable scheme (any one satisfies).
/// - Optional: as protected, plus `{}`.
/// - None: no `security` field.
///
/// Applicable schemes are the operation's `security` names, or every declared
/// scheme. With no applicable scheme, protected and optional operations emit
/// no `security` field. A name that is not declared fails generation.
fn add_security(
	mut builder: OperationBuilder,
	endpoint: &ResolvedEndpoint,
	docs: &EndpointDocs,
	security_schemes: &[String],
) -> Result<OperationBuilder, SchemaError> {
	let applicable: Vec<&str> = match docs.security {
		Some(names) => {
			if let Some(undeclared) = names
				.iter()
				.find(|name| !security_schemes.iter().any(|declared| declared == *name))
			{
				return Err(SchemaError::UndeclaredSecurityScheme {
					scheme: undeclared.to_string(),
					route: super::generator::describe_route(endpoint),
				});
			}
			names.to_vec()
		}
		None => security_schemes.iter().map(String::as_str).collect(),
	};
	let requirements = applicable
		.iter()
		.map(|name| SecurityRequirement::new::<&str, [&str; 0], &str>(name, []));
	Ok(match endpoint.auth_protection {
		AuthProtection::Public => builder.security(SecurityRequirement::default()),
		AuthProtection::Protected => {
			for requirement in requirements {
				builder = builder.security(requirement);
			}
			builder
		}
		AuthProtection::Optional if applicable.is_empty() => builder,
		AuthProtection::Optional => {
			for requirement in requirements {
				builder = builder.security(requirement);
			}
			builder.security(SecurityRequirement::default())
		}
		AuthProtection::None => builder,
	})
}

/// Builds the declared responses of an operation.
///
/// The success response comes first under `status_code`. A declared entry
/// with the same status adds its headers, examples, and content type to it;
/// every other entry becomes its own response.
fn build_responses(docs: &EndpointDocs) -> Vec<(String, Response)> {
	let success_status = docs.status_code.to_string();
	let merged = docs
		.responses
		.iter()
		.find(|response| response.status == success_status);

	let mut success = ResponseDocs::new("")
		.with_description(docs.response_description.unwrap_or("Successful response"));
	if let Some(body) = docs.response {
		success = success.with_body(body);
	}
	if let Some(merged) = merged {
		success = success.with_headers(merged.headers);
		if let Some(content_type) = merged.content_type {
			success = success.with_content_type(content_type);
		}
		if let Some(examples) = merged.examples {
			success = success.with_examples(examples);
		}
	}

	let mut responses = vec![(success_status.clone(), build_response(&success))];
	responses.extend(
		docs.responses
			.iter()
			.filter(|response| response.status != success_status)
			.map(|response| (response.status.to_string(), build_response(response))),
	);
	responses
}

/// Builds one OpenAPI response from its declaration.
fn build_response(declared: &ResponseDocs) -> Response {
	let mut response = ResponseBuilder::new().description(declared.description.unwrap_or_default());
	if declared.body.is_some() || declared.examples.is_some() {
		let mut content = ContentBuilder::new();
		if let Some(body) = declared.body {
			let schema = body
				.schema()
				.and_then(|schema| schema.downcast::<Schema>().ok())
				.map_or_else(
					|| placeholder_schema("Body", body.type_name()),
					|schema| *schema,
				);
			content = content.schema(Some(schema));
		}
		if let Some(examples) = declared.examples {
			let mut named = Vec::new();
			for (name, value) in examples() {
				match name {
					Some(name) => {
						named.push((name, ExampleBuilder::new().value(Some(value)).build()))
					}
					None => content = content.example(Some(value)),
				}
			}
			content = content.examples_from_iter(named);
		}
		response = response.content(
			declared.content_type.unwrap_or("application/json"),
			content.build(),
		);
	}
	for header in declared.headers {
		response = response.header(
			header.name,
			HeaderBuilder::new()
				.schema(Schema::Object(
					ObjectBuilder::new().schema_type(Type::String).build(),
				))
				.description(header.description)
				.build(),
		);
	}
	response.build()
}

/// Schema documented for a request body type without `ToSchema`.
fn placeholder_schema(label: &str, type_name: &str) -> Schema {
	let short_name = MODULE_PATH.replace_all(type_name, "");
	Schema::Object(
		ObjectBuilder::new()
			.description(Some(format!("{label} for {short_name}")))
			.build(),
	)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::openapi::ToSchema;
	use reinhardt_core::endpoint::EndpointDocs;
	use rstest::rstest;

	mod first {
		use utoipa::openapi::schema::{ObjectBuilder, Schema};

		pub(super) struct Payload;

		impl crate::openapi::ToSchema for Payload {
			fn schema() -> Schema {
				Schema::Object(ObjectBuilder::new().title(Some("first")).build())
			}
		}
	}

	mod second {
		use utoipa::openapi::schema::{ObjectBuilder, Schema};

		pub(super) struct Payload;

		impl crate::openapi::ToSchema for Payload {
			fn schema() -> Schema {
				Schema::Object(ObjectBuilder::new().title(Some("second")).build())
			}
		}
	}

	struct Undocumented;

	static FIRST_DOCS: EndpointDocs = EndpointDocs::EMPTY.with_request_body(RequestBodyDocs::new(
		"application/json",
		Some(crate::__reinhardt_endpoint_schema!(first::Payload)),
	));

	static SECOND_DOCS: EndpointDocs = EndpointDocs::EMPTY.with_request_body(RequestBodyDocs::new(
		"application/json",
		Some(crate::__reinhardt_endpoint_schema!(second::Payload)),
	));

	static UNDOCUMENTED_DOCS: EndpointDocs =
		EndpointDocs::EMPTY.with_request_body(RequestBodyDocs::new(
			"application/x-www-form-urlencoded",
			Some(crate::__reinhardt_endpoint_schema!(Vec<Undocumented>)),
		));

	static MULTIPART_DOCS: EndpointDocs =
		EndpointDocs::EMPTY.with_request_body(RequestBodyDocs::new("multipart/form-data", None));

	fn endpoint(
		method: &str,
		name: Option<&str>,
		function_name: &str,
		docs: &'static EndpointDocs,
	) -> ResolvedEndpoint {
		ResolvedEndpoint {
			handler_identity: format!("app::views::{function_name}"),
			method: method.to_string(),
			resolved_path: "/api/items/".to_string(),
			name: name.map(str::to_string),
			auth_protection: AuthProtection::Public,
			guard_description: None,
			module_path: "app::views".to_string(),
			function_name: function_name.to_string(),
			docs: Some(docs),
		}
	}

	fn request_body_schema(
		operation: &InspectedOperation,
		content_type: &str,
	) -> Option<serde_json::Value> {
		let request_body = operation.operation.request_body.as_ref()?;
		let schema = request_body.content.get(content_type)?.schema.as_ref()?;
		Some(serde_json::to_value(schema).unwrap())
	}

	fn json(value: impl serde::Serialize) -> serde_json::Value {
		serde_json::to_value(value).unwrap()
	}

	#[rstest]
	#[case::uuid("/users/{<uuid:user_id>}/", "/users/{user_id}/")]
	#[case::int("/posts/{<int:id>}/", "/posts/{id}/")]
	#[case::str("/articles/{<str:slug>}/", "/articles/{slug}/")]
	#[case::plain("/articles/{slug}/", "/articles/{slug}/")]
	fn normalize_path_converts_django_parameters(#[case] path: &str, #[case] expected: &str) {
		// Arrange
		let inspector = EndpointInspector::new();

		// Act
		let normalized = inspector.normalize_path(path);

		// Assert
		assert_eq!(normalized, expected);
	}

	#[rstest]
	#[case::uuid("uuid", Type::String, Some(SchemaFormat::Custom("uuid".to_string())))]
	#[case::int("int", Type::Integer, None)]
	#[case::str("str", Type::String, None)]
	#[case::unknown("other", Type::String, None)]
	fn django_type_maps_to_openapi_type(
		#[case] django_type: &str,
		#[case] expected_type: Type,
		#[case] expected_format: Option<SchemaFormat>,
	) {
		// Arrange
		let inspector = EndpointInspector::new();

		// Act
		let (schema_type, format) = inspector.django_type_to_openapi(django_type);

		// Assert
		assert_eq!(json(schema_type), json(expected_type));
		assert_eq!(json(format), json(expected_format));
	}

	#[rstest]
	#[case::auth("my_project::apps::auth::views::register", "Auth")]
	#[case::profile("my_project::apps::profile::views::fetch_profile", "Profile")]
	#[case::fallback("my_project::some_module::function", "Default")]
	fn infer_tags_uses_app_module(#[case] module_path: &str, #[case] expected: &str) {
		// Arrange
		let inspector = EndpointInspector::new();

		// Act
		let tags = inspector.infer_tags(module_path);

		// Assert
		assert_eq!(tags, vec![expected.to_string()]);
	}

	#[rstest]
	#[case::function_name(None, "channel_message_create", "Channel Message Create")]
	#[case::keeps_acronyms(None, "get_HTTP_status", "Get HTTP Status")]
	#[case::unqualified_name(
		Some("api:threads:channel-message-create"),
		"create",
		"Channel Message Create"
	)]
	#[case::unnamespaced_name(Some("list_items"), "handler", "List Items")]
	#[case::skips_empty_words(None, "_private__handler", "Private Handler")]
	fn summary_is_title_case_of_name(
		#[case] name: Option<&str>,
		#[case] function_name: &str,
		#[case] expected: &str,
	) {
		// Arrange
		let endpoint = endpoint("GET", name, function_name, &EndpointDocs::EMPTY);

		// Act
		let summary = inferred_summary(&endpoint);

		// Assert
		assert_eq!(summary, expected);
	}

	#[rstest]
	#[case::qualified_name(
		Some("api:threads:channel-message-create"),
		"create",
		"api:threads:channel-message-create"
	)]
	#[case::function_name(None, "list_items", "list_items")]
	fn operation_id_is_resolved_name_or_function_name(
		#[case] name: Option<&str>,
		#[case] function_name: &str,
		#[case] expected: &str,
	) {
		// Arrange
		let endpoint = endpoint("GET", name, function_name, &EndpointDocs::EMPTY);

		// Act
		let operation_id = endpoint_operation_id(&endpoint);

		// Assert
		assert_eq!(operation_id, expected);
	}

	#[rstest]
	fn request_body_schemas_resolve_by_type() {
		// Arrange
		let inspector = EndpointInspector::new();
		let first = endpoint("POST", None, "create_first", &FIRST_DOCS);
		let second = endpoint("PUT", None, "update_second", &SECOND_DOCS);

		// Act
		let first = inspector.inspect(&first, "create_first", &[]).unwrap();
		let second = inspector.inspect(&second, "update_second", &[]).unwrap();

		// Assert
		assert_eq!(
			request_body_schema(&first, "application/json"),
			Some(json(first::Payload::schema()))
		);
		assert_eq!(
			request_body_schema(&second, "application/json"),
			Some(json(second::Payload::schema()))
		);
		assert_eq!(first.missing_schema, None);
		assert_eq!(second.missing_schema, None);
	}

	#[rstest]
	fn request_body_without_to_schema_uses_placeholder() {
		// Arrange
		let inspector = EndpointInspector::new();
		let endpoint = endpoint("POST", None, "submit", &UNDOCUMENTED_DOCS);

		// Act
		let operation = inspector.inspect(&endpoint, "submit", &[]).unwrap();

		// Assert
		assert_eq!(
			operation.missing_schema,
			Some(
				"alloc::vec::Vec<reinhardt_rest::openapi::endpoint_inspector::tests::Undocumented>"
			)
		);
		assert_eq!(
			request_body_schema(&operation, "application/x-www-form-urlencoded"),
			Some(serde_json::json!({
				"type": "object",
				"description": "Request body for Vec<Undocumented>"
			}))
		);
	}

	#[rstest]
	fn multipart_request_body_has_no_schema() {
		// Arrange
		let inspector = EndpointInspector::new();
		let endpoint = endpoint("POST", None, "upload", &MULTIPART_DOCS);

		// Act
		let operation = inspector.inspect(&endpoint, "upload", &[]).unwrap();

		// Assert
		let request_body = operation.operation.request_body.as_ref().unwrap();
		assert_eq!(
			request_body
				.content
				.get("multipart/form-data")
				.map(|content| content.schema.is_none()),
			Some(true)
		);
		assert_eq!(operation.missing_schema, None);
	}

	#[rstest]
	#[case::get("GET")]
	#[case::delete("DELETE")]
	fn bodyless_methods_have_no_request_body(#[case] method: &str) {
		// Arrange
		let inspector = EndpointInspector::new();
		let endpoint = endpoint(method, None, "read", &FIRST_DOCS);

		// Act
		let operation = inspector.inspect(&endpoint, "read", &[]).unwrap();

		// Assert
		assert!(operation.operation.request_body.is_none());
		assert_eq!(operation.missing_schema, None);
	}

	#[rstest]
	fn django_path_parameters_are_documented() {
		// Arrange
		let inspector = EndpointInspector::new();
		let mut endpoint = endpoint("GET", None, "detail", &EndpointDocs::EMPTY);
		endpoint.resolved_path = "/api/users/{<uuid:user_id>}/".to_string();

		// Act
		let operation = inspector.inspect(&endpoint, "detail", &[]).unwrap();

		// Assert
		assert_eq!(operation.path, "/api/users/{user_id}/");
		let parameters = operation.operation.parameters.unwrap();
		assert_eq!(parameters.len(), 1);
		assert_eq!(parameters[0].name, "user_id");
		assert_eq!(json(&parameters[0].parameter_in), serde_json::json!("path"));
	}

	#[rstest]
	#[case::get("GET", HttpMethod::Get)]
	#[case::post("POST", HttpMethod::Post)]
	#[case::put("PUT", HttpMethod::Put)]
	#[case::patch("PATCH", HttpMethod::Patch)]
	#[case::delete("DELETE", HttpMethod::Delete)]
	#[case::head("HEAD", HttpMethod::Head)]
	#[case::options("OPTIONS", HttpMethod::Options)]
	#[case::trace("TRACE", HttpMethod::Trace)]
	fn http_method_maps_known_methods(#[case] method: &str, #[case] expected: HttpMethod) {
		// Act
		let mapped = http_method(method).unwrap();

		// Assert
		assert_eq!(json(mapped), json(expected));
	}

	#[rstest]
	fn http_method_rejects_unknown_method() {
		// Act
		let error = http_method("CONNECT").err().map(|error| error.to_string());

		// Assert
		assert_eq!(
			error.as_deref(),
			Some("Inspector error: Unsupported HTTP method: CONNECT")
		);
	}

	static BEARER_ONLY: EndpointDocs = EndpointDocs::EMPTY.with_security(&["bearer"]);
	static UNDECLARED: EndpointDocs = EndpointDocs::EMPTY.with_security(&["oauth"]);

	#[rstest]
	#[case::public(AuthProtection::Public, &EndpointDocs::EMPTY, serde_json::json!([{}]))]
	#[case::protected_all(
		AuthProtection::Protected,
		&EndpointDocs::EMPTY,
		serde_json::json!([{"bearer": []}, {"cookie": []}])
	)]
	#[case::protected_named(
		AuthProtection::Protected,
		&BEARER_ONLY,
		serde_json::json!([{"bearer": []}])
	)]
	#[case::optional_all(
		AuthProtection::Optional,
		&EndpointDocs::EMPTY,
		serde_json::json!([{"bearer": []}, {"cookie": []}, {}])
	)]
	#[case::optional_named(
		AuthProtection::Optional,
		&BEARER_ONLY,
		serde_json::json!([{"bearer": []}, {}])
	)]
	#[case::none(AuthProtection::None, &EndpointDocs::EMPTY, serde_json::Value::Null)]
	fn security_follows_auth_and_declared_schemes(
		#[case] protection: AuthProtection,
		#[case] docs: &'static EndpointDocs,
		#[case] expected: serde_json::Value,
	) {
		// Arrange
		let inspector = EndpointInspector::new();
		let mut endpoint = endpoint("GET", None, "secured", docs);
		endpoint.auth_protection = protection;
		let declared = ["bearer".to_string(), "cookie".to_string()];

		// Act
		let operation = inspector.inspect(&endpoint, "secured", &declared).unwrap();
		let json = serde_json::to_value(&operation.operation).unwrap();

		// Assert
		assert_eq!(json["security"], expected);
	}

	#[rstest]
	#[case::protected(AuthProtection::Protected)]
	#[case::optional(AuthProtection::Optional)]
	fn without_declared_schemes_security_is_omitted(#[case] protection: AuthProtection) {
		// Arrange
		let inspector = EndpointInspector::new();
		let mut endpoint = endpoint("GET", None, "secured", &EndpointDocs::EMPTY);
		endpoint.auth_protection = protection;

		// Act
		let operation = inspector.inspect(&endpoint, "secured", &[]).unwrap();
		let json = serde_json::to_value(&operation.operation).unwrap();

		// Assert
		assert_eq!(json["security"], serde_json::Value::Null);
	}

	#[rstest]
	fn undeclared_security_scheme_fails() {
		// Arrange
		let inspector = EndpointInspector::new();
		let mut endpoint = endpoint("GET", None, "secured", &UNDECLARED);
		endpoint.auth_protection = AuthProtection::Protected;

		// Act
		let error = inspector
			.inspect(&endpoint, "secured", &["bearer".to_string()])
			.err();

		// Assert
		assert!(matches!(
			error,
			Some(SchemaError::UndeclaredSecurityScheme { ref scheme, ref route })
				if scheme == "oauth" && route == "GET /api/items/ (app::views::secured)"
		));
	}

	#[rstest]
	#[case::guarded(Some("HasPerm(read:items)"), serde_json::json!("HasPerm(read:items)"))]
	#[case::unguarded(None, serde_json::Value::Null)]
	fn guard_description_sets_x_guard_extension(
		#[case] guard: Option<&str>,
		#[case] expected: serde_json::Value,
	) {
		// Arrange
		let inspector = EndpointInspector::new();
		let mut endpoint = endpoint("GET", None, "guarded", &EndpointDocs::EMPTY);
		endpoint.guard_description = guard.map(str::to_string);

		// Act
		let operation = inspector.inspect(&endpoint, "guarded", &[]).unwrap();
		let json = serde_json::to_value(&operation.operation).unwrap();

		// Assert
		assert_eq!(json["x-guard"], expected);
	}

	fn declared_extensions() -> Vec<(&'static str, serde_json::Value)> {
		vec![("x-idempotent", serde_json::json!(true))]
	}

	static DECLARED_DOCS: EndpointDocs = EndpointDocs::EMPTY
		.with_summary("List threads")
		.with_description("Every readable thread.")
		.with_tags(&["Threads", "Reading"])
		.with_deprecated(true)
		.with_operation_id("listThreads")
		.with_external_docs(
			reinhardt_core::endpoint::ExternalDocs::new("https://docs.example.com")
				.with_description("Guide"),
		)
		.with_extensions(declared_extensions);

	#[rstest]
	fn declared_docs_reach_the_operation() {
		// Arrange
		let inspector = EndpointInspector::new();
		let mut endpoint = endpoint("GET", Some("thread-list"), "thread_list", &DECLARED_DOCS);
		endpoint.guard_description = Some("role=reader".to_string());

		// Act
		let inspected = inspector
			.inspect(&endpoint, endpoint_operation_id(&endpoint), &[])
			.unwrap();

		// Assert
		let json = json(&inspected.operation);
		assert_eq!(json["operationId"], "listThreads");
		assert_eq!(json["summary"], "List threads");
		assert_eq!(json["description"], "Every readable thread.");
		assert_eq!(json["tags"], serde_json::json!(["Threads", "Reading"]));
		assert_eq!(json["deprecated"], true);
		assert_eq!(
			json["externalDocs"],
			serde_json::json!({ "url": "https://docs.example.com", "description": "Guide" })
		);
		assert_eq!(json["x-idempotent"], true);
		assert_eq!(json["x-guard"], "role=reader");
	}
}
