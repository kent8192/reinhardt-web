//! Regression tests for unified per-request body caching across body extractors
//! and body-preserving DI request views.

#![cfg(feature = "params")]

use bytes::Bytes;
use http::Method;
use http::header::CONTENT_TYPE;
#[cfg(feature = "multipart")]
use reinhardt_di::params::Multipart;
use reinhardt_di::params::{Body, Form, FromRequest, Json, ParamContext, ParamError};
use reinhardt_di::{DiError, DiResult, Injectable, InjectionContext, Request, SingletonScope};
use rstest::rstest;
use serde::Deserialize;
use std::sync::Arc;

#[derive(Debug, Deserialize, PartialEq)]
struct ItemPayload {
	name: String,
	count: u32,
}

#[derive(Debug, Deserialize, PartialEq)]
struct LoginForm {
	username: String,
	age: u32,
}

#[cfg(feature = "multipart")]
#[derive(Debug, Deserialize, PartialEq)]
struct MultipartForm {
	username: String,
}

#[derive(Debug, Deserialize, PartialEq)]
struct WrongSchema {
	// Field is consumed by serde::Deserialize to assert deserialization failure
	// on payloads that do not match this schema.
	#[allow(dead_code)]
	missing_required_id: u64,
}

#[derive(Debug, PartialEq)]
struct OptionalBodyProbe(Option<WrongSchema>);

#[async_trait::async_trait]
impl Injectable for OptionalBodyProbe {
	async fn inject(ctx: &InjectionContext) -> DiResult<Self> {
		match Json::<WrongSchema>::inject(ctx).await {
			Ok(Json(value)) => Ok(Self(Some(value))),
			Err(DiError::ParamExtraction(err))
				if matches!(*err, ParamError::DeserializationError(_)) =>
			{
				Ok(Self(None))
			}
			Err(other) => Err(other),
		}
	}
}

fn post_request(uri: &str, content_type: &str, body: impl Into<Bytes>) -> Request {
	Request::builder()
		.method(Method::POST)
		.uri(uri)
		.header(CONTENT_TYPE, content_type)
		.body(body.into())
		.build()
		.expect("test request should be valid")
}

#[rstest]
#[case::json_then_body(true)]
#[case::body_then_json(false)]
#[tokio::test]
async fn json_and_body_coexist_via_shared_param_context(#[case] json_first: bool) {
	// Arrange
	let raw = r#"{"name":"alice","count":3}"#;
	let req = post_request("/api/items", "application/json", raw);
	let ctx = ParamContext::new();

	// Act
	let (json, body) = if json_first {
		let json = Json::<ItemPayload>::from_request(&req, &ctx)
			.await
			.expect("Json extraction should succeed");
		let body = Body::from_request(&req, &ctx)
			.await
			.expect("Body extraction should reuse cached body bytes");
		(json, body)
	} else {
		let body = Body::from_request(&req, &ctx)
			.await
			.expect("Body extraction should succeed");
		let json = Json::<ItemPayload>::from_request(&req, &ctx)
			.await
			.expect("Json extraction should reuse cached body bytes");
		(json, body)
	};

	// Assert
	assert_eq!(
		json.into_inner(),
		ItemPayload {
			name: "alice".to_string(),
			count: 3,
		}
	);
	assert_eq!(body.0, raw.as_bytes());
}

#[rstest]
#[tokio::test]
async fn body_and_form_coexist_via_shared_param_context() {
	// Arrange
	let raw = "username=alice&age=30";
	let req = post_request("/api/login", "application/x-www-form-urlencoded", raw);
	let ctx = ParamContext::new();

	// Act
	let body = Body::from_request(&req, &ctx)
		.await
		.expect("Body extraction should succeed");
	let first_form = Form::<LoginForm>::from_request(&req, &ctx)
		.await
		.expect("first Form extraction should reuse cached body bytes");
	let second_form = Form::<LoginForm>::from_request(&req, &ctx)
		.await
		.expect("second Form extraction should reuse cached body bytes");

	// Assert
	assert_eq!(body.0, raw.as_bytes());
	assert_eq!(
		first_form.into_inner(),
		LoginForm {
			username: "alice".to_string(),
			age: 30,
		}
	);
	assert_eq!(
		second_form.into_inner(),
		LoginForm {
			username: "alice".to_string(),
			age: 30,
		}
	);
}

