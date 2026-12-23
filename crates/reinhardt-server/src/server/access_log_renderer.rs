//! A `tracing-subscriber` layer that prints access log events for humans.

use colored::Colorize;
use reinhardt_http::ACCESS_LOG_TARGET;
use std::fmt;
use std::time::Duration;
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context, Layer};

/// Prints access log events in the Django development server format.
///
/// Each event with target [`ACCESS_LOG_TARGET`] becomes one line such as
/// `[18/Dec/2026 14:38:05] "GET /users HTTP/1.1" 200 512 3ms`, coloured by
/// status class. 2xx and 3xx lines go to stdout; 4xx, 5xx and aborted
/// responses go to stderr. gRPC calls print their method and status name,
/// as in `[18/Dec/2026 14:38:05] "gRPC pkg.Users/Get" OK 128 3ms`; calls
/// that did not end with `OK` go to stderr. Other events are ignored, so
/// combine this layer with a formatter for the rest.
///
/// `runserver` installs it automatically. Applications that install their
/// own subscriber can add it to keep the development output:
///
/// ```
/// use reinhardt_server::AccessLogRenderer;
/// use tracing_subscriber::layer::SubscriberExt;
///
/// let subscriber = tracing_subscriber::registry().with(AccessLogRenderer::new());
/// let _guard = tracing::subscriber::set_default(subscriber);
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct AccessLogRenderer {
	_private: (),
}

impl AccessLogRenderer {
	/// Create the renderer.
	pub fn new() -> Self {
		Self::default()
	}
}

impl<S: Subscriber> Layer<S> for AccessLogRenderer {
	fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
		if event.metadata().target() != ACCESS_LOG_TARGET {
			return;
		}
		let mut record = AccessRecord::default();
		event.record(&mut record);
		let timestamp = chrono::Local::now().format("%d/%b/%Y %H:%M:%S");
		let line = record.render(&timestamp.to_string());
		if record.is_failure() {
			eprintln!("{line}");
		} else {
			println!("{line}");
		}
	}
}

/// The access log fields the renderer prints.
#[derive(Debug, Default)]
struct AccessRecord {
	method: String,
	path: String,
	protocol_version: String,
	status: Option<u64>,
	rpc: Option<RpcCall>,
	body_size: u64,
	duration_ms: f64,
	aborted: bool,
}

/// The RPC fields of a gRPC call's access log event.
#[derive(Debug, Default)]
struct RpcCall {
	service: String,
	method: String,
	status: Option<i64>,
}

impl AccessRecord {
	fn is_failure(&self) -> bool {
		match &self.rpc {
			Some(rpc) => self.aborted || rpc.status != Some(0),
			None => self.aborted || self.status.is_none_or(|status| status >= 400),
		}
	}

	fn rpc_mut(&mut self) -> &mut RpcCall {
		self.rpc.get_or_insert_with(RpcCall::default)
	}

	fn render(&self, timestamp: &str) -> String {
		let (request_line, status) = match &self.rpc {
			Some(rpc) => (
				format!("\"gRPC {}/{}\"", rpc.service, rpc.method),
				rpc.status.map_or_else(|| "-".white(), colorize_grpc_status),
			),
			None => (
				format!(
					"\"{} {} {}\"",
					self.method,
					self.path,
					http_version(&self.protocol_version)
				),
				self.status.map_or_else(|| "-".white(), colorize_status),
			),
		};
		let mut line = format!(
			"{} {} {} {} {}",
			format!("[{timestamp}]").dimmed(),
			request_line.white(),
			status,
			self.body_size.to_string().cyan(),
			format_duration(self.duration_ms).dimmed(),
		);
		if self.aborted {
			line.push_str(&format!(" {}", "(aborted)".red()));
		}
		line
	}
}

