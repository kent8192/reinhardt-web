//! Checks of test responses against a generated OpenAPI document.
//!
//! Route options such as `status_code` and `responses` document a handler
//! without changing what it returns. [`OpenApiContract`](crate::openapi::OpenApiContract) catches drift
//! between the two: it finds the documented operation of a request and
//! checks that the received status, and optionally the body, are declared.
//!
//! Pass the document that the application serves, as JSON. It already
//! contains the operation's own responses merged with the defaults of the
//! routers it is mounted beneath.
//!
//! ```
//! use http::{HeaderMap, Method, StatusCode};
//! use reinhardt_testkit::openapi::OpenApiContract;
//! use reinhardt_testkit::response::TestResponse;
//! use serde_json::json;
//!
//! let contract = OpenApiContract::new(json!({
//!     "openapi": "3.1.0",
//!     "paths": {
//!         "/threads/{id}/": {
//!             "get": {
//!                 "operationId": "thread-detail",
//!                 "responses": {
//!                     "200": { "description": "Successful response" },
//!                     "4XX": { "description": "Client error" }
//!                 }
//!             }
//!         }
//!     }
//! }));
//!
//! let not_found = TestResponse::with_body(StatusCode::NOT_FOUND, HeaderMap::new(), Default::default());
//! assert!(contract.check(&Method::GET, "/threads/7/", &not_found).is_ok());
//!
//! let failed = TestResponse::with_body(StatusCode::INTERNAL_SERVER_ERROR, HeaderMap::new(), Default::default());
//! assert_eq!(
//!     contract.check(&Method::GET, "/threads/7/", &failed).unwrap_err().to_string(),
//!     "GET /threads/{id}/ (operationId `thread-detail`) returned status 500, which it does \
//!      not declare; declared: 200, 4XX",
//! );
//! ```

use crate::response::{RecordedRequest, TestResponse};
use http::Method;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, LazyLock, Mutex};

const MAX_RECORDED_NETWORK_ROUTES: usize = 2048;

struct NetworkRouteRegistry {
	entries: HashMap<String, String>,
	order: VecDeque<String>,
}

static NETWORK_MATCHED_ROUTES: LazyLock<Mutex<NetworkRouteRegistry>> = LazyLock::new(|| {
	Mutex::new(NetworkRouteRegistry {
		entries: HashMap::new(),
		order: VecDeque::new(),
	})
});

pub(crate) fn record_network_matched_route(request_id: String, template: String) {
	let mut registry = NETWORK_MATCHED_ROUTES
		.lock()
		.unwrap_or_else(|e| e.into_inner());
	if registry
		.entries
		.insert(request_id.clone(), template)
		.is_none()
	{
		registry.order.push_back(request_id);
		while registry.order.len() > MAX_RECORDED_NETWORK_ROUTES {
			if let Some(oldest) = registry.order.pop_front() {
				registry.entries.remove(&oldest);
			}
		}
	}
}

pub(crate) fn take_network_matched_route(request_id: &str) -> Option<String> {
	let mut registry = NETWORK_MATCHED_ROUTES
		.lock()
		.unwrap_or_else(|e| e.into_inner());
	registry.entries.remove(request_id)
}

/// Wraps a test-server handler so each handled request's canonical
/// matched route template is correlated with its `x-request-id` for
/// network `APIClient` OpenAPI contract assertions without modifying
/// HTTP response headers or bodies.
pub(crate) struct RouteRecordingHandler {
	inner: Arc<dyn reinhardt_http::Handler>,
}

impl RouteRecordingHandler {
	pub(crate) fn wrap(
		inner: Arc<dyn reinhardt_http::Handler>,
	) -> Arc<dyn reinhardt_http::Handler> {
		Arc::new(Self { inner })
	}
}

#[async_trait::async_trait]
impl reinhardt_http::Handler for RouteRecordingHandler {
	async fn handle(
		&self,
		request: reinhardt_http::Request,
	) -> reinhardt_http::Result<reinhardt_http::Response> {
		let request_id = request.request_id().map(|id| id.as_str().to_owned());
		let route_handle = request.matched_route_handle();
		let result = self.inner.handle(request).await;
		if let (Some(request_id), Some(route_handle)) = (request_id, route_handle) {
			let template = route_handle
				.lock()
				.unwrap_or_else(|e| e.into_inner())
				.as_deref()
				.map(str::to_owned);
			if let Some(template) = template {
				record_network_matched_route(request_id, template);
			}
		}
		result
	}
}

/// The operations and responses of an OpenAPI document, for checking test
/// responses.
///
/// Built from the document as JSON, for example the body served at
/// `/api/openapi.json` by `OpenApiRouter`, or a serialized
/// `SchemaGenerator::generate()` result.
#[derive(Clone, Debug)]
pub struct OpenApiContract {
	document: Value,
	validate_bodies: bool,
}

/// A response that its OpenAPI document does not declare.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ContractViolation {
	/// No documented operation matches the request's method and path.
	#[error("no documented operation matches {method} {path}")]
	UndocumentedOperation {
		/// Request method.
		method: String,
		/// Request path, without the query.
		path: String,
	},

	/// The operation declares neither the received status, a range that
	/// contains it, nor `default`.
	#[error(
		"{operation} returned status {status}, which it does not declare; declared: {}",
		.declared.join(", ")
	)]
	UndeclaredStatus {
		/// The operation, as `METHOD template (operationId)`.
		operation: String,
		/// The received status.
		status: u16,
		/// The declared response keys, in sorted order.
		declared: Vec<String>,
	},

	/// The response for the received status declares content, but has no
	/// valid `Content-Type` header.
	#[error(
		"{operation} returned status {status} without a valid `Content-Type` header; \
		 declared: {}",
		.declared.join(", ")
	)]
	MissingContentType {
		/// The operation, as `METHOD template (operationId)`.
		operation: String,
		/// The received status.
		status: u16,
		/// The declared media types.
		declared: Vec<String>,
	},

	/// The response for the received status declares content, but not of
	/// the received media type.
	#[error(
		"{operation} returned status {status} as `{content_type}`, which the response does \
		 not declare; declared: {}",
		.declared.join(", ")
	)]
	UndeclaredContentType {
		/// The operation, as `METHOD template (operationId)`.
		operation: String,
		/// The received status.
		status: u16,
		/// The received media type, without parameters.
		content_type: String,
		/// The declared media types.
		declared: Vec<String>,
	},

	/// The body does not validate against the declared schema.
	#[error(
		"{operation} returned a status {status} body that does not match its declared schema: {}",
		.errors.join("; ")
	)]
	InvalidBody {
		/// The operation, as `METHOD template (operationId)`.
		operation: String,
		/// The received status.
		status: u16,
		/// Validation errors, each with the location in the body.
		errors: Vec<String>,
	},
}

