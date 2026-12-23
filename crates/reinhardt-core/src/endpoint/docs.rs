#![cfg(native)]

//! Operation documentation carried by HTTP method macro handlers.
//!
//! Every handler declared with an HTTP method macro (`#[get]`, `#[post]`, …)
//! exposes an [`EndpointDocs`] through [`EndpointInfo::docs`]. Route
//! registration copies it into the router's route contract, so the API
//! document is generated from the routes that are actually mounted rather
//! than from every handler that was compiled.
//!
//! These types stay free of any OpenAPI model crate. Values that need the
//! model, such as schemas, are stored as function pointers that run only when
//! the document is generated.
//!
//! [`EndpointInfo::docs`]: super::EndpointInfo::docs

use std::any::Any;
use std::fmt;

/// Documentation declared or derived for one documented operation.
///
/// HTTP method macros generate a `static` value of this type for each
/// handler. Build values with the `const` builder methods, starting from
/// [`EndpointDocs::EMPTY`]; the type is `#[non_exhaustive]` so that new
/// documentation fields are not breaking changes:
///
/// ```rust
/// use reinhardt_core::endpoint::{EndpointDocs, RequestBodyDocs};
///
/// static DOCS: EndpointDocs = EndpointDocs::EMPTY
///     .with_summary("Upload an avatar")
///     .with_tags(&["Accounts"])
///     .with_request_body(RequestBodyDocs::new("multipart/form-data", None));
///
/// assert_eq!(DOCS.summary, Some("Upload an avatar"));
/// assert_eq!(
///     DOCS.request_body.as_ref().map(|body| body.content_type),
///     Some("multipart/form-data"),
/// );
/// ```
///
/// All values are *declared values*: they document the handler and never
/// change its runtime behavior.
#[non_exhaustive]
#[derive(Clone, Copy, Debug)]
pub struct EndpointDocs {
	/// The request body the handler extracts, if any.
	pub request_body: Option<RequestBodyDocs>,
	/// Operation summary. `None` infers it from the route name.
	pub summary: Option<&'static str>,
	/// Operation description, declared or taken from the doc comment.
	pub description: Option<&'static str>,
	/// Operation tags. Empty infers them from the module path.
	pub tags: &'static [&'static str],
	/// Whether the operation is documented as deprecated.
	pub deprecated: bool,
	/// Operation ID. `None` infers it from the route name.
	pub operation_id: Option<&'static str>,
	/// Whether the operation appears in the API document.
	pub include_in_schema: bool,
	/// Link to external documentation for the operation.
	pub external_docs: Option<ExternalDocs>,
	/// `x-*` specification extensions, evaluated when the document is
	/// generated.
	pub extensions: Option<ExtensionsFn>,
	/// Status code of the success response.
	pub status_code: u16,
	/// Whether [`status_code`](Self::status_code) was explicitly declared on
	/// the operation rather than left at the inferred default (`200`).
	pub status_code_explicit: bool,
	/// Schema of the success response body.
	pub response: Option<TypeSchema>,
	/// Description of the success response. `None` uses
	/// `"Successful response"`.
	pub response_description: Option<&'static str>,
	/// Additional responses. An entry whose status equals
	/// [`status_code`](Self::status_code) adds its headers and examples to
	/// the success response.
	pub responses: &'static [ResponseDocs],
	/// Names of the security schemes that apply, any one of which
	/// satisfies the operation. `None` applies every declared scheme.
	pub security: Option<&'static [&'static str]>,
	/// Parameters read by the handler's extractors.
	pub parameters: &'static [ParameterDocs],
}

