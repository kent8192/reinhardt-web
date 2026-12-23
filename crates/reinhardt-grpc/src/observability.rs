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
	ResBody: Body,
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
	ResBody: Body,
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
		let empty_body = response.body().is_end_stream();
		Poll::Ready(Ok(response.map(|body| ObservedBody {
			inner: Box::pin(body),
			access_log: Some(access_log),
			empty_body,
		})))
	}
}

/// A gRPC response body that counts the bytes it yields, reads the status
/// from the trailers, and finishes the call's access log when it ends.
pub struct ObservedBody<B> {
	inner: Pin<Box<B>>,
	access_log: Option<AccessLog>,
	empty_body: bool,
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
		let polled = {
			let _entered = this.access_log.as_ref().map(|log| log.span().enter());
			this.inner.as_mut().poll_frame(cx)
		};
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
		// without polling. An empty body (such as a non-gRPC HTTP error like
		// 415) is also already complete without polling; otherwise a missing
		// status means the stream was cut short.
		let complete = self.empty_body
			|| self
				.access_log
				.as_ref()
				.is_some_and(|access_log| access_log.grpc_status().is_some());
		self.finish(!complete);
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use rstest::rstest;
	use std::convert::Infallible;
	use std::future::poll_fn;
	use std::sync::Mutex;
	use tracing::field::{Field, Visit};
	use tracing_subscriber::layer::{Context as LayerContext, Layer as TracingLayer, SubscriberExt};

	struct SpanObservingBody {
		yielded: bool,
		observed_span: Arc<Mutex<Option<&'static str>>>,
	}

	impl Body for SpanObservingBody {
		type Data = bytes::Bytes;
		type Error = Infallible;

		fn poll_frame(
			mut self: Pin<&mut Self>,
			_cx: &mut Context<'_>,
		) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
			if self.yielded {
				return Poll::Ready(None);
			}
			self.yielded = true;
			*self.observed_span.lock().unwrap() =
				tracing::Span::current().metadata().map(|meta| meta.name());
			Poll::Ready(Some(Ok(Frame::data(bytes::Bytes::from_static(b"chunk")))))
		}

		fn is_end_stream(&self) -> bool {
			self.yielded
		}
	}

	struct EmptyBody;

	impl Body for EmptyBody {
		type Data = bytes::Bytes;
		type Error = Infallible;

		fn poll_frame(
			self: Pin<&mut Self>,
			_cx: &mut Context<'_>,
		) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
			Poll::Ready(None)
		}

		fn is_end_stream(&self) -> bool {
			true
		}
	}

	#[derive(Clone)]
	struct StubService<B> {
		make_response: Arc<dyn Fn() -> http::Response<B> + Send + Sync>,
	}

	impl<B> Service<http::Request<()>> for StubService<B> {
		type Response = http::Response<B>;
		type Error = Infallible;
		type Future = std::future::Ready<Result<Self::Response, Self::Error>>;

		fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
			Poll::Ready(Ok(()))
		}

		fn call(&mut self, _req: http::Request<()>) -> Self::Future {
			std::future::ready(Ok((self.make_response)()))
		}
	}

	#[derive(Clone, Default)]
	struct AbortedCapture(Arc<Mutex<Vec<bool>>>);

	struct AbortedVisitor(Option<bool>);

	impl Visit for AbortedVisitor {
		fn record_bool(&mut self, field: &Field, value: bool) {
			if field.name() == "aborted" {
				self.0 = Some(value);
			}
		}

		fn record_debug(&mut self, _field: &Field, _value: &dyn std::fmt::Debug) {}
	}

	impl<S: tracing::Subscriber> TracingLayer<S> for AbortedCapture {
		fn on_event(&self, event: &tracing::Event<'_>, _ctx: LayerContext<'_, S>) {
			if event.metadata().target() == reinhardt_http::ACCESS_LOG_TARGET {
				let mut visitor = AbortedVisitor(None);
				event.record(&mut visitor);
				if let Some(aborted) = visitor.0 {
					self.0.lock().unwrap().push(aborted);
				}
			}
		}
	}

	#[rstest]
	#[tokio::test(flavor = "current_thread")]
	async fn streaming_poll_frame_enters_rpc_request_span() {
		// Arrange
		let _guard = tracing::subscriber::set_default(tracing_subscriber::registry());
		let observed_span = Arc::new(Mutex::new(None));
		let span_ref = Arc::clone(&observed_span);
		let mut service = RequestObservabilityLayer::new(RequestEntry::default()).layer(
			StubService {
				make_response: Arc::new(move || {
					http::Response::new(SpanObservingBody {
						yielded: false,
						observed_span: Arc::clone(&span_ref),
					})
				}),
			},
		);
		let request = http::Request::builder()
			.uri("/pkg.Svc/Stream")
			.body(())
			.unwrap();

		// Act
		let response = service.call(request).await.unwrap();
		let mut body = Box::pin(response.into_body());
		while poll_fn(|cx| body.as_mut().poll_frame(cx)).await.is_some() {}

		// Assert
		assert_eq!(*observed_span.lock().unwrap(), Some("rpc.request"));
	}

	#[rstest]
	#[tokio::test(flavor = "current_thread")]
	async fn empty_non_grpc_body_drop_logs_not_aborted() {
		// Arrange
		let capture = AbortedCapture::default();
		let _guard = tracing::subscriber::set_default(
			tracing_subscriber::registry().with(capture.clone()),
		);
		let mut service = RequestObservabilityLayer::new(RequestEntry::default()).layer(
			StubService {
				make_response: Arc::new(|| {
					http::Response::builder()
						.status(http::StatusCode::UNSUPPORTED_MEDIA_TYPE)
						.body(EmptyBody)
						.unwrap()
				}),
			},
		);
		let request = http::Request::builder()
			.uri("/pkg.Svc/Unary")
			.body(())
			.unwrap();

		// Act: drop the empty response body without polling.
		let response = service.call(request).await.unwrap();
		drop(response);

		// Assert
		assert_eq!(*capture.0.lock().unwrap(), vec![false]);
	}
}
