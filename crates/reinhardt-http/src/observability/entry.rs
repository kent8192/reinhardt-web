use super::access_log::AccessLog;
use super::request_id::{RequestId, RequestIdPolicy};
use super::trace_context::{TRACEPARENT_HEADER, TRACESTATE_HEADER, TraceContext};
use super::trusted_upstreams::TrustedUpstreams;
use hyper::header::HeaderValue;
use hyper::{HeaderMap, Method, StatusCode, Version};
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Instant;
use tracing::Span;
use tracing::field::Empty;

/// `tracing` target of the request span and of request entry events.
pub const REQUEST_TRACING_TARGET: &str = "reinhardt::request";

/// The entry step every server runs once per request.
///
/// It decides the [`RequestId`] from the request headers and the peer
/// address alone, so it runs before admission and before the body is read,
/// and it behaves the same for every protocol. An inbound request id is
/// adopted only when the peer is a [trusted upstream](TrustedUpstreams) and
/// the value passes the policy's validator. Otherwise the server generates
/// one.
///
/// # Examples
///
/// ```
/// use hyper::HeaderMap;
/// use reinhardt_http::{RequestEntry, RequestIdPolicy, TrustedUpstreams};
///
/// let entry = RequestEntry::new(
///     TrustedUpstreams::parse(["10.0.0.0/8"]).unwrap(),
///     RequestIdPolicy::new(),
/// );
/// let mut headers = HeaderMap::new();
/// headers.insert("x-request-id", "lb-42".parse().unwrap());
///
/// // A trusted load balancer's id is kept ...
/// let trusted = entry.assign_request_id(&headers, Some("10.0.0.5".parse().unwrap()));
/// assert_eq!(trusted.as_str(), "lb-42");
///
/// // ... while a client cannot choose its own.
/// let direct = entry.assign_request_id(&headers, Some("203.0.113.9".parse().unwrap()));
/// assert_ne!(direct.as_str(), "lb-42");
/// ```
#[derive(Debug, Clone, Default)]
pub struct RequestEntry {
	trusted_upstreams: TrustedUpstreams,
	request_id_policy: RequestIdPolicy,
	span_hook: Option<RequestSpanHook>,
}

/// A function the entry step runs on each new request span.
///
/// It receives the span after the span is created and before it is first
/// entered, together with the [`TraceContext`] accepted from a trusted
/// upstream, if any. Applications exporting through OpenTelemetry make the
/// span a child of the remote span here, for example with
/// `tracing_opentelemetry::OpenTelemetrySpanExt::set_parent`, which only
/// works before the span is entered.
///
/// # Examples
///
/// ```
/// use reinhardt_http::{RequestEntry, RequestSpanHook};
///
/// let entry = RequestEntry::default().with_span_hook(RequestSpanHook::new(|span, context| {
///     if let Some(context) = context {
///         // Convert `context` into the OpenTelemetry parent of `span`.
///         let _ = (span, context.trace_id());
///     }
/// }));
/// ```
#[derive(Clone)]
pub struct RequestSpanHook(Arc<SpanHookFn>);

type SpanHookFn = dyn Fn(&Span, Option<&TraceContext>) + Send + Sync;

impl RequestSpanHook {
	/// Wrap `hook`.
	pub fn new(hook: impl Fn(&Span, Option<&TraceContext>) + Send + Sync + 'static) -> Self {
		Self(Arc::new(hook))
	}

	/// Run the hook.
	pub fn call(&self, span: &Span, trace_context: Option<&TraceContext>) {
		(self.0)(span, trace_context);
	}
}

impl std::fmt::Debug for RequestSpanHook {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("RequestSpanHook").finish_non_exhaustive()
	}
}

impl RequestEntry {
	/// Create an entry step.
	pub fn new(trusted_upstreams: TrustedUpstreams, request_id_policy: RequestIdPolicy) -> Self {
		Self {
			trusted_upstreams,
			request_id_policy,
			span_hook: None,
		}
	}

	/// Use `trusted_upstreams`.
	pub fn with_trusted_upstreams(mut self, trusted_upstreams: TrustedUpstreams) -> Self {
		self.trusted_upstreams = trusted_upstreams;
		self
	}

	/// Use `request_id_policy`.
	pub fn with_request_id_policy(mut self, request_id_policy: RequestIdPolicy) -> Self {
		self.request_id_policy = request_id_policy;
		self
	}

