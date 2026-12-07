//! What a listener does when accepting a connection fails.
//!
//! Running out of file descriptors (`EMFILE`, `ENFILE`) is the usual cause,
//! and it ends once connections close, so by default a listener waits and
//! accepts again instead of ending the server. A client that resets its
//! connection before it is accepted (`ECONNABORTED`, `ECONNRESET`) only loses
//! that one connection, so the listener accepts again at once.

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use tokio::net::{TcpListener, TcpStream};
use tokio::time::Instant;

/// What a listener does after a failed `accept`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AcceptErrorAction {
	/// Wait this long, then accept again. A shutdown ends the wait.
	///
	/// Connections already accepted keep being served while the listener waits.
	/// [`Duration::ZERO`] accepts again immediately.
	RetryAfter(Duration),
	/// Stop accepting, shut the server down as a shutdown signal would, and
	/// return the error.
	Stop,
}

/// Decides what a listener does when accepting a connection fails.
///
/// Install one with the `with_accept_error_handler` method of each server:
/// [`HttpServer`](super::HttpServer::with_accept_error_handler),
/// [`Http2Server`](super::Http2Server::with_accept_error_handler), and
/// `WebSocketServer` (with the `websocket` feature).
/// The listener calls it from its accept loop, so it must not block.
pub trait AcceptErrorHandler: Send + Sync {
	/// Called after each failed `accept`.
	fn on_error(&self, error: &io::Error) -> AcceptErrorAction;

	/// Called after each successful `accept`, so a handler can tell when
	/// failures have ended. Does nothing by default.
	fn on_accepted(&self) {}
}

/// The default handler: accept again at once after an error that only affects
/// one connection, otherwise log a warning and accept again after a delay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryAcceptErrors {
	delay: Duration,
}

impl RetryAcceptErrors {
	/// The wait between tries that the default handler uses.
	pub const DEFAULT_DELAY: Duration = Duration::from_secs(1);

	/// Retry after `delay` instead of [`Self::DEFAULT_DELAY`].
	pub const fn after(delay: Duration) -> Self {
		Self { delay }
	}
}

impl Default for RetryAcceptErrors {
	fn default() -> Self {
		Self::after(Self::DEFAULT_DELAY)
	}
}

/// Whether `error` ends only the connection being accepted, leaving the
/// listener able to accept the next one immediately.
fn is_connection_error(error: &io::Error) -> bool {
	matches!(
		error.kind(),
		io::ErrorKind::ConnectionAborted
			| io::ErrorKind::ConnectionReset
			| io::ErrorKind::ConnectionRefused
			| io::ErrorKind::Interrupted
	)
}

impl AcceptErrorHandler for RetryAcceptErrors {
	fn on_error(&self, error: &io::Error) -> AcceptErrorAction {
		if is_connection_error(error) {
			// Waiting would let one client stall every other connection.
			tracing::debug!(%error, "accepting a connection failed; accepting the next one");
			return AcceptErrorAction::RetryAfter(Duration::ZERO);
		}
		tracing::warn!(
			%error,
			retry_after_ms = self.delay.as_millis() as u64,
			"accepting a connection failed; retrying"
		);
		AcceptErrorAction::RetryAfter(self.delay)
	}
}

/// Takes connections off a listener, asking an [`AcceptErrorHandler`] what to
/// do after each failed `accept`.
///
/// The retry deadline lives here rather than in the future returned by
/// [`Acceptor::accept`], so that future can be a `tokio::select!` branch:
/// dropping it when another branch completes does not restart the wait.
pub(crate) struct Acceptor {
	handler: Arc<dyn AcceptErrorHandler>,
	retry_at: Option<Instant>,
}

impl Acceptor {
	pub(crate) fn new(handler: Arc<dyn AcceptErrorHandler>) -> Self {
		Self {
			handler,
			retry_at: None,
		}
	}

	/// Returns the next connection, or the error the handler chose to stop on.
	pub(crate) async fn accept(
		&mut self,
		listener: &TcpListener,
	) -> io::Result<(TcpStream, SocketAddr)> {
		loop {
			if let Some(retry_at) = self.retry_at {
				tokio::time::sleep_until(retry_at).await;
				self.retry_at = None;
			}
			match listener.accept().await {
				Ok(connection) => {
					self.handler.on_accepted();
					return Ok(connection);
				}
				Err(error) => match self.handler.on_error(&error) {
					AcceptErrorAction::RetryAfter(delay) if delay.is_zero() => {
						// A failure that persists, such as EMFILE on Linux where
						// the connection stays queued, fails every retry at once.
						// Yielding lets the server's other work and shutdown run.
						tokio::task::yield_now().await;
					}
					AcceptErrorAction::RetryAfter(delay) => {
						self.retry_at = Some(Instant::now() + delay);
					}
					AcceptErrorAction::Stop => return Err(error),
				},
			}
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use rstest::rstest;

	#[rstest]
	fn default_handler_retries_after_one_second() {
		// Arrange
		let handler = RetryAcceptErrors::default();
		let error = io::Error::from_raw_os_error(24);

		// Act
		let action = handler.on_error(&error);

		// Assert
		assert_eq!(
			action,
			AcceptErrorAction::RetryAfter(Duration::from_secs(1))
		);
	}

	#[rstest]
	fn custom_delay_is_used() {
		// Arrange
		let handler = RetryAcceptErrors::after(Duration::from_millis(50));
		let error = io::Error::other("accept failed");

		// Act
		let action = handler.on_error(&error);

		// Assert
		assert_eq!(
			action,
			AcceptErrorAction::RetryAfter(Duration::from_millis(50))
		);
	}

	#[rstest]
	#[case::aborted(io::ErrorKind::ConnectionAborted)]
	#[case::reset(io::ErrorKind::ConnectionReset)]
	#[case::refused(io::ErrorKind::ConnectionRefused)]
	#[case::interrupted(io::ErrorKind::Interrupted)]
	fn connection_errors_retry_immediately(#[case] kind: io::ErrorKind) {
		// Arrange
		let handler = RetryAcceptErrors::default();
		let error = io::Error::from(kind);

		// Act
		let action = handler.on_error(&error);

		// Assert
		assert_eq!(action, AcceptErrorAction::RetryAfter(Duration::ZERO));
	}
}
