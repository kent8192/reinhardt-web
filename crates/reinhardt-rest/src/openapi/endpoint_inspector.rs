//! Operation builder for documented endpoints.
//!
//! Builds the OpenAPI operation of each documented endpoint of a mounted
//! route topology. [`SchemaGenerator`](super::SchemaGenerator) passes the
//! endpoints in; see [`SchemaGenerator::add_operations`](super::SchemaGenerator::add_operations).

use super::SchemaError;
use regex::Regex;
use reinhardt_core::endpoint::{
	AuthProtection, EndpointDocs, ParameterDocs, ParameterLocation, ParameterShape,
	RequestBodyDocs, ResolvedEndpoint, ResponseDocs, TypeSchema,
};
use reinhardt_core::openapi_document::OperationDefaults;
use std::sync::{Arc, LazyLock};
use utoipa::openapi::{
	Deprecated, HttpMethod, RefOr, Response, ResponseBuilder,
	content::ContentBuilder,
	example::ExampleBuilder,
	extensions::Extensions,
	header::HeaderBuilder,
	path::{Operation, OperationBuilder, Parameter, ParameterBuilder, ParameterIn},
	request_body::{RequestBody, RequestBodyBuilder},
	schema::{ObjectBuilder, Schema, SchemaFormat, SchemaType, Type},
	security::SecurityRequirement,
};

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
	/// Types documented without a schema because they do not implement
	/// `ToSchema`.
	pub(crate) missing_schemas: Vec<&'static str>,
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

	/// Builds the operation of a documented endpoint, merged with the
	/// defaults of the routers it is mounted beneath, outermost first.
	///
	/// See [`OperationDefaults`] for the merge rules.
	pub(crate) fn inspect(
		&self,
		endpoint: &ResolvedEndpoint,
		defaults: &[Arc<OperationDefaults>],
		operation_id: &str,
		security_schemes: &[String],
	) -> Result<InspectedOperation, SchemaError> {
		let method = http_method(&endpoint.method)?;
		let (request_body, missing_body_schema) = self.create_request_body(endpoint);

		let docs = endpoint.docs.unwrap_or(&EndpointDocs::EMPTY);
		let (parameters, mut missing_schemas) = build_parameters(&endpoint.resolved_path, docs);
		missing_schemas.extend(missing_body_schema);
		let summary = docs
			.summary
			.map_or_else(|| inferred_summary(endpoint), str::to_string);
		let mut tags: Vec<String> = Vec::new();
		let declared_tags = defaults
			.iter()
			.flat_map(|level| level.declared_tags().iter().map(String::as_str))
			.chain(docs.tags.iter().copied());
		for tag in declared_tags {
			if !tags.iter().any(|existing| existing == tag) {
				tags.push(tag.to_string());
			}
		}
		if tags.is_empty() {
			tags = self.infer_tags(&endpoint.module_path);
		}
		let mut builder = OperationBuilder::new()
			.operation_id(Some(operation_id))
			.summary(Some(summary))
			.description(docs.description)
			.tags(Some(tags));
		if docs.deprecated || defaults.iter().any(|level| level.is_deprecated()) {
			builder = builder.deprecated(Some(Deprecated::True));
		}
		for parameter in parameters {
			builder = builder.parameter(parameter);
		}
		if let Some(request_body) = request_body {
			builder = builder.request_body(Some(request_body));
		}
		for (status, response) in
			build_responses_with_defaults(docs, defaults, &mut missing_schemas)
		{
			builder = builder.response(status, response);
		}
		builder = add_security(builder, endpoint, docs, defaults, security_schemes)?;
		let mut extensions = Extensions::default();
		if let Some(declared) = docs.extensions {
			for (key, value) in declared() {
				extensions.insert(key.to_string(), value);
			}
		}
		if let Some(guard) = &endpoint.guard_description {
			extensions.insert("x-guard".to_string(), serde_json::json!(guard));
		}
		if let Some(external_docs) = docs.external_docs {
			extensions.insert(
				"externalDocs".to_string(),
				super::generator::external_docs_value(external_docs.url, external_docs.description),
			);
		}
		if !extensions.is_empty() {
			builder = builder.extensions(Some(extensions));
		}

		let operation = builder.build();

		Ok(InspectedOperation {
			path: self.normalize_path(&endpoint.resolved_path),
			method,
			operation,
			missing_schemas,
		})
	}

	/// Normalize Django-style and catch-all path templates to OpenAPI format,
	/// preserving matchit escaped literal braces (`{{` / `}}`).
	///
	/// Converts patterns like:
	/// - `{<uuid:user_id>}` → `{user_id}`
	/// - `{<int:id>}` → `{id}`
	/// - `{<str:slug>}` → `{slug}`
	/// - `{*asset}` → `{asset}`
	fn normalize_path(&self, path: &str) -> String {
		let mut out = String::with_capacity(path.len());
		let bytes = path.as_bytes();
		let mut cursor = 0;
		while cursor < bytes.len() {
			if bytes[cursor] == b'{' {
				if bytes.get(cursor + 1) == Some(&b'{') {
					out.push_str("{{");
					cursor += 2;
					continue;
				}
				if let Some(rel_close) = path[cursor + 1..].find('}') {
					let close = cursor + 1 + rel_close;
					let inner = &path[cursor + 1..close];
					if let Some(placeholder) = parse_placeholder_inner(inner)
						&& placeholder.converter.is_some()
					{
						out.push('{');
						out.push_str(placeholder.name);
						out.push('}');
						cursor = close + 1;
						continue;
					}
				}
			} else if bytes[cursor] == b'}' && bytes.get(cursor + 1) == Some(&b'}') {
				out.push_str("}}");
				cursor += 2;
				continue;
			}
			let Some(ch) = path[cursor..].chars().next() else {
				break;
			};
			out.push(ch);
			cursor += ch.len_utf8();
		}
		out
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
/// Applicable schemes are the operation's `security` names, else those of the
/// innermost router defaults that name any, else every declared scheme. With
/// no applicable scheme, protected and optional operations emit no `security`
/// field. An operation name that is not declared fails generation; the
/// generator checks router defaults before inspection.
fn add_security(
	mut builder: OperationBuilder,
	endpoint: &ResolvedEndpoint,
	docs: &EndpointDocs,
	defaults: &[Arc<OperationDefaults>],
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
		None => match defaults
			.iter()
			.rev()
			.find_map(|level| level.declared_security().filter(|names| !names.is_empty()))
		{
			Some(names) => names.iter().map(String::as_str).collect(),
			None => security_schemes.iter().map(String::as_str).collect(),
		},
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
/// One placeholder of a mounted path.
struct Placeholder<'a> {
	name: &'a str,
	/// Converter of `{<converter:name>}`, such as `int` or `path` (also `Some("path")` for `{*name}`).
	converter: Option<&'a str>,
}

fn parse_placeholder_inner(inner: &str) -> Option<Placeholder<'_>> {
	if inner.is_empty() || inner.contains('{') {
		return None;
	}
	if let Some(angled) = inner.strip_prefix('<').and_then(|s| s.strip_suffix('>')) {
		let (converter, name) = angled.split_once(':')?;
		if converter.is_empty() || name.is_empty() || converter.contains('>') || name.contains('>')
		{
			return None;
		}
		return Some(Placeholder {
			name,
			converter: Some(converter),
		});
	}
	if inner.contains('<') || inner.contains('>') {
		return None;
	}
	if let Some(name) = inner.strip_prefix('*') {
		if name.is_empty() {
			return None;
		}
		return Some(Placeholder {
			name,
			converter: Some("path"),
		});
	}
	Some(Placeholder {
		name: inner,
		converter: None,
	})
}