	/// Run `hook` on every request span, replacing any previous hook.
	pub fn with_span_hook(mut self, hook: RequestSpanHook) -> Self {
		self.span_hook = Some(hook);
		self
	}

	/// The trusted upstreams.
	pub fn trusted_upstreams(&self) -> &TrustedUpstreams {
		&self.trusted_upstreams
	}

	/// The request id policy.
	pub fn request_id_policy(&self) -> &RequestIdPolicy {
		&self.request_id_policy
	}

	/// Decide the request id for a request.
	///
	/// A discarded inbound request id emits one `debug` event with its
	/// length and the reason. The value itself is never logged.
	pub fn assign_request_id(&self, headers: &HeaderMap, peer: Option<IpAddr>) -> RequestId {
		let mut values = headers.get_all(self.request_id_policy.header()).iter();
		let Some(inbound) = values.next() else {
			return RequestId::generate();
		};
		let trusted = peer.is_some_and(|peer| self.trusted_upstreams.is_trusted(&peer));
		if !trusted {
			tracing::debug!(
				target: REQUEST_TRACING_TARGET,
				reason = "untrusted_peer",
				length = inbound.len(),
				"discarded inbound request id",
			);
			return RequestId::generate();
		}
		if values.next().is_some() {
			tracing::debug!(
				target: REQUEST_TRACING_TARGET,
				reason = "duplicate_header",
				length = inbound.len(),
				"discarded inbound request id",
			);
			return RequestId::generate();
		}
		let adopted = inbound
			.to_str()
			.ok()
			.and_then(|value| RequestId::adopt(value, self.request_id_policy.validator()));
		adopted.unwrap_or_else(|| {
			tracing::debug!(
				target: REQUEST_TRACING_TARGET,
				reason = "invalid_value",
				length = inbound.len(),
				"discarded inbound request id",
			);
			RequestId::generate()
		})
	}

	/// Read W3C trace context from a request.
	///
	/// Trace context is accepted only from trusted upstreams. A discarded
	/// `traceparent` emits one `debug` event with the reason, never the
	/// value. Without trace context the request starts a new trace; Reinhardt
	/// never invents a trace id.
	pub fn accept_trace_context(
		&self,
		headers: &HeaderMap,
		peer: Option<IpAddr>,
	) -> Option<TraceContext> {
		if !headers.contains_key(TRACEPARENT_HEADER) {
			return None;
		}
		let trusted = peer.is_some_and(|peer| self.trusted_upstreams.is_trusted(&peer));
		let reason = if trusted {
			match TraceContext::from_headers(headers) {
				Ok(context) => return context,
				Err(rejection) => rejection.as_str(),
			}
		} else {
			"untrusted_peer"
		};
		tracing::debug!(
			target: REQUEST_TRACING_TARGET,
			reason,
			"discarded inbound trace context",
		);
		None
	}

	/// Run the entry step for an HTTP request.
	///
	/// Assigns the request id, replaces the request id header in `headers`
	/// with it so code that reads the header sees the assigned value, accepts
	/// trace context, creates the request span and runs the
	/// [span hook](RequestSpanHook) on it.
	///
	/// `traceparent` and `tracestate` are removed from `headers` unless the
	/// trace context was accepted, and `tracestate` is replaced with its
	/// validated form, so an OpenTelemetry propagator that reads the headers
	/// cannot adopt trace context from an untrusted peer.
	pub fn enter_http(
		&self,
		method: &Method,
		path: &str,
		headers: &mut HeaderMap,
		peer: Option<IpAddr>,
	) -> EnteredRequest {
		self.enter(method, path, headers, peer, |request_id| {
			http_request_span(method, path, request_id)
		})
	}

	/// Run the entry step for a gRPC call.
	///
	/// `path` is the HTTP/2 `:path` of the call, `/package.Service/Method`,
	/// and `headers` its request metadata. The request id, trace context and
	/// span hook are handled as in [`enter_http`](Self::enter_http); the span
	/// follows the OpenTelemetry RPC conventions instead: `rpc.system`,
	/// `rpc.service`, `rpc.method`, and `otel.name` `package.Service/Method`.
	pub fn enter_grpc(
		&self,
		path: &str,
		headers: &mut HeaderMap,
		peer: Option<IpAddr>,
	) -> EnteredRequest {
		self.enter(&Method::POST, path, headers, peer, |request_id| {
			grpc_request_span(path, request_id)
		})
	}

