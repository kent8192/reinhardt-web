//! Finish the access log when the response has been fully sent or aborted.

use super::response_body::ServerResponseBody;
use bytes::Bytes;
use hyper::body::{Body, Frame, SizeHint};
use reinhardt_http::AccessLog;
use std::pin::Pin;
use std::task::{Context, Poll};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// A response body that counts the bytes it yields and finishes the request's
/// access log when it ends.
///
/// Ending normally finishes the log as complete; a body error, or the
/// transport dropping the body before its end, finishes it as aborted.
/// Responses that carry no body on the wire (`HEAD`, 1xx, 204, 304) are
/// complete once the transport drops the body, because the transport never
/// polls it.
pub(crate) struct AccessLoggedBody {
	inner: ServerResponseBody,
	access_log: Option<AccessLog>,
	bodyless: bool,
	empty_from_start: bool,
	expected_bytes: Option<u64>,
	seen_eof: bool,
}

impl AccessLoggedBody {
	pub(super) fn new(inner: ServerResponseBody, access_log: AccessLog, bodyless: bool) -> Self {
		let empty_from_start = inner.is_end_stream();
		let expected_bytes = inner.size_hint().exact();
		Self {
			inner,
			access_log: Some(access_log),
			bodyless,
			empty_from_start,
			expected_bytes,
			seen_eof: false,
		}
	}

	fn finish(&mut self, aborted: bool) {
		if let Some(access_log) = self.access_log.take() {
			access_log.finish(aborted);
		}
	}
}

impl Body for AccessLoggedBody {
	type Data = Bytes;
	type Error = BoxError;

	fn poll_frame(
		self: Pin<&mut Self>,
		cx: &mut Context<'_>,
	) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
		let this = self.get_mut();
		let polled = {
			let _entered = this.access_log.as_ref().map(|log| log.span().enter());
			Pin::new(&mut this.inner).poll_frame(cx)
		};
		match &polled {
			Poll::Ready(Some(Ok(frame))) => {
				if let (Some(data), Some(access_log)) = (frame.data_ref(), this.access_log.as_mut())
				{
					access_log.record_bytes(data.len() as u64);
				}
			}
			Poll::Ready(Some(Err(_))) => this.finish(true),
			Poll::Ready(None) => {
				this.seen_eof = true;
				this.finish(false);
			}
			Poll::Pending => {}
		}
		polled
	}

	fn is_end_stream(&self) -> bool {
		self.empty_from_start || self.seen_eof || self.inner.is_end_stream()
	}

	fn size_hint(&self) -> SizeHint {
		self.inner.size_hint()
	}
}

impl Drop for AccessLoggedBody {
	fn drop(&mut self) {
		// A transport may drop a body without polling for a trailing `None`
		// when the response carries no body on the wire, is already empty, or
		// has yielded its exact declared Content-Length.
		let reached_expected = self.expected_bytes.is_some_and(|expected| {
			self.access_log
				.as_ref()
				.is_some_and(|log| log.bytes_sent() >= expected)
		});
		let complete =
			self.bodyless || self.empty_from_start || self.seen_eof || reached_expected;
		self.finish(!complete);
	}
}

/// Whether a response to `method` with `status` carries no body on the wire.
pub(super) fn is_bodyless(method: &hyper::Method, status: hyper::StatusCode) -> bool {
	method == hyper::Method::HEAD
		|| status.is_informational()
		|| status == hyper::StatusCode::NO_CONTENT
		|| status == hyper::StatusCode::NOT_MODIFIED
}