/// Extract unescaped placeholders from `path`, skipping matchit's escaped
/// literal braces `{{` and `}}`.
fn path_placeholders(path: &str) -> Vec<Placeholder<'_>> {
	let mut placeholders = Vec::new();
	let bytes = path.as_bytes();
	let mut cursor = 0;
	while cursor < bytes.len() {
		if bytes[cursor] == b'{' {
			if bytes.get(cursor + 1) == Some(&b'{') {
				cursor += 2;
				continue;
			}
			if let Some(rel_close) = path[cursor + 1..].find('}') {
				let close = cursor + 1 + rel_close;
				let inner = &path[cursor + 1..close];
				if let Some(placeholder) = parse_placeholder_inner(inner) {
					placeholders.push(placeholder);
					cursor = close + 1;
					continue;
				}
			}
		} else if bytes[cursor] == b'}' && bytes.get(cursor + 1) == Some(&b'}') {
			cursor += 2;
			continue;
		}
		cursor += 1;
	}
	placeholders
}

/// Collect object properties and required flags from a `Schema::Object` or
/// recursively from a `Schema::AllOf` (emitted by `#[derive(Schema)]` for
/// structs with `#[serde(flatten)]` fields).
fn collect_object_fields(
	schema: &Schema,
	fields: &mut indexmap::IndexMap<String, (RefOr<Schema>, bool)>,
) {
	match schema {
		Schema::Object(object) => {
			for (name, property) in &object.properties {
				let is_required = object.required.contains(name);
				fields
					.entry(name.clone())
					.and_modify(|(existing_prop, existing_req)| {
						*existing_prop = property.clone();
						*existing_req |= is_required;
					})
					.or_insert_with(|| (property.clone(), is_required));
			}
		}
		Schema::AllOf(all_of) => {
			for item in &all_of.items {
				if let RefOr::T(inner) = item {
					collect_object_fields(inner, fields);
				}
			}
		}
		_ => {}
	}
}

/// Schema of a path placeholder that no extractor type describes, derived
/// from its converter. A placeholder without one is a string.
fn converter_schema(converter: Option<&str>) -> Schema {
	let (schema_type, format) = match converter.unwrap_or("str") {
		"int" | "i8" | "i16" | "i32" | "i64" | "u8" | "u16" | "u32" | "u64" => {
			(Type::Integer, None)
		}
		"f32" | "f64" => (Type::Number, None),
		"bool" => (Type::Boolean, None),
		format @ ("uuid" | "email" | "date") => (Type::String, Some(format)),
		_ => (Type::String, None),
	};
	let mut schema = ObjectBuilder::new().schema_type(schema_type);
	if let Some(format) = format {
		schema = schema.format(Some(SchemaFormat::Custom(format.to_string())));
	}
	Schema::Object(schema.build())
}

