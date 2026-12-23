//! Both HTTP listeners emit exactly one access log event per request, and
//! turning an error into a response emits one error detail event.
use bytes::Bytes;
use reinhardt_http::{ACCESS_LOG_TARGET, ERROR_DETAIL_TARGET, Handler};
use reinhardt_server::{Http2Server, HttpServer, Request, Response, ShutdownCoordinator};
use rstest::rstest;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::{net::TcpListener, task::JoinHandle};
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

/// One captured `tracing` event.
#[derive(Debug, Clone)]
struct Captured {
	target: String,
	level: Level,
	fields: BTreeMap<String, String>,
}

impl Captured {
	fn field(&self, name: &str) -> &str {
		self.fields
			.get(name)
			.unwrap_or_else(|| panic!("event lacks {name}: {self:?}"))
	}
}

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<Captured>>>);

impl Capture {
	fn with_target(&self, target: &str) -> Vec<Captured> {
		self.0
			.lock()
			.unwrap()
			.iter()
			.filter(|event| event.target == target)
			.cloned()
			.collect()
	}

	/// Wait until `count` events with `target` exist; the access log is
	/// emitted after the client may already have read the response.
	async fn wait_for(&self, target: &str, count: usize) -> Vec<Captured> {
		for _ in 0..200 {
			let events = self.with_target(target);
			if events.len() >= count {
				// Give a duplicate emission the chance to show up.
				tokio::time::sleep(Duration::from_millis(20)).await;
				return self.with_target(target);
			}
			tokio::time::sleep(Duration::from_millis(10)).await;
		}
		self.with_target(target)
	}

	fn all_field_values(&self) -> Vec<String> {
		self.0
			.lock()
			.unwrap()
			.iter()
			.flat_map(|event| event.fields.values().cloned())
			.collect()
	}
}

struct FieldMap<'a>(&'a mut BTreeMap<String, String>);

impl Visit for FieldMap<'_> {
	fn record_str(&mut self, field: &Field, value: &str) {
		self.0.insert(field.name().to_owned(), value.to_owned());
	}

	fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
		self.0.insert(field.name().to_owned(), format!("{value:?}"));
	}
}

impl<S: Subscriber> Layer<S> for Capture {
	fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
		let mut fields = BTreeMap::new();
		event.record(&mut FieldMap(&mut fields));
		self.0.lock().unwrap().push(Captured {
			target: event.metadata().target().to_owned(),
			level: *event.metadata().level(),
			fields,
		});
	}
}

/// Answers by path: `/ok`, `/missing` (404 error), `/broken` (500 error),
/// `/stream-fails` (a body stream that fails after one chunk), `/empty` (204).
struct Routes;

#[async_trait::async_trait]
impl Handler for Routes {
	async fn handle(&self, request: Request) -> reinhardt_http::Result<Response> {
		match request.path() {
			"/missing" => Err(reinhardt_http::Error::NotFound("no such page".into())),
			"/broken" => Err(reinhardt_http::Error::Internal("database down".into())),
			"/stream-fails" => {
				let chunks = futures_util::stream::iter([
					Ok(Bytes::from_static(b"partial")),
					Err(std::io::Error::other("producer failed").into()),
				]);
				Ok(Response::ok().with_stream(chunks))
			}
			"/empty" => Ok(Response::no_content()),
			_ => Ok(Response::ok().with_body("hello")),
		}
	}
}

#[derive(Clone, Copy, Debug)]
enum Protocol {
	Http1,
	Http2,
}

/// Shuts the server down when the test ends, including on panic.
struct ServerTask {
	task: JoinHandle<()>,
	coordinator: ShutdownCoordinator,
}

impl Drop for ServerTask {
	fn drop(&mut self) {
		self.coordinator.shutdown();
		self.task.abort();
	}
}

async fn serve(protocol: Protocol) -> (String, reqwest::Client, ServerTask) {
	let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
	let address = listener.local_addr().unwrap();
	let coordinator = ShutdownCoordinator::new(Duration::from_secs(1));
	let serving = coordinator.clone();
	let task = tokio::spawn(async move {
		match protocol {
			Protocol::Http1 => HttpServer::new(Routes)
				.with_max_body_size(4)
				.listen_on_with_shutdown(listener, serving)
				.await
				.unwrap(),
			Protocol::Http2 => Http2Server::new(Routes)
				.with_max_body_size(4)
				.listen_on_with_shutdown(listener, serving)
				.await
				.unwrap(),
		}
	});
	let client = reqwest::Client::builder().timeout(Duration::from_secs(10));
	let client = match protocol {
		Protocol::Http1 => client.http1_only(),
		Protocol::Http2 => client.http2_prior_knowledge(),
	}
	.build()
	.unwrap();
	(
		format!("http://{address}"),
		client,
		ServerTask { task, coordinator },
	)
}

/// Install a capturing subscriber for the current test thread.
fn capture() -> (Capture, tracing::subscriber::DefaultGuard) {
	let capture = Capture::default();
	let subscriber = tracing_subscriber::registry().with(capture.clone());
	(capture, tracing::subscriber::set_default(subscriber))
}