/// Produces the `x-*` extensions of an operation.
pub type ExtensionsFn = fn() -> Vec<(&'static str, serde_json::Value)>;

impl EndpointDocs {
	/// Documentation with no declared or derived values.
	pub const EMPTY: Self = Self {
		request_body: None,
		summary: None,
		description: None,
		tags: &[],
		deprecated: false,
		operation_id: None,
		include_in_schema: true,
		external_docs: None,
		extensions: None,
		status_code: 200,
		status_code_explicit: false,
		response: None,
		response_description: None,
		responses: &[],
		security: None,
		parameters: &[],
	};

	/// Set the request body.
	pub const fn with_request_body(mut self, request_body: RequestBodyDocs) -> Self {
		self.request_body = Some(request_body);
		self
	}

	/// Set the summary.
	pub const fn with_summary(mut self, summary: &'static str) -> Self {
		self.summary = Some(summary);
		self
	}

	/// Set the description.
	pub const fn with_description(mut self, description: &'static str) -> Self {
		self.description = Some(description);
		self
	}

	/// Set the tags.
	pub const fn with_tags(mut self, tags: &'static [&'static str]) -> Self {
		self.tags = tags;
		self
	}

	/// Set whether the operation is deprecated.
	pub const fn with_deprecated(mut self, deprecated: bool) -> Self {
		self.deprecated = deprecated;
		self
	}

	/// Set the operation ID.
	pub const fn with_operation_id(mut self, operation_id: &'static str) -> Self {
		self.operation_id = Some(operation_id);
		self
	}

	/// Set whether the operation appears in the API document.
	pub const fn with_include_in_schema(mut self, include_in_schema: bool) -> Self {
		self.include_in_schema = include_in_schema;
		self
	}

	/// Set the external documentation link.
	pub const fn with_external_docs(mut self, external_docs: ExternalDocs) -> Self {
		self.external_docs = Some(external_docs);
		self
	}

	/// Set the function producing the `x-*` extensions.
	pub const fn with_extensions(mut self, extensions: ExtensionsFn) -> Self {
		self.extensions = Some(extensions);
		self
	}

	/// Set the status code of the success response.
	pub const fn with_status_code(mut self, status_code: u16) -> Self {
		self.status_code = status_code;
		self.status_code_explicit = true;
		self
	}

	/// Set the schema of the success response body.
	pub const fn with_response(mut self, response: TypeSchema) -> Self {
		self.response = Some(response);
		self
	}

	/// Set the description of the success response.
	pub const fn with_response_description(mut self, description: &'static str) -> Self {
		self.response_description = Some(description);
		self
	}

	/// Set the additional responses.
	pub const fn with_responses(mut self, responses: &'static [ResponseDocs]) -> Self {
		self.responses = responses;
		self
	}

	/// Set the names of the security schemes that apply.
	pub const fn with_security(mut self, security: &'static [&'static str]) -> Self {
		self.security = Some(security);
		self
	}

	/// Set the parameters.
	pub const fn with_parameters(mut self, parameters: &'static [ParameterDocs]) -> Self {
		self.parameters = parameters;
		self
	}
}

/// Where an operation parameter is read from.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParameterLocation {
	/// A placeholder of the mounted path.
	Path,
	/// The query string.
	Query,
	/// A request header.
	Header,
	/// A request cookie.
	Cookie,
}

/// How one handler argument maps to operation parameters.
#[non_exhaustive]
#[derive(Clone, Copy, Debug)]
pub enum ParameterShape {
	/// The only value of a scalar `Path<T>`. Its name is the last placeholder
	/// of the mounted path.
	PathValue(TypeSchema),
	/// The elements of a tuple `Path<(A, B)>`, matched to the placeholders of
	/// the mounted path in order.
	PathTuple(&'static [TypeSchema]),
	/// One parameter per property of the type's object schema, as read by
	/// `Query<T>`, `PathStruct<T>`, `HeaderStruct<T>`, and `CookieStruct<T>`.
	Fields(TypeSchema),
	/// One parameter whose wire name is carried by the extractor type, as
	/// read by `HeaderNamed<N, T>` and `CookieNamed<N, T>`.
	Named {
		/// Wire name of the parameter.
		name: &'static str,
		/// Schema of the value.
		schema: TypeSchema,
		/// Whether the request must carry the parameter.
		required: bool,
	},
}

/// The operation parameters read by one handler argument.
///
/// HTTP method macros derive these from the handler's extractors and add
/// the values of a `#[param(...)]` attribute:
///
/// ```rust
/// use reinhardt_core::endpoint::{ParameterDocs, ParameterLocation, TypeSchema};
///
/// static REQUEST_ID: ParameterDocs = ParameterDocs::named(
///     ParameterLocation::Header,
///     "X-Request-Id",
///     TypeSchema::unavailable::<String>(),
/// )
/// .with_description("Correlation id");
///
/// assert_eq!(REQUEST_ID.location, ParameterLocation::Header);
/// assert_eq!(REQUEST_ID.description, Some("Correlation id"));
/// ```
#[non_exhaustive]
#[derive(Clone, Copy, Debug)]
pub struct ParameterDocs {
	/// Where the parameters are read from.
	pub location: ParameterLocation,
	/// How the argument maps to parameters.
	pub shape: ParameterShape,
	/// Parameter description.
	pub description: Option<&'static str>,
	/// Examples of the parameter value, evaluated when the document is
	/// generated.
	pub examples: Option<ExamplesFn>,
	/// Whether the parameter is documented as deprecated.
	pub deprecated: bool,
	/// Whether the parameter appears in the API document.
	pub include_in_schema: bool,
}

impl ParameterDocs {
	const fn new(location: ParameterLocation, shape: ParameterShape) -> Self {
		Self {
			location,
			shape,
			description: None,
			examples: None,
			deprecated: false,
			include_in_schema: true,
		}
	}

	/// The value of a scalar `Path<T>`.
	pub const fn path(schema: TypeSchema) -> Self {
		Self::new(ParameterLocation::Path, ParameterShape::PathValue(schema))
	}

