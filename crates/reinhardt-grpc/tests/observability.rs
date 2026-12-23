//! `RequestObservabilityLayer` gives gRPC calls the same request id, trace
//! context and access log as HTTP requests, and logs streaming calls when
//! the stream ends.
use reinhardt_grpc::RequestObservabilityLayer;
use reinhardt_grpc::proto::graphql::{
	GraphQlRequest, GraphQlResponse, SubscriptionEvent,
	graph_ql_service_client::GraphQlServiceClient,
	graph_ql_service_server::{GraphQlService, GraphQlServiceServer},
};
use reinhardt_http::{ACCESS_LOG_TARGET, RequestEntry, RequestId, TraceContext, TrustedUpstreams};
use rstest::rstest;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_stream::wrappers::{ReceiverStream, TcpListenerStream};
use tonic::transport::Channel;
use tonic::{Code, Request, Response, Status};
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

const TRACE_ID: &str = "4bf92f3577b34da6a3ce929d0e0e4736";
const TRACEPARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

/// One captured access log event.
#[derive(Debug, Clone)]
struct AccessEvent {
	level: Level,
	fields: BTreeMap<String, String>,
}

impl AccessEvent {
	fn field(&self, name: &str) -> &str {
		self.fields
			.get(name)
			.unwrap_or_else(|| panic!("event lacks {name}: {self:?}"))
	}
}

#[derive(Clone, Default)]
struct AccessEvents(Arc<Mutex<Vec<AccessEvent>>>);

impl AccessEvents {
	fn snapshot(&self) -> Vec<AccessEvent> {
		self.0.lock().unwrap().clone()
	}

	/// Wait for the access log event; it is emitted after the client may
	/// already have read the response.
	async fn wait_for_one(&self) -> Vec<AccessEvent> {
		for _ in 0..200 {
			if !self.0.lock().unwrap().is_empty() {
				// Give a duplicate emission the chance to show up.
				tokio::time::sleep(Duration::from_millis(20)).await;
				break;
			}
			tokio::time::sleep(Duration::from_millis(10)).await;
		}
		self.snapshot()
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
		self.0.lock().unwrap().push(AccessEvent {
			level: *event.metadata().level(),
			fields,
		});
	}
}

/// Answers `ExecuteQuery` with the request id and trace id the handler
/// sees, or with `INTERNAL` for the query `fail`; `ExecuteMutation` with
/// `NOT_FOUND`; and `ExecuteSubscription` with events the test sends.
struct Probe {
	subscription: Mutex<Option<mpsc::Receiver<Result<SubscriptionEvent, Status>>>>,
}

#[tonic::async_trait]
impl GraphQlService for Probe {
	async fn execute_query(
		&self,
		request: Request<GraphQlRequest>,
	) -> Result<Response<GraphQlResponse>, Status> {
		if request.get_ref().query == "fail" {
			return Err(Status::internal("resolver failed"));
		}
		let request_id = request
			.extensions()
			.get::<RequestId>()
			.map(|id| id.as_str().to_owned())
			.unwrap_or_default();
		let trace_id = request
			.extensions()
			.get::<TraceContext>()
			.map(|context| context.trace_id().to_owned())
			.unwrap_or_default();
		Ok(Response::new(GraphQlResponse {
			data: Some(format!("{request_id}|{trace_id}")),
			errors: vec![],
			extensions: None,
		}))
	}

	async fn execute_mutation(
		&self,
		_: Request<GraphQlRequest>,
	) -> Result<Response<GraphQlResponse>, Status> {
		Err(Status::not_found("no such record"))
	}

	type ExecuteSubscriptionStream = ReceiverStream<Result<SubscriptionEvent, Status>>;

	async fn execute_subscription(
		&self,
		_: Request<GraphQlRequest>,
	) -> Result<Response<Self::ExecuteSubscriptionStream>, Status> {
		let receiver = self
			.subscription
			.lock()
			.unwrap()
			.take()
			.ok_or_else(|| Status::failed_precondition("one subscription per test"))?;
		Ok(Response::new(ReceiverStream::new(receiver)))
	}
}