#[rstest]
#[case::http1(Protocol::Http1)]
#[case::http2(Protocol::Http2)]
#[tokio::test]
async fn completed_request_emits_one_access_event(#[case] protocol: Protocol) {
	// Arrange
	let (capture, _guard) = capture();
	let (base, client, _server) = serve(protocol).await;

	// Act
	let response = client
		.get(format!("{base}/ok?token=secret-value"))
		.send()
		.await
		.unwrap();
	let request_id = response.headers()["x-request-id"]
		.to_str()
		.unwrap()
		.to_owned();
	assert_eq!(response.text().await.unwrap(), "hello");
	let events = capture.wait_for(ACCESS_LOG_TARGET, 1).await;

	// Assert
	assert_eq!(events.len(), 1, "{events:?}");
	let event = &events[0];
	assert_eq!(event.level, Level::INFO);
	assert_eq!(event.field("http.request.method"), "GET");
	assert_eq!(event.field("url.path"), "/ok");
	assert_eq!(event.field("http.response.status_code"), "200");
	assert_eq!(event.field("http.response.body.size"), "5");
	assert_eq!(event.field("request_id"), request_id);
	assert_eq!(event.field("aborted"), "false");
	assert!(
		capture
			.all_field_values()
			.iter()
			.all(|value| !value.contains("secret-value")),
		"the query string must never be logged"
	);
}

#[rstest]
#[case::http1(Protocol::Http1)]
#[case::http2(Protocol::Http2)]
#[tokio::test]
async fn body_limit_rejection_emits_one_access_event(#[case] protocol: Protocol) {
	// Arrange
	let (capture, _guard) = capture();
	let (base, client, _server) = serve(protocol).await;

	// Act
	let response = client
		.post(format!("{base}/ok"))
		.body("too large")
		.send()
		.await
		.unwrap();
	let status = response.status();
	drop(response.bytes().await);
	let events = capture.wait_for(ACCESS_LOG_TARGET, 1).await;

	// Assert
	assert_eq!(status, reqwest::StatusCode::PAYLOAD_TOO_LARGE);
	assert_eq!(events.len(), 1, "{events:?}");
	assert_eq!(events[0].field("http.response.status_code"), "413");
	assert_eq!(events[0].level, Level::INFO);
}

#[rstest]
#[case::http1(Protocol::Http1)]
#[case::http2(Protocol::Http2)]
#[tokio::test]
async fn failed_body_stream_is_logged_as_aborted(#[case] protocol: Protocol) {
	// Arrange
	let (capture, _guard) = capture();
	let (base, client, _server) = serve(protocol).await;

	// Act: the client sees a truncated or reset response, depending on
	// whether the failure happens before the response head is flushed.
	if let Ok(response) = client.get(format!("{base}/stream-fails")).send().await {
		assert!(response.bytes().await.is_err());
	}
	let events = capture.wait_for(ACCESS_LOG_TARGET, 1).await;

	// Assert
	assert_eq!(events.len(), 1, "{events:?}");
	assert_eq!(events[0].field("aborted"), "true");
	assert_eq!(events[0].field("http.response.body.size"), "7");
}

#[rstest]
#[case::http1(Protocol::Http1)]
#[case::http2(Protocol::Http2)]
#[tokio::test]
async fn bodyless_response_is_logged_as_complete(#[case] protocol: Protocol) {
	// Arrange
	let (capture, _guard) = capture();
	let (base, client, _server) = serve(protocol).await;

	// Act
	let no_content = client.get(format!("{base}/empty")).send().await.unwrap();
	let head = client.head(format!("{base}/ok")).send().await.unwrap();
	let events = capture.wait_for(ACCESS_LOG_TARGET, 2).await;

	// Assert
	assert_eq!(no_content.status(), reqwest::StatusCode::NO_CONTENT);
	assert_eq!(head.status(), reqwest::StatusCode::OK);
	assert_eq!(events.len(), 2, "{events:?}");
	assert!(
		events.iter().all(|event| event.field("aborted") == "false"),
		"{events:?}"
	);
}

#[rstest]
#[case::client_error("/missing", "404", Level::DEBUG, Level::INFO)]
#[case::server_error("/broken", "500", Level::ERROR, Level::ERROR)]
#[tokio::test]
async fn error_response_emits_error_detail_event(
	#[case] path: &str,
	#[case] status: &str,
	#[case] detail_level: Level,
	#[case] access_level: Level,
) {
	// Arrange
	let (capture, _guard) = capture();
	let (base, client, _server) = serve(Protocol::Http1).await;

	// Act
	let response = client.get(format!("{base}{path}")).send().await.unwrap();
	let _ = response.bytes().await;
	let access = capture.wait_for(ACCESS_LOG_TARGET, 1).await;
	let details = capture.with_target(ERROR_DETAIL_TARGET);

	// Assert
	assert_eq!(details.len(), 1, "{details:?}");
	assert_eq!(details[0].level, detail_level);
	assert_eq!(details[0].field("http.response.status_code"), status);
	assert!(!details[0].field("error.type").is_empty());
	assert_eq!(access.len(), 1, "{access:?}");
	assert_eq!(access[0].level, access_level);
	assert_eq!(access[0].field("http.response.status_code"), status);
}