/// The documented operation that a request matched.
struct MatchedOperation<'a> {
	template: &'a str,
	operation: &'a Map<String, Value>,
}

impl OpenApiContract {
	/// A contract that checks statuses against `document`.
	pub fn new(document: Value) -> Self {
		Self {
			document,
			validate_bodies: false,
		}
	}

	/// Also validate JSON bodies against the schema declared for the
	/// received status and media type.
	///
	/// Schemas are validated as JSON Schema 2020-12, the dialect of
	/// OpenAPI 3.1, which Reinhardt generates. Local `#/components/...`
	/// references resolve against the document; external references are
	/// rejected. Responses that declare no content or no schema,
	/// intentionally bodyless responses (`HEAD`, `1xx`, `204`, `304`), and
	/// non-JSON media types are not validated. A body-bearing response whose
	/// declared operation includes content must carry a matching
	/// `Content-Type` header and, for JSON media types with a schema, a
	/// valid JSON body (including rejecting an empty body).
	pub fn validate_bodies(mut self) -> Self {
		self.validate_bodies = true;
		self
	}

	/// Checks `response` to a `method` request for `path` against the
	/// document.
	///
	/// The operation is the one whose path template matches `path`, without
	/// its query; a literal segment matches before a `{placeholder}`. The
	/// status is declared when the operation's `responses` contain it, its
	/// range such as `4XX`, or `default`.
	///
	/// # Errors
	///
	/// Returns the [`ContractViolation`] that `response` commits.
	pub fn check(
		&self,
		method: &Method,
		path: &str,
		response: &TestResponse,
	) -> Result<(), ContractViolation> {
		let path = request_path(path);
		let matched_template = match response.recorded_request() {
			Some(RecordedRequest::Exact {
				method: recorded_method,
				path: recorded_path,
				matched_template: Some(template),
			}) if recorded_method == method && request_path(recorded_path) == path => {
				Some(template.as_str())
			}
			_ => None,
		};
		let matched = match matched_template {
			Some(template) => self.find_operation_by_template(method, template),
			None => self.find_operation(method, path),
		}
		.ok_or_else(|| ContractViolation::UndocumentedOperation {
			method: method.to_string(),
			path: path.to_string(),
		})?;
		let operation = describe_operation(method, &matched);
		let status = response.status_code();
		let responses = matched
			.operation
			.get("responses")
			.and_then(Value::as_object);
		let declared = responses.and_then(|responses| declared_response(responses, status));
		let Some(declared) = declared else {
			return Err(ContractViolation::UndeclaredStatus {
				operation,
				status,
				declared: responses
					.map(|responses| responses.keys().cloned().collect())
					.unwrap_or_default(),
			});
		};
		if self.validate_bodies {
			self.check_body(method, &operation, status, declared, response)?;
		}
		Ok(())
	}

	fn find_operation_by_template(
		&self,
		method: &Method,
		matched_template: &str,
	) -> Option<MatchedOperation<'_>> {
		let method = method.as_str().to_ascii_lowercase();
		let paths = self.document.get("paths")?.as_object()?;
		let (normalized, matched_catchall) = normalize_route_template(matched_template);

		if let Some((template, item)) = paths.get_key_value(&normalized) {
			let resolved_item = resolve_local_ref(&self.document, item).ok()?.as_object()?;
			let operation = resolved_item.get(&method)?.as_object()?;
			return Some(MatchedOperation {
				template,
				operation,
			});
		}

