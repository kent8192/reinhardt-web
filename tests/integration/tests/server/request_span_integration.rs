//! A request served by `HttpServer` through a `ServerRouter` carries the
//! route template and the trusted trace id on its `http.request` span.
use reinhardt_http::{Handler, Request, Response, TrustedUpstreams};
use reinhardt_server::{HttpServer, ShutdownCoordinator};
use reinhardt_urls::routers::ServerRouter;
use rstest::rstest;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tracing::Subscriber;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};
use tracing_subscriber::registry::LookupSpan;

const TRACE_ID: &str = "4bf92f3577b34da6a3ce929d0e0e4736";
const TRACEPARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

/// The fields recorded on `http.request` spans.
#[derive(Clone, Default)]
struct RequestSpanFields(Arc<Mutex<BTreeMap<String, String>>>);

struct FieldMap<'a>(&'a mut BTreeMap<String, String>);

impl Visit for FieldMap<'_> {
	fn record_str(&mut self, field: &Field, value: &str) {
		self.0.insert(field.name().to_owned(), value.to_owned());
	}

	fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
		self.0.insert(field.name().to_owned(), format!("{value:?}"));
	}
}

impl<S> Layer<S> for RequestSpanFields
where
	S: Subscriber + for<'a> LookupSpan<'a>,
{
	fn on_new_span(&self, attrs: &Attributes<'_>, _id: &Id, _ctx: Context<'_, S>) {
		if attrs.metadata().name() == "http.request" {
			attrs.record(&mut FieldMap(&mut self.0.lock().unwrap()));
		}
	}

	fn on_record(&self, id: &Id, values: &Record<'_>, ctx: Context<'_, S>) {
		if ctx
			.span(id)
			.is_some_and(|span| span.name() == "http.request")
		{
			values.record(&mut FieldMap(&mut self.0.lock().unwrap()));
		}
	}
}

struct Ok200;

#[async_trait::async_trait]
impl Handler for Ok200 {
	async fn handle(&self, _request: Request) -> reinhardt_http::Result<Response> {
		Ok(Response::ok())
	}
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

#[rstest]
#[tokio::test]
async fn routed_request_span_carries_route_template_and_trace_id() {
	// Arrange
	let fields = RequestSpanFields::default();
	let _guard =
		tracing::subscriber::set_default(tracing_subscriber::registry().with(fields.clone()));
	let router =
		ServerRouter::new().mount("/api/", ServerRouter::new().handler("/users/{id}/", Ok200));
	let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
	let address = listener.local_addr().unwrap();
	let coordinator = ShutdownCoordinator::new(Duration::from_secs(1));
	let serving = coordinator.clone();
	let task = tokio::spawn(async move {
		HttpServer::new(router)
			.with_trusted_upstreams(TrustedUpstreams::parse(["127.0.0.1/32"]).unwrap())
			.listen_on_with_shutdown(listener, serving)
			.await
			.unwrap();
	});
	let _server = ServerTask { task, coordinator };

	// Act
	let status = reqwest::Client::new()
		.get(format!("http://{address}/api/users/42/"))
		.header("traceparent", TRACEPARENT)
		.send()
		.await
		.unwrap()
		.status();
	let recorded = fields.0.lock().unwrap().clone();

	// Assert
	assert_eq!(status, reqwest::StatusCode::OK);
	assert_eq!(
		recorded.get("http.route").map(String::as_str),
		Some("/api/users/{id}/")
	);
	assert_eq!(
		recorded.get("otel.name").map(String::as_str),
		Some("GET /api/users/{id}/")
	);
	assert_eq!(recorded.get("trace_id").map(String::as_str), Some(TRACE_ID));
	assert_eq!(
		recorded
			.get("http.response.status_code")
			.map(String::as_str),
		Some("200")
	);
}