/// Resolve a type's schema, recording its name when it has none.
fn resolve_schema(schema: &TypeSchema, missing: &mut Vec<&'static str>) -> Option<Schema> {
	let resolved = schema
		.schema()
		.and_then(|schema| schema.downcast::<Schema>().ok())
		.map(|schema| *schema);
	if resolved.is_none() {
		missing.push(schema.type_name());
	}
	resolved
}

fn parameter_in(location: ParameterLocation) -> ParameterIn {
	match location {
		ParameterLocation::Path => ParameterIn::Path,
		ParameterLocation::Header => ParameterIn::Header,
		ParameterLocation::Cookie => ParameterIn::Cookie,
		_ => ParameterIn::Query,
	}
}

fn required(value: bool) -> utoipa::openapi::Required {
	if value {
		utoipa::openapi::Required::True
	} else {
		utoipa::openapi::Required::False
	}
}

/// Build one parameter, adding the values of a `#[param(...)]` attribute.
fn build_parameter(
	name: &str,
	location: ParameterIn,
	is_required: bool,
	schema: RefOr<Schema>,
	declared: Option<&ParameterDocs>,
) -> Parameter {
	// A field's own description and deprecation describe the parameter.
	let (field_description, field_deprecated) = match &schema {
		RefOr::T(Schema::Object(object)) => (
			object.description.clone(),
			matches!(object.deprecated, Some(Deprecated::True)),
		),
		_ => (None, false),
	};
	let description = declared
		.and_then(|declared| declared.description)
		.map(str::to_string)
		.or(field_description);
	let deprecated = field_deprecated || declared.is_some_and(|declared| declared.deprecated);
	let mut builder = ParameterBuilder::new()
		.name(name)
		.parameter_in(location)
		.required(required(is_required))
		.description(description)
		.schema(Some(schema));
	if deprecated {
		builder = builder.deprecated(Some(Deprecated::True));
	}
	let mut named_examples = serde_json::Map::new();
	if let Some(examples) = declared.and_then(|declared| declared.examples) {
		for (example_name, value) in examples() {
			match example_name {
				Some(example_name) => {
					named_examples.insert(
						example_name.to_string(),
						serde_json::json!({ "value": value }),
					);
				}
				None => builder = builder.example(Some(value)),
			}
		}
	}
	let mut parameter = builder.build();
	if !named_examples.is_empty() {
		// utoipa 5.5's `Parameter` has no `examples` field. Its extensions map is
		// flattened into the serialized parameter without a key check, so the
		// OpenAPI `examples` map is written through it. Replace this with the
		// field once utoipa's `Parameter` gains one.
		parameter
			.extensions
			.get_or_insert_with(Extensions::default)
			.insert(
				"examples".to_string(),
				serde_json::Value::Object(named_examples),
			);
	}
	parameter
}

/// Build the operation parameters of an endpoint.
///
/// Path parameters come first, one per placeholder of the mounted path in
/// order. Each takes its schema from the handler's path extractor when the
/// extractor type has one, and otherwise from the placeholder's converter.
/// The parameters of the other extractors follow in argument order. Returns
/// the types that have no schema as well.
fn build_parameters(path: &str, docs: &EndpointDocs) -> (Vec<Parameter>, Vec<&'static str>) {
	let placeholders = path_placeholders(path);
	let mut path_schemas: Vec<Option<RefOr<Schema>>> = vec![None; placeholders.len()];
	let mut path_declared: Vec<Option<&ParameterDocs>> = vec![None; placeholders.len()];
	let mut others = Vec::new();
	let mut missing = Vec::new();

	for declared in docs.parameters {
		match declared.shape {
			ParameterShape::PathValue(schema) => {
				// A scalar path value binds the handler's own path segment: the last one.
				let resolved = resolve_schema(&schema, &mut missing);
				if let Some(last) = placeholders.len().checked_sub(1) {
					path_declared[last] = Some(declared);
					path_schemas[last] = resolved.map(RefOr::T);
				}
			}
			ParameterShape::PathTuple(schemas) => {
				for (index, schema) in schemas.iter().enumerate() {
					let resolved = resolve_schema(schema, &mut missing);
					if let Some(slot) = path_schemas.get_mut(index) {
						*slot = resolved.map(RefOr::T);
					}
				}
			}
			ParameterShape::Fields(schema) => {
				let Some(resolved) = resolve_schema(&schema, &mut missing) else {
					continue;
				};
				let mut fields = indexmap::IndexMap::new();
				collect_object_fields(&resolved, &mut fields);
				if fields.is_empty() {
					continue;
				}
				if declared.location == ParameterLocation::Path {
					for (index, placeholder) in placeholders.iter().enumerate() {
						if let Some((property, _)) = fields.get(placeholder.name) {
							path_schemas[index] = Some(property.clone());
						}
					}
					continue;
				}
				for (name, (property, is_required)) in fields {
					others.push(build_parameter(
						&name,
						parameter_in(declared.location),
						is_required,
						property,
						None,
					));
				}
			}
			ParameterShape::Named {
				name,
				schema,
				required,
			} => {
				if !declared.include_in_schema {
					continue;
				}
				let Some(resolved) = resolve_schema(&schema, &mut missing) else {
					continue;
				};
				others.push(build_parameter(
					name,
					parameter_in(declared.location),
					required,
					RefOr::T(resolved),
					Some(declared),
				));
			}
			_ => {}
		}
	}

	let mut parameters: Vec<Parameter> = placeholders
		.iter()
		.zip(path_schemas)
		.zip(path_declared)
		.map(|((placeholder, schema), declared)| {
			let schema =
				schema.unwrap_or_else(|| RefOr::T(converter_schema(placeholder.converter)));
			let mut parameter =
				build_parameter(placeholder.name, ParameterIn::Path, true, schema, declared);
			if placeholder.converter == Some("path") {
				parameter
					.extensions
					.get_or_insert_with(Extensions::default)
					.insert(
						"x-reinhardt-catchall".to_string(),
						serde_json::Value::Bool(true),
					);
			}
			parameter
		})
		.collect();
	parameters.extend(others);
	(parameters, missing)
}

