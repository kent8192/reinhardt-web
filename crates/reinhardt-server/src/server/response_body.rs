//! Stream owned producers and file ranges with transport backpressure.

use bytes::Bytes;
use hyper::body::{Body, Frame, SizeHint};
use reinhardt_http::response::FileResponseBody;
use reinhardt_http::{Response, StreamBody};
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::task::JoinHandle;

type BoxError = Box<dyn std::error::Error + Send + Sync>;
const CHUNK_SIZE: usize = 64 * 1024;

pub(super) enum ServerResponseBody {
	Buffered(Bytes),
	Stream(Option<StreamBody>),
	File {
		source: FileResponseBody,
		position: u64,
		pending: Option<JoinHandle<std::io::Result<Bytes>>>,
		failed: bool,
	},
}

impl ServerResponseBody {
	fn from_response(response: &mut Response) -> Self {
		if let Some(stream) = response.take_stream_body() {
			return Self::Stream(Some(stream));
		}
		match response.file_body() {
			Some(source) => Self::File {
				source: source.clone(),
				position: 0,
				pending: None,
				failed: false,
			},
			None => Self::Buffered(response.body.clone()),
		}
	}
}

impl Body for ServerResponseBody {
	type Data = Bytes;
	type Error = BoxError;

	fn poll_frame(
		self: Pin<&mut Self>,
		cx: &mut Context<'_>,
	) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
		match self.get_mut() {
			Self::Buffered(bytes) => {
				if bytes.is_empty() {
					Poll::Ready(None)
				} else {
					let len = bytes.len().min(CHUNK_SIZE);
					Poll::Ready(Some(Ok(Frame::data(bytes.split_to(len)))))
				}
			}
			Self::Stream(source) => {
				let Some(stream) = source.as_mut() else {
					return Poll::Ready(None);
				};
				match stream.as_mut().poll_next(cx) {
					Poll::Ready(Some(Ok(bytes))) => Poll::Ready(Some(Ok(Frame::data(bytes)))),
					Poll::Ready(result) => {
						// Release the producer at EOF or the first error, even if the
						// transport keeps this body allocated until connection teardown.
						*source = None;
						Poll::Ready(result.map(|result| result.map(Frame::data)))
					}
					Poll::Pending => Poll::Pending,
				}
			}
			Self::File {
				source,
				position,
				pending,
				failed,
			} => {
				if *failed || *position == source.len() {
					return Poll::Ready(None);
				}
				let task = pending.get_or_insert_with(|| {
					let source = source.clone();
					let offset = *position;
					tokio::task::spawn_blocking(move || source.read_chunk(offset, CHUNK_SIZE))
				});
				match Pin::new(task).poll(cx) {
					Poll::Pending => Poll::Pending,
					Poll::Ready(result) => {
						*pending = None;
						let bytes = match result {
							Ok(Ok(bytes)) => bytes,
							Ok(Err(error)) => {
								*failed = true;
								return Poll::Ready(Some(Err(Box::new(error))));
							}
							Err(error) => {
								*failed = true;
								return Poll::Ready(Some(Err(Box::new(error))));
							}
						};
						*position += bytes.len() as u64;
						Poll::Ready(Some(Ok(Frame::data(bytes))))
					}
				}
			}
		}
	}

	fn is_end_stream(&self) -> bool {
		match self {
			Self::Buffered(bytes) => bytes.is_empty(),
			Self::Stream(source) => source.is_none(),
			Self::File {
				source,
				position,
				failed,
				..
			} => *failed || *position == source.len(),
		}
	}

	fn size_hint(&self) -> SizeHint {
		match self {
			Self::Buffered(bytes) => SizeHint::with_exact(bytes.len() as u64),
			Self::Stream(Some(_)) => SizeHint::default(),
			Self::Stream(None) => SizeHint::with_exact(0),
			Self::File {
				source, position, ..
			} => SizeHint::with_exact(source.len() - position),
		}
	}
}

