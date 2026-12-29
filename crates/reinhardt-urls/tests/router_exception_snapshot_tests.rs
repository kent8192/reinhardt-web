//! Regression tests verifying that `ServerRouter` passes a bodyless
//! exception snapshot (`Request::clone_for_exception()`) to an installed
//! `ExceptionHandler` when routing fails (e.g. unmatched path / 404).

#![cfg(native)]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use bytes::Bytes;
use hyper::{HeaderMap, Method, StatusCode, Version};
use reinhardt_http::{Error, ExceptionHandler, Handler, Request, Response};
use reinhardt_urls::routers::ServerRouter;
use rstest::rstest;

struct RecordingExceptionHandler {
	observed_bodies: Arc<Mutex<Vec<Bytes>>>,
	observed_uris: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl ExceptionHandler for RecordingExceptionHandler {
	async fn handle_exception(&self, request: &Request, _error: Error) -> Response {
		self.observed_bodies
			.lock()
			.expect("mutex should not be poisoned")
			.push(request.body().clone());
		self.observed_uris
			.lock()
			.expect("mutex should not be poisoned")
			.push(request.uri.to_string());
		Response::new(StatusCode::NOT_FOUND).with_body("handled-by-exception-handler")
	}
}

#[rstest]
#[tokio::test]
async fn unmatched_route_exception_handler_receives_empty_body_snapshot() {
	// Arrange
	let observed_bodies = Arc::new(Mutex::new(Vec::new()));
	let observed_uris = Arc::new(Mutex::new(Vec::new()));
	let exception_handler = Arc::new(RecordingExceptionHandler {
		observed_bodies: Arc::clone(&observed_bodies),
		observed_uris: Arc::clone(&observed_uris),
	});
	let router = ServerRouter::new().with_exception_handler(exception_handler);
	let request = Request::builder()
		.method(Method::POST)
		.uri("/does-not-exist")
		.version(Version::HTTP_11)
		.headers(HeaderMap::new())
		.body(Bytes::from_static(b"{\"secret\":\"payload\"}"))
		.build()
		.expect("request builder should succeed");

	// Act
	let response = router
		.handle(request)
		.await
		.expect("exception handler should convert unmatched route error into a response");

	// Assert
	assert_eq!(response.status, StatusCode::NOT_FOUND);
	assert_eq!(
		response.body,
		Bytes::from_static(b"handled-by-exception-handler")
	);
	let bodies = observed_bodies
		.lock()
		.expect("mutex should not be poisoned");
	assert_eq!(bodies.len(), 1);
	assert!(
		bodies[0].is_empty(),
		"ServerRouter exception snapshot must omit the request body"
	);
	assert_eq!(
		observed_uris
			.lock()
			.expect("mutex should not be poisoned")
			.as_slice(),
		&["/does-not-exist"]
	);
}