		// Fall back to structural template matching (ignoring parameter names)
		// for hand-written documents whose placeholder names differ from the
		// router's, without ever confusing a parameterized template with a
		// literal route such as `/users/me/`.
		paths.iter().find_map(|(template, item)| {
			let resolved_item = resolve_local_ref(&self.document, item).ok()?.as_object()?;
			let operation = resolved_item.get(&method)?.as_object()?;
			let catchall_params = catchall_path_params(&self.document, resolved_item, operation);
			templates_structurally_equal(&normalized, matched_catchall, template, &catchall_params)
				.then_some(MatchedOperation {
					template,
					operation,
				})
		})
	}

	fn find_operation(&self, method: &Method, path: &str) -> Option<MatchedOperation<'_>> {
		self.match_operation_exact(method, path).or_else(|| {
			let fallback = alternate_trailing_slash(path)?;
			self.match_operation_exact(method, &fallback)
		})
	}

	fn match_operation_exact(&self, method: &Method, path: &str) -> Option<MatchedOperation<'_>> {
		let method = method.as_str().to_ascii_lowercase();
		self.document
			.get("paths")?
			.as_object()?
			.iter()
			.filter_map(|(template, item)| {
				let resolved_item = resolve_local_ref(&self.document, item).ok()?.as_object()?;
				let operation = resolved_item.get(&method)?.as_object()?;
				let catchall_params =
					catchall_path_params(&self.document, resolved_item, operation);
				let priority = template_priority(template, path, &catchall_params)?;
				Some((
					priority,
					MatchedOperation {
						template,
						operation,
					},
				))
			})
			.max_by(|(left, _), (right, _)| left.cmp(right))
			.map(|(_, matched)| matched)
	}

	fn check_body(
		&self,
		method: &Method,
		operation: &str,
		status: u16,
		declared: &Value,
		response: &TestResponse,
	) -> Result<(), ContractViolation> {
		let invalid = |errors: Vec<String>| ContractViolation::InvalidBody {
			operation: operation.to_string(),
			status,
			errors,
		};
		if is_bodyless_response(method, status) && response.body().is_empty() {
			return Ok(());
		}
		let declared =
			resolve_local_ref(&self.document, declared).map_err(|error| invalid(vec![error]))?;
		let Some(content) = declared.get("content").and_then(Value::as_object) else {
			return Ok(());
		};
		if content.is_empty() {
			return Ok(());
		}
		let Some(content_type) = response
			.content_type()
			.map(str::trim)
			.filter(|value| !value.is_empty())
		else {
			return Err(ContractViolation::MissingContentType {
				operation: operation.to_string(),
				status,
				declared: content.keys().cloned().collect(),
			});
		};
		let media_type = normalize_media_type(content_type);
		let Some(media) = declared_media_type(content, &media_type) else {
			return Err(ContractViolation::UndeclaredContentType {
				operation: operation.to_string(),
				status,
				content_type: media_type,
				declared: content.keys().cloned().collect(),
			});
		};
		let Some(schema) = media.get("schema") else {
			return Ok(());
		};
		if !is_json(&media_type) {
			return Ok(());
		}
		let body: Value = serde_json::from_slice(response.body())
			.map_err(|error| invalid(vec![format!("the body is not JSON: {error}")]))?;
		// References such as `#/components/schemas/Thread` resolve against
		// the root of the validated schema, so the root carries the
		// document's components next to the declared schema.
		let root = serde_json::json!({
			"components": self.document.get("components").cloned().unwrap_or(Value::Null),
			"allOf": [schema],
		});
		let validator = jsonschema::draft202012::options()
			.with_retriever(NoExternalReferences)
			.build(&root)
			.map_err(|error| invalid(vec![format!("the declared schema is invalid: {error}")]))?;
		let errors: Vec<String> = validator
			.iter_errors(&body)
			.map(|error| {
				format!(
					"{}: {error}",
					display_location(&error.instance_path.to_string())
				)
			})
			.collect();
		if errors.is_empty() {
			Ok(())
		} else {
			Err(invalid(errors))
		}
	}
}

/// Rejects every external schema `$ref` even when Cargo feature unification
/// enables `jsonschema`'s `resolve-http` or `resolve-file` features elsewhere
/// in the workspace.
struct NoExternalReferences;

impl jsonschema::Retrieve for NoExternalReferences {
	fn retrieve(
		&self,
		uri: &jsonschema::Uri<&str>,
	) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
		Err(format!(
			"external schema reference `{}` is not allowed",
			uri.as_str()
		)
		.into())
	}
}

impl TestResponse {
	/// Asserts that the OpenAPI document declares this response to the
	/// request that produced it.
	///
	/// See [`OpenApiContract::check`] for the matching rules.
	///
	/// # Panics
	///
	/// Panics with the [`ContractViolation`] message when the response is
	/// not declared, when the response was not received through `APIClient`,
	/// or when a non-`GET`/`HEAD` network request followed redirects so its
	/// final method is ambiguous; check such a response with
	/// [`OpenApiContract::check`] instead.
	pub fn assert_documented(&self, contract: &OpenApiContract) -> &Self {
		let (method, path) = match self.recorded_request() {
			Some(RecordedRequest::Exact { method, path, .. }) => (method, path.as_str()),
			Some(RecordedRequest::RedirectedNonIdempotent) => {
				panic!(
					"the response followed a redirect for a non-GET/HEAD request, so its final \
					 HTTP method is ambiguous; configure RedirectPolicy::Never or check it with \
					 OpenApiContract::check and the final method and path"
				);
			}
			None => {
				panic!(
					"the response does not record its request; check it with \
					 OpenApiContract::check and the request method and path"
				);
			}
		};
		if let Err(violation) = contract.check(method, path, self) {
			panic!("{violation}");
		}
		self
	}
}

/// Resolve a chain of local JSON Pointer `$ref`s within `document`.
fn resolve_local_ref<'a>(document: &'a Value, mut value: &'a Value) -> Result<&'a Value, String> {
	for _ in 0..16 {
		let Some(reference) = value.get("$ref").and_then(Value::as_str) else {
			return Ok(value);
		};
		let Some(pointer) = reference.strip_prefix('#') else {
			return Err(format!("external reference `{reference}` is not allowed"));
		};
		value = document
			.pointer(pointer)
			.ok_or_else(|| format!("unresolved reference `{reference}`"))?;
	}
	Err("cyclic `$ref` in OpenAPI document".to_string())
}

/// Collect path parameter names marked with `x-reinhardt-catchall: true` on
/// either the Path Item or the Operation.
fn catchall_path_params<'a>(
	document: &'a Value,
	path_item: &'a Map<String, Value>,
	operation: &'a Map<String, Value>,
) -> HashSet<&'a str> {
	let mut names = HashSet::new();
	for container in [path_item, operation] {
		let Some(params) = container.get("parameters").and_then(Value::as_array) else {
			continue;
		};
		for param in params {
			let Ok(resolved) = resolve_local_ref(document, param) else {
				continue;
			};
			if resolved.get("in").and_then(Value::as_str) == Some("path")
				&& resolved
					.get("x-reinhardt-catchall")
					.and_then(Value::as_bool)
					== Some(true)
				&& let Some(name) = resolved.get("name").and_then(Value::as_str)
			{
				names.insert(name);
			}
		}
	}
	names
}

