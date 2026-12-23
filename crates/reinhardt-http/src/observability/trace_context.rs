use hyper::HeaderMap;
use hyper::header::{HeaderName, HeaderValue};

/// The W3C `traceparent` request header.
pub const TRACEPARENT_HEADER: HeaderName = HeaderName::from_static("traceparent");

/// The W3C `tracestate` request header.
pub const TRACESTATE_HEADER: HeaderName = HeaderName::from_static("tracestate");

/// The most `tracestate` list members W3C Trace Context allows.
const MAX_TRACESTATE_MEMBERS: usize = 32;

/// W3C Trace Context received from an upstream with a request.
///
/// The server takes it from the `traceparent` and `tracestate` headers of
/// [trusted upstreams](crate::TrustedUpstreams) only, records
/// [`trace_id`](Self::trace_id) on the request span and the access log, and
/// stores it in the request extensions. Reinhardt does not depend on
/// OpenTelemetry: to make the request span a child of the remote span,
/// convert this value in a [`RequestSpanHook`](crate::RequestSpanHook).
///
/// # Examples
///
/// ```
/// use reinhardt_http::TraceContext;
///
/// let context = TraceContext::parse(
///     "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
///     None,
/// )
/// .unwrap();
/// assert_eq!(context.trace_id(), "4bf92f3577b34da6a3ce929d0e0e4736");
/// assert_eq!(context.parent_id(), "00f067aa0ba902b7");
/// assert!(context.is_sampled());
///
/// // Values that break the W3C grammar are rejected.
/// assert!(TraceContext::parse("00-00000000000000000000000000000000-00f067aa0ba902b7-01", None).is_none());
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceContext {
	trace_id: String,
	parent_id: String,
	trace_flags: u8,
	tracestate: Option<String>,
}

/// Why an inbound `traceparent` was discarded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TraceContextRejection {
	/// The value breaks the W3C grammar.
	InvalidValue,
	/// The request carried more than one `traceparent` header.
	DuplicateHeader,
}

impl TraceContextRejection {
	pub(super) fn as_str(self) -> &'static str {
		match self {
			Self::InvalidValue => "invalid_value",
			Self::DuplicateHeader => "duplicate_header",
		}
	}
}

impl TraceContext {
	/// Parse a `traceparent` value and an optional `tracestate` value.
	///
	/// Returns `None` when `traceparent` is invalid. An invalid `tracestate`
	/// is dropped while the `traceparent` is kept, as W3C Trace Context
	/// requires. Versions above `00` are read as version `00`, ignoring any
	/// trailing fields.
	pub fn parse(traceparent: &str, tracestate: Option<&str>) -> Option<Self> {
		let mut context = parse_traceparent(traceparent)?;
		context.tracestate = tracestate.and_then(normalize_tracestate);
		Some(context)
	}

	/// Read trace context from request headers.
	///
	/// Multiple `tracestate` headers are joined into one list. A request
	/// with more than one `traceparent` header has no trace context.
	pub(super) fn from_headers(headers: &HeaderMap) -> Result<Option<Self>, TraceContextRejection> {
		let mut traceparents = headers.get_all(TRACEPARENT_HEADER).iter();
		let Some(traceparent) = traceparents.next() else {
			return Ok(None);
		};
		if traceparents.next().is_some() {
			return Err(TraceContextRejection::DuplicateHeader);
		}
		let mut context = traceparent
			.to_str()
			.ok()
			.and_then(parse_traceparent)
			.ok_or(TraceContextRejection::InvalidValue)?;
		context.tracestate =
			joined_tracestate(headers).and_then(|value| normalize_tracestate(&value));
		Ok(Some(context))
	}

	/// The trace id: 32 lowercase hex digits, never all zero.
	pub fn trace_id(&self) -> &str {
		&self.trace_id
	}

	/// The id of the upstream span: 16 lowercase hex digits, never all zero.
	pub fn parent_id(&self) -> &str {
		&self.parent_id
	}

	/// The trace flags byte.
	pub fn trace_flags(&self) -> u8 {
		self.trace_flags
	}

	/// Whether the upstream sampled this trace.
	pub fn is_sampled(&self) -> bool {
		self.trace_flags & 0x01 != 0
	}

	/// The `tracestate` list, normalized to comma-separated members without
	/// surrounding whitespace, or `None` when absent or invalid.
	pub fn tracestate(&self) -> Option<&str> {
		self.tracestate.as_deref()
	}
}