/// Aborts the server task when the test ends, including on panic.
struct RunningServer {
	task: JoinHandle<Result<(), tonic::transport::Error>>,
}

impl Drop for RunningServer {
	fn drop(&mut self) {
		self.task.abort();
	}
}

struct Setup {
	client: GraphQlServiceClient<Channel>,
	events: AccessEvents,
	subscription: mpsc::Sender<Result<SubscriptionEvent, Status>>,
	_server: RunningServer,
	_guard: tracing::subscriber::DefaultGuard,
}

async fn serve(trusted_upstreams: TrustedUpstreams) -> Setup {
	let events = AccessEvents::default();
	let guard =
		tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));
	let (subscription, receiver) = mpsc::channel(4);
	let probe = Probe {
		subscription: Mutex::new(Some(receiver)),
	};
	let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
	let endpoint = format!("http://{}", listener.local_addr().unwrap());
	let entry = RequestEntry::default().with_trusted_upstreams(trusted_upstreams);
	let task = tokio::spawn(
		tonic::transport::Server::builder()
			.layer(RequestObservabilityLayer::new(entry))
			.add_service(GraphQlServiceServer::new(probe))
			.serve_with_incoming(TcpListenerStream::new(listener)),
	);
	let client = GraphQlServiceClient::connect(endpoint).await.unwrap();
	Setup {
		client,
		events,
		subscription,
		_server: RunningServer { task },
		_guard: guard,
	}
}

fn query(text: &str) -> Request<GraphQlRequest> {
	Request::new(GraphQlRequest {
		query: text.to_owned(),
		variables: None,
		operation_name: None,
	})
}

#[rstest]
#[tokio::test]
async fn unary_call_emits_one_access_event() {
	// Arrange
	let mut setup = serve(TrustedUpstreams::none()).await;

	// Act
	let response = setup.client.execute_query(query("{ ok }")).await.unwrap();
	let events = setup.events.wait_for_one().await;

	// Assert
	let response_request_id = response
		.metadata()
		.get("x-request-id")
		.unwrap()
		.to_str()
		.unwrap()
		.to_owned();
	let data = response.into_inner().data.unwrap();
	assert_eq!(data, format!("{response_request_id}|"));
	assert_eq!(events.len(), 1, "{events:?}");
	let event = &events[0];
	assert_eq!(event.level, Level::INFO);
	assert_eq!(event.field("rpc.system"), "grpc");
	assert_eq!(
		event.field("rpc.service"),
		"reinhardt.graphql.GraphQLService"
	);
	assert_eq!(event.field("rpc.method"), "ExecuteQuery");
	assert_eq!(event.field("rpc.grpc.status_code"), "0");
	assert_eq!(event.field("request_id"), response_request_id);
	assert_eq!(event.field("aborted"), "false");
	assert_ne!(event.field("http.response.body.size"), "0");
}

#[rstest]
#[tokio::test]
async fn server_streaming_call_is_logged_when_the_stream_ends() {
	// Arrange
	let mut setup = serve(TrustedUpstreams::none()).await;
	let mut stream = setup
		.client
		.execute_subscription(query("subscription { ticks }"))
		.await
		.unwrap()
		.into_inner();
	let event = SubscriptionEvent {
		id: "1".to_owned(),
		event_type: "tick".to_owned(),
		payload: None,
		timestamp: None,
	};

	// Act
	setup.subscription.send(Ok(event.clone())).await.unwrap();
	let first = stream.message().await.unwrap();
	tokio::time::sleep(Duration::from_millis(50)).await;
	let logged_while_open = setup.events.snapshot().len();
	setup.subscription.send(Ok(event)).await.unwrap();
	drop(setup.subscription);
	let mut received = usize::from(first.is_some());
	while stream.message().await.unwrap().is_some() {
		received += 1;
	}
	let events = setup.events.wait_for_one().await;

	// Assert
	assert_eq!(received, 2);
	assert_eq!(
		logged_while_open, 0,
		"an open stream must not be logged yet"
	);
	assert_eq!(events.len(), 1, "{events:?}");
	assert_eq!(events[0].field("rpc.method"), "ExecuteSubscription");
	assert_eq!(events[0].field("rpc.grpc.status_code"), "0");
	assert_eq!(events[0].field("aborted"), "false");
}

