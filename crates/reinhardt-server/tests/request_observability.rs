//! The request entry step must run on both HTTP listeners: every response
//! carries a request id, inbound ids are adopted only from trusted upstreams,
//! and handlers see the same id and the trusted client address.
use reinhardt_http::Handler;
use reinhardt_server::{
	AdmittedRequest, Http2Server, HttpServer, Request, RequestAdmission, RequestHead,
	RequestIdPolicy, Response, ShutdownCoordinator, TrustedUpstreams,
};
use rstest::rstest;
use std::{sync::Arc, time::Duration};
use tokio::{net::TcpListener, task::JoinHandle};

/// Echoes the request id and client address the handler observes.
struct EchoObservability;

#[async_trait::async_trait]
impl Handler for EchoObservability {
	async fn handle(&self, request: Request) -> reinhardt_http::Result<Response> {
		let request_id = request
			.request_id()
			.map(|id| id.as_str().to_owned())
			.unwrap_or_default();
		let client_ip = request
			.get_client_ip()
			.map(|ip| ip.to_string())
			.unwrap_or_default();
		Ok(Response::ok().with_body(format!("{request_id}|{client_ip}")))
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

struct Setup {
	trusted_upstreams: TrustedUpstreams,
	policy: RequestIdPolicy,
	max_body_size: Option<u64>,
	admission: Option<Arc<dyn RequestAdmission>>,
}

/// Rejects every request before the handler runs.
struct RejectAll;

#[async_trait::async_trait]
impl RequestAdmission for RejectAll {
	async fn admit(&self, _head: RequestHead<'_>) -> Result<AdmittedRequest, Response> {
		Err(Response::new(hyper::StatusCode::SERVICE_UNAVAILABLE))
	}
}

/// Admits every request but allows only a short body receive window.
struct ShortReceiveWindow;

#[async_trait::async_trait]
impl RequestAdmission for ShortReceiveWindow {
	async fn admit(&self, _head: RequestHead<'_>) -> Result<AdmittedRequest, Response> {
		Ok(AdmittedRequest::new(1024, Duration::from_millis(100), ()))
	}
}

impl Default for Setup {
	fn default() -> Self {
		Self {
			trusted_upstreams: TrustedUpstreams::none(),
			policy: RequestIdPolicy::default(),
			max_body_size: None,
			admission: None,
		}
	}
}

async fn serve(protocol: Protocol, setup: Setup) -> (String, reqwest::Client, ServerTask) {
	let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
	let address = listener.local_addr().unwrap();
	let coordinator = ShutdownCoordinator::new(Duration::from_secs(1));
	let serving = coordinator.clone();
	let task = tokio::spawn(async move {
		match protocol {
			Protocol::Http1 => {
				let mut server = HttpServer::new(EchoObservability)
					.with_trusted_upstreams(setup.trusted_upstreams)
					.with_request_id_policy(setup.policy);
				if let Some(limit) = setup.max_body_size {
					server = server.with_max_body_size(limit);
				}
				if let Some(admission) = setup.admission {
					server = server.with_request_admission(admission);
				}
				server
					.listen_on_with_shutdown(listener, serving)
					.await
					.unwrap();
			}
			Protocol::Http2 => {
				let mut server = Http2Server::new(EchoObservability)
					.with_trusted_upstreams(setup.trusted_upstreams)
					.with_request_id_policy(setup.policy);
				if let Some(limit) = setup.max_body_size {
					server = server.with_max_body_size(limit);
				}
				if let Some(admission) = setup.admission {
					server = server.with_request_admission(admission);
				}
				server
					.listen_on_with_shutdown(listener, serving)
					.await
					.unwrap();
			}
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
		format!("http://{address}/observe"),
		client,
		ServerTask { task, coordinator },
	)
}

fn loopback_trusted() -> TrustedUpstreams {
	TrustedUpstreams::parse(["127.0.0.0/8"]).unwrap()
}

/// Assert `id` is a hyphenated UUIDv7, the format the server generates.
fn assert_generated(id: &str) {
	let uuid = uuid::Uuid::try_parse(id).unwrap();
	assert_eq!(uuid.get_version_num(), 7, "generated id {id} is not UUIDv7");
	assert_eq!(uuid.hyphenated().to_string(), id);
}

async fn observe(response: reqwest::Response, header: &str) -> (String, String, String) {
	let response_id = response
		.headers()
		.get(header)
		.unwrap_or_else(|| panic!("response lacks {header}"))
		.to_str()
		.unwrap()
		.to_owned();
	let body = response.text().await.unwrap();
	let (seen_id, client_ip) = body.split_once('|').unwrap();
	(response_id, seen_id.to_owned(), client_ip.to_owned())
}

#[rstest]
#[case::http1(Protocol::Http1)]
#[case::http2(Protocol::Http2)]
#[tokio::test]
async fn untrusted_peer_gets_a_generated_request_id(#[case] protocol: Protocol) {
	// Arrange
	let (url, client, _server) = serve(protocol, Setup::default()).await;

	// Act
	let response = client
		.get(&url)
		.header("x-request-id", "edge-123")
		.header("x-forwarded-for", "203.0.113.9")
		.send()
		.await
		.unwrap();
	let (response_id, seen_id, client_ip) = observe(response, "x-request-id").await;

	// Assert
	assert_generated(&response_id);
	assert_eq!(seen_id, response_id);
	assert_eq!(client_ip, "127.0.0.1");
}

#[rstest]
#[case::http1(Protocol::Http1)]
#[case::http2(Protocol::Http2)]
#[tokio::test]
async fn trusted_upstream_request_id_and_client_address_are_adopted(#[case] protocol: Protocol) {
	// Arrange
	let setup = Setup {
		trusted_upstreams: loopback_trusted(),
		..Setup::default()
	};
	let (url, client, _server) = serve(protocol, setup).await;

	// Act
	let response = client
		.get(&url)
		.header("x-request-id", "edge-123")
		.header("x-forwarded-for", "203.0.113.9")
		.send()
		.await
		.unwrap();
	let (response_id, seen_id, client_ip) = observe(response, "x-request-id").await;

	// Assert
	assert_eq!(response_id, "edge-123");
	assert_eq!(seen_id, "edge-123");
	assert_eq!(client_ip, "203.0.113.9");
}

#[rstest]
#[case::http1(Protocol::Http1)]
#[case::http2(Protocol::Http2)]
#[tokio::test]
async fn trusted_upstream_invalid_request_id_is_replaced(#[case] protocol: Protocol) {
	// Arrange
	let setup = Setup {
		trusted_upstreams: loopback_trusted(),
		..Setup::default()
	};
	let (url, client, _server) = serve(protocol, setup).await;

	// Act
	let response = client
		.get(&url)
		.header("x-request-id", "not a token!")
		.send()
		.await
		.unwrap();
	let (response_id, seen_id, _) = observe(response, "x-request-id").await;

	// Assert
	assert_generated(&response_id);
	assert_eq!(seen_id, response_id);
}

#[rstest]
#[case::http1(Protocol::Http1)]
#[case::http2(Protocol::Http2)]
#[tokio::test]
async fn request_id_policy_header_is_used(#[case] protocol: Protocol) {
	// Arrange
	let setup = Setup {
		trusted_upstreams: loopback_trusted(),
		policy: RequestIdPolicy::new()
			.with_header(hyper::header::HeaderName::from_static("x-correlation-id")),
		..Setup::default()
	};
	let (url, client, _server) = serve(protocol, setup).await;

	// Act
	let response = client
		.get(&url)
		.header("x-correlation-id", "corr-7")
		.header("x-request-id", "ignored")
		.send()
		.await
		.unwrap();
	let has_default_header = response.headers().contains_key("x-request-id");
	let (response_id, seen_id, _) = observe(response, "x-correlation-id").await;

	// Assert
	assert_eq!(response_id, "corr-7");
	assert_eq!(seen_id, "corr-7");
	assert!(!has_default_header);
}

#[rstest]
#[case::http1(Protocol::Http1)]
#[case::http2(Protocol::Http2)]
#[tokio::test]
async fn server_rejection_carries_the_request_id(#[case] protocol: Protocol) {
	// Arrange
	let setup = Setup {
		trusted_upstreams: loopback_trusted(),
		max_body_size: Some(1),
		..Setup::default()
	};
	let (url, client, _server) = serve(protocol, setup).await;

	// Act
	let response = client
		.post(&url)
		.header("x-request-id", "edge-413")
		.body("too large")
		.send()
		.await
		.unwrap();

	// Assert
	assert_eq!(response.status(), reqwest::StatusCode::PAYLOAD_TOO_LARGE);
	assert_eq!(response.headers()["x-request-id"], "edge-413");
}

#[rstest]
#[case::http1(Protocol::Http1)]
#[case::http2(Protocol::Http2)]
#[tokio::test]
async fn admission_rejection_carries_the_request_id(#[case] protocol: Protocol) {
	// Arrange
	let setup = Setup {
		trusted_upstreams: loopback_trusted(),
		admission: Some(Arc::new(RejectAll)),
		..Setup::default()
	};
	let (url, client, _server) = serve(protocol, setup).await;

	// Act
	let response = client
		.get(&url)
		.header("x-request-id", "edge-503")
		.send()
		.await
		.unwrap();

	// Assert
	assert_eq!(response.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
	assert_eq!(response.headers()["x-request-id"], "edge-503");
}

#[rstest]
#[case::http1(Protocol::Http1)]
#[case::http2(Protocol::Http2)]
#[tokio::test]
async fn body_receive_timeout_carries_the_request_id(#[case] protocol: Protocol) {
	// Arrange
	let setup = Setup {
		admission: Some(Arc::new(ShortReceiveWindow)),
		..Setup::default()
	};
	let (url, client, _server) = serve(protocol, setup).await;
	let stalled_body = futures_util::StreamExt::chain(
		futures_util::stream::once(async { Ok::<_, std::io::Error>(bytes::Bytes::from("a")) }),
		futures_util::stream::pending(),
	);

	// Act
	let response = client
		.post(&url)
		.body(reqwest::Body::wrap_stream(stalled_body))
		.send()
		.await
		.unwrap();

	// Assert
	assert_eq!(response.status(), reqwest::StatusCode::REQUEST_TIMEOUT);
	assert_generated(response.headers()["x-request-id"].to_str().unwrap());
}