/// The path of a request target: without scheme, authority, query, or
/// fragment.
fn request_path(target: &str) -> &str {
	let without_query = target.split(['?', '#']).next().unwrap_or_default();
	match without_query.find("://") {
		Some(scheme_end) if is_uri_scheme(&without_query[..scheme_end]) => {
			let rest = &without_query[scheme_end + 3..];
			rest.find('/').map_or("/", |path_start| &rest[path_start..])
		}
		_ => without_query,
	}
}

fn is_uri_scheme(candidate: &str) -> bool {
	let mut bytes = candidate.bytes();
	matches!(bytes.next(), Some(b) if b.is_ascii_alphabetic())
		&& bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum SegmentPriority {
	CatchAll,
	Param,
	Affix(usize),
	Literal,
}

#[derive(Clone, Copy, Debug)]
enum SegmentPart<'a> {
	Literal(&'a str),
	Param(&'a str),
}

fn parse_segment(segment: &str) -> Vec<SegmentPart<'_>> {
	let mut parts = Vec::new();
	let mut lit_start = 0;
	let mut cursor = 0;
	let bytes = segment.as_bytes();
	while cursor < bytes.len() {
		if bytes[cursor] == b'{' {
			if bytes.get(cursor + 1) == Some(&b'{') {
				cursor += 2;
				continue;
			}
			if let Some(rel_close) = segment[cursor + 1..].find('}') {
				let close = cursor + 1 + rel_close;
				let name = &segment[cursor + 1..close];
				if !name.is_empty() && !name.contains('{') {
					if cursor > lit_start {
						parts.push(SegmentPart::Literal(&segment[lit_start..cursor]));
					}
					parts.push(SegmentPart::Param(name));
					cursor = close + 1;
					lit_start = cursor;
					continue;
				}
			}
		} else if bytes[cursor] == b'}' && bytes.get(cursor + 1) == Some(&b'}') {
			cursor += 2;
			continue;
		}
		cursor += 1;
	}
	if lit_start < bytes.len() {
		parts.push(SegmentPart::Literal(&segment[lit_start..]));
	}
	parts
}

/// Normalize router route templates (`{*asset}`, `{<int:id>}`, `{<path:asset>}`)
/// to OpenAPI path template syntax (`{asset}`, `{id}`), while reporting whether
/// the final segment is a catch-all placeholder.
fn normalize_route_template(template: &str) -> (String, bool) {
	let mut out = String::with_capacity(template.len());
	let mut is_catchall = false;
	let bytes = template.as_bytes();
	let mut cursor = 0;
	while cursor < bytes.len() {
		if bytes[cursor] == b'{' {
			if bytes.get(cursor + 1) == Some(&b'{') {
				out.push_str("{{");
				cursor += 2;
				continue;
			}
			if let Some(rel_close) = template[cursor + 1..].find('}') {
				let close = cursor + 1 + rel_close;
				let inner = &template[cursor + 1..close];
				if !inner.is_empty() && !inner.contains('{') {
					let at_end = close + 1 == bytes.len();
					if let Some(name) = inner.strip_prefix('*') {
						out.push('{');
						out.push_str(name);
						out.push('}');
						if at_end {
							is_catchall = true;
						}
					} else if let Some(angled) =
						inner.strip_prefix('<').and_then(|s| s.strip_suffix('>'))
						&& let Some((converter, name)) = angled.split_once(':')
					{
						out.push('{');
						out.push_str(name);
						out.push('}');
						if converter == "path" && at_end {
							is_catchall = true;
						}
					} else {
						out.push_str(&template[cursor..=close]);
					}
					cursor = close + 1;
					continue;
				}
			}
		} else if bytes[cursor] == b'}' && bytes.get(cursor + 1) == Some(&b'}') {
			out.push_str("}}");
			cursor += 2;
			continue;
		}
		let Some(ch) = template[cursor..].chars().next() else {
			break;
		};
		out.push(ch);
		cursor += ch.len_utf8();
	}
	(out, is_catchall)
}

fn template_is_catchall(template_segments: &[&str], catchall_params: &HashSet<&str>) -> bool {
	let last_parts = template_segments.last().map(|seg| parse_segment(seg));
	matches!(
		last_parts.as_deref(),
		Some([SegmentPart::Param(name)])
			if name.starts_with('*') || catchall_params.contains(name)
	)
}

fn templates_structurally_equal(
	matched: &str,
	matched_catchall: bool,
	candidate: &str,
	candidate_catchalls: &HashSet<&str>,
) -> bool {
	let matched_segments: Vec<&str> = matched.split('/').collect();
	let candidate_segments: Vec<&str> = candidate.split('/').collect();
	if matched_segments.len() != candidate_segments.len() {
		return false;
	}
	let candidate_catchall = template_is_catchall(&candidate_segments, candidate_catchalls);
	if matched_catchall != candidate_catchall {
		return false;
	}
	matched_segments
		.iter()
		.zip(&candidate_segments)
		.all(|(m_seg, c_seg)| {
			let m_parts = parse_segment(m_seg);
			let c_parts = parse_segment(c_seg);
			m_parts.len() == c_parts.len()
				&& m_parts.iter().zip(&c_parts).all(|pair| match pair {
					(SegmentPart::Literal(a), SegmentPart::Literal(b)) => a == b,
					(SegmentPart::Param(_), SegmentPart::Param(_)) => true,
					_ => false,
				})
		})
}

/// Alternate trailing-slash form matching `ServerRouter`'s Django-style
/// fallback (`dispatch.rs`).
fn alternate_trailing_slash(path: &str) -> Option<String> {
	if path.ends_with('/') {
		let trimmed = path.trim_end_matches('/');
		let fallback = if trimmed.is_empty() { "/" } else { trimmed };
		(fallback != path).then(|| fallback.to_string())
	} else {
		Some(format!("{path}/"))
	}
}

fn match_parts(parts: &[SegmentPart<'_>], actual: &str) -> bool {
	match parts {
		[] => actual.is_empty(),
		[SegmentPart::Literal(lit), rest @ ..] => actual
			.strip_prefix(lit)
			.is_some_and(|rem| match_parts(rest, rem)),
		[SegmentPart::Param(_)] => !actual.is_empty(),
		[SegmentPart::Param(_), rest @ ..] => {
			for (idx, _) in actual.char_indices().skip(1) {
				if match_parts(rest, &actual[idx..]) {
					return true;
				}
			}
			false
		}
	}
}

fn match_segment(parts: &[SegmentPart<'_>], actual: &str) -> Option<SegmentPriority> {
	match parts {
		[] => actual.is_empty().then_some(SegmentPriority::Literal),
		[SegmentPart::Literal(lit)] => (*lit == actual).then_some(SegmentPriority::Literal),
		[SegmentPart::Param(_)] => (!actual.is_empty()).then_some(SegmentPriority::Param),
		_ => {
			if !match_parts(parts, actual) {
				return None;
			}
			let literal_len = parts
				.iter()
				.filter_map(|part| match part {
					SegmentPart::Literal(lit) => Some(lit.len()),
					SegmentPart::Param(_) => None,
				})
				.sum();
			Some(SegmentPriority::Affix(literal_len))
		}
	}
}

/// Segment-by-segment routing priority of `template` when it matches `path`,
/// mirroring `matchit`'s left-to-right specificity order.
fn template_priority(
	template: &str,
	path: &str,
	catchall_params: &HashSet<&str>,
) -> Option<Vec<SegmentPriority>> {
	let template_segments: Vec<&str> = template.split('/').collect();
	let path_segments: Vec<&str> = path.split('/').collect();

	let is_catchall = template_is_catchall(&template_segments, catchall_params);

	if is_catchall {
		let prefix_len = template_segments.len() - 1;
		if path_segments.len() < template_segments.len() {
			return None;
		}
		let mut priorities = Vec::with_capacity(template_segments.len());
		for (expected, actual) in template_segments[..prefix_len]
			.iter()
			.zip(&path_segments[..prefix_len])
		{
			let parts = parse_segment(expected);
			priorities.push(match_segment(&parts, actual)?);
		}
		let tail_non_empty = path_segments[prefix_len..]
			.iter()
			.any(|segment| !segment.is_empty())
			|| path_segments.len() > template_segments.len();
		if !tail_non_empty {
			return None;
		}
		priorities.push(SegmentPriority::CatchAll);
		return Some(priorities);
	}

	if template_segments.len() != path_segments.len() {
		return None;
	}
	let mut priorities = Vec::with_capacity(template_segments.len());
	for (expected, actual) in template_segments.iter().zip(&path_segments) {
		let parts = parse_segment(expected);
		priorities.push(match_segment(&parts, actual)?);
	}
	Some(priorities)
}

fn normalize_media_type(raw: &str) -> String {
	raw.split(';')
		.next()
		.unwrap_or_default()
		.trim()
		.to_ascii_lowercase()
}

/// Select the most specific declared media type matching `actual`: exact match,
/// then `type/*`, then `*/*` (OpenAPI 3.1 Response Object rules).
fn declared_media_type<'a>(content: &'a Map<String, Value>, actual: &str) -> Option<&'a Value> {
	let mut type_range = None;
	let mut any_range = None;
	let type_wildcard = actual.split_once('/').map(|(ty, _)| format!("{ty}/*"));
	for (key, media) in content {
		let normalized = normalize_media_type(key);
		if normalized == actual {
			return Some(media);
		}
		if type_range.is_none() && type_wildcard.as_deref() == Some(normalized.as_str()) {
			type_range = Some(media);
		} else if any_range.is_none() && normalized == "*/*" {
			any_range = Some(media);
		}
	}
	type_range.or(any_range)
}

/// The declared response for `status`: the exact status, then its range,
/// then `default`.
fn declared_response(responses: &Map<String, Value>, status: u16) -> Option<&Value> {
	responses
		.get(&status.to_string())
		.or_else(|| responses.get(&format!("{}XX", status / 100)))
		.or_else(|| responses.get("default"))
}

fn describe_operation(method: &Method, matched: &MatchedOperation<'_>) -> String {
	match matched.operation.get("operationId").and_then(Value::as_str) {
		Some(operation_id) => format!(
			"{method} {} (operationId `{operation_id}`)",
			matched.template
		),
		None => format!("{method} {}", matched.template),
	}
}

fn is_bodyless_response(method: &Method, status: u16) -> bool {
	*method == Method::HEAD || (100..200).contains(&status) || matches!(status, 204 | 304)
}

fn is_json(media_type: &str) -> bool {
	media_type == "application/json" || media_type.ends_with("+json")
}

fn display_location(pointer: &str) -> &str {
	if pointer.is_empty() { "body" } else { pointer }
}

#[cfg(test)]
mod tests {
	use super::*;
	use bytes::Bytes;
	use http::{HeaderMap, HeaderValue, StatusCode, header::CONTENT_TYPE};
	use rstest::rstest;
	use serde_json::json;

	fn document() -> Value {
		json!({
			"openapi": "3.1.0",
			"paths": {
				"/users/{id}/": {
					"get": {
						"operationId": "user-detail",
						"responses": {
							"200": {
								"description": "Successful response",
								"content": {
									"application/json": {
										"schema": { "$ref": "#/components/schemas/User" }
									}
								}
							},
							"404": { "description": "Not found" },
							"5XX": { "description": "Server error" }
						}
					}
				},
				"/users/me/": {
					"get": {
						"operationId": "user-me",
						"responses": { "200": { "description": "Successful response" } }
					}
				},
				"/health/": {
					"get": {
						"responses": {
							"204": { "description": "Healthy" },
							"default": { "description": "Unexpected error" }
						}
					}
				}
			},
			"components": {
				"schemas": {
					"User": {
						"type": "object",
						"properties": { "name": { "type": "string" } },
						"required": ["name"]
					}
				}
			}
		})
	}

	fn response(status: u16, content_type: Option<&str>, body: &str) -> TestResponse {
		let mut headers = HeaderMap::new();
		if let Some(content_type) = content_type {
			headers.insert(CONTENT_TYPE, HeaderValue::from_str(content_type).unwrap());
		}
		TestResponse::with_body(
			StatusCode::from_u16(status).unwrap(),
			headers,
			Bytes::from(body.to_string()),
		)
	}

	#[rstest]
	#[case::exact(200)]
	#[case::declared_error(404)]
	#[case::range(503)]
	fn declared_statuses_pass(#[case] status: u16) {
		// Arrange
		let contract = OpenApiContract::new(document());

		// Act
		let result = contract.check(&Method::GET, "/users/7/", &response(status, None, ""));

		// Assert
		assert_eq!(result, Ok(()));
	}

	#[rstest]
	fn default_declares_every_status() {
		// Arrange
		let contract = OpenApiContract::new(document());

		// Act
		let result = contract.check(&Method::GET, "/health/", &response(418, None, ""));

		// Assert
		assert_eq!(result, Ok(()));
	}

	#[rstest]
	fn undeclared_status_lists_the_declared_statuses() {
		// Arrange
		let contract = OpenApiContract::new(document());

		// Act
		let violation = contract
			.check(&Method::GET, "/users/7/", &response(401, None, ""))
			.unwrap_err();

		// Assert
		assert_eq!(
			violation.to_string(),
			"GET /users/{id}/ (operationId `user-detail`) returned status 401, which it does not \
			 declare; declared: 200, 404, 5XX"
		);
	}

	#[rstest]
	#[case::literal_segment("/users/me/", Some("GET /users/me/ (operationId `user-me`)"))]
	#[case::placeholder("/users/42/", Some("GET /users/{id}/ (operationId `user-detail`)"))]
	#[case::with_query(
		"/users/42/?expand=1",
		Some("GET /users/{id}/ (operationId `user-detail`)")
	)]
	#[case::absolute_url(
		"http://testserver/users/42/",
		Some("GET /users/{id}/ (operationId `user-detail`)")
	)]
	#[case::empty_placeholder("/users//", None)]
	#[case::missing_trailing_slash(
		"/users/42",
		Some("GET /users/{id}/ (operationId `user-detail`)")
	)]
	fn requests_match_the_most_literal_template(
		#[case] path: &str,
		#[case] expected: Option<&str>,
	) {
		// Arrange
		let contract = OpenApiContract::new(document());

		// Act
		let violation = contract
			.check(&Method::GET, path, &response(418, None, ""))
			.unwrap_err();

		// Assert
		let matched = match violation {
			ContractViolation::UndeclaredStatus { operation, .. } => Some(operation),
			ContractViolation::UndocumentedOperation { .. } => None,
			other => panic!("unexpected violation: {other}"),
		};
		assert_eq!(matched.as_deref(), expected);
	}

	#[rstest]
	fn unmatched_method_is_undocumented() {
		// Arrange
		let contract = OpenApiContract::new(document());

		// Act
		let violation = contract
			.check(&Method::DELETE, "/users/7/", &response(204, None, ""))
			.unwrap_err();

		// Assert
		assert_eq!(
			violation.to_string(),
			"no documented operation matches DELETE /users/7/"
		);
	}

	#[rstest]
	#[case::matching_body("application/json", r#"{"name": "Ada"}"#)]
	#[case::content_type_parameters("application/json; charset=utf-8", r#"{"name": "Ada"}"#)]
	fn bodies_matching_the_schema_pass(#[case] content_type: &str, #[case] body: &str) {
		// Arrange
		let contract = OpenApiContract::new(document()).validate_bodies();

		// Act
		let result = contract.check(
			&Method::GET,
			"/users/7/",
			&response(200, Some(content_type), body),
		);

		// Assert
		assert_eq!(result, Ok(()));
	}

	#[rstest]
	fn body_validation_is_opt_in() {
		// Arrange
		let contract = OpenApiContract::new(document());

		// Act
		let result = contract.check(
			&Method::GET,
			"/users/7/",
			&response(200, Some("application/json"), r#"{"name": 7}"#),
		);

		// Assert
		assert_eq!(result, Ok(()));
	}

	#[rstest]
	#[case::wrong_type(
		r#"{"name": 7}"#,
		vec![r#"/name: 7 is not of type "string""#.to_string()]
	)]
	#[case::missing_property("{}", vec![r#"body: "name" is a required property"#.to_string()])]
	fn bodies_violating_the_referenced_schema_fail(
		#[case] body: &str,
		#[case] expected: Vec<String>,
	) {
		// Arrange
		let contract = OpenApiContract::new(document()).validate_bodies();

		// Act
		let violation = contract
			.check(
				&Method::GET,
				"/users/7/",
				&response(200, Some("application/json"), body),
			)
			.unwrap_err();

		// Assert
		assert_eq!(
			violation,
			ContractViolation::InvalidBody {
				operation: "GET /users/{id}/ (operationId `user-detail`)".to_string(),
				status: 200,
				errors: expected,
			}
		);
	}

	#[rstest]
	fn undeclared_media_type_fails() {
		// Arrange
		let contract = OpenApiContract::new(document()).validate_bodies();

		// Act
		let violation = contract
			.check(
				&Method::GET,
				"/users/7/",
				&response(200, Some("text/plain"), "Ada"),
			)
			.unwrap_err();

		// Assert
		assert_eq!(
			violation,
			ContractViolation::UndeclaredContentType {
				operation: "GET /users/{id}/ (operationId `user-detail`)".to_string(),
				status: 200,
				content_type: "text/plain".to_string(),
				declared: vec!["application/json".to_string()],
			}
		);
	}

	#[rstest]
	fn response_without_declared_content_is_not_validated() {
		// Arrange
		let contract = OpenApiContract::new(document()).validate_bodies();

		// Act
		let result = contract.check(
			&Method::GET,
			"/users/7/",
			&response(404, Some("text/plain"), "missing"),
		);

		// Assert
		assert_eq!(result, Ok(()));
	}

	#[rstest]
	#[should_panic(expected = "the response does not record its request")]
	fn assert_documented_requires_a_recorded_request() {
		// Arrange
		let contract = OpenApiContract::new(document());

		// Act
		response(200, None, "").assert_documented(&contract);
	}

	#[rstest]
	fn left_to_right_segment_precedence_matches_matchit() {
		let doc = json!({
			"openapi": "3.1.0",
			"paths": {
				"/a/{x}/{y}": {
					"get": {
						"operationId": "prefix-literal",
						"responses": { "200": { "description": "ok" } }
					}
				},
				"/{x}/b/c": {
					"get": {
						"operationId": "suffix-literals",
						"responses": { "201": { "description": "created" } }
					}
				},
				"/a/{x}": {
					"get": {
						"operationId": "equal-first-literal",
						"responses": { "200": { "description": "ok" } }
					}
				},
				"/{x}/b": {
					"get": {
						"operationId": "equal-second-literal",
						"responses": { "201": { "description": "created" } }
					}
				}
			}
		});
		let contract = OpenApiContract::new(doc);
		assert_eq!(
			contract.check(&Method::GET, "/a/b/c", &response(200, None, "")),
			Ok(())
		);
		assert_eq!(
			contract.check(&Method::GET, "/a/b", &response(200, None, "")),
			Ok(())
		);
	}

	#[rstest]
	fn intra_segment_placeholders_and_multi_params_match() {
		let doc = json!({
			"openapi": "3.1.0",
			"paths": {
				"/files/{name}.json": {
					"get": {
						"operationId": "json-file",
						"responses": { "200": { "description": "ok" } }
					}
				},
				"/pairs/{a}-{b}": {
					"get": {
						"operationId": "pair",
						"responses": { "200": { "description": "ok" } }
					}
				}
			}
		});
		let contract = OpenApiContract::new(doc);
		assert_eq!(
			contract.check(&Method::GET, "/files/report.json", &response(200, None, "")),
			Ok(())
		);
		assert!(matches!(
			contract.check(&Method::GET, "/files/.json", &response(200, None, "")),
			Err(ContractViolation::UndocumentedOperation { .. })
		));
		assert_eq!(
			contract.check(&Method::GET, "/pairs/foo-bar", &response(200, None, "")),
			Ok(())
		);
		assert!(matches!(
			contract.check(&Method::GET, "/pairs/nohyphen", &response(200, None, "")),
			Err(ContractViolation::UndocumentedOperation { .. })
		));
	}

	#[rstest]
	fn catchall_path_parameters_match_multi_segment_paths() {
		let doc = json!({
			"openapi": "3.1.0",
			"paths": {
				"/files/{asset}": {
					"get": {
						"operationId": "serve-asset",
						"parameters": [
							{
								"name": "asset",
								"in": "path",
								"required": true,
								"schema": { "type": "string" },
								"x-reinhardt-catchall": true
							}
						],
						"responses": { "200": { "description": "ok" } }
					}
				}
			}
		});
		let contract = OpenApiContract::new(doc);
		assert_eq!(
			contract.check(
				&Method::GET,
				"/files/images/logo.png",
				&response(200, None, "")
			),
			Ok(())
		);
		assert!(matches!(
			contract.check(&Method::GET, "/files/", &response(200, None, "")),
			Err(ContractViolation::UndocumentedOperation { .. })
		));
	}

	#[rstest]
	fn request_path_handles_query_embedded_schemes_and_path_schemes() {
		assert_eq!(
			request_path("/users/7/?next=https://example.com/landing"),
			"/users/7/"
		);
		assert_eq!(request_path("http://testserver?next=http://a/b"), "/");
		assert_eq!(
			request_path("/proxy/https://example.com/item"),
			"/proxy/https://example.com/item"
		);
	}

	#[rstest]
	fn missing_content_type_fails_for_non_empty_body() {
		let contract = OpenApiContract::new(document()).validate_bodies();
		let violation = contract
			.check(&Method::GET, "/users/7/", &response(200, None, "not json"))
			.unwrap_err();
		assert_eq!(
			violation,
			ContractViolation::MissingContentType {
				operation: "GET /users/{id}/ (operationId `user-detail`)".to_string(),
				status: 200,
				declared: vec!["application/json".to_string()],
			}
		);
	}

	#[rstest]
	fn media_type_ranges_and_case_normalization_match_by_specificity() {
		let doc = json!({
			"openapi": "3.1.0",
			"paths": {
				"/items/": {
					"get": {
						"operationId": "items",
						"responses": {
							"200": {
								"description": "ok",
								"content": {
									"*/*": {
										"schema": { "type": "object", "required": ["any"] }
									},
									"Application/*; charset=utf-8": {
										"schema": { "type": "object", "required": ["app"] }
									}
								}
							}
						}
					}
				}
			}
		});
		let contract = OpenApiContract::new(doc).validate_bodies();
		// `application/json` matches `Application/*` (more specific than `*/*`).
		assert_eq!(
			contract.check(
				&Method::GET,
				"/items/",
				&response(200, Some("application/json"), r#"{"app": 1}"#)
			),
			Ok(())
		);
		assert!(matches!(
			contract.check(
				&Method::GET,
				"/items/",
				&response(200, Some("application/json"), r#"{"any": 1}"#)
			),
			Err(ContractViolation::InvalidBody { .. })
		));
	}

	#[rstest]
	fn response_and_path_item_local_refs_are_dereferenced() {
		let doc = json!({
			"openapi": "3.1.0",
			"paths": {
				"/items/{id}/": { "$ref": "#/components/pathItems/ItemPath" }
			},
			"components": {
				"pathItems": {
					"ItemPath": {
						"get": {
							"operationId": "item-detail",
							"responses": {
								"404": { "$ref": "#/components/responses/NotFound" }
							}
						}
					}
				},
				"responses": {
					"NotFound": {
						"description": "Not found",
						"content": {
							"application/json": {
								"schema": { "$ref": "#/components/schemas/ErrorBody" }
							}
						}
					}
				},
				"schemas": {
					"ErrorBody": {
						"type": "object",
						"properties": { "detail": { "type": "string" } },
						"required": ["detail"]
					}
				}
			}
		});
		let contract = OpenApiContract::new(doc).validate_bodies();
		assert_eq!(
			contract.check(
				&Method::GET,
				"/items/7/",
				&response(404, Some("application/json"), r#"{"detail": "missing"}"#)
			),
			Ok(())
		);
		assert!(matches!(
			contract.check(
				&Method::GET,
				"/items/7/",
				&response(404, Some("application/json"), r#"{"detail": 123}"#)
			),
			Err(ContractViolation::InvalidBody { .. })
		));
	}

	#[rstest]
	#[case::file_ref("file:///etc/hosts")]
	#[case::http_ref("http://127.0.0.1:9/schema.json")]
	fn external_schema_references_are_rejected(#[case] reference: &str) {
		let doc = json!({
			"openapi": "3.1.0",
			"paths": {
				"/ext/": {
					"get": {
						"operationId": "ext",
						"responses": {
							"200": {
								"description": "ok",
								"content": {
									"application/json": {
										"schema": { "$ref": reference }
									}
								}
							}
						}
					}
				}
			}
		});
		let contract = OpenApiContract::new(doc).validate_bodies();
		assert!(matches!(
			contract.check(
				&Method::GET,
				"/ext/",
				&response(200, Some("application/json"), "{}")
			),
			Err(ContractViolation::InvalidBody { .. })
		));
	}

	#[rstest]
	fn trailing_slash_fallback_matches_without_conflating_distinct_exact_routes() {
		let doc = json!({
			"openapi": "3.1.0",
			"paths": {
				"/threads/{id}/": {
					"get": {
						"operationId": "thread-detail",
						"responses": { "200": { "description": "ok" } }
					}
				},
				"/notes/{id}": {
					"get": {
						"operationId": "note-detail",
						"responses": { "200": { "description": "ok" } }
					}
				},
				"/items": {
					"get": {
						"operationId": "items-no-slash",
						"responses": { "200": { "description": "no slash" } }
					}
				},
				"/items/": {
					"get": {
						"operationId": "items-with-slash",
						"responses": { "201": { "description": "with slash" } }
					}
				}
			}
		});
		let contract = OpenApiContract::new(doc);

		// Fallback matches both missing and extra trailing slash against a single route.
		assert_eq!(
			contract.check(&Method::GET, "/threads/7", &response(200, None, "")),
			Ok(())
		);
		assert_eq!(
			contract.check(&Method::GET, "/notes/7/", &response(200, None, "")),
			Ok(())
		);

		// Distinct exact routes keep their own contracts.
		assert_eq!(
			contract.check(&Method::GET, "/items", &response(200, None, "")),
			Ok(())
		);
		assert!(matches!(
			contract.check(&Method::GET, "/items", &response(201, None, "")),
			Err(ContractViolation::UndeclaredStatus { .. })
		));
		assert_eq!(
			contract.check(&Method::GET, "/items/", &response(201, None, "")),
			Ok(())
		);
		assert!(matches!(
			contract.check(&Method::GET, "/items/", &response(200, None, "")),
			Err(ContractViolation::UndeclaredStatus { .. })
		));
	}

	#[rstest]
	fn normalize_route_template_rewrites_catchall_and_django_converters() {
		assert_eq!(
			normalize_route_template("/files/{*asset}"),
			("/files/{asset}".to_string(), true)
		);
		assert_eq!(
			normalize_route_template("/files/{<path:asset>}"),
			("/files/{asset}".to_string(), true)
		);
		assert_eq!(
			normalize_route_template("/items/{<int:id>}/{{literal}}/"),
			("/items/{id}/{{literal}}/".to_string(), false)
		);
	}

	#[rstest]
	fn empty_json_body_fails_when_schema_is_declared() {
		// Arrange
		let contract = OpenApiContract::new(document()).validate_bodies();

		// Act
		let violation = contract
			.check(
				&Method::GET,
				"/users/7/",
				&response(200, Some("application/json"), ""),
			)
			.unwrap_err();

		// Assert
		assert!(matches!(
			violation,
			ContractViolation::InvalidBody { status: 200, .. }
		));
	}

	#[rstest]
	fn bodyless_head_204_and_304_pass_body_validation() {
		let doc = json!({
			"openapi": "3.1.0",
			"paths": {
				"/items/": {
					"head": {
						"operationId": "item-head",
						"responses": {
							"200": {
								"description": "OK",
								"content": {
									"application/json": {
										"schema": {
											"type": "object",
											"required": ["name"],
											"properties": { "name": { "type": "string" } }
										}
									}
								}
							}
						}
					},
					"get": {
						"operationId": "item-get",
						"responses": {
							"204": {
								"description": "No content",
								"content": {
									"application/json": {
										"schema": { "type": "object", "required": ["name"] }
									}
								}
							},
							"304": {
								"description": "Not modified",
								"content": {
									"application/json": {
										"schema": { "type": "object", "required": ["name"] }
									}
								}
							}
						}
					}
				}
			}
		});
		let contract = OpenApiContract::new(doc).validate_bodies();

		assert_eq!(
			contract.check(
				&Method::HEAD,
				"/items/",
				&response(200, Some("application/json"), "")
			),
			Ok(())
		);
		assert_eq!(
			contract.check(&Method::GET, "/items/", &response(204, None, "")),
			Ok(())
		);
		assert_eq!(
			contract.check(&Method::GET, "/items/", &response(304, None, "")),
			Ok(())
		);
	}
}