/// Parse a `traceparent` value; `tracestate` is left unset.
fn parse_traceparent(value: &str) -> Option<TraceContext> {
	let value = value.trim();
	let version = value.get(0..2)?;
	if !is_lower_hex(version) || version == "ff" {
		return None;
	}
	// Version 00 has exactly four fields. Later versions may append fields
	// after a dash; a reader that only knows version 00 ignores them.
	let fields = if value.len() == 55 {
		value
	} else if version != "00" && value.len() > 55 && value.as_bytes()[55] == b'-' {
		&value[..55]
	} else {
		return None;
	};
	let mut parts = fields.split('-');
	let (_, trace_id, parent_id, flags) =
		(parts.next()?, parts.next()?, parts.next()?, parts.next()?);
	let valid = trace_id.len() == 32
		&& parent_id.len() == 16
		&& flags.len() == 2
		&& [trace_id, parent_id, flags]
			.iter()
			.all(|part| is_lower_hex(part))
		&& !is_all_zero(trace_id)
		&& !is_all_zero(parent_id);
	if !valid {
		return None;
	}
	Some(TraceContext {
		trace_id: trace_id.to_owned(),
		parent_id: parent_id.to_owned(),
		trace_flags: u8::from_str_radix(flags, 16).ok()?,
		tracestate: None,
	})
}

/// Join every `tracestate` header into one list, or `None` when absent or
/// not visible ASCII.
fn joined_tracestate(headers: &HeaderMap) -> Option<String> {
	let values = headers
		.get_all(TRACESTATE_HEADER)
		.iter()
		.map(HeaderValue::to_str)
		.collect::<Result<Vec<_>, _>>()
		.ok()?;
	(!values.is_empty()).then(|| values.join(","))
}

/// Validate a `tracestate` list and drop empty members.
///
/// Returns `None` when any member is invalid, when any key is duplicated,
/// when there are more than 32 members, or when no member remains.
fn normalize_tracestate(value: &str) -> Option<String> {
	let members = value
		.split(',')
		.map(str::trim)
		.filter(|member| !member.is_empty())
		.collect::<Vec<_>>();
	let mut seen = std::collections::HashSet::with_capacity(members.len());
	let valid = !members.is_empty()
		&& members.len() <= MAX_TRACESTATE_MEMBERS
		&& members.iter().all(|member| {
			member.split_once('=').is_some_and(|(key, value)| {
				is_tracestate_key(key) && is_tracestate_value(value) && seen.insert(key)
			})
		});
	valid.then(|| members.join(","))
}

