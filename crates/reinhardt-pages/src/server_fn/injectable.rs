//! Injectable implementations for Server Functions
//!
//! This module provides Injectable trait implementations for types commonly
//! used in server function handlers, enabling automatic dependency injection.

use async_trait::async_trait;
use reinhardt_di::{DiError, DiResult, Injectable, InjectionContext};
use reinhardt_http::{Request, ResponseCookies, SharedResponseCookies};
use std::sync::Arc;

/// Wrapper for Request that can be injected into server function handlers.
///
/// This allows server functions to access the HTTP request via dependency injection
/// rather than receiving it as a direct parameter.
#[derive(Clone)]
pub struct ServerFnRequest(pub Arc<Request>);

impl ServerFnRequest {
	/// Returns a reference to the inner Request.
	pub fn inner(&self) -> &Request {
		&self.0
	}

	/// Consumes self and returns the inner Request.
	pub fn into_inner(self) -> Arc<Request> {
		self.0
	}

	/// Add a `Set-Cookie` header value to the response.
	///
	/// Uses the [`SharedResponseCookies`] jar inserted by the server function
	/// router wrapper. Falls back to inserting [`ResponseCookies`] directly
	/// into extensions if the shared jar is not available.
	///
	/// # Example
	///
	/// ```ignore
	/// #[server_fn]
	/// pub async fn login(
	///     #[inject] http_request: ServerFnRequest,
	/// ) -> Result<(), ServerFnError> {
	///     http_request.add_response_cookie(
	///         "session=abc; HttpOnly; Path=/".to_string(),
	///     );
	///     Ok(())
	/// }
	/// ```
	pub fn add_response_cookie(&self, cookie: String) {
		if let Some(jar) = self.inner().extensions.get::<SharedResponseCookies>() {
			jar.add(cookie);
		} else {
			// Fallback for handlers not invoked through the server_fn router
			let mut cookies = self
				.inner()
				.extensions
				.remove::<ResponseCookies>()
				.unwrap_or_default();
			cookies.add(cookie);
			self.inner().extensions.insert(cookies);
		}
	}
}

#[async_trait]
impl Injectable for ServerFnRequest {
	async fn inject(ctx: &InjectionContext) -> DiResult<Self> {
		// Try to get Request from the injection context
		// The request should be set via ctx.with_request() when handling the HTTP request
		ctx.get_request::<Request>()
			.map(ServerFnRequest)
			.ok_or_else(|| DiError::NotFound("Request not found in InjectionContext. Ensure the server function handler is invoked with a properly configured InjectionContext containing the Request".to_string()))
	}
}

/// Wrapper for the request body that can be injected into server function handlers.
///
/// This extracts and provides the request body as a String for server function
/// argument deserialization.
#[derive(Debug, Clone)]
pub struct ServerFnBody(pub String);

impl ServerFnBody {
	/// Returns a reference to the body string.
	pub fn inner(&self) -> &str {
		&self.0
	}

	/// Consumes self and returns the body string.
	pub fn into_inner(self) -> String {
		self.0
	}
}

#[async_trait]
impl Injectable for ServerFnBody {
	async fn inject(ctx: &InjectionContext) -> DiResult<Self> {
		// Get the request from context
		let request = ctx.get_request::<Request>().ok_or_else(|| {
			DiError::NotFound(
				"Cannot extract body: Request not found in InjectionContext".to_string(),
			)
		})?;

		// Read through the shared ParamContext body cache when present so a
		// `#[server_fn]` that already decoded regular arguments (or another DI
		// body extractor) shares the cached bytes instead of failing one-shot
		// `Request::read_body()` on the shared consumption flag.
		let body = if let Some(param_ctx) = ctx.get_param_context() {
			param_ctx.read_body_cached(request.as_ref()).map_err(|e| {
				DiError::ProviderError(format!("Failed to read request body: {}", e))
			})?
		} else {
			request.read_body().map_err(|e| {
				DiError::ProviderError(format!("Failed to read request body: {}", e))
			})?
		};

		let body_string = String::from_utf8(body.to_vec()).map_err(|e| {
			DiError::ProviderError(format!("Request body is not valid UTF-8: {}", e))
		})?;

		Ok(ServerFnBody(body_string))
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn test_server_fn_request_wrapper() {
		let request = Request::builder().uri("/test").build().unwrap();
		let wrapped = ServerFnRequest(Arc::new(request));
		assert_eq!(wrapped.inner().uri.path(), "/test");
	}

	#[test]
	fn test_server_fn_body_wrapper() {
		let body = ServerFnBody("test body".to_string());
		assert_eq!(body.inner(), "test body");
		assert_eq!(body.into_inner(), "test body".to_string());
	}

	#[rstest::rstest]
	#[tokio::test]
	async fn test_server_fn_body_inject_reads_body_from_forked_clone_for_di() {
		// Arrange
		let payload = r#"{"message":"hello server fn"}"#;
		let request = Request::builder()
			.method(hyper::Method::POST)
			.uri("/api/server_fn/echo")
			.header(hyper::header::CONTENT_TYPE, "application/json")
			.body(bytes::Bytes::from(payload))
			.build()
			.unwrap();
		let root_ctx =
			InjectionContext::builder(Arc::new(reinhardt_di::SingletonScope::new())).build();
		let di_ctx = root_ctx.fork_for_request(request.clone_for_di());

		// Act
		let injected = ServerFnBody::inject(&di_ctx).await;

		// Assert
		let body = injected.expect("ServerFnBody::inject must succeed on forked DI request");
		assert_eq!(body.inner(), payload);
	}

	#[rstest::rstest]
	#[tokio::test]
	async fn test_server_fn_body_inject_shares_cached_bytes_after_regular_arg_body_read() {
		// Arrange — mirrors generated `#[server_fn]` ordering:
		// 1. `__param_ctx.read_body_cached(&__req)` consumes `__req` for regular arg decoding.
		// 2. `__di_ctx` is forked with `clone_for_di()` + `Arc::clone(&__param_ctx)`.
		// 3. `ServerFnBody::inject(&__di_ctx)` runs and must share the cached bytes
		//    even though `__req` and `__di_request` share the one-shot consumption flag.
		let payload = r#"{"name":"Alice","count":3}"#;
		let request = Request::builder()
			.method(hyper::Method::POST)
			.uri("/api/server_fn/with_args_and_body")
			.header(hyper::header::CONTENT_TYPE, "application/json")
			.body(bytes::Bytes::from(payload))
			.build()
			.unwrap();
		let param_ctx = Arc::new(reinhardt_di::params::ParamContext::with_path_params(
			request.path_params.clone(),
		));
		let decoded_bytes = param_ctx
			.read_body_cached(&request)
			.expect("initial regular-arg cached body read must succeed");
		assert_eq!(decoded_bytes.as_ref(), payload.as_bytes());
		assert!(
			request.read_body().is_err(),
			"uncached direct read_body must observe one-shot consumption"
		);

		let root_ctx =
			InjectionContext::builder(Arc::new(reinhardt_di::SingletonScope::new())).build();
		let di_request = request.clone_for_di();
		assert!(
			di_request.read_body().is_err(),
			"DI clone must share the consumed one-shot state"
		);
		let di_ctx =
			root_ctx.fork_for_request_with_param_context(di_request, Arc::clone(&param_ctx));

		// Act
		let injected = ServerFnBody::inject(&di_ctx)
			.await
			.expect("ServerFnBody::inject must succeed via shared ParamContext body cache");

		// Assert
		assert_eq!(injected.inner(), payload);
	}
}