/// Builds the responses of an operation merged with router defaults.
///
/// The operation's explicit responses come first and win. When the operation
/// did not explicitly declare its success status or description, the innermost
/// router default response for that status supplies the description before the
/// inferred `"Successful response"` fallback is used, while preserving any
/// operation-declared body, headers, content type, or examples. Remaining
/// default responses follow in order of first declaration, outermost router
/// first, with inner routers overriding outer ones of the same status.
fn build_responses_with_defaults(
	docs: &EndpointDocs,
	defaults: &[Arc<OperationDefaults>],
	missing: &mut Vec<&'static str>,
) -> Vec<(String, Response)> {
	let mut inherited: indexmap::IndexMap<&str, &str> = indexmap::IndexMap::new();
	for response in defaults.iter().flat_map(|level| level.declared_responses()) {
		inherited.insert(&response.status, &response.description);
	}

	let success_status = docs.status_code.to_string();
	let merged = docs
		.responses
		.iter()
		.find(|response| response.status == success_status);

	let explicit_description = docs
		.response_description
		.or_else(|| merged.and_then(|response| response.description));
	let description = match explicit_description {
		Some(description) => description,
		None if !docs.status_code_explicit => inherited
			.get(success_status.as_str())
			.copied()
			.unwrap_or("Successful response"),
		None => "Successful response",
	};

	let mut success = ResponseDocs::new("");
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

	let mut responses = vec![(
		success_status.clone(),
		build_response_with_description(&success, description, missing),
	)];
	responses.extend(
		docs.responses
			.iter()
			.filter(|response| response.status != success_status)
			.map(|response| {
				(
					response.status.to_string(),
					build_response(response, missing),
				)
			}),
	);
	for (status, description) in inherited {
		if !responses.iter().any(|(declared, _)| declared == status) {
			responses.push((
				status.to_string(),
				ResponseBuilder::new().description(description).build(),
			));
		}
	}
	responses
}

/// Builds one OpenAPI response from its declaration.
fn build_response(declared: &ResponseDocs, missing: &mut Vec<&'static str>) -> Response {
	build_response_with_description(declared, declared.description.unwrap_or_default(), missing)
}