/// A simple key, or a multi-tenant `tenant@system` key.
fn is_tracestate_key(key: &str) -> bool {
	let key_char = |c: u8| {
		c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-' | b'*' | b'/')
	};
	let starts_well = |part: &str, max: usize| {
		let bytes = part.as_bytes();
		!bytes.is_empty()
			&& bytes.len() <= max
			&& (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
			&& bytes.iter().all(|&c| key_char(c))
	};
	match key.split_once('@') {
		None => starts_well(key, 256) && key.as_bytes()[0].is_ascii_lowercase(),
		Some((tenant, system)) => {
			starts_well(tenant, 241)
				&& starts_well(system, 14)
				&& system.as_bytes()[0].is_ascii_lowercase()
		}
	}
}

/// 1 to 256 printable ASCII characters other than `,` and `=`, not ending
/// in a space.
fn is_tracestate_value(value: &str) -> bool {
	let bytes = value.as_bytes();
	!bytes.is_empty()
		&& bytes.len() <= 256
		&& bytes
			.iter()
			.all(|&c| (0x20..=0x7e).contains(&c) && c != b',' && c != b'=')
		&& bytes.last() != Some(&b' ')
}

fn is_lower_hex(value: &str) -> bool {
	value
		.bytes()
		.all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn is_all_zero(value: &str) -> bool {
	value.bytes().all(|c| c == b'0')
}

#[cfg(test)]
mod tests {
	use super::*;
	use rstest::rstest;

	const TRACE_ID: &str = "4bf92f3577b34da6a3ce929d0e0e4736";
	const VALID: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

	#[rstest]
	fn valid_traceparent_is_parsed() {
		// Act
		let context = TraceContext::parse(VALID, None).unwrap();

		// Assert
		assert_eq!(context.trace_id(), TRACE_ID);
		assert_eq!(context.parent_id(), "00f067aa0ba902b7");
		assert_eq!(context.trace_flags(), 0x01);
		assert!(context.is_sampled());
		assert_eq!(context.tracestate(), None);
	}

	#[rstest]
	#[case::future_version("cc-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-00")]
	#[case::future_version_with_extra_field(
		"cc-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-00-what-the-future-holds"
	)]
	fn future_versions_are_read_as_version_00(#[case] value: &str) {
		// Act
		let context = TraceContext::parse(value, None).unwrap();

		// Assert
		assert_eq!(context.trace_id(), TRACE_ID);
		assert!(!context.is_sampled());
	}

	#[rstest]
	#[case::empty("")]
	#[case::forbidden_version("ff-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01")]
	#[case::version_00_with_extra_field(
		"00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01-extra"
	)]
	#[case::future_version_without_dash("cc-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01x")]
	#[case::uppercase_hex("00-4BF92F3577B34DA6A3CE929D0E0E4736-00f067aa0ba902b7-01")]
	#[case::zero_trace_id("00-00000000000000000000000000000000-00f067aa0ba902b7-01")]
	#[case::zero_parent_id("00-4bf92f3577b34da6a3ce929d0e0e4736-0000000000000000-01")]
	#[case::short_trace_id("00-4bf92f3577b34da6a3ce929d0e0e473-000f067aa0ba902b7-01")]
	#[case::non_hex_flags("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-0g")]
	#[case::wrong_separator("00_4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01")]
	fn invalid_traceparent_is_rejected(#[case] value: &str) {
		// Act
		let context = TraceContext::parse(value, None);

		// Assert
		assert_eq!(context, None);
	}

	#[rstest]
	#[case::single("rojo=00f067aa0ba902b7", Some("rojo=00f067aa0ba902b7"))]
	#[case::empty_members_and_spaces(
		" rojo=00f067aa0ba902b7 ,, congo=t61rcWkgMzE ",
		Some("rojo=00f067aa0ba902b7,congo=t61rcWkgMzE")
	)]
	#[case::multi_tenant_key("tenant@vendor=value", Some("tenant@vendor=value"))]
	#[case::digit_start_tenant("0tenant@vendor=value", Some("0tenant@vendor=value"))]
	#[case::digit_start_system("tenant@1vendor=value", None)]
	#[case::duplicate_key("vendor=a,vendor=b", None)]
	#[case::missing_equals("rojo", None)]
	#[case::uppercase_key("Rojo=1", None)]
	#[case::value_with_equals("rojo=a=b", None)]
	#[case::only_empty_members(" , ", None)]
	fn tracestate_is_validated(#[case] tracestate: &str, #[case] expected: Option<&str>) {
		// Act
		let context = TraceContext::parse(VALID, Some(tracestate)).unwrap();

		// Assert
		assert_eq!(context.tracestate(), expected);
	}

	#[rstest]
	fn more_than_32_tracestate_members_are_dropped() {
		// Arrange
		let tracestate = (0..33)
			.map(|i| format!("k{i}=v"))
			.collect::<Vec<_>>()
			.join(",");

		// Act
		let context = TraceContext::parse(VALID, Some(&tracestate)).unwrap();

		// Assert
		assert_eq!(context.tracestate(), None);
	}

	#[rstest]
	fn headers_join_tracestate_and_reject_duplicate_traceparent() {
		// Arrange
		let mut headers = HeaderMap::new();
		headers.insert(TRACEPARENT_HEADER, VALID.parse().unwrap());
		headers.append(TRACESTATE_HEADER, "a=1".parse().unwrap());
		headers.append(TRACESTATE_HEADER, "b=2".parse().unwrap());

		// Act
		let joined = TraceContext::from_headers(&headers).unwrap().unwrap();
		headers.append(TRACEPARENT_HEADER, VALID.parse().unwrap());
		let duplicate = TraceContext::from_headers(&headers);

		// Assert
		assert_eq!(joined.tracestate(), Some("a=1,b=2"));
		assert_eq!(duplicate, Err(TraceContextRejection::DuplicateHeader));
	}

	#[rstest]
	fn duplicate_tracestate_keys_across_headers_are_dropped_keeping_traceparent() {
		// Arrange
		let mut headers = HeaderMap::new();
		headers.insert(TRACEPARENT_HEADER, VALID.parse().unwrap());
		headers.append(TRACESTATE_HEADER, "vendor=a".parse().unwrap());
		headers.append(TRACESTATE_HEADER, "vendor=b".parse().unwrap());

		// Act
		let context = TraceContext::from_headers(&headers).unwrap().unwrap();

		// Assert
		assert_eq!(context.trace_id(), TRACE_ID);
		assert_eq!(context.tracestate(), None);
	}
}