#[cfg(feature = "multipart")]
#[rstest]
#[tokio::test]
async fn multipart_form_and_body_coexist_via_shared_param_context() {
	// Arrange
	let boundary = "shared-cache-boundary";
	let raw = format!(
		"--{boundary}\r\nContent-Disposition: form-data; name=\"username\"\r\n\r\nalice\r\n--{boundary}--\r\n"
	);
	let content_type = format!("multipart/form-data; boundary={boundary}");
	let req = post_request("/api/upload", &content_type, raw.clone());
	let ctx = ParamContext::new();

	// Act
	let body = Body::from_request(&req, &ctx)
		.await
		.expect("Body extraction should succeed");
	let form = Form::<MultipartForm>::from_request(&req, &ctx)
		.await
		.expect("Form multipart extraction should reuse cached body bytes");
	let mut multipart = Multipart::from_request(&req, &ctx)
		.await
		.expect("Multipart extraction should reuse cached body bytes");
	let field = multipart
		.next_field()
		.await
		.expect("reading multipart field should succeed")
		.expect("multipart body should yield username field");
	let field_name = field.name().map(str::to_owned);
	let field_value = field
		.text()
		.await
		.expect("reading field text should succeed");

	// Assert
	assert_eq!(body.0, raw.as_bytes());
	assert_eq!(
		form.into_inner(),
		MultipartForm {
			username: "alice".to_string(),
		}
	);
	assert_eq!(field_name.as_deref(), Some("username"));
	assert_eq!(field_value, "alice");
}

#[rstest]
#[tokio::test]
async fn fork_for_request_with_clone_for_di_preserves_body_for_json_inject_and_shared_param_context()
 {
	// Arrange
	let raw = r#"{"name":"bob","count":7}"#;
	let req = post_request("/api/items", "application/json", raw);
	let root_ctx = InjectionContext::builder(Arc::new(SingletonScope::new())).build();
	let di_ctx = root_ctx.fork_for_request(req.clone_for_di());
	let shared_param_ctx = di_ctx
		.get_param_context()
		.expect("fork_for_request must attach ParamContext");

	// Act
	let injected = Json::<ItemPayload>::inject(&di_ctx)
		.await
		.expect("Json<T>::inject must observe the real body from clone_for_di");
	let handler_body = Body::from_request(&req, shared_param_ctx)
		.await
		.expect("handler Body extractor must reuse the DI ParamContext body cache");

	// Assert
	assert_eq!(
		injected.into_inner(),
		ItemPayload {
			name: "bob".to_string(),
			count: 7,
		}
	);
	assert_eq!(handler_body.0, raw.as_bytes());
}

#[rstest]
#[tokio::test]
async fn optional_body_probe_deserialization_failure_still_allows_right_schema_on_same_param_context()
 {
	// Arrange
	let raw = r#"{"name":"carol","count":9}"#;
	let req = post_request("/api/items", "application/json", raw);
	let root_ctx = InjectionContext::builder(Arc::new(SingletonScope::new())).build();
	let di_ctx = root_ctx.fork_for_request(req.clone_for_di());
	let shared_param_ctx = di_ctx
		.get_param_context()
		.expect("fork_for_request must attach ParamContext");

	// Act: first read fails deserialization against WrongSchema, populating the
	// body cache with the real payload bytes; subsequent reads must still succeed.
	let probe = OptionalBodyProbe::inject(&di_ctx)
		.await
		.expect("OptionalBodyProbe should recover from deserialization mismatch");
	let di_right = Json::<ItemPayload>::inject(&di_ctx)
		.await
		.expect("Json<RightSchema>::inject must succeed on the same ParamContext");
	let handler_right = Json::<ItemPayload>::from_request(&req, shared_param_ctx)
		.await
		.expect("handler Json<RightSchema> must succeed on the same ParamContext");

	// Assert
	assert_eq!(probe, OptionalBodyProbe(None));
	assert_eq!(
		di_right.into_inner(),
		ItemPayload {
			name: "carol".to_string(),
			count: 9,
		}
	);
	assert_eq!(
		handler_right.into_inner(),
		ItemPayload {
			name: "carol".to_string(),
			count: 9,
		}
	);
}

#[rstest]
fn direct_request_read_body_remains_one_shot() {
	// Arrange
	let req = post_request("/api/raw", "application/octet-stream", "one-shot");

	// Act
	let first = req.read_body();
	let second = req.read_body();

	// Assert
	assert_eq!(
		first.expect("first direct read_body must succeed"),
		Bytes::from_static(b"one-shot")
	);
	assert!(second.is_err());
}