	fn enter(
		&self,
		method: &Method,
		path: &str,
		headers: &mut HeaderMap,
		peer: Option<IpAddr>,
		make_span: impl FnOnce(&RequestId) -> Span,
	) -> EnteredRequest {
		let request_id = self.assign_request_id(headers, peer);
		headers.insert(
			self.request_id_policy.header().clone(),
			request_id.header_value().clone(),
		);
		let trace_context = self.accept_trace_context(headers, peer);
		retain_accepted_trace_headers(headers, trace_context.as_ref());
		let span = make_span(&request_id);
		if let Some(context) = &trace_context {
			span.record("trace_id", context.trace_id());
		}
		if let Some(hook) = &self.span_hook {
			hook.call(&span, trace_context.as_ref());
		}
		EnteredRequest {
			request_id,
			trace_context,
			span,
			route: Arc::new(std::sync::Mutex::new(None)),
			header: self.request_id_policy.header().clone(),
			trusted_upstreams: self.trusted_upstreams.clone(),
			method: method.clone(),
			path: Arc::from(path),
			started: Instant::now(),
		}
	}
}

/// Make the trace headers match the accepted trace context: remove them
/// when none was accepted, and keep only the validated `tracestate`.
fn retain_accepted_trace_headers(headers: &mut HeaderMap, trace_context: Option<&TraceContext>) {
	let Some(context) = trace_context else {
		headers.remove(TRACEPARENT_HEADER);
		headers.remove(TRACESTATE_HEADER);
		return;
	};
	// A validated `tracestate` is visible ASCII, so it is a valid header value.
	match context
		.tracestate()
		.and_then(|tracestate| HeaderValue::from_str(tracestate).ok())
	{
		Some(tracestate) => {
			headers.insert(TRACESTATE_HEADER, tracestate);
		}
		None => {
			headers.remove(TRACESTATE_HEADER);
		}
	}
}

/// Create the request span for an HTTP request.
///
/// Fields that later stages learn are declared empty so they can be
/// recorded: the trace id, the route template, the response status, and the
/// OpenTelemetry span name and status. The query string is never recorded.
fn http_request_span(method: &Method, path: &str, request_id: &RequestId) -> Span {
	tracing::info_span!(
		target: REQUEST_TRACING_TARGET,
		"http.request",
		request_id = %request_id,
		trace_id = Empty,
		"http.request.method" = %method,
		"url.path" = path,
		"http.route" = Empty,
		"http.response.status_code" = Empty,
		"otel.kind" = "server",
		"otel.name" = %method,
		"otel.status_code" = Empty,
	)
}

/// The request span stored in request extensions; read it with
/// [`Request::request_span`](crate::Request::request_span).
#[derive(Debug, Clone)]
pub(crate) struct RequestSpan(pub(crate) Span);

/// Shared slot holding the matched route template so `AccessLog::emit` carries
/// `http.route` even when the request span is disabled.
#[derive(Debug, Clone)]
pub(crate) struct MatchedRoute(pub(crate) Arc<std::sync::Mutex<Option<Arc<str>>>>);

/// Create the request span for a gRPC call.
fn grpc_request_span(path: &str, request_id: &RequestId) -> Span {
	let (service, method) = grpc_service_method(path);
	tracing::info_span!(
		target: REQUEST_TRACING_TARGET,
		"rpc.request",
		request_id = %request_id,
		trace_id = Empty,
		"rpc.system" = "grpc",
		"rpc.service" = service,
		"rpc.method" = method,
		"rpc.grpc.status_code" = Empty,
		"otel.kind" = "server",
		"otel.name" = path.trim_start_matches('/'),
		"otel.status_code" = Empty,
	)
}

/// Split a gRPC `:path` into its service and method names.
///
/// A path without a method yields it whole as the service and an empty
/// method.
pub(super) fn grpc_service_method(path: &str) -> (&str, &str) {
	let path = path.trim_start_matches('/');
	path.split_once('/').unwrap_or((path, ""))
}

/// The outcome of the entry step for one request.
#[derive(Debug, Clone)]
pub struct EnteredRequest {
	request_id: RequestId,
	trace_context: Option<TraceContext>,
	span: Span,
	route: Arc<std::sync::Mutex<Option<Arc<str>>>>,
	header: hyper::header::HeaderName,
	trusted_upstreams: TrustedUpstreams,
	method: Method,
	path: Arc<str>,
	started: Instant,
}

impl EnteredRequest {
	/// The assigned request id.
	pub fn request_id(&self) -> &RequestId {
		&self.request_id
	}