	/// The elements of a tuple `Path<(A, B)>`, in placeholder order.
	pub const fn path_tuple(schemas: &'static [TypeSchema]) -> Self {
		Self::new(ParameterLocation::Path, ParameterShape::PathTuple(schemas))
	}

	/// One parameter per property of `schema`, read from `location`.
	pub const fn fields(location: ParameterLocation, schema: TypeSchema) -> Self {
		Self::new(location, ParameterShape::Fields(schema))
	}

	/// One required parameter named `name`, read from `location`.
	pub const fn named(
		location: ParameterLocation,
		name: &'static str,
		schema: TypeSchema,
	) -> Self {
		Self::new(
			location,
			ParameterShape::Named {
				name,
				schema,
				required: true,
			},
		)
	}

	/// Mark a [`named`](Self::named) parameter as optional. Other shapes
	/// take their requirement from the path or the type's schema and are
	/// returned unchanged.
	pub const fn optional(mut self) -> Self {
		if let ParameterShape::Named { name, schema, .. } = self.shape {
			self.shape = ParameterShape::Named {
				name,
				schema,
				required: false,
			};
		}
		self
	}

	/// Set the description.
	pub const fn with_description(mut self, description: &'static str) -> Self {
		self.description = Some(description);
		self
	}

	/// Set the function producing the examples.
	pub const fn with_examples(mut self, examples: ExamplesFn) -> Self {
		self.examples = Some(examples);
		self
	}

	/// Set whether the parameter is deprecated.
	pub const fn with_deprecated(mut self, deprecated: bool) -> Self {
		self.deprecated = deprecated;
		self
	}

	/// Set whether the parameter appears in the API document.
	pub const fn with_include_in_schema(mut self, include_in_schema: bool) -> Self {
		self.include_in_schema = include_in_schema;
		self
	}
}

/// Produces named examples. A `None` name is the single `example` value.
pub type ExamplesFn = fn() -> Vec<(Option<&'static str>, serde_json::Value)>;

/// One declared response of a documented operation.
///
/// ```rust
/// use reinhardt_core::endpoint::{HeaderDocs, ResponseDocs};
///
/// static RETRY_AFTER: [HeaderDocs; 1] =
///     [HeaderDocs::new("Retry-After").with_description("Seconds to wait")];
/// static RATE_LIMITED: ResponseDocs = ResponseDocs::new("429")
///     .with_description("Message limit reached")
///     .with_headers(&RETRY_AFTER);
///
/// assert_eq!(RATE_LIMITED.status, "429");
/// assert_eq!(RATE_LIMITED.headers[0].name, "Retry-After");
/// ```
#[non_exhaustive]
#[derive(Clone, Copy, Debug)]
pub struct ResponseDocs {
	/// Status code (`"404"`), status range (`"4XX"`), or `"default"`.
	pub status: &'static str,
	/// Response description.
	pub description: Option<&'static str>,
	/// Schema of the response body.
	pub body: Option<TypeSchema>,
	/// Media type of the body. `None` uses `application/json`.
	pub content_type: Option<&'static str>,
	/// Headers sent with this response.
	pub headers: &'static [HeaderDocs],
	/// Examples of the response body, evaluated when the document is
	/// generated.
	pub examples: Option<ExamplesFn>,
}

impl ResponseDocs {
	/// Create a response for `status`.
	pub const fn new(status: &'static str) -> Self {
		Self {
			status,
			description: None,
			body: None,
			content_type: None,
			headers: &[],
			examples: None,
		}
	}

	/// Set the description.
	pub const fn with_description(mut self, description: &'static str) -> Self {
		self.description = Some(description);
		self
	}

	/// Set the body schema.
	pub const fn with_body(mut self, body: TypeSchema) -> Self {
		self.body = Some(body);
		self
	}

	/// Set the media type of the body.
	pub const fn with_content_type(mut self, content_type: &'static str) -> Self {
		self.content_type = Some(content_type);
		self
	}

	/// Set the headers.
	pub const fn with_headers(mut self, headers: &'static [HeaderDocs]) -> Self {
		self.headers = headers;
		self
	}

	/// Set the function producing the examples.
	pub const fn with_examples(mut self, examples: ExamplesFn) -> Self {
		self.examples = Some(examples);
		self
	}
}

/// A header sent with a declared response.
#[non_exhaustive]
#[derive(Clone, Copy, Debug)]
pub struct HeaderDocs {
	/// Header name.
	pub name: &'static str,
	/// Header description.
	pub description: Option<&'static str>,
}

impl HeaderDocs {
	/// Create a header named `name`.
	pub const fn new(name: &'static str) -> Self {
		Self {
			name,
			description: None,
		}
	}

	/// Set the description.
	pub const fn with_description(mut self, description: &'static str) -> Self {
		self.description = Some(description);
		self
	}
}

impl Default for EndpointDocs {
	fn default() -> Self {
		Self::EMPTY
	}
}

/// The request body of a documented operation.
#[non_exhaustive]
#[derive(Clone, Copy, Debug)]
pub struct RequestBodyDocs {
	/// Media type of the body, such as `application/json`.
	pub content_type: &'static str,
	/// Schema source for the body type.
	///
	/// `None` means the extractor has no typed payload (for example
	/// `Multipart`), so there is no schema to look for. A
	/// [`TypeSchema`] whose schema is unavailable means the payload type
	/// does not implement the OpenAPI schema trait.
	pub schema: Option<TypeSchema>,
}

impl RequestBodyDocs {
	/// Create request body documentation.
	pub const fn new(content_type: &'static str, schema: Option<TypeSchema>) -> Self {
		Self {
			content_type,
			schema,
		}
	}
}

/// A link to external documentation.
#[non_exhaustive]
#[derive(Clone, Copy, Debug)]
pub struct ExternalDocs {
	/// URL of the documentation.
	pub url: &'static str,
	/// Description of the linked documentation.
	pub description: Option<&'static str>,
}

impl ExternalDocs {
	/// Create a link to `url`.
	pub const fn new(url: &'static str) -> Self {
		Self {
			url,
			description: None,
		}
	}

	/// Set the description of the link.
	pub const fn with_description(mut self, description: &'static str) -> Self {
		self.description = Some(description);
		self
	}
}

/// A lazily produced schema for one Rust type.
///
/// The schema value is type-erased because this crate does not depend on an
/// OpenAPI model. The OpenAPI generator downcasts it to its own schema type.
#[derive(Clone, Copy)]
pub struct TypeSchema {
	type_name: fn() -> &'static str,
	schema: fn() -> Option<Box<dyn Any>>,
}

impl TypeSchema {
	/// Create a schema source from a type name function and a schema function.
	///
	/// The schema function returns `None` when the type has no schema.
	pub const fn new(
		type_name: fn() -> &'static str,
		schema: fn() -> Option<Box<dyn Any>>,
	) -> Self {
		Self { type_name, schema }
	}

	/// Create a schema source for a type whose schema is unavailable.
	pub const fn unavailable<T: ?Sized>() -> Self {
		Self::new(std::any::type_name::<T>, no_schema)
	}

	/// The fully qualified Rust type name.
	pub fn type_name(&self) -> &'static str {
		(self.type_name)()
	}

	/// Produce the type-erased schema, or `None` when it is unavailable.
	pub fn schema(&self) -> Option<Box<dyn Any>> {
		(self.schema)()
	}
}

impl fmt::Debug for TypeSchema {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("TypeSchema")
			.field("type_name", &self.type_name())
			.finish_non_exhaustive()
	}
}