impl Visit for AccessRecord {
	fn record_str(&mut self, field: &Field, value: &str) {
		match field.name() {
			"url.path" => self.path = value.to_owned(),
			"network.protocol.version" => self.protocol_version = value.to_owned(),
			"http.request.method" => self.method = value.to_owned(),
			"rpc.service" => self.rpc_mut().service = value.to_owned(),
			"rpc.method" => self.rpc_mut().method = value.to_owned(),
			_ => {}
		}
	}

	fn record_i64(&mut self, field: &Field, value: i64) {
		if field.name() == "rpc.grpc.status_code" {
			self.rpc_mut().status = Some(value);
		}
	}

	fn record_u64(&mut self, field: &Field, value: u64) {
		match field.name() {
			"http.response.status_code" => self.status = Some(value),
			"http.response.body.size" => self.body_size = value,
			_ => {}
		}
	}

	fn record_f64(&mut self, field: &Field, value: f64) {
		if field.name() == "duration_ms" {
			self.duration_ms = value;
		}
	}

	fn record_bool(&mut self, field: &Field, value: bool) {
		if field.name() == "aborted" {
			self.aborted = value;
		}
	}

	fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
		// `%value` fields arrive here; their `Debug` output is their `Display`.
		if field.name() == "http.request.method" {
			self.method = format!("{value:?}");
		}
	}
}

/// The request line's HTTP version for a `network.protocol.version` value.
fn http_version(protocol_version: &str) -> String {
	match protocol_version {
		"2" => "HTTP/2.0".to_owned(),
		"3" => "HTTP/3.0".to_owned(),
		version => format!("HTTP/{version}"),
	}
}

fn colorize_status(status: u64) -> colored::ColoredString {
	let text = status.to_string();
	match status {
		200..=299 => text.green().bold(),
		300..=399 => text.cyan().bold(),
		400..=499 => text.yellow().bold(),
		500..=599 => text.red().bold(),
		_ => text.white(),
	}
}

/// The canonical name of a gRPC status code, coloured by outcome: green
/// for `OK`, red for codes that report a server-side failure, yellow
/// otherwise.
fn colorize_grpc_status(code: i64) -> colored::ColoredString {
	const NAMES: [&str; 17] = [
		"OK",
		"CANCELLED",
		"UNKNOWN",
		"INVALID_ARGUMENT",
		"DEADLINE_EXCEEDED",
		"NOT_FOUND",
		"ALREADY_EXISTS",
		"PERMISSION_DENIED",
		"RESOURCE_EXHAUSTED",
		"FAILED_PRECONDITION",
		"ABORTED",
		"OUT_OF_RANGE",
		"UNIMPLEMENTED",
		"INTERNAL",
		"UNAVAILABLE",
		"DATA_LOSS",
		"UNAUTHENTICATED",
	];
	let text = usize::try_from(code)
		.ok()
		.and_then(|index| NAMES.get(index))
		.map_or_else(|| code.to_string(), |name| (*name).to_owned());
	match code {
		0 => text.green().bold(),
		2 | 4 | 12 | 13 | 14 | 15 => text.red().bold(),
		_ => text.yellow().bold(),
	}
}

fn format_duration(duration_ms: f64) -> String {
	let duration = Duration::from_secs_f64((duration_ms / 1000.0).max(0.0));
	if duration.is_zero() {
		return "0ms".to_owned();
	}
	if duration < Duration::from_millis(1) {
		return format!("{}us", duration.as_nanos().div_ceil(1_000));
	}
	if duration < Duration::from_secs(1) {
		return format!("{}ms", duration.as_millis());
	}
	format!("{:.3}s", duration.as_secs_f64())
}

#[cfg(test)]
mod tests {
	use super::*;
	use rstest::rstest;
	use serial_test::serial;

	struct NoColorGuard;

	impl NoColorGuard {
		fn new() -> Self {
			colored::control::set_override(false);
			Self
		}
	}

	impl Drop for NoColorGuard {
		fn drop(&mut self) {
			colored::control::unset_override();
		}
	}