	/// The trace context accepted from a trusted upstream.
	pub fn trace_context(&self) -> Option<&TraceContext> {
		self.trace_context.as_ref()
	}

	/// The request span. Run the rest of the request inside it.
	pub fn span(&self) -> &Span {
		&self.span
	}

	/// The trusted upstreams the request was judged against.
	pub fn trusted_upstreams(&self) -> &TrustedUpstreams {
		&self.trusted_upstreams
	}

	/// The matched route template recorded via [`Request::record_route`](crate::Request::record_route),
	/// or `None` when no route matched the request.
	pub fn matched_route(&self) -> Option<String> {
		self.route
			.lock()
			.unwrap_or_else(|e| e.into_inner())
			.as_deref()
			.map(str::to_owned)
	}

	/// Attach the entry step's results to a request.
	pub fn attach(&self, request: &crate::Request) {
		request.extensions.insert(self.request_id.clone());
		request.extensions.insert(RequestSpan(self.span.clone()));
		request
			.extensions
			.insert(MatchedRoute(Arc::clone(&self.route)));
		if let Some(context) = &self.trace_context {
			request.extensions.insert(context.clone());
		}
		request.set_trusted_upstreams(self.trusted_upstreams.clone());
	}

	/// Record the response status on the span and set the request id header.
	pub fn finish_response(&self, status: StatusCode, headers: &mut HeaderMap) {
		headers.insert(self.header.clone(), self.request_id.header_value().clone());
		self.span
			.record("http.response.status_code", status.as_u16());
		if status.is_server_error() {
			self.span.record("otel.status_code", "error");
		}
	}

	/// Start the access log record of this gRPC call.
	///
	/// Like [`access_log`](Self::access_log), but the event carries the
	/// RPC fields and the gRPC status code instead of the HTTP request line.
	pub fn grpc_access_log(&self) -> AccessLog {
		AccessLog::new_grpc(
			self.span.clone(),
			Arc::clone(&self.path),
			self.request_id.clone(),
			self.trace_context
				.as_ref()
				.map(|context| Arc::from(context.trace_id())),
			self.started,
		)
	}