fn no_schema() -> Option<Box<dyn Any>> {
	None
}

/// Dependencies that macro-generated documentation refers to.
#[doc(hidden)]
pub mod __private {
	pub use serde_json;
}

/// Produce a [`TypeSchema`] for a request or response payload type.
///
/// HTTP method macros expand to this macro through the facade or
/// `reinhardt-rest` when either is available. This fallback is used when
/// only `reinhardt-core` is in scope, so the schema is always unavailable.
#[doc(hidden)]
#[macro_export]
macro_rules! __reinhardt_endpoint_schema {
	(@required $ty:ty) => {
		$crate::endpoint::TypeSchema::unavailable::<$ty>()
	};
	($ty:ty) => {
		$crate::endpoint::TypeSchema::unavailable::<$ty>()
	};
}

#[cfg(test)]
mod tests {
	use super::*;
	use rstest::rstest;

	struct Payload;

	#[rstest]
	fn unavailable_schema_reports_type_name_without_schema() {
		// Arrange
		let schema = TypeSchema::unavailable::<Payload>();

		// Act
		let produced = schema.schema();

		// Assert
		assert_eq!(
			schema.type_name(),
			"reinhardt_core::endpoint::docs::tests::Payload"
		);
		assert!(produced.is_none());
	}

	#[rstest]
	fn fallback_macro_produces_unavailable_schema() {
		// Arrange
		const SCHEMA: TypeSchema = crate::__reinhardt_endpoint_schema!(Vec<Payload>);

		// Act
		let produced = SCHEMA.schema();

		// Assert
		assert_eq!(
			SCHEMA.type_name(),
			"alloc::vec::Vec<reinhardt_core::endpoint::docs::tests::Payload>"
		);
		assert!(produced.is_none());
	}

	#[rstest]
	fn empty_docs_has_no_request_body() {
		// Arrange
		let docs = EndpointDocs::default();

		// Act
		let request_body = docs.request_body;

		// Assert
		assert!(request_body.is_none());
	}
}
