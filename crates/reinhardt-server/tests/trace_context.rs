//! Both HTTP listeners accept W3C trace context only from trusted upstreams,
//! record its trace id on the access log, hand it to handlers, and run the
//! request span hook before the request span is entered.
use reinhardt_http::{ACCESS_LOG_TARGET, Handler};
use reinhardt_server::{
	Http2Server, HttpServer, Request, RequestSpanHook, Response, ShutdownCoordinator, TraceContext,
	TrustedUpstreams,
};
use rstest::rstest;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::{net::TcpListener, task::JoinHandle};
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

const TRACE_ID: &str = "4bf92f3577b34da6a3ce929d0e0e4736";
const TRACEPARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

/// Fields of captured access log events.
#[derive(Clone, Default)]
struct AccessEvents(Arc<Mutex<Vec<BTreeMap<String, String>>>>);

impl AccessEvents {
	/// Wait for the access log event; it is emitted after the client may
	/// already have read the response.
	async fn wait_for_one(&self) -> Vec<BTreeMap<String, String>> {
		for _ in 0..200 {
			if !self.0.lock().unwrap().is_empty() {
				break;
			}
			tokio::time::sleep(Duration::from_millis(10)).await;
		}
		self.0.lock().unwrap().clone()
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

impl<S: Subscriber> Layer<S> for AccessEvents {
	fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
		if event.metadata().target() != ACCESS_LOG_TARGET {
			return;
		}
		let mut fields = BTreeMap::new();
		event.record(&mut FieldMap(&mut fields));
		self.0.lock().unwrap().push(fields);
	}
}

/// What the span hook saw for one request.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HookCall {
	trace_id: Option<String>,
	span_was_current: bool,
}

/// Answers with the trace id the handler sees, or an empty body.
struct EchoTraceId;

#[async_trait::async_trait]
impl Handler for EchoTraceId {
	async fn handle(&self, request: Request) -> reinhardt_http::Result<Response> {
		let trace_id = request
			.extensions
			.get::<TraceContext>()
			.map(|context| context.trace_id().to_owned())
			.unwrap_or_default();
		Ok(Response::ok().with_body(trace_id))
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

async fn serve(
	protocol: Protocol,
	trusted_upstreams: TrustedUpstreams,
	hook_calls: Arc<Mutex<Vec<HookCall>>>,
) -> (String, reqwest::Client, ServerTask) {
	let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
	let address = listener.local_addr().unwrap();
	let coordinator = ShutdownCoordinator::new(Duration::from_secs(1));
	let serving = coordinator.clone();
	let hook = RequestSpanHook::new(move |span, trace_context| {
		hook_calls.lock().unwrap().push(HookCall {
			trace_id: trace_context.map(|context| context.trace_id().to_owned()),
			span_was_current: tracing::Span::current().id() == span.id(),
		});
	});
	let task = tokio::spawn(async move {
		match protocol {
			Protocol::Http1 => HttpServer::new(EchoTraceId)
				.with_trusted_upstreams(trusted_upstreams)
				.with_request_span_hook(hook)
				.listen_on_with_shutdown(listener, serving)
				.await
				.unwrap(),
			Protocol::Http2 => Http2Server::new(EchoTraceId)
				.with_trusted_upstreams(trusted_upstreams)
				.with_request_span_hook(hook)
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
		format!("http://{address}/"),
		client,
		ServerTask { task, coordinator },
	)
}

/// Install a capturing subscriber for the current test thread.
fn capture() -> (AccessEvents, tracing::subscriber::DefaultGuard) {
	let events = AccessEvents::default();
	let subscriber = tracing_subscriber::registry().with(events.clone());
	(events, tracing::subscriber::set_default(subscriber))
}

fn loopback_trusted() -> TrustedUpstreams {
	TrustedUpstreams::parse(["127.0.0.1/32"]).unwrap()
}

#[rstest]
#[case::trusted_valid(Protocol::Http1, loopback_trusted(), TRACEPARENT, Some(TRACE_ID))]
#[case::trusted_valid(Protocol::Http2, loopback_trusted(), TRACEPARENT, Some(TRACE_ID))]
#[case::untrusted(Protocol::Http1, TrustedUpstreams::none(), TRACEPARENT, None)]
#[case::untrusted(Protocol::Http2, TrustedUpstreams::none(), TRACEPARENT, None)]
#[case::trusted_malformed(Protocol::Http1, loopback_trusted(), "00-not-a-trace-01", None)]
#[case::trusted_malformed(Protocol::Http2, loopback_trusted(), "00-not-a-trace-01", None)]
#[tokio::test]
async fn trace_context_is_accepted_only_when_trusted_and_valid(
	#[case] protocol: Protocol,
	#[case] trusted_upstreams: TrustedUpstreams,
	#[case] traceparent: &str,
	#[case] expected: Option<&str>,
) {
	// Arrange
	let (events, _guard) = capture();
	let hook_calls = Arc::new(Mutex::new(Vec::new()));
	let (url, client, _server) = serve(protocol, trusted_upstreams, Arc::clone(&hook_calls)).await;

	// Act
	let body = client
		.get(&url)
		.header("traceparent", traceparent)
		.header("tracestate", "vendor=value")
		.send()
		.await
		.unwrap()
		.text()
		.await
		.unwrap();
	let events = events.wait_for_one().await;

	// Assert
	assert_eq!(body, expected.unwrap_or_default());
	assert_eq!(
		*hook_calls.lock().unwrap(),
		vec![HookCall {
			trace_id: expected.map(str::to_owned),
			span_was_current: false,
		}]
	);
	assert_eq!(events.len(), 1, "{events:?}");
	assert_eq!(events[0].get("trace_id").map(String::as_str), expected);
}