#[rstest]
#[tokio::test]
async fn streaming_response_body_polls_inside_request_span() {
	// Arrange
	struct SpanCheckingStream {
		observed_in_span: Arc<Mutex<Vec<bool>>>,
	}

	#[async_trait::async_trait]
	impl Handler for SpanCheckingStream {
		async fn handle(&self, _request: Request) -> reinhardt_http::Result<Response> {
			let expected = tracing::Span::current().id();
			let observed = Arc::clone(&self.observed_in_span);
			let mut sent = false;
			let stream = futures_util::stream::poll_fn(move |_| {
				if sent {
					std::task::Poll::Ready(None)
				} else {
					sent = true;
					observed
						.lock()
						.unwrap()
						.push(tracing::Span::current().id() == expected && expected.is_some());
					std::task::Poll::Ready(Some(Ok(Bytes::from_static(b"chunk"))))
				}
			});
			Ok(Response::ok().with_stream(stream))
		}
	}

	let (capture, _guard) = capture();
	let observed = Arc::new(Mutex::new(Vec::new()));
	let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
	let address = listener.local_addr().unwrap();
	let coordinator = ShutdownCoordinator::new(Duration::from_secs(1));
	let serving = coordinator.clone();
	let handler = SpanCheckingStream {
		observed_in_span: Arc::clone(&observed),
	};
	let _server = ServerTask {
		task: tokio::spawn(async move {
			HttpServer::new(handler)
				.listen_on_with_shutdown(listener, serving)
				.await
				.unwrap();
		}),
		coordinator,
	};

	// Act
	let response = reqwest::Client::new()
		.get(format!("http://{address}/stream"))
		.send()
		.await
		.unwrap();
	assert_eq!(response.text().await.unwrap(), "chunk");
	let events = capture.wait_for(ACCESS_LOG_TARGET, 1).await;

	// Assert
	assert_eq!(events.len(), 1, "{events:?}");
	assert_eq!(*observed.lock().unwrap(), vec![true]);
}

#[rstest]
#[tokio::test]
async fn error_detail_events_never_leak_raw_request_values() {
	// Arrange
	struct CanaryErrorHandler;

	#[async_trait::async_trait]
	impl Handler for CanaryErrorHandler {
		async fn handle(&self, request: Request) -> reinhardt_http::Result<Response> {
			let query = request.uri.query().unwrap_or_default().to_owned();
			let header = request
				.headers
				.get("x-canary")
				.and_then(|value| value.to_str().ok())
				.unwrap_or_default()
				.to_owned();
			let body = String::from_utf8_lossy(request.body().as_ref()).into_owned();
			let detail = format!("q={query} h={header} b={body}");
			match request.path() {
				"/validation" => Err(reinhardt_http::Error::Validation(detail)),
				_ => Err(reinhardt_http::Error::Internal(detail)),
			}
		}
	}

	let (capture, _guard) = capture();
	let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
	let address = listener.local_addr().unwrap();
	let coordinator = ShutdownCoordinator::new(Duration::from_secs(1));
	let serving = coordinator.clone();
	let _server = ServerTask {
		task: tokio::spawn(async move {
			HttpServer::new(CanaryErrorHandler)
				.listen_on_with_shutdown(listener, serving)
				.await
				.unwrap();
		}),
		coordinator,
	};
	let client = reqwest::Client::new();

	// Act: trigger both a 4xx validation error and a 5xx internal error carrying request canaries.
	for path in ["/validation", "/internal"] {
		let response = client
			.post(format!("http://{address}{path}?secret=QUERY_CANARY_111"))
			.header("x-canary", "HEADER_CANARY_222")
			.body("BODY_CANARY_333")
			.send()
			.await
			.unwrap();
		let _ = response.bytes().await;
	}
	let access = capture.wait_for(ACCESS_LOG_TARGET, 2).await;
	let details = capture.with_target(ERROR_DETAIL_TARGET);

	// Assert
	assert_eq!(access.len(), 2, "{access:?}");
	assert_eq!(details.len(), 2, "{details:?}");
	assert!(details.iter().any(|event| {
		event.level == Level::DEBUG
			&& event.field("http.response.status_code") == "400"
			&& event.field("error.type") == "Validation"
	}));
	assert!(details.iter().any(|event| {
		event.level == Level::ERROR
			&& event.field("http.response.status_code") == "500"
			&& event.field("error.type") == "Internal"
	}));
	for canary in ["QUERY_CANARY_111", "HEADER_CANARY_222", "BODY_CANARY_333"] {
		assert!(
			capture
				.all_field_values()
				.iter()
				.all(|value| !value.contains(canary)),
			"captured events leaked {canary}: {details:?} {access:?}"
		);
	}
}