impl Drop for ServerResponseBody {
	fn drop(&mut self) {
		if let Self::File {
			pending: Some(task),
			..
		} = self
		{
			// Abort a queued read on disconnect. Tokio cannot cancel a running blocking
			// read; that one bounded read owns its file guard until it returns.
			task.abort();
		}
	}
}

pub(super) fn into_hyper_response(mut response: Response) -> hyper::Response<ServerResponseBody> {
	let body = ServerResponseBody::from_response(&mut response);
	let mut output = hyper::Response::new(body);
	*output.status_mut() = response.status;
	*output.headers_mut() = response.headers;
	output
}

pub(super) fn request_body_too_large_response() -> hyper::Response<ServerResponseBody> {
	into_hyper_response(
		Response::new(hyper::StatusCode::PAYLOAD_TOO_LARGE)
			.with_static_body(b"Request body too large"),
	)
}

#[cfg(test)]
mod tests {
	use super::*;
	use http_body_util::BodyExt;
	use rstest::rstest;
	use std::io::Write;
	use std::sync::Arc;

	struct FileHandler(std::fs::File);

	#[rstest]
	#[tokio::test]
	async fn stream_transport_polls_on_demand_and_stops_after_errors() {
		// Arrange
		use std::sync::atomic::{AtomicUsize, Ordering};
		let polls = Arc::new(AtomicUsize::new(0));
		let observed = polls.clone();
		let stream = futures_util::stream::poll_fn(move |_| {
			let result = match observed.fetch_add(1, Ordering::SeqCst) {
				0 => Ok(Bytes::from_static(b"first")),
				1 => Err(std::io::Error::other("producer failed").into()),
				_ => panic!("producer must not be polled after its first error"),
			};
			Poll::Ready(Some(result))
		});
		let mut body = into_hyper_response(Response::ok().with_stream(stream)).into_body();
		assert_eq!(polls.load(Ordering::SeqCst), 0);
		assert_eq!(body.size_hint().exact(), None);
		assert!(!body.is_end_stream());
		// Act / Assert: each requested frame polls exactly once; nothing is prefetched.
		assert_eq!(
			body.frame().await.unwrap().unwrap().into_data().unwrap(),
			"first"
		);
		assert_eq!(polls.load(Ordering::SeqCst), 1);
		assert_eq!(
			body.frame().await.unwrap().unwrap_err().to_string(),
			"producer failed"
		);
		assert!(body.is_end_stream());
		assert_eq!(body.size_hint().exact(), Some(0));
		assert!(body.frame().await.is_none());
		assert_eq!(polls.load(Ordering::SeqCst), 2);
	}

	#[rstest]
	#[tokio::test]
	async fn stream_transport_releases_producer_on_completion() {
		// Arrange
		let (sender, receiver) = tokio::sync::oneshot::channel::<()>();
		let stream = futures_util::stream::poll_fn(move |_| {
			let _keep_alive = &sender;
			Poll::Ready(None::<Result<Bytes, BoxError>>)
		});
		let mut response = Response::ok().with_stream(stream);
		let surviving_clone = response.clone();
		let mut body = ServerResponseBody::from_response(&mut response);
		// Act
		assert!(body.frame().await.is_none());
		// Assert
		assert!(body.is_end_stream());
		assert_eq!(body.size_hint().exact(), Some(0));
		assert!(surviving_clone.is_streaming());
		assert!(
			receiver.await.is_err(),
			"EOF must release the producer immediately"
		);
	}

	#[async_trait::async_trait]
	impl reinhardt_http::Handler for FileHandler {
		async fn handle(&self, _: reinhardt_http::Request) -> reinhardt_http::Result<Response> {
			let file = self.0.try_clone().unwrap();
			let length = file.metadata().unwrap().len();
			Ok(Response::ok()
				.with_file_body(file, 0, length)
				.unwrap()
				.with_header("content-type", "video/mp4"))
		}
	}

	struct ServerTask(JoinHandle<()>);
	impl Drop for ServerTask {
		fn drop(&mut self) {
			self.0.abort();
		}
	}

