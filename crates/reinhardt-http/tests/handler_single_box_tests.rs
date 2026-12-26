//! Regression tests verifying lazy-polling and shared-extension semantics for
//! generic pass-through `Handler` implementations (`Arc<T>` and bare
//! `MiddlewareChain`), including hand-written non-`async_trait` handlers with
//! synchronous prologue side effects.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use bytes::Bytes;
use hyper::{HeaderMap, Method, StatusCode, Version};
use reinhardt_http::{
	Error, ExceptionHandler, Handler, Middleware, MiddlewareChain, Request, Response, Result,
};
use rstest::rstest;

fn create_test_request() -> Request {
	Request::builder()
		.method(Method::GET)
		.uri("/")
		.version(Version::HTTP_11)
		.headers(HeaderMap::new())
		.body(Bytes::new())
		.build()
		.unwrap()
}

/// Hand-written `Handler` (without `#[async_trait]`) that increments an entry
/// counter synchronously before returning its boxed future, detecting eager
/// invocation when a wrapper calls `inner.handle(request)` before polling.
struct EagerPrologueHandler {
	entry_calls: Arc<AtomicUsize>,
	poll_calls: Arc<AtomicUsize>,
}

impl Handler for EagerPrologueHandler {
	#[allow(clippy::needless_lifetimes, clippy::type_complexity)]
	fn handle<'life0, 'async_trait>(
		&'life0 self,
		_request: Request,
	) -> Pin<Box<dyn Future<Output = Result<Response>> + Send + 'async_trait>>
	where
		'life0: 'async_trait,
		Self: 'async_trait,
	{
		self.entry_calls.fetch_add(1, Ordering::SeqCst);
		let poll_calls = Arc::clone(&self.poll_calls);
		Box::pin(async move {
			poll_calls.fetch_add(1, Ordering::SeqCst);
			Ok(Response::ok().with_body("executed"))
		})
	}
}

struct ErroringHandler;

#[async_trait]
impl Handler for ErroringHandler {
	async fn handle(&self, _request: Request) -> Result<Response> {
		Err(Error::NotFound("missing resource".to_string()))
	}
}

struct CountingExceptionHandler {
	calls: Arc<AtomicUsize>,
}

#[async_trait]
impl ExceptionHandler for CountingExceptionHandler {
	async fn handle_exception(&self, _request: &Request, _error: Error) -> Response {
		self.calls.fetch_add(1, Ordering::SeqCst);
		Response::new(StatusCode::IM_A_TEAPOT).with_body("teapot")
	}
}

struct HeaderMiddleware {
	name: &'static str,
	value: &'static str,
}

#[async_trait]
impl Middleware for HeaderMiddleware {
	async fn process(&self, request: Request, next: Arc<dyn Handler>) -> Result<Response> {
		let response = next.handle(request).await?;
		Ok(response.with_header(self.name, self.value))
	}
}

#[rstest]
#[tokio::test]
async fn arc_handler_preserves_lazy_invocation_for_manual_handler() {
	// Arrange
	let entry_calls = Arc::new(AtomicUsize::new(0));
	let poll_calls = Arc::new(AtomicUsize::new(0));
	let handler: Arc<dyn Handler> = Arc::new(EagerPrologueHandler {
		entry_calls: Arc::clone(&entry_calls),
		poll_calls: Arc::clone(&poll_calls),
	});

	// Act: construct and drop future without polling
	let dropped = <Arc<dyn Handler> as Handler>::handle(&handler, create_test_request());
	assert_eq!(entry_calls.load(Ordering::SeqCst), 0);
	assert_eq!(poll_calls.load(Ordering::SeqCst), 0);
	drop(dropped);

	// Assert: unpolled drop causes zero entry calls; polling invokes exactly once
	assert_eq!(entry_calls.load(Ordering::SeqCst), 0);
	let response = <Arc<dyn Handler> as Handler>::handle(&handler, create_test_request())
		.await
		.unwrap();
	assert_eq!(response.status, StatusCode::OK);
	assert_eq!(entry_calls.load(Ordering::SeqCst), 1);
	assert_eq!(poll_calls.load(Ordering::SeqCst), 1);
}

