//! Request observability for gRPC servers.
//!
//! [`RequestObservabilityLayer`] runs the same entry step as Reinhardt's
//! HTTP servers on every gRPC call: it assigns the request id, accepts W3C
//! trace context from trusted upstreams, runs the call inside an
//! `rpc.request` span and emits one access log event when the response
//! stream ends.

use bytes::Buf;
use http_body::{Body, Frame, SizeHint};
use reinhardt_http::{AccessLog, EnteredRequest, RequestEntry};
use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use tonic::transport::server::TcpConnectInfo;
use tower_layer::Layer;
use tower_service::Service;
use tracing::Instrument;
use tracing::instrument::Instrumented;

/// The gRPC status header and trailer.
const GRPC_STATUS: &str = "grpc-status";

/// A tower layer that adds request observability to a tonic server.
///
/// For each call it:
///
/// - assigns the request id, adopting an inbound `x-request-id` only from a
///   [trusted upstream](reinhardt_http::TrustedUpstreams), rewrites the
///   request metadata to it, and returns it in the initial response
///   metadata;
/// - accepts `traceparent`/`tracestate` from trusted upstreams and runs the
///   [request span hook](reinhardt_http::RequestSpanHook);
/// - stores the [`RequestId`](reinhardt_http::RequestId) and any
///   [`TraceContext`](reinhardt_http::TraceContext) in the request
///   extensions, where handlers read them through `tonic::Request::extensions`;
/// - serves the call inside an `rpc.request` span with `rpc.system`,
///   `rpc.service`, `rpc.method` and `rpc.grpc.status_code`;
/// - emits one access log event when the response stream ends, so
///   streaming calls are logged when they finish. The gRPC status comes from
///   the response headers for trailers-only responses and from the trailers
///   otherwise. A stream dropped before its end is logged as aborted.
///
/// The peer address for the trust check comes from tonic's
/// [`TcpConnectInfo`], also when it is wrapped in TLS connect info.
///
/// `runserver` adds this layer to its gRPC server with the same
/// configuration as its HTTP server. Applications that run their own tonic
/// server add it as the outermost layer:
///
/// ```no_run
/// use reinhardt_grpc::RequestObservabilityLayer;
/// use reinhardt_http::{RequestEntry, TrustedUpstreams};
///
/// # async fn serve(routes: tonic::service::Routes) -> Result<(), tonic::transport::Error> {
/// let entry = RequestEntry::default()
///     .with_trusted_upstreams(TrustedUpstreams::parse(["10.0.0.0/8"]).unwrap());
/// tonic::transport::Server::builder()
///     .layer(RequestObservabilityLayer::new(entry))
///     .add_routes(routes)
///     .serve("127.0.0.1:50051".parse().unwrap())
///     .await
/// # }
/// ```
#[derive(Debug, Clone, Default)]
pub struct RequestObservabilityLayer {
	entry: Arc<RequestEntry>,
}

impl RequestObservabilityLayer {
	/// Create the layer with the entry step configuration to apply.
	pub fn new(entry: RequestEntry) -> Self {
		Self {
			entry: Arc::new(entry),
		}
	}
}

impl<S> Layer<S> for RequestObservabilityLayer {
	type Service = RequestObservability<S>;

	fn layer(&self, inner: S) -> Self::Service {
		RequestObservability {
			inner,
			entry: Arc::clone(&self.entry),
		}
	}
}

/// The service [`RequestObservabilityLayer`] wraps around a gRPC service.
#[derive(Debug, Clone)]
pub struct RequestObservability<S> {
	inner: S,
	entry: Arc<RequestEntry>,
}

impl<S, ReqBody, ResBody> Service<http::Request<ReqBody>> for RequestObservability<S>
where
	S: Service<http::Request<ReqBody>, Response = http::Response<ResBody>>,
{
	type Response = http::Response<ObservedBody<ResBody>>;
	type Error = S::Error;
	type Future = ObservedResponseFuture<S::Future>;

	fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
		self.inner.poll_ready(cx)
	}

	fn call(&mut self, mut request: http::Request<ReqBody>) -> Self::Future {
		let peer = peer_ip(request.extensions());
		let path = request.uri().path().to_owned();
		let entered = self.entry.enter_grpc(&path, request.headers_mut(), peer);
		request
			.extensions_mut()
			.insert(entered.request_id().clone());
		if let Some(trace_context) = entered.trace_context() {
			request.extensions_mut().insert(trace_context.clone());
		}
		// Created before the call is served, so a call that fails or is
		// cancelled before it responds is still logged, as aborted.
		let access_log = entered.grpc_access_log();
		let span = entered.span().clone();
		let inner = span.in_scope(|| self.inner.call(request));
		ObservedResponseFuture {
			inner: Box::pin(inner.instrument(span)),
			pending: Some((entered, access_log)),
		}
	}
}

