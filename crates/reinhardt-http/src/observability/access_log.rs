use super::entry::grpc_service_method;
use super::request_id::RequestId;
use hyper::{Method, StatusCode, Version};
use std::sync::Arc;
use std::time::Instant;
use tracing::{Level, Span};

/// `tracing` target of access log events.
pub const ACCESS_LOG_TARGET: &str = "reinhardt::access";

/// `tracing` target of error detail events.
pub const ERROR_DETAIL_TARGET: &str = "reinhardt::error";

/// gRPC status codes that report a server-side failure: `UNKNOWN`,
/// `DEADLINE_EXCEEDED`, `UNIMPLEMENTED`, `INTERNAL`, `UNAVAILABLE` and
/// `DATA_LOSS`.
const GRPC_SERVER_ERROR_CODES: [i32; 6] = [2, 4, 12, 13, 14, 15];

/// The access log record of one request.
///
/// The server creates one when the request enters, sets the status once
/// the response exists, and finishes it when the response has been fully
/// sent or aborted. Finishing emits one event with target
/// [`ACCESS_LOG_TARGET`] inside the request span.
///
/// An HTTP request's event carries `http.request.method`, `url.path`,
/// `http.route` (when a router matched a route), `network.protocol.version`
/// and `http.response.status_code`, and is
/// logged at `error` for a 5xx response and at `info` otherwise. A gRPC
/// call's event carries `rpc.system`, `rpc.service`, `rpc.method` and
/// `rpc.grpc.status_code`, and is logged at `error` for the codes that
/// report a server-side failure (`UNKNOWN`, `DEADLINE_EXCEEDED`,
/// `UNIMPLEMENTED`, `INTERNAL`, `UNAVAILABLE`, `DATA_LOSS`) and at `info`
/// otherwise.
///
/// Both carry `request_id`, `duration_ms`, `http.response.body.size` (the
/// bytes sent) and `aborted`, plus `trace_id` when trace context was
/// accepted from a trusted upstream. The query string is never logged.
///
/// A record dropped without [`finish`](Self::finish) is reported as
/// aborted, so every request is logged exactly once.
#[derive(Debug)]
#[must_use = "an access log is emitted when it is finished or dropped"]
pub struct AccessLog {
	span: Span,
	protocol: Protocol,
	method: Method,
	path: Arc<str>,
	route: Option<Arc<std::sync::Mutex<Option<Arc<str>>>>>,
	request_id: RequestId,
	trace_id: Option<Arc<str>>,
	started: Instant,
	status: Option<StatusCode>,
	grpc_status: Option<i32>,
	bytes_sent: u64,
	emitted: bool,
}

/// The protocol whose fields an access log event carries.
#[derive(Debug, Clone, Copy)]
enum Protocol {
	Http(Version),
	Grpc,
}

