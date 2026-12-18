use super::request_id::RequestId;
use hyper::{Method, StatusCode, Version};
use std::sync::Arc;
use std::time::Instant;
use tracing::{Level, Span};

/// `tracing` target of access log events.
pub const ACCESS_LOG_TARGET: &str = "reinhardt::access";

/// `tracing` target of error detail events.
pub const ERROR_DETAIL_TARGET: &str = "reinhardt::error";

/// The access log record of one request.
///
/// The server creates one when the request enters, sets the status once
/// the response exists, and finishes it when the response has been fully
/// sent or aborted. Finishing emits one
/// event with target [`ACCESS_LOG_TARGET`] inside the request span: `error`
/// for a 5xx response, `info` otherwise.
///
/// The event carries `http.request.method`, `url.path`,
/// `network.protocol.version`, `http.response.status_code`, `request_id`,
/// `duration_ms`, `http.response.body.size` (the bytes sent) and `aborted`,
/// plus `trace_id` when trace context was accepted from a trusted upstream.
/// The query string is never logged.
///
/// A record dropped without [`finish`](Self::finish) is reported as
/// aborted, so every request is logged exactly once.
#[derive(Debug)]
#[must_use = "an access log is emitted when it is finished or dropped"]
pub struct AccessLog {
	span: Span,
	method: Method,
	path: Arc<str>,
	version: Version,
	request_id: RequestId,
	trace_id: Option<Arc<str>>,
	started: Instant,
	status: Option<StatusCode>,
	bytes_sent: u64,
	emitted: bool,
}

impl AccessLog {
	pub(super) fn new(
		span: Span,
		method: Method,
		path: Arc<str>,
		version: Version,
		request_id: RequestId,
		trace_id: Option<Arc<str>>,
		started: Instant,
	) -> Self {
		Self {
			span,
			method,
			path,
			version,
			request_id,
			trace_id,
			started,
			status: None,
			bytes_sent: 0,
			emitted: false,
		}
	}

	/// Count `bytes` more response body bytes as sent.
	pub fn record_bytes(&mut self, bytes: u64) {
		self.bytes_sent = self.bytes_sent.saturating_add(bytes);
	}

	/// The response body bytes counted so far.
	pub fn bytes_sent(&self) -> u64 {
		self.bytes_sent
	}

	/// Record the status of the response being sent.
	pub fn set_status(&mut self, status: StatusCode) {
		self.status = Some(status);
	}

	/// The response status, or `None` while no response exists.
	pub fn status(&self) -> Option<StatusCode> {
		self.status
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
		let status = self.status.map(|status| status.as_u16());
		let _entered = self.span.enter();
		macro_rules! access_event {
			($level:expr) => {
				tracing::event!(
					target: ACCESS_LOG_TARGET,
					$level,
					http.request.method = %self.method,
					url.path = &*self.path,
					network.protocol.version = protocol_version(self.version),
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
}

impl Drop for AccessLog {
	fn drop(&mut self) {
		self.emit(true);
	}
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
