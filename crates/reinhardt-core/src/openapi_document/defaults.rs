//! Operation defaults declared on a router.

/// Documentation applied to every documented operation mounted beneath a
/// router, modelled on FastAPI's `APIRouter(tags=…, responses=…,
/// deprecated=…)`.
///
/// Declare it with `ServerRouter::openapi_defaults` or
/// `UnifiedRouter::openapi_defaults`. Defaults of nested routers and the
/// operation's own route options merge as follows:
///
/// | Key | Rule | FastAPI |
/// |---|---|---|
/// | `tags` | Concatenated from the outer router, to the inner router, to the operation, with duplicates removed. Tags are inferred from the module path only when no level declares any | Concatenated |
/// | `responses` | Merged by status. An inner router overrides an outer one, and the operation overrides both | Merged by status |
/// | `deprecated` | `true` at any level deprecates the operation; an operation cannot reverse it | OR |
/// | `security` | The innermost declaration wins: operation, then inner router, then outer router. It applies only to operations whose `auth` documents security | — |
///
/// ViewSet actions beneath the router receive the defaults too; their
/// built-in responses, such as `404` on `retrieve`, win over a default with
/// the same status.
///
/// The values are checked when the document is generated, for each router
/// with at least one documented operation beneath it. A status that is
/// not an integer from 100 to 599, a range from `"1XX"` to `"5XX"`, or
/// `"default"`, a status declared twice, an empty or duplicate security
/// scheme list, and a security scheme that the document does not declare
/// fail generation.
///
/// ```rust
/// use reinhardt_core::openapi_document::OperationDefaults;
///
/// let defaults = OperationDefaults::new()
///     .tags(["Threads"])
///     .response(404, "Thread not found")
///     .response("5XX", "Server error")
///     .security(["bearer_auth"]);
/// assert_eq!(defaults.declared_tags(), ["Threads"]);
/// assert_eq!(defaults.declared_responses()[0].status, "404");
/// ```
#[non_exhaustive]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OperationDefaults {
	tags: Vec<String>,
	responses: Vec<DefaultResponse>,
	deprecated: bool,
	security: Option<Vec<String>>,
}

/// A response declared by [`OperationDefaults::response`].
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DefaultResponse {
	/// Status code (`"404"`), status range (`"4XX"`), or `"default"`, as
	/// declared.
	pub status: String,
	/// Response description.
	pub description: String,
}

impl OperationDefaults {
	/// Defaults that declare nothing.
	pub fn new() -> Self {
		Self::default()
	}

	/// Add tags to every operation beneath the router.
	pub fn tags<I, S>(mut self, tags: I) -> Self
	where
		I: IntoIterator<Item = S>,
		S: Into<String>,
	{
		self.tags.extend(tags.into_iter().map(Into::into));
		self
	}

	/// Add a response to every operation beneath the router.
	///
	/// `status` is a status code such as `404`, a range such as `"4XX"`, or
	/// `"default"`.
	pub fn response(mut self, status: impl ToString, description: impl Into<String>) -> Self {
		self.responses.push(DefaultResponse {
			status: status.to_string(),
			description: description.into(),
		});
		self
	}

	/// Document every operation beneath the router as deprecated.
	pub fn deprecated(mut self) -> Self {
		self.deprecated = true;
		self
	}

	/// Name the security schemes that apply to operations beneath the
	/// router, any one of which satisfies them.
	pub fn security<I, S>(mut self, schemes: I) -> Self
	where
		I: IntoIterator<Item = S>,
		S: Into<String>,
	{
		self.security = Some(schemes.into_iter().map(Into::into).collect());
		self
	}

	/// Declared tags, in declaration order.
	pub fn declared_tags(&self) -> &[String] {
		&self.tags
	}

	/// Declared responses, in declaration order.
	pub fn declared_responses(&self) -> &[DefaultResponse] {
		&self.responses
	}

	/// Whether the operations are deprecated.
	pub fn is_deprecated(&self) -> bool {
		self.deprecated
	}

	/// Declared security scheme names.
	pub fn declared_security(&self) -> Option<&[String]> {
		self.security.as_deref()
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use rstest::rstest;

	#[rstest]
	fn builder_records_values_in_declaration_order() {
		// Act
		let defaults = OperationDefaults::new()
			.tags(["Threads"])
			.tags(vec!["Messages".to_string()])
			.response(404, "Not found")
			.response("default", "Unexpected error")
			.deprecated()
			.security(["bearer_auth"]);

		// Assert
		assert_eq!(defaults.declared_tags(), ["Threads", "Messages"]);
		assert_eq!(
			defaults.declared_responses(),
			&[
				DefaultResponse {
					status: "404".to_string(),
					description: "Not found".to_string(),
				},
				DefaultResponse {
					status: "default".to_string(),
					description: "Unexpected error".to_string(),
				},
			]
		);
		assert!(defaults.is_deprecated());
		assert_eq!(
			defaults.declared_security(),
			Some(["bearer_auth".to_string()].as_slice())
		);
	}

	#[rstest]
	fn empty_defaults_declare_nothing() {
		// Act
		let defaults = OperationDefaults::new();

		// Assert
		assert!(defaults.declared_tags().is_empty());
		assert!(defaults.declared_responses().is_empty());
		assert!(!defaults.is_deprecated());
		assert_eq!(defaults.declared_security(), None);
	}
}