	fn record(status: Option<u64>, aborted: bool) -> AccessRecord {
		AccessRecord {
			method: "GET".to_owned(),
			path: "/users".to_owned(),
			protocol_version: "1.1".to_owned(),
			status,
			rpc: None,
			body_size: 512,
			duration_ms: 3.4,
			aborted,
		}
	}

	fn grpc_record(status: Option<i64>, aborted: bool) -> AccessRecord {
		AccessRecord {
			rpc: Some(RpcCall {
				service: "pkg.Users".to_owned(),
				method: "Get".to_owned(),
				status,
			}),
			body_size: 128,
			duration_ms: 3.4,
			aborted,
			..AccessRecord::default()
		}
	}

	#[rstest]
	#[serial(colored_control)]
	#[case::ok(Some(0), false, "\"gRPC pkg.Users/Get\" OK 128 3ms", false)]
	#[case::not_found(Some(5), false, "\"gRPC pkg.Users/Get\" NOT_FOUND 128 3ms", true)]
	#[case::unknown_code(Some(42), false, "\"gRPC pkg.Users/Get\" 42 128 3ms", true)]
	#[case::aborted(None, true, "\"gRPC pkg.Users/Get\" - 128 3ms (aborted)", true)]
	fn renders_grpc_calls(
		#[case] status: Option<i64>,
		#[case] aborted: bool,
		#[case] expected: &str,
		#[case] failure: bool,
	) {
		// Arrange
		let _no_color = NoColorGuard::new();
		let record = grpc_record(status, aborted);

		// Act
		let line = record.render("18/Dec/2026 14:38:05");

		// Assert
		assert_eq!(line, format!("[18/Dec/2026 14:38:05] {expected}"));
		assert_eq!(record.is_failure(), failure);
	}

	#[rstest]
	#[serial(colored_control)]
	fn renders_the_django_request_line() {
		// Arrange
		let _no_color = NoColorGuard::new();
		let record = record(Some(200), false);

		// Act
		let line = record.render("18/Dec/2026 14:38:05");

		// Assert
		assert_eq!(
			line,
			"[18/Dec/2026 14:38:05] \"GET /users HTTP/1.1\" 200 512 3ms"
		);
	}

	#[rstest]
	#[serial(colored_control)]
	fn marks_aborted_responses() {
		// Arrange
		let _no_color = NoColorGuard::new();
		let record = record(None, true);

		// Act
		let line = record.render("18/Dec/2026 14:38:05");

		// Assert
		assert_eq!(
			line,
			"[18/Dec/2026 14:38:05] \"GET /users HTTP/1.1\" - 512 3ms (aborted)"
		);
	}

	#[rstest]
	#[case::success(Some(200), false, false)]
	#[case::redirect(Some(302), false, false)]
	#[case::client_error(Some(404), false, true)]
	#[case::server_error(Some(503), false, true)]
	#[case::aborted_success(Some(200), true, true)]
	#[case::no_response(None, true, true)]
	fn routes_failures_to_stderr(
		#[case] status: Option<u64>,
		#[case] aborted: bool,
		#[case] failure: bool,
	) {
		// Arrange
		let record = record(status, aborted);

		// Act / Assert
		assert_eq!(record.is_failure(), failure);
	}

	#[rstest]
	#[case::zero(0.0, "0ms")]
	#[case::micros(0.0004, "1us")]
	#[case::millis(12.9, "12ms")]
	#[case::seconds(1500.0, "1.500s")]
	fn formats_durations(#[case] duration_ms: f64, #[case] expected: &str) {
		assert_eq!(format_duration(duration_ms), expected);
	}

	#[rstest]
	#[case::http11("1.1", "HTTP/1.1")]
	#[case::http2("2", "HTTP/2.0")]
	fn maps_protocol_versions(#[case] version: &str, #[case] expected: &str) {
		assert_eq!(http_version(version), expected);
	}
}