#[rstest]
#[case::server_error("fail", Code::Internal, Level::ERROR)]
#[case::client_error("mutation", Code::NotFound, Level::INFO)]
#[tokio::test]
async fn trailers_only_error_status_is_logged(
	#[case] call: &str,
	#[case] code: Code,
	#[case] level: Level,
) {
	// Arrange
	let mut setup = serve(TrustedUpstreams::none()).await;

	// Act
	let status = if call == "mutation" {
		setup.client.execute_mutation(query("mutation { x }")).await
	} else {
		setup.client.execute_query(query(call)).await
	}
	.unwrap_err();
	let events = setup.events.wait_for_one().await;

	// Assert
	assert_eq!(status.code(), code);
	assert!(status.metadata().get("x-request-id").is_some());
	assert_eq!(events.len(), 1, "{events:?}");
	assert_eq!(events[0].level, level);
	assert_eq!(
		events[0].field("rpc.grpc.status_code"),
		(code as i32).to_string()
	);
	assert_eq!(events[0].field("aborted"), "false");
}

#[rstest]
#[case::trusted(TrustedUpstreams::parse(["127.0.0.1/32"]).unwrap(), true)]
#[case::untrusted(TrustedUpstreams::none(), false)]
#[tokio::test]
async fn inbound_request_id_and_trace_context_need_a_trusted_peer(
	#[case] trusted_upstreams: TrustedUpstreams,
	#[case] trusted: bool,
) {
	// Arrange
	let mut setup = serve(trusted_upstreams).await;
	let mut request = query("{ ok }");
	request
		.metadata_mut()
		.insert("x-request-id", "lb-42".parse().unwrap());
	request
		.metadata_mut()
		.insert("traceparent", TRACEPARENT.parse().unwrap());

	// Act
	let response = setup.client.execute_query(request).await.unwrap();
	let events = setup.events.wait_for_one().await;

	// Assert
	let response_request_id = response
		.metadata()
		.get("x-request-id")
		.unwrap()
		.to_str()
		.unwrap()
		.to_owned();
	let data = response.into_inner().data.unwrap();
	assert_eq!(response_request_id == "lb-42", trusted);
	let expected_trace_id = if trusted { TRACE_ID } else { "" };
	assert_eq!(data, format!("{response_request_id}|{expected_trace_id}"));
	assert_eq!(events.len(), 1, "{events:?}");
	assert_eq!(
		events[0].fields.get("trace_id").map(String::as_str),
		trusted.then_some(TRACE_ID)
	);
}

#[rstest]
#[tokio::test]
async fn cancelled_stream_is_logged_as_aborted() {
	// Arrange
	let mut setup = serve(TrustedUpstreams::none()).await;
	let mut stream = setup
		.client
		.execute_subscription(query("subscription { ticks }"))
		.await
		.unwrap()
		.into_inner();
	setup
		.subscription
		.send(Ok(SubscriptionEvent {
			id: "1".to_owned(),
			event_type: "tick".to_owned(),
			payload: None,
			timestamp: None,
		}))
		.await
		.unwrap();
	stream.message().await.unwrap();

	// Act
	drop(stream);
	let events = setup.events.wait_for_one().await;

	// Assert
	assert_eq!(events.len(), 1, "{events:?}");
	assert_eq!(events[0].field("rpc.method"), "ExecuteSubscription");
	assert_eq!(events[0].field("aborted"), "true");
	assert_eq!(events[0].fields.get("rpc.grpc.status_code"), None);
}