/// Builds a response with a resolved description, including runtime router defaults.
fn build_response_with_description(
	declared: &ResponseDocs,
	description: &str,
	missing: &mut Vec<&'static str>,
) -> Response {
	let mut response = ResponseBuilder::new().description(description);
	if declared.body.is_some() || declared.examples.is_some() || declared.content_type.is_some() {
		let mut content = ContentBuilder::new();
		if let Some(body) = declared.body {
			let schema = resolve_schema(&body, missing)
				.unwrap_or_else(|| placeholder_schema("Body", body.type_name()));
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

/// Schema documented for a body type without `ToSchema`.
///
/// It names the type and constrains nothing, since the shape of the type is
/// unknown: a `type: object` would wrongly reject an array or string body.
fn placeholder_schema(label: &str, type_name: &str) -> Schema {
	let short_name = MODULE_PATH.replace_all(type_name, "");
	Schema::Object(
		ObjectBuilder::new()
			.schema_type(SchemaType::AnyValue)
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
	fn owned_router_default_description_preserves_success_metadata_and_response_order() {
		use reinhardt_core::endpoint::HeaderDocs;

		fn schema() -> Option<Box<dyn std::any::Any>> {
			Some(Box::new(Schema::Object(
				ObjectBuilder::new().schema_type(Type::String).build(),
			)))
		}
		fn examples() -> Vec<(Option<&'static str>, serde_json::Value)> {
			vec![(Some("sample"), serde_json::json!("value"))]
		}
		static HEADERS: [HeaderDocs; 1] =
			[HeaderDocs::new("X-Request-Id").with_description("Request identifier")];
		static RESPONSES: [ResponseDocs; 2] = [
			ResponseDocs::new("200")
				.with_content_type("text/plain")
				.with_headers(&HEADERS)
				.with_examples(examples),
			ResponseDocs::new("409").with_description("Operation conflict"),
		];
		static DOCS: EndpointDocs = EndpointDocs::EMPTY
			.with_response(TypeSchema::new(std::any::type_name::<String>, schema))
			.with_responses(&RESPONSES);

		// Generate using runtime-owned descriptions, then drop the routers.
		let result = {
			let defaults = [
				Arc::new(
					OperationDefaults::new()
						.response(200, String::from("Outer success"))
						.response(404, String::from("Outer not found"))
						.response(409, String::from("Router conflict"))
						.response("5XX", String::from("Server error")),
				),
				Arc::new(
					OperationDefaults::new()
						.response(200, String::from("Inner success"))
						.response(404, String::from("Inner not found"))
						.response(401, String::from("Unauthorized")),
				),
			];
			let mut missing = Vec::new();
			let responses = build_responses_with_defaults(&DOCS, &defaults, &mut missing);
			assert!(missing.is_empty());
			responses
		};

		assert_eq!(
			result
				.iter()
				.map(|(status, _)| status.as_str())
				.collect::<Vec<_>>(),
			["200", "409", "404", "5XX", "401"]
		);
		assert_eq!(result[0].1.description, "Inner success");
		assert_eq!(result[1].1.description, "Operation conflict");
		assert_eq!(result[2].1.description, "Inner not found");
		let success = serde_json::to_value(&result[0].1).unwrap();
		assert_eq!(
			success["headers"]["X-Request-Id"]["description"],
			"Request identifier"
		);
		assert_eq!(success["content"]["text/plain"]["schema"]["type"], "string");
		assert_eq!(
			success["content"]["text/plain"]["examples"]["sample"]["value"],
			"value"
		);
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
	#[case::uuid(Some("uuid"), serde_json::json!({"type": "string", "format": "uuid"}))]
	#[case::int(Some("int"), serde_json::json!({"type": "integer"}))]
	#[case::signed(Some("i64"), serde_json::json!({"type": "integer"}))]
	#[case::float(Some("f64"), serde_json::json!({"type": "number"}))]
	#[case::boolean(Some("bool"), serde_json::json!({"type": "boolean"}))]
	#[case::date(Some("date"), serde_json::json!({"type": "string", "format": "date"}))]
	#[case::str(Some("str"), serde_json::json!({"type": "string"}))]
	#[case::plain(None, serde_json::json!({"type": "string"}))]
	fn converter_maps_to_openapi_schema(
		#[case] converter: Option<&str>,
		#[case] expected: serde_json::Value,
	) {
		// Act
		let schema = converter_schema(converter);

		// Assert
		assert_eq!(json(schema), expected);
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
		let first = inspector.inspect(&first, &[], "create_first", &[]).unwrap();
		let second = inspector
			.inspect(&second, &[], "update_second", &[])
			.unwrap();

		// Assert
		assert_eq!(
			request_body_schema(&first, "application/json"),
			Some(json(first::Payload::schema()))
		);
		assert_eq!(
			request_body_schema(&second, "application/json"),
			Some(json(second::Payload::schema()))
		);
		assert!(first.missing_schemas.is_empty());
		assert!(second.missing_schemas.is_empty());
	}

	#[rstest]
	fn request_body_without_to_schema_uses_placeholder() {
		// Arrange
		let inspector = EndpointInspector::new();
		let endpoint = endpoint("POST", None, "submit", &UNDOCUMENTED_DOCS);

		// Act
		let operation = inspector.inspect(&endpoint, &[], "submit", &[]).unwrap();

		// Assert
		assert_eq!(
			operation.missing_schemas,
			vec![
				"alloc::vec::Vec<reinhardt_rest::openapi::endpoint_inspector::tests::Undocumented>"
			]
		);
		assert_eq!(
			request_body_schema(&operation, "application/x-www-form-urlencoded"),
			Some(serde_json::json!({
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
		let operation = inspector.inspect(&endpoint, &[], "upload", &[]).unwrap();

		// Assert
		let request_body = operation.operation.request_body.as_ref().unwrap();
		assert_eq!(
			request_body
				.content
				.get("multipart/form-data")
				.map(|content| content.schema.is_none()),
			Some(true)
		);
		assert!(operation.missing_schemas.is_empty());
	}

	#[rstest]
	#[case::get("GET")]
	#[case::delete("DELETE")]
	fn bodyless_methods_have_no_request_body(#[case] method: &str) {
		// Arrange
		let inspector = EndpointInspector::new();
		let endpoint = endpoint(method, None, "read", &FIRST_DOCS);

		// Act
		let operation = inspector.inspect(&endpoint, &[], "read", &[]).unwrap();

		// Assert
		assert!(operation.operation.request_body.is_none());
		assert!(operation.missing_schemas.is_empty());
	}

	#[rstest]
	fn django_path_parameters_are_documented() {
		// Arrange
		let inspector = EndpointInspector::new();
		let mut endpoint = endpoint("GET", None, "detail", &EndpointDocs::EMPTY);
		endpoint.resolved_path = "/api/users/{<uuid:user_id>}/".to_string();

		// Act
		let operation = inspector.inspect(&endpoint, &[], "detail", &[]).unwrap();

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
		let operation = inspector
			.inspect(&endpoint, &[], "secured", &declared)
			.unwrap();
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
		let operation = inspector.inspect(&endpoint, &[], "secured", &[]).unwrap();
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
			.inspect(&endpoint, &[], "secured", &["bearer".to_string()])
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
		let operation = inspector.inspect(&endpoint, &[], "guarded", &[]).unwrap();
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
			.inspect(&endpoint, &[], endpoint_operation_id(&endpoint), &[])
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

	static LINK_ONLY_DOCS: EndpointDocs = EndpointDocs::EMPTY.with_external_docs(
		reinhardt_core::endpoint::ExternalDocs::new("https://docs.example.com"),
	);

	#[rstest]
	fn external_docs_without_description_omit_the_field() {
		// Arrange
		let inspector = EndpointInspector::new();
		let endpoint = endpoint("GET", Some("thread-list"), "thread_list", &LINK_ONLY_DOCS);

		// Act
		let inspected = inspector
			.inspect(&endpoint, &[], endpoint_operation_id(&endpoint), &[])
			.unwrap();

		// Assert
		assert_eq!(
			json(&inspected.operation)["externalDocs"],
			serde_json::json!({ "url": "https://docs.example.com" })
		);
	}

	mod parameters {
		use super::*;
		use utoipa::openapi::schema::{ObjectBuilder, Schema, Type};

		/// Query, header, and cookie fields: `page` is required, `q` is not.
		struct Page;

		impl ToSchema for Page {
			fn schema() -> Schema {
				Schema::Object(
					ObjectBuilder::new()
						.property(
							"page",
							ObjectBuilder::new()
								.schema_type(Type::Integer)
								.description(Some("Page number")),
						)
						.property("q", ObjectBuilder::new().schema_type(Type::String))
						.required("page")
						.build(),
				)
			}
		}

		/// Path fields named after the placeholders.
		struct ThreadPath;

		impl ToSchema for ThreadPath {
			fn schema() -> Schema {
				Schema::Object(
					ObjectBuilder::new()
						.property("org", ObjectBuilder::new().schema_type(Type::Integer))
						.property("id", ObjectBuilder::new().schema_type(Type::Boolean))
						.build(),
				)
			}
		}

		struct Undocumented;

		const PATH: &str = "/orgs/{org}/threads/{<int:id>}/";

		fn thread_id_examples() -> Vec<(Option<&'static str>, serde_json::Value)> {
			vec![(None, serde_json::json!(7))]
		}

		fn request_id_examples() -> Vec<(Option<&'static str>, serde_json::Value)> {
			vec![
				(Some("first"), serde_json::json!("a1")),
				(Some("second"), serde_json::json!("b2")),
			]
		}

		static PATH_TUPLE: [TypeSchema; 2] = [
			crate::__reinhardt_endpoint_schema!(String),
			crate::__reinhardt_endpoint_schema!(Undocumented),
		];

		fn operation(path: &str, parameters: &'static [ParameterDocs]) -> serde_json::Value {
			let docs = Box::leak(Box::new(EndpointDocs::EMPTY.with_parameters(parameters)));
			let mut endpoint = endpoint("GET", None, "show", docs);
			endpoint.resolved_path = path.to_string();
			let inspected = EndpointInspector::new()
				.inspect(&endpoint, &[], "show", &[])
				.unwrap();
			let mut operation = json(&inspected.operation);
			operation["missing"] = json(&inspected.missing_schemas);
			operation
		}

		#[rstest]
		fn placeholders_without_extractors_are_documented_from_the_template() {
			// Act
			let operation = operation(PATH, &[]);

			// Assert
			assert_eq!(
				operation["parameters"],
				serde_json::json!([
					{"name": "org", "in": "path", "required": true, "schema": {"type": "string"}},
					{"name": "id", "in": "path", "required": true, "schema": {"type": "integer"}},
				])
			);
		}

		#[rstest]
		fn scalar_path_describes_the_last_placeholder() {
			// Arrange
			static PARAMETERS: [ParameterDocs; 1] =
				[
					ParameterDocs::path(crate::__reinhardt_endpoint_schema!(u64))
						.with_description("Thread id")
						.with_examples(thread_id_examples)
						.with_deprecated(true),
				];

			// Act
			let operation = operation(PATH, &PARAMETERS);

			// Assert
			assert_eq!(
				operation["parameters"][0]["schema"],
				serde_json::json!({"type": "string"})
			);
			let id = &operation["parameters"][1];
			assert_eq!(id["name"], "id");
			assert_eq!(id["description"], "Thread id");
			assert_eq!(id["example"], 7);
			assert_eq!(id["deprecated"], true);
			assert_eq!(id["schema"]["type"], "integer");
		}

		#[rstest]
		fn tuple_path_follows_placeholder_order() {
			// Arrange
			static PARAMETERS: [ParameterDocs; 1] = [ParameterDocs::path_tuple(&PATH_TUPLE)];

			// Act
			let operation = operation(PATH, &PARAMETERS);

			// Assert
			assert_eq!(
				operation["parameters"][0]["schema"],
				serde_json::json!({"type": "string"})
			);
			// The second element has no schema, so the converter decides it.
			assert_eq!(
				operation["parameters"][1]["schema"],
				serde_json::json!({"type": "integer"})
			);
			assert_eq!(
				operation["missing"],
				serde_json::json!([
					"reinhardt_rest::openapi::endpoint_inspector::tests::parameters::Undocumented"
				])
			);
		}

		#[rstest]
		fn path_struct_fields_match_placeholders_by_name() {
			// Arrange
			static PARAMETERS: [ParameterDocs; 1] = [ParameterDocs::fields(
				ParameterLocation::Path,
				crate::__reinhardt_endpoint_schema!(ThreadPath),
			)];

			// Act
			let operation = operation(PATH, &PARAMETERS);

			// Assert
			assert_eq!(
				operation["parameters"][0]["schema"],
				serde_json::json!({"type": "integer"})
			);
			assert_eq!(
				operation["parameters"][1]["schema"],
				serde_json::json!({"type": "boolean"})
			);
		}

		#[rstest]
		#[case::query(ParameterLocation::Query, "query")]
		#[case::header(ParameterLocation::Header, "header")]
		#[case::cookie(ParameterLocation::Cookie, "cookie")]
		fn fields_become_one_parameter_each(
			#[case] location: ParameterLocation,
			#[case] expected_in: &str,
		) {
			// Arrange
			let parameters: &'static [ParameterDocs] =
				Box::leak(Box::new([ParameterDocs::fields(
					location,
					crate::__reinhardt_endpoint_schema!(Page),
				)]));

			// Act
			let operation = operation("/threads/", parameters);

			// Assert
			assert_eq!(
				operation["parameters"],
				serde_json::json!([
					{
						"name": "page",
						"in": expected_in,
						"required": true,
						"description": "Page number",
						"schema": {"type": "integer", "description": "Page number"},
					},
					{"name": "q", "in": expected_in, "required": false, "schema": {"type": "string"}},
				])
			);
		}

		#[rstest]
		fn named_parameters_carry_their_wire_name_and_examples() {
			// Arrange
			static PARAMETERS: [ParameterDocs; 2] = [
				ParameterDocs::named(
					ParameterLocation::Header,
					"X-Request-Id",
					crate::__reinhardt_endpoint_schema!(String),
				)
				.with_description("Correlation id")
				.with_examples(request_id_examples),
				ParameterDocs::named(
					ParameterLocation::Cookie,
					"sessionid",
					crate::__reinhardt_endpoint_schema!(String),
				)
				.optional(),
			];

			// Act
			let operation = operation("/threads/", &PARAMETERS);

			// Assert
			assert_eq!(
				operation["parameters"],
				serde_json::json!([
					{
						"name": "X-Request-Id",
						"in": "header",
						"required": true,
						"description": "Correlation id",
						"schema": {"type": "string"},
						"examples": {"first": {"value": "a1"}, "second": {"value": "b2"}},
					},
					{"name": "sessionid", "in": "cookie", "required": false, "schema": {"type": "string"}},
				])
			);
		}

		#[rstest]
		fn hidden_named_parameter_is_left_out() {
			// Arrange
			static PARAMETERS: [ParameterDocs; 1] = [ParameterDocs::named(
				ParameterLocation::Header,
				"X-Internal",
				crate::__reinhardt_endpoint_schema!(String),
			)
			.with_include_in_schema(false)];

			// Act
			let operation = operation("/threads/", &PARAMETERS);

			// Assert
			assert_eq!(operation.get("parameters"), None);
		}

		#[rstest]
		fn extractor_types_without_schema_emit_no_parameters() {
			// Arrange
			static PARAMETERS: [ParameterDocs; 2] = [
				ParameterDocs::fields(
					ParameterLocation::Query,
					crate::__reinhardt_endpoint_schema!(Undocumented),
				),
				ParameterDocs::named(
					ParameterLocation::Header,
					"X-Request-Id",
					crate::__reinhardt_endpoint_schema!(Undocumented),
				),
			];

			// Act
			let operation = operation("/threads/", &PARAMETERS);

			// Assert
			assert_eq!(operation.get("parameters"), None);
			assert_eq!(
				operation["missing"],
				serde_json::json!([
					"reinhardt_rest::openapi::endpoint_inspector::tests::parameters::Undocumented",
					"reinhardt_rest::openapi::endpoint_inspector::tests::parameters::Undocumented",
				])
			);
		}

		#[rstest]
		fn hidden_named_parameter_does_not_report_missing_schema() {
			// Arrange
			static PARAMETERS: [ParameterDocs; 1] = [ParameterDocs::named(
				ParameterLocation::Header,
				"X-Internal",
				crate::__reinhardt_endpoint_schema!(Undocumented),
			)
			.with_include_in_schema(false)];

			// Act
			let operation = operation("/threads/", &PARAMETERS);

			// Assert
			assert_eq!(operation.get("parameters"), None);
			assert_eq!(operation["missing"], serde_json::json!([]));
		}

		#[rstest]
		fn flattened_allof_fields_become_parameters_for_query_and_path() {
			use utoipa::openapi::schema::AllOfBuilder;

			struct FlattenedQuery;
			impl ToSchema for FlattenedQuery {
				fn schema() -> Schema {
					Schema::AllOf(
						AllOfBuilder::new()
							.item(RefOr::T(Schema::Object(
								ObjectBuilder::new()
									.property(
										"sort",
										ObjectBuilder::new().schema_type(Type::String),
									)
									.required("sort")
									.build(),
							)))
							.item(RefOr::T(Page::schema()))
							.build(),
					)
				}
			}

			struct FlattenedPath;
			impl ToSchema for FlattenedPath {
				fn schema() -> Schema {
					Schema::AllOf(
						AllOfBuilder::new()
							.item(RefOr::T(Schema::Object(
								ObjectBuilder::new()
									.property(
										"org",
										ObjectBuilder::new().schema_type(Type::Integer),
									)
									.build(),
							)))
							.item(RefOr::T(Schema::Object(
								ObjectBuilder::new()
									.property("id", ObjectBuilder::new().schema_type(Type::Boolean))
									.build(),
							)))
							.build(),
					)
				}
			}

			static QUERY_PARAMS: [ParameterDocs; 1] = [ParameterDocs::fields(
				ParameterLocation::Query,
				crate::__reinhardt_endpoint_schema!(FlattenedQuery),
			)];
			static PATH_PARAMS: [ParameterDocs; 1] = [ParameterDocs::fields(
				ParameterLocation::Path,
				crate::__reinhardt_endpoint_schema!(FlattenedPath),
			)];

			// Act
			let query_op = operation("/threads/", &QUERY_PARAMS);
			let path_op = operation(PATH, &PATH_PARAMS);

			// Assert
			assert_eq!(
				query_op["parameters"],
				serde_json::json!([
					{"name": "sort", "in": "query", "required": true, "schema": {"type": "string"}},
					{
						"name": "page",
						"in": "query",
						"required": true,
						"description": "Page number",
						"schema": {"type": "integer", "description": "Page number"},
					},
					{"name": "q", "in": "query", "required": false, "schema": {"type": "string"}},
				])
			);
			assert_eq!(
				path_op["parameters"][0]["schema"],
				serde_json::json!({"type": "integer"})
			);
			assert_eq!(
				path_op["parameters"][1]["schema"],
				serde_json::json!({"type": "boolean"})
			);
		}

		#[rstest]
		fn escaped_braces_are_ignored_in_placeholders_and_normalize_path() {
			// Arrange
			static PARAMETERS: [ParameterDocs; 1] = [ParameterDocs::path(
				crate::__reinhardt_endpoint_schema!(u64),
			)];
			let raw_path = "/items/{id}/{{literal}}/{{<int:not_a_param>}}/";

			// Act
			let op = operation(raw_path, &PARAMETERS);
			let normalized = EndpointInspector::new().normalize_path(raw_path);

			// Assert
			assert_eq!(normalized, raw_path);
			assert_eq!(
				op["parameters"],
				serde_json::json!([
					{"name": "id", "in": "path", "required": true, "schema": {"type": "integer"}}
				])
			);
		}

		#[rstest]
		fn content_type_only_responses_emit_empty_media_type_object() {
			// Arrange
			static RESPONSES: [ResponseDocs; 2] = [
				ResponseDocs::new("200").with_content_type("text/plain"),
				ResponseDocs::new("409")
					.with_description("Conflict")
					.with_content_type("application/problem+json"),
			];
			static DOCS: EndpointDocs = EndpointDocs::EMPTY.with_responses(&RESPONSES);
			let endpoint = endpoint("GET", Some("export"), "export", &DOCS);

			// Act
			let inspected = EndpointInspector::new()
				.inspect(&endpoint, &[], "export", &[])
				.unwrap();
			let op = json(&inspected.operation);

			// Assert
			assert_eq!(
				op["responses"]["200"]["content"],
				serde_json::json!({ "text/plain": {} })
			);
			assert_eq!(
				op["responses"]["409"]["content"],
				serde_json::json!({ "application/problem+json": {} })
			);
		}

		#[rstest]
		fn unavailable_response_body_schemas_are_recorded_in_missing_schemas() {
			// Arrange
			static EXTRA: [ResponseDocs; 1] = [ResponseDocs::new("409")
				.with_description("Conflict")
				.with_body(TypeSchema::unavailable::<Undocumented>())];
			static DOCS: EndpointDocs = EndpointDocs::EMPTY
				.with_response(TypeSchema::unavailable::<Undocumented>())
				.with_responses(&EXTRA);
			let endpoint = endpoint("GET", Some("items"), "items", &DOCS);

			// Act
			let inspected = EndpointInspector::new()
				.inspect(&endpoint, &[], "items", &[])
				.unwrap();

			// Assert
			assert_eq!(
				inspected.missing_schemas,
				vec![
					"reinhardt_rest::openapi::endpoint_inspector::tests::parameters::Undocumented",
					"reinhardt_rest::openapi::endpoint_inspector::tests::parameters::Undocumented",
				]
			);
		}
	}
}
