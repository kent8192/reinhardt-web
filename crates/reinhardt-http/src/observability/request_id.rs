use hyper::header::{HeaderName, HeaderValue};
use std::fmt;
use std::sync::Arc;
use uuid::Uuid;

/// Default header that carries the request id.
pub const REQUEST_ID_HEADER: &str = "x-request-id";

/// Longest inbound request id the default [`RequestIdValidator::token`] accepts.
const DEFAULT_TOKEN_MAX_LEN: usize = 128;

/// The identifier the server assigns to one request.
///
/// The server returns it to the client in the request id header, so the
/// client can quote it and an operator can find exactly that request. It is
/// unique per request unless a [trusted upstream](crate::TrustedUpstreams)
/// assigned it before the request reached the server. Correlation across
/// services uses the W3C trace id instead.
///
/// A `RequestId` is never empty, and its text is always a valid header
/// value. Handlers read it with [`Request::request_id`](crate::Request::request_id).
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct RequestId(HeaderValue);

impl RequestId {
	/// Generate a new request id (a UUIDv7, so ids sort by creation time).
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_http::RequestId;
	///
	/// let first = RequestId::generate();
	/// let second = RequestId::generate();
	/// assert_ne!(first, second);
	/// assert_eq!(first.as_str().len(), 36);
	/// ```
	pub fn generate() -> Self {
		let mut buf = Uuid::encode_buffer();
		let text = Uuid::now_v7().hyphenated().encode_lower(&mut buf);
		Self(HeaderValue::from_str(text).unwrap_or_else(|_| unreachable!("UUIDs are ASCII")))
	}

	/// Adopt `value` as a request id if `validator` accepts it.
	///
	/// Returns `None` for an empty value, for one that is not visible ASCII,
	/// or for one the validator rejects.
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_http::{RequestId, RequestIdValidator};
	///
	/// let token = RequestIdValidator::token();
	/// assert!(RequestId::adopt("lb-7f3a.9", &token).is_some());
	/// assert!(RequestId::adopt("has space", &token).is_none());
	/// ```
	pub fn adopt(value: &str, validator: &RequestIdValidator) -> Option<Self> {
		if value.is_empty()
			|| value.starts_with(' ')
			|| value.ends_with(' ')
			|| !value.bytes().all(|b| b.is_ascii_graphic() || b == b' ')
			|| !validator.accepts(value)
		{
			return None;
		}
		HeaderValue::from_str(value).ok().map(Self)
	}

	/// The request id text.
	pub fn as_str(&self) -> &str {
		// Both constructors only admit visible ASCII, which `to_str` accepts.
		self.0.to_str().unwrap_or_default()
	}

	/// The request id as a header value.
	pub fn header_value(&self) -> &HeaderValue {
		&self.0
	}
}

impl fmt::Display for RequestId {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(self.as_str())
	}
}

impl fmt::Debug for RequestId {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_tuple("RequestId").field(&self.as_str()).finish()
	}
}

type ValidatorFn = dyn Fn(&str) -> bool + Send + Sync;

/// Decides whether an inbound request id from a trusted upstream is
/// acceptable.
///
/// The validator only sees values sent by
/// [trusted upstreams](crate::TrustedUpstreams). It protects logs from a
/// misconfigured upstream; values from other peers are discarded without
/// being validated.
#[derive(Clone)]
pub struct RequestIdValidator {
	name: &'static str,
	accepts: Arc<ValidatorFn>,
}

impl RequestIdValidator {
	/// Accept 1 to 128 characters from `[A-Za-z0-9._-]` (the default).
	///
	/// The character set excludes spaces, quotes and `=`, so an inbound id
	/// cannot forge fields in text or logfmt log lines.
	pub fn token() -> Self {
		Self {
			name: "token",
			accepts: Arc::new(|value: &str| {
				(1..=DEFAULT_TOKEN_MAX_LEN).contains(&value.len())
					&& value
						.bytes()
						.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
			}),
		}
	}

	/// Accept only UUIDs in hyphenated form.
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_http::RequestIdValidator;
	///
	/// let uuid = RequestIdValidator::uuid();
	/// assert!(uuid.accepts("0192f7e4-6d7a-7cc1-b1a2-3c4d5e6f7a8b"));
	/// assert!(!uuid.accepts("lb-7f3a"));
	/// ```
	pub fn uuid() -> Self {
		Self {
			name: "uuid",
			accepts: Arc::new(|value: &str| value.len() == 36 && Uuid::try_parse(value).is_ok()),
		}
	}