	/// Start the access log record of this request.
	///
	/// Create it before the request is served and set the status once the
	/// response exists, so a request whose processing is cancelled is still
	/// logged as aborted. The duration is measured from the entry step.
	pub fn access_log(&self, version: Version) -> AccessLog {
		AccessLog::new(
			self.span.clone(),
			self.method.clone(),
			Arc::clone(&self.path),
			Arc::clone(&self.route),
			version,
			self.request_id.clone(),
			self.trace_context
				.as_ref()
				.map(|context| Arc::from(context.trace_id())),
			self.started,
		)
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::RequestIdValidator;
	use rstest::rstest;

	fn headers_with(value: &str) -> HeaderMap {
		let mut headers = HeaderMap::new();
		headers.insert("x-request-id", value.parse().unwrap());
		headers
	}

	fn entry() -> RequestEntry {
		RequestEntry::new(
			TrustedUpstreams::parse(["10.0.0.0/8"]).unwrap(),
			RequestIdPolicy::new(),
		)
	}

	#[rstest]
	fn trusted_valid_inbound_id_is_adopted() {
		// Act
		let id =
			entry().assign_request_id(&headers_with("lb-1"), Some("10.0.0.1".parse().unwrap()));

		// Assert
		assert_eq!(id.as_str(), "lb-1");
	}

	#[rstest]
	#[case(Some("203.0.113.1"))]
	#[case(None)]
	fn untrusted_inbound_id_is_replaced(#[case] peer: Option<&str>) {
		// Act
		let id = entry().assign_request_id(&headers_with("lb-1"), peer.map(|p| p.parse().unwrap()));

		// Assert
		assert_ne!(id.as_str(), "lb-1");
		assert!(uuid::Uuid::parse_str(id.as_str()).is_ok());
	}

	#[rstest]
	fn trusted_invalid_inbound_id_is_replaced() {
		// Act
		let id = entry().assign_request_id(
			&headers_with("status=200 forged"),
			Some("10.0.0.1".parse().unwrap()),
		);

		// Assert
		assert!(uuid::Uuid::parse_str(id.as_str()).is_ok());
	}

	#[rstest]
	fn custom_validator_accepts_upstream_format() {
		// Arrange
		let entry = entry().with_request_id_policy(
			RequestIdPolicy::new()
				.with_validator(RequestIdValidator::custom(|v| v.starts_with("Root="))),
		);

		// Act
		let id = entry.assign_request_id(
			&headers_with("Root=1-abc"),
			Some("10.0.0.1".parse().unwrap()),
		);

		// Assert
		assert_eq!(id.as_str(), "Root=1-abc");
	}

	#[rstest]
	fn enter_http_rewrites_request_header_and_finish_sets_response_header() {
		// Arrange
		let mut headers = headers_with("client-chosen");

		// Act
		let entered = entry().enter_http(
			&Method::GET,
			"/users/1",
			&mut headers,
			Some("203.0.113.1".parse().unwrap()),
		);
		let mut response_headers = HeaderMap::new();
		entered.finish_response(StatusCode::OK, &mut response_headers);

		// Assert
		let assigned = entered.request_id().as_str();
		assert_ne!(assigned, "client-chosen");
		assert_eq!(headers.get("x-request-id").unwrap(), assigned);
		assert_eq!(response_headers.get("x-request-id").unwrap(), assigned);
	}

	const TRACEPARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

	fn headers_with_traceparent(value: &str) -> HeaderMap {
		let mut headers = HeaderMap::new();
		headers.insert("traceparent", value.parse().unwrap());
		headers
	}

	#[rstest]
	#[case::trusted(Some("10.0.0.1"), Some("4bf92f3577b34da6a3ce929d0e0e4736"))]
	#[case::untrusted(Some("203.0.113.1"), None)]
	#[case::no_peer(None, None)]
	fn trace_context_is_accepted_only_from_trusted_upstreams(
		#[case] peer: Option<&str>,
		#[case] expected: Option<&str>,
	) {
		// Act
		let context = entry().accept_trace_context(
			&headers_with_traceparent(TRACEPARENT),
			peer.map(|p| p.parse().unwrap()),
		);

		// Assert
		assert_eq!(context.as_ref().map(TraceContext::trace_id), expected);
	}

	#[rstest]
	fn malformed_trace_context_from_trusted_upstream_is_ignored() {
		// Act
		let context = entry().accept_trace_context(
			&headers_with_traceparent("00-not-a-trace-01"),
			Some("10.0.0.1".parse().unwrap()),
		);

		// Assert
		assert_eq!(context, None);
	}

	#[rstest]
	fn enter_http_passes_trace_context_to_span_hook_and_request() {
		// Arrange
		let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
		let hook_seen = Arc::clone(&seen);
		let entry = entry().with_span_hook(RequestSpanHook::new(move |_, context| {
			hook_seen
				.lock()
				.unwrap()
				.push(context.map(|c| c.trace_id().to_owned()));
		}));
		let mut headers = headers_with_traceparent(TRACEPARENT);

		// Act
		let entered = entry.enter_http(
			&Method::GET,
			"/",
			&mut headers,
			Some("10.0.0.1".parse().unwrap()),
		);
		let request = crate::Request::builder().uri("/").build().unwrap();
		entered.attach(&request);

		// Assert
		assert_eq!(
			*seen.lock().unwrap(),
			vec![Some("4bf92f3577b34da6a3ce929d0e0e4736".to_owned())]
		);
		assert_eq!(
			request
				.extensions
				.get::<TraceContext>()
				.map(|c| c.trace_id().to_owned()),
			Some("4bf92f3577b34da6a3ce929d0e0e4736".to_owned())
		);
	}

	#[rstest]
	#[case::untrusted(Some("203.0.113.1"), TRACEPARENT, None, None)]
	#[case::trusted_malformed(Some("10.0.0.1"), "00-not-a-trace-01", None, None)]
	#[case::trusted_valid(Some("10.0.0.1"), TRACEPARENT, Some(TRACEPARENT), Some("a=1,b=2"))]
	fn enter_http_keeps_trace_headers_only_when_accepted(
		#[case] peer: Option<&str>,
		#[case] traceparent: &str,
		#[case] expected_traceparent: Option<&str>,
		#[case] expected_tracestate: Option<&str>,
	) {
		// Arrange
		let mut headers = headers_with_traceparent(traceparent);
		headers.insert("tracestate", " a=1 ,, b=2".parse().unwrap());

		// Act
		entry().enter_http(
			&Method::GET,
			"/",
			&mut headers,
			peer.map(|p| p.parse().unwrap()),
		);

		// Assert
		let header = |name: &str| headers.get(name).map(|v| v.to_str().unwrap().to_owned());
		assert_eq!(header("traceparent").as_deref(), expected_traceparent);
		assert_eq!(header("tracestate").as_deref(), expected_tracestate);
	}

	#[rstest]
	#[case::duplicate_across_headers(&["vendor=a", "vendor=b"], None)]
	#[case::digit_start_system_id(&["tenant@1app=value"], None)]
	#[case::digit_start_tenant_id(&["0tenant@app=value"], Some("0tenant@app=value"))]
	fn trusted_http_and_grpc_entry_validate_tracestate_and_preserve_trace_id(
		#[case] raw_states: &[&str],
		#[case] expected_tracestate: Option<&str>,
	) {
		let expected_trace_id = "4bf92f3577b34da6a3ce929d0e0e4736";
		let peer = Some("10.0.0.1".parse().unwrap());

		// HTTP entry
		let http_hook_seen = Arc::new(std::sync::Mutex::new(None));
		let http_hook_capture = Arc::clone(&http_hook_seen);
		let http_entry = entry().with_span_hook(RequestSpanHook::new(move |_, context| {
			*http_hook_capture.lock().unwrap() = context.map(|c| {
				(
					c.trace_id().to_owned(),
					c.tracestate().map(str::to_owned),
				)
			});
		}));
		let mut http_headers = headers_with_traceparent(TRACEPARENT);
		for state in raw_states {
			http_headers.append("tracestate", state.parse().unwrap());
		}
		let entered_http = http_entry.enter_http(&Method::GET, "/", &mut http_headers, peer);
		let request = crate::Request::builder().uri("/").build().unwrap();
		entered_http.attach(&request);

		assert_eq!(
			*http_hook_seen.lock().unwrap(),
			Some((
				expected_trace_id.to_owned(),
				expected_tracestate.map(str::to_owned)
			))
		);
		let attached = request.extensions.get::<TraceContext>().unwrap();
		assert_eq!(attached.trace_id(), expected_trace_id);
		assert_eq!(attached.tracestate(), expected_tracestate);
		assert_eq!(
			http_headers
				.get("traceparent")
				.and_then(|v| v.to_str().ok()),
			Some(TRACEPARENT)
		);
		assert_eq!(
			http_headers.get("tracestate").and_then(|v| v.to_str().ok()),
			expected_tracestate
		);

		// gRPC entry
		let grpc_hook_seen = Arc::new(std::sync::Mutex::new(None));
		let grpc_hook_capture = Arc::clone(&grpc_hook_seen);
		let grpc_entry = entry().with_span_hook(RequestSpanHook::new(move |_, context| {
			*grpc_hook_capture.lock().unwrap() = context.map(|c| {
				(
					c.trace_id().to_owned(),
					c.tracestate().map(str::to_owned),
				)
			});
		}));
		let mut grpc_headers = headers_with_traceparent(TRACEPARENT);
		for state in raw_states {
			grpc_headers.append("tracestate", state.parse().unwrap());
		}
		let entered_grpc = grpc_entry.enter_grpc("/pkg.Service/Call", &mut grpc_headers, peer);

		assert_eq!(
			*grpc_hook_seen.lock().unwrap(),
			Some((
				expected_trace_id.to_owned(),
				expected_tracestate.map(str::to_owned)
			))
		);
		let grpc_ctx = entered_grpc.trace_context().unwrap();
		assert_eq!(grpc_ctx.trace_id(), expected_trace_id);
		assert_eq!(grpc_ctx.tracestate(), expected_tracestate);
		assert_eq!(
			grpc_headers
				.get("traceparent")
				.and_then(|v| v.to_str().ok()),
			Some(TRACEPARENT)
		);
		assert_eq!(
			grpc_headers.get("tracestate").and_then(|v| v.to_str().ok()),
			expected_tracestate
		);
	}

	#[rstest]
	fn duplicate_request_id_headers_from_trusted_upstream_are_discarded() {
		// Arrange: appending proxy leaves both client-supplied and proxy-supplied headers.
		let mut headers = headers_with("attacker-id");
		headers.append("x-request-id", "proxy-id".parse().unwrap());

		// Act
		let id = entry().assign_request_id(&headers, Some("10.0.0.1".parse().unwrap()));

		// Assert: neither duplicate header is adopted; a fresh UUIDv7 is generated.
		assert_ne!(id.as_str(), "attacker-id");
		assert_ne!(id.as_str(), "proxy-id");
		assert!(uuid::Uuid::try_parse(id.as_str()).is_ok());
	}
}