	#[rstest]
	#[case(false)]
	#[case(true)]
	#[tokio::test]
	async fn native_http_transports_send_complete_file_bodies(#[case] http2: bool) {
		// Arrange
		let mut file = tempfile::tempfile().unwrap();
		let expected = vec![23; CHUNK_SIZE * 3 + 11];
		file.write_all(&expected).unwrap();
		let handler = Arc::new(FileHandler(file));
		let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
		let address = listener.local_addr().unwrap();
		let _server = ServerTask(tokio::spawn(async move {
			let (stream, peer) = listener.accept().await.unwrap();
			if http2 {
				super::super::http2::Http2Server::handle_connection(stream, handler)
					.await
					.unwrap();
			} else {
				super::super::http::HttpServer::handle_connection(stream, peer, handler, None)
					.await
					.unwrap();
			}
		}));
		let mut builder = reqwest::Client::builder().timeout(std::time::Duration::from_secs(10));
		if http2 {
			builder = builder.http2_prior_knowledge();
		}
		let client = builder.build().unwrap();
		// Act
		let response = client
			.get(format!("http://{address}/movie.mp4"))
			.send()
			.await
			.unwrap();
		// Assert
		assert_eq!(response.status(), hyper::StatusCode::OK);
		assert_eq!(response.headers()[hyper::header::CONTENT_TYPE], "video/mp4");
		assert_eq!(response.content_length(), Some(expected.len() as u64));
		assert_eq!(response.bytes().await.unwrap().as_ref(), expected);
	}

	#[rstest]
	#[tokio::test]
	async fn file_transport_preserves_ranges_and_never_emits_an_oversized_frame() {
		// Arrange
		let mut file = tempfile::tempfile().unwrap();
		let content = vec![17; CHUNK_SIZE * 3 + 11];
		file.write_all(&content).unwrap();
		let response = Response::ok()
			.with_file_body(file, 7, (content.len() - 9) as u64)
			.unwrap();
		let mut body = into_hyper_response(response).into_body();
		let mut received = Vec::new();
		// Act
		while let Some(frame) = body.frame().await {
			let data = frame.unwrap().into_data().unwrap();
			assert!(data.len() <= CHUNK_SIZE);
			received.extend_from_slice(&data);
		}
		// Assert
		assert_eq!(received, content[7..content.len() - 2]);
		assert!(body.is_end_stream());
		assert_eq!(body.size_hint().exact(), Some(0));
	}

	#[rstest]
	#[tokio::test]
	async fn truncated_files_fail_the_stream_instead_of_sending_a_successful_short_body() {
		// Arrange
		let file = tempfile::tempfile().unwrap();
		file.set_len(20).unwrap();
		let mutation = file.try_clone().unwrap();
		let response = Response::ok().with_file_body(file, 0, 20).unwrap();
		mutation.set_len(0).unwrap();
		let mut body = into_hyper_response(response).into_body();
		// Act
		let frame = body.frame().await.unwrap();
		// Assert
		assert!(frame.is_err());
		assert!(body.is_end_stream());
	}