	/// Accept values for which `accepts` returns `true`.
	///
	/// Use this for upstream formats the defaults reject, such as
	/// `X-Amzn-Trace-Id`. The value must still be a valid, non-empty header
	/// value.
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_http::RequestIdValidator;
	///
	/// let amzn = RequestIdValidator::custom(|value| value.starts_with("Root=") && value.len() <= 256);
	/// assert!(amzn.accepts("Root=1-5759e988-bd862e3fe1be46a994272793"));
	/// ```
	pub fn custom(accepts: impl Fn(&str) -> bool + Send + Sync + 'static) -> Self {
		Self {
			name: "custom",
			accepts: Arc::new(accepts),
		}
	}

	/// Whether `value` is acceptable.
	pub fn accepts(&self, value: &str) -> bool {
		(self.accepts)(value)
	}
}

impl Default for RequestIdValidator {
	fn default() -> Self {
		Self::token()
	}
}

impl fmt::Debug for RequestIdValidator {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_tuple("RequestIdValidator")
			.field(&self.name)
			.finish()
	}
}

/// How the server reads and returns request ids.
///
/// # Examples
///
/// ```
/// use hyper::header::HeaderName;
/// use reinhardt_http::{RequestIdPolicy, RequestIdValidator};
///
/// let policy = RequestIdPolicy::new()
///     .with_header(HeaderName::from_static("x-correlation-id"))
///     .with_validator(RequestIdValidator::uuid());
/// assert_eq!(policy.header().as_str(), "x-correlation-id");
/// ```
#[derive(Debug, Clone)]
pub struct RequestIdPolicy {
	header: HeaderName,
	validator: RequestIdValidator,
}

impl RequestIdPolicy {
	/// `X-Request-ID` with the [`token`](RequestIdValidator::token) validator.
	pub fn new() -> Self {
		Self {
			header: HeaderName::from_static(REQUEST_ID_HEADER),
			validator: RequestIdValidator::token(),
		}
	}

	/// Read and return the request id in `header`.
	pub fn with_header(mut self, header: HeaderName) -> Self {
		self.header = header;
		self
	}

	/// Validate inbound request ids from trusted upstreams with `validator`.
	pub fn with_validator(mut self, validator: RequestIdValidator) -> Self {
		self.validator = validator;
		self
	}

	/// The request id header.
	pub fn header(&self) -> &HeaderName {
		&self.header
	}

	/// The inbound request id validator.
	pub fn validator(&self) -> &RequestIdValidator {
		&self.validator
	}
}

impl Default for RequestIdPolicy {
	fn default() -> Self {
		Self::new()
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use rstest::rstest;

	#[rstest]
	#[case("abc", true)]
	#[case("A-Z_a.z-09", true)]
	#[case("", false)]
	#[case("has space", false)]
	#[case("quote\"d", false)]
	#[case("status=200", false)]
	#[case("semi;colon", false)]
	fn token_accepts_only_safe_characters(#[case] value: &str, #[case] expected: bool) {
		// Arrange
		let validator = RequestIdValidator::token();

		// Act / Assert
		assert_eq!(validator.accepts(value), expected);
	}

	#[rstest]
	#[case(128, true)]
	#[case(129, false)]
	fn token_bounds_length(#[case] len: usize, #[case] expected: bool) {
		// Arrange
		let value = "a".repeat(len);

		// Act / Assert
		assert_eq!(RequestIdValidator::token().accepts(&value), expected);
	}

	#[rstest]
	fn uuid_rejects_simple_form() {
		// Arrange
		let simple = Uuid::now_v7().simple().to_string();

		// Act / Assert
		assert!(!RequestIdValidator::uuid().accepts(&simple));
	}

	#[rstest]
	#[case("line\nbreak")]
	#[case("   ")]
	#[case(" leading")]
	#[case("trailing ")]
	fn adopt_rejects_invalid_header_value_even_for_custom_validator(#[case] value: &str) {
		// Arrange
		let anything = RequestIdValidator::custom(|_| true);

		// Act
		let adopted = RequestId::adopt(value, &anything);

		// Assert
		assert_eq!(adopted, None);
	}

	#[rstest]
	fn generated_id_is_a_uuid_v7() {
		// Act
		let id = RequestId::generate();

		// Assert
		let uuid = Uuid::parse_str(id.as_str()).unwrap();
		assert_eq!(uuid.get_version_num(), 7);
	}
}