impl AccessLog {
	#[allow(
		clippy::too_many_arguments,
		reason = "Internal constructor called only from EnteredRequest::access_log with distinct entry fields."
	)]
	pub(super) fn new(
		span: Span,
		method: Method,
		path: Arc<str>,
		route: Arc<std::sync::Mutex<Option<Arc<str>>>>,
		version: Version,
		request_id: RequestId,
		trace_id: Option<Arc<str>>,
		started: Instant,
	) -> Self {
		Self::with_protocol(
			Protocol::Http(version),
			span,
			method,
			path,
			Some(route),
			request_id,
			trace_id,
			started,
		)
	}

	pub(super) fn new_grpc(
		span: Span,
		path: Arc<str>,
		request_id: RequestId,
		trace_id: Option<Arc<str>>,
		started: Instant,
	) -> Self {
		Self::with_protocol(
			Protocol::Grpc,
			span,
			Method::POST,
			path,
			None,
			request_id,
			trace_id,
			started,
		)
	}

	#[allow(
		clippy::too_many_arguments,
		reason = "Internal constructor shared by new and new_grpc with distinct protocol fields."
	)]
	fn with_protocol(
		protocol: Protocol,
		span: Span,
		method: Method,
		path: Arc<str>,
		route: Option<Arc<std::sync::Mutex<Option<Arc<str>>>>>,
		request_id: RequestId,
		trace_id: Option<Arc<str>>,
		started: Instant,
	) -> Self {
		Self {
			span,
			protocol,
			method,
			path,
			route,
			request_id,
			trace_id,
			started,
			status: None,
			grpc_status: None,
			bytes_sent: 0,
			emitted: false,
		}
	}

	/// The request span associated with this access log.
	pub fn span(&self) -> &Span {
		&self.span
	}

	/// Count `bytes` more response body bytes as sent.
	pub fn record_bytes(&mut self, bytes: u64) {
		self.bytes_sent = self.bytes_sent.saturating_add(bytes);
	}

	/// The response body bytes counted so far.
	pub fn bytes_sent(&self) -> u64 {
		self.bytes_sent
	}

	/// Record the HTTP status of the response being sent.
	pub fn set_status(&mut self, status: StatusCode) {
		self.status = Some(status);
	}

	/// The HTTP response status, or `None` while no response exists.
	pub fn status(&self) -> Option<StatusCode> {
		self.status
	}

	/// Record the gRPC status code of the call, from the `grpc-status`
	/// response header or trailer.
	///
	/// Also records `rpc.grpc.status_code` on the request span, and marks
	/// the span as failed for codes that report a server-side failure.
	pub fn set_grpc_status(&mut self, code: i32) {
		self.grpc_status = Some(code);
		self.span.record("rpc.grpc.status_code", code);
		if is_grpc_server_error(code) {
			self.span.record("otel.status_code", "error");
		}
	}

	/// The gRPC status code, or `None` while it is unknown.
	pub fn grpc_status(&self) -> Option<i32> {
		self.grpc_status
	}

	/// Emit the access log event.
	///
	/// `aborted` reports that the response was not sent completely, for
	/// example because the client disconnected or the body stream failed.
	pub fn finish(mut self, aborted: bool) {
		self.emit(aborted);
	}

	fn emit(&mut self, aborted: bool) {
		if self.emitted {
			return;
		}
		self.emitted = true;
		let duration_ms = self.started.elapsed().as_secs_f64() * 1000.0;
		let _entered = self.span.enter();
		match self.protocol {
			Protocol::Http(version) => self.emit_http(version, duration_ms, aborted),
			Protocol::Grpc => self.emit_grpc(duration_ms, aborted),
		}
	}

	fn emit_http(&self, version: Version, duration_ms: f64, aborted: bool) {
		let status = self.status.map(|status| status.as_u16());
		let route = self
			.route
			.as_ref()
			.and_then(|slot| slot.lock().unwrap_or_else(|e| e.into_inner()).clone());
		macro_rules! access_event {
			($level:expr) => {
				tracing::event!(
					target: ACCESS_LOG_TARGET,
					$level,
					http.request.method = %self.method,
					url.path = &*self.path,
					http.route = route.as_deref(),
					network.protocol.version = protocol_version(version),
					http.response.status_code = status,
					request_id = %self.request_id,
					trace_id = self.trace_id.as_deref(),
					duration_ms,
					http.response.body.size = self.bytes_sent,
					aborted,
					"request finished",
				)
			};
		}
		if self.status.is_some_and(|status| status.is_server_error()) {
			access_event!(Level::ERROR);
		} else {
			access_event!(Level::INFO);
		}
	}

	fn emit_grpc(&self, duration_ms: f64, aborted: bool) {
		let (service, method) = grpc_service_method(&self.path);
		macro_rules! access_event {
			($level:expr) => {
				tracing::event!(
					target: ACCESS_LOG_TARGET,
					$level,
					rpc.system = "grpc",
					rpc.service = service,
					rpc.method = method,
					rpc.grpc.status_code = self.grpc_status,
					request_id = %self.request_id,
					trace_id = self.trace_id.as_deref(),
					duration_ms,
					http.response.body.size = self.bytes_sent,
					aborted,
					"call finished",
				)
			};
		}
		if self.grpc_status.is_some_and(is_grpc_server_error) {
			access_event!(Level::ERROR);
		} else {
			access_event!(Level::INFO);
		}
	}
}

impl Drop for AccessLog {
	fn drop(&mut self) {
		self.emit(true);
	}
}

fn is_grpc_server_error(code: i32) -> bool {
	GRPC_SERVER_ERROR_CODES.contains(&code)
}

/// The OpenTelemetry `network.protocol.version` value of an HTTP version.
fn protocol_version(version: Version) -> &'static str {
	match version {
		Version::HTTP_09 => "0.9",
		Version::HTTP_10 => "1.0",
		Version::HTTP_11 => "1.1",
		Version::HTTP_2 => "2",
		Version::HTTP_3 => "3",
		_ => "unknown",
	}
}