/// The peer IP address tonic recorded for the connection.
fn peer_ip(extensions: &http::Extensions) -> Option<IpAddr> {
	let tcp = extensions.get::<TcpConnectInfo>();
	#[cfg(feature = "tls")]
	let tcp = tcp.or_else(|| {
		extensions
			.get::<tonic::transport::server::TlsConnectInfo<TcpConnectInfo>>()
			.map(|info| info.get_ref())
	});
	tcp.and_then(TcpConnectInfo::remote_addr)
		.map(|address| address.ip())
}

/// Parse a `grpc-status` value.
fn grpc_status(headers: &http::HeaderMap) -> Option<i32> {
	headers.get(GRPC_STATUS)?.to_str().ok()?.parse().ok()
}

/// The response future of [`RequestObservability`].
pub struct ObservedResponseFuture<F> {
	inner: Pin<Box<Instrumented<F>>>,
	pending: Option<(EnteredRequest, AccessLog)>,
}

impl<F, ResBody, E> Future for ObservedResponseFuture<F>
where
	F: Future<Output = Result<http::Response<ResBody>, E>>,
{
	type Output = Result<http::Response<ObservedBody<ResBody>>, E>;

	fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
		let this = self.get_mut();
		let mut response = match this.inner.as_mut().poll(cx) {
			Poll::Pending => return Poll::Pending,
			// Dropping the pending access log reports the call as aborted.
			Poll::Ready(Err(error)) => {
				this.pending = None;
				return Poll::Ready(Err(error));
			}
			Poll::Ready(Ok(response)) => response,
		};
		let (entered, mut access_log) = this
			.pending
			.take()
			.expect("ObservedResponseFuture polled after completion");
		let status = response.status();
		entered.finish_response(status, response.headers_mut());
		access_log.set_status(status);
		// A trailers-only response carries the status in its headers.
		if let Some(code) = grpc_status(response.headers()) {
			access_log.set_grpc_status(code);
		}
		Poll::Ready(Ok(response.map(|body| ObservedBody {
			inner: Box::pin(body),
			access_log: Some(access_log),
		})))
	}
}

/// A gRPC response body that counts the bytes it yields, reads the status
/// from the trailers, and finishes the call's access log when it ends.
pub struct ObservedBody<B> {
	inner: Pin<Box<B>>,
	access_log: Option<AccessLog>,
}

impl<B> ObservedBody<B> {
	fn finish(&mut self, aborted: bool) {
		if let Some(access_log) = self.access_log.take() {
			access_log.finish(aborted);
		}
	}
}

impl<B: Body> Body for ObservedBody<B> {
	type Data = B::Data;
	type Error = B::Error;

	fn poll_frame(
		self: Pin<&mut Self>,
		cx: &mut Context<'_>,
	) -> Poll<Option<Result<Frame<B::Data>, B::Error>>> {
		let this = self.get_mut();
		let polled = this.inner.as_mut().poll_frame(cx);
		match &polled {
			Poll::Ready(Some(Ok(frame))) => {
				if let Some(access_log) = this.access_log.as_mut() {
					if let Some(data) = frame.data_ref() {
						access_log.record_bytes(data.remaining() as u64);
					}
					if let Some(code) = frame.trailers_ref().and_then(grpc_status) {
						access_log.set_grpc_status(code);
					}
				}
			}
			Poll::Ready(Some(Err(_))) => this.finish(true),
			Poll::Ready(None) => this.finish(false),
			Poll::Pending => {}
		}
		polled
	}

	fn is_end_stream(&self) -> bool {
		self.inner.is_end_stream()
	}

	fn size_hint(&self) -> SizeHint {
		self.inner.size_hint()
	}
}

impl<B> Drop for ObservedBody<B> {
	fn drop(&mut self) {
		// The status arrives in the final trailers, or in the headers of a
		// trailers-only response whose empty body the transport may drop
		// without polling. A known status therefore means the call's outcome
		// reached the transport; without one the stream was cut short.
		let complete = self
			.access_log
			.as_ref()
			.is_some_and(|access_log| access_log.grpc_status().is_some());
		self.finish(!complete);
	}
}
