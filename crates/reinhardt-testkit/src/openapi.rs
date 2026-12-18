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

use crate::response::TestResponse;
use http::Method;
use serde_json::{Map, Value};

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
		/// The declared response keys, in document order.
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
	/// OpenAPI 3.1, which Reinhardt generates. `#/components/...`
	/// references resolve against the document. Responses that declare no
	/// content or no schema, empty bodies, and non-JSON media types are not
	/// validated.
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
		let matched = self.find_operation(method, path).ok_or_else(|| {
			ContractViolation::UndocumentedOperation {
				method: method.to_string(),
				path: path.to_string(),
			}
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
			self.check_body(&operation, status, declared, response)?;
		}
		Ok(())
	}

	fn find_operation(&self, method: &Method, path: &str) -> Option<MatchedOperation<'_>> {
		let method = method.as_str().to_ascii_lowercase();
		self.document
			.get("paths")?
			.as_object()?
			.iter()
			.filter_map(|(template, item)| {
				let operation = item.get(&method)?.as_object()?;
				let literals = template_literals(template, path)?;
				Some((
					literals,
					MatchedOperation {
						template,
						operation,
					},
				))
			})
			.max_by_key(|(literals, _)| *literals)
			.map(|(_, matched)| matched)
	}

	fn check_body(
		&self,
		operation: &str,
		status: u16,
		declared: &Value,
		response: &TestResponse,
	) -> Result<(), ContractViolation> {
		let Some(content) = declared.get("content").and_then(Value::as_object) else {
			return Ok(());
		};
		let Some(content_type) = response.content_type() else {
			return Ok(());
		};
		if response.body().is_empty() {
			return Ok(());
		}
		let media_type = content_type
			.split(';')
			.next()
			.unwrap_or_default()
			.trim()
			.to_ascii_lowercase();
		let Some(media) = content.get(&media_type) else {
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
		let invalid = |errors: Vec<String>| ContractViolation::InvalidBody {
			operation: operation.to_string(),
			status,
			errors,
		};
		let body: Value = serde_json::from_slice(response.body())
			.map_err(|error| invalid(vec![format!("the body is not JSON: {error}")]))?;
		// References such as `#/components/schemas/Thread` resolve against
		// the root of the validated schema, so the root carries the
		// document's components next to the declared schema.
		let root = serde_json::json!({
			"components": self.document.get("components").cloned().unwrap_or(Value::Null),
			"allOf": [schema],
		});
		let validator = jsonschema::draft202012::new(&root)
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

impl TestResponse {
	/// Asserts that the OpenAPI document declares this response to the
	/// request that produced it.
	///
	/// See [`OpenApiContract::check`] for the matching rules.
	///
	/// # Panics
	///
	/// Panics with the [`ContractViolation`] message when the response is
	/// not declared, and when the response was not received through
	/// `APIClient`, which records the request; check such a response with
	/// [`OpenApiContract::check`] instead.
	pub fn assert_documented(&self, contract: &OpenApiContract) -> &Self {
		let Some((method, path)) = self.request() else {
			panic!(
				"the response does not record its request; check it with \
				 OpenApiContract::check and the request method and path"
			);
		};
		if let Err(violation) = contract.check(method, path, self) {
			panic!("{violation}");
		}
		self
	}
}

/// The path of a request target: without scheme, authority, query, or
/// fragment.
fn request_path(target: &str) -> &str {
	let target = match target.find("://") {
		Some(scheme_end) => {
			let rest = &target[scheme_end + 3..];
			rest.find('/').map_or("/", |path_start| &rest[path_start..])
		}
		None => target,
	};
	target.split(['?', '#']).next().unwrap_or_default()
}

/// The number of literal segments of `template` when it matches `path`.
fn template_literals(template: &str, path: &str) -> Option<usize> {
	let template_segments: Vec<&str> = template.split('/').collect();
	let path_segments: Vec<&str> = path.split('/').collect();
	if template_segments.len() != path_segments.len() {
		return None;
	}
	let mut literals = 0;
	for (expected, actual) in template_segments.iter().zip(&path_segments) {
		if expected.starts_with('{') && expected.ends_with('}') {
			if actual.is_empty() {
				return None;
			}
		} else if expected == actual {
			literals += 1;
		} else {
			return None;
		}
	}
	Some(literals)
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
	#[case::missing_trailing_slash("/users/42", None)]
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
	#[case::empty_body("application/json", "")]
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
}