#[rstest]
#[tokio::test]
async fn bare_middleware_chain_preserves_lazy_invocation_for_manual_handler() {
	// Arrange
	let entry_calls = Arc::new(AtomicUsize::new(0));
	let poll_calls = Arc::new(AtomicUsize::new(0));
	let chain = MiddlewareChain::new(Arc::new(EagerPrologueHandler {
		entry_calls: Arc::clone(&entry_calls),
		poll_calls: Arc::clone(&poll_calls),
	}));

	// Act: construct and drop future without polling
	let dropped = chain.handle(create_test_request());
	assert_eq!(entry_calls.load(Ordering::SeqCst), 0);
	assert_eq!(poll_calls.load(Ordering::SeqCst), 0);
	drop(dropped);

	// Assert: unpolled drop causes zero entry calls; polling invokes exactly once
	assert_eq!(entry_calls.load(Ordering::SeqCst), 0);
	let response = chain.handle(create_test_request()).await.unwrap();
	assert_eq!(response.status, StatusCode::OK);
	assert_eq!(entry_calls.load(Ordering::SeqCst), 1);
	assert_eq!(poll_calls.load(Ordering::SeqCst), 1);
}

#[rstest]
#[tokio::test]
async fn bare_middleware_chain_observes_extension_exception_handler_inserted_before_poll() {
	// Arrange
	let chain = MiddlewareChain::new(Arc::new(ErroringHandler));
	let request = create_test_request();
	// Initialize and clone the shared Extensions map before calling `handle`.
	request.extensions.insert(0u32);
	let shared_extensions = request.extensions.clone();
	let calls = Arc::new(AtomicUsize::new(0));
	let exception_handler: Arc<dyn ExceptionHandler> = Arc::new(CountingExceptionHandler {
		calls: Arc::clone(&calls),
	});

	// Act: create future before installing the exception handler, then install
	// through the shared Extensions clone prior to first poll.
	let future = chain.handle(request);
	shared_extensions.insert(exception_handler);
	let response = future
		.await
		.expect("late-installed exception handler must convert error on poll");

	// Assert
	assert_eq!(response.status, StatusCode::IM_A_TEAPOT);
	assert_eq!(std::str::from_utf8(&response.body).unwrap(), "teapot");
	assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[rstest]
#[tokio::test]
async fn bare_middleware_chain_observes_extension_exception_handler_removed_before_poll() {
	// Arrange
	let chain = MiddlewareChain::new(Arc::new(ErroringHandler));
	let request = create_test_request();
	let calls = Arc::new(AtomicUsize::new(0));
	let exception_handler: Arc<dyn ExceptionHandler> = Arc::new(CountingExceptionHandler {
		calls: Arc::clone(&calls),
	});
	request.extensions.insert(exception_handler);
	let shared_extensions = request.extensions.clone();

	// Act: remove the exception handler via the shared clone before polling.
	let future = chain.handle(request);
	shared_extensions.remove::<Arc<dyn ExceptionHandler>>();
	let err = future
		.await
		.expect_err("removed extension exception handler must let error propagate");

	// Assert
	assert!(matches!(err, Error::NotFound(_)));
	assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[rstest]
#[tokio::test]
async fn bare_middleware_chain_without_exception_handler_propagates_error() {
	// Arrange
	let chain = MiddlewareChain::new(Arc::new(ErroringHandler));

	// Act
	let err = chain
		.handle(create_test_request())
		.await
		.expect_err("bare chain without exception handler must propagate Err");

	// Assert
	assert!(matches!(err, Error::NotFound(_)));
}

#[rstest]
#[tokio::test]
async fn bare_middleware_chain_with_installed_exception_handler_converts_error() {
	// Arrange
	let calls = Arc::new(AtomicUsize::new(0));
	let chain = MiddlewareChain::new(Arc::new(ErroringHandler)).with_exception_handler(Arc::new(
		CountingExceptionHandler {
			calls: Arc::clone(&calls),
		},
	));
	let request = create_test_request();

	// Act
	let response = chain.handle(request).await.unwrap();

	// Assert
	assert_eq!(response.status, StatusCode::IM_A_TEAPOT);
	assert_eq!(std::str::from_utf8(&response.body).unwrap(), "teapot");
	assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[rstest]
#[tokio::test]
async fn middleware_chain_with_middleware_applies_headers_and_converts_errors() {
	// Arrange
	let chain = MiddlewareChain::new(Arc::new(ErroringHandler)).with_middleware(Arc::new(
		HeaderMiddleware {
			name: "x-middleware-applied",
			value: "yes",
		},
	));
	let request = create_test_request();

	// Act
	let response = chain.handle(request).await.unwrap();

	// Assert
	assert_eq!(response.status, StatusCode::NOT_FOUND);
	assert_eq!(
		response
			.headers
			.get("x-middleware-applied")
			.and_then(|v| v.to_str().ok()),
		Some("yes")
	);
}