	#[rstest]
	#[tokio::test]
	async fn buffered_transport_chunks_large_bodies_and_reports_early_drop_as_aborted() {
		// Arrange: a buffered body larger than CHUNK_SIZE yields bounded frames.
		let payload = vec![42u8; CHUNK_SIZE * 2 + 19];
		let mut body = into_hyper_response(Response::ok().with_body(payload.clone())).into_body();
		assert_eq!(body.size_hint().exact(), Some(payload.len() as u64));
		assert!(!body.is_end_stream());

		// Act: drain all chunks and check size_hint decreases accurately.
		let first = body.frame().await.unwrap().unwrap().into_data().unwrap();
		assert_eq!(first.len(), CHUNK_SIZE);
		assert!(!body.is_end_stream());
		assert_eq!(
			body.size_hint().exact(),
			Some((payload.len() - CHUNK_SIZE) as u64)
		);
		let mut received = first.to_vec();
		while let Some(frame) = body.frame().await {
			let data = frame.unwrap().into_data().unwrap();
			assert!(data.len() <= CHUNK_SIZE);
			received.extend_from_slice(&data);
		}
		assert_eq!(received, payload);
		assert!(body.is_end_stream());
		assert_eq!(body.size_hint().exact(), Some(0));

		// Verify AccessLoggedBody drop semantics for partial vs exact-length completion.
		use std::sync::Mutex;
		use tracing::field::{Field, Visit};
		use tracing_subscriber::layer::{Context as LayerContext, Layer, SubscriberExt};

		#[derive(Clone, Default)]
		struct AbortedCapture(Arc<Mutex<Vec<(String, String)>>>);

		struct AbortedVisitor {
			path: String,
			aborted: String,
		}
		impl Visit for AbortedVisitor {
			fn record_str(&mut self, field: &Field, value: &str) {
				if field.name() == "url.path" {
					self.path = value.to_owned();
				}
			}
			fn record_bool(&mut self, field: &Field, value: bool) {
				if field.name() == "aborted" {
					self.aborted = value.to_string();
				}
			}
			fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
				if field.name() == "aborted" {
					self.aborted = format!("{value:?}");
				}
			}
		}
		impl<S: tracing::Subscriber> Layer<S> for AbortedCapture {
			fn on_event(&self, event: &tracing::Event<'_>, _ctx: LayerContext<'_, S>) {
				if event.metadata().target() == reinhardt_http::ACCESS_LOG_TARGET {
					let mut visitor = AbortedVisitor {
						path: String::new(),
						aborted: String::new(),
					};
					event.record(&mut visitor);
					self.0.lock().unwrap().push((visitor.path, visitor.aborted));
				}
			}
		}

		let capture = AbortedCapture::default();
		let _guard =
			tracing::subscriber::set_default(tracing_subscriber::registry().with(capture.clone()));

		// 1. Dropping AccessLoggedBody after the first chunk of a multi-chunk body logs aborted = true.
		let entered_partial = reinhardt_http::RequestEntry::default().enter_http(
			&hyper::Method::GET,
			"/partial",
			&mut hyper::HeaderMap::new(),
			None,
		);
		let mut partial_log = entered_partial.access_log(hyper::Version::HTTP_11);
		partial_log.set_status(hyper::StatusCode::OK);
		let partial_inner = into_hyper_response(Response::ok().with_body(payload)).into_body();
		let mut partial_logged = super::super::access_logged_body::AccessLoggedBody::new(
			partial_inner,
			partial_log,
			false,
		);
		let chunk = partial_logged
			.frame()
			.await
			.unwrap()
			.unwrap()
			.into_data()
			.unwrap();
		assert_eq!(chunk.len(), CHUNK_SIZE);
		assert!(!partial_logged.is_end_stream());
		drop(partial_logged);

		// 2. Dropping AccessLoggedBody after reading all bytes of a fixed-length body without
		//    a trailing None poll (matching HTTP/1.1 Content-Length framing) logs aborted = false.
		let entered_exact = reinhardt_http::RequestEntry::default().enter_http(
			&hyper::Method::GET,
			"/exact",
			&mut hyper::HeaderMap::new(),
			None,
		);
		let mut exact_log = entered_exact.access_log(hyper::Version::HTTP_11);
		exact_log.set_status(hyper::StatusCode::OK);
		let exact_inner = into_hyper_response(Response::ok().with_body("hello")).into_body();
		let mut exact_logged = super::super::access_logged_body::AccessLoggedBody::new(
			exact_inner,
			exact_log,
			false,
		);
		let only = exact_logged
			.frame()
			.await
			.unwrap()
			.unwrap()
			.into_data()
			.unwrap();
		assert_eq!(only.as_ref(), b"hello");
		assert!(exact_logged.is_end_stream());
		drop(exact_logged);

		assert_eq!(
			*capture.0.lock().unwrap(),
			vec![
				("/partial".to_owned(), "true".to_owned()),
				("/exact".to_owned(), "false".to_owned()),
			]
		);
	}
}
