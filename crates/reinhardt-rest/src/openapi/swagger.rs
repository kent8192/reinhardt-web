//! Swagger UI integration
//!
//! Provides Swagger UI for browsing generated OpenAPI schemas.

use super::SchemaResult;
use crate::OpenApiSchema;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use once_cell::sync::Lazy;
use reinhardt_http::{Request, Response, Result};
use serde::Serialize;
use std::sync::Arc;
use tera::Tera;

/// Embedded favicon for Swagger UI (loaded at compile time)
const SWAGGER_FAVICON_PNG: &[u8] = include_bytes!("../../assets/swagger.png");

/// Embedded favicon for Redoc UI (loaded at compile time)
const REDOC_FAVICON_PNG: &[u8] = include_bytes!("../../assets/redoc.png");

/// Lazy-initialized Tera instance
static TEMPLATES: Lazy<Tera> = Lazy::new(|| {
	let mut tera = Tera::default();

	// Add embedded templates
	tera.add_raw_template("swagger_ui.tpl", include_str!("templates/swagger_ui.tpl"))
		.expect("Failed to add swagger_ui.tpl template");

	tera.add_raw_template("redoc_ui.tpl", include_str!("templates/redoc_ui.tpl"))
		.expect("Failed to add redoc_ui.tpl template");

	tera
});

/// Swagger UI template data
#[derive(Serialize)]
struct SwaggerUITemplate<'a> {
	title: &'a str,
	spec_url: &'a str,
}

/// Redoc UI template data
#[derive(Serialize)]
struct RedocUITemplate<'a> {
	title: &'a str,
	spec_url: &'a str,
}

/// Default URL path for the OpenAPI JSON specification
const DEFAULT_SPEC_URL: &str = "/api/openapi.json";

/// Swagger UI handler
pub struct SwaggerUI {
	openapi_spec: Arc<utoipa::openapi::OpenApi>,
	spec_url: String,
}

impl SwaggerUI {
	/// Create a new Swagger UI handler
	///
	/// # Examples
	///
	/// ```ignore
	/// use reinhardt_rest::openapi::{OpenApiSchema, SwaggerUI};
	///
	/// let schema = OpenApiSchema::new("My API", "1.0.0");
	/// let swagger_ui = SwaggerUI::new(schema);
	/// ```
	pub fn new(schema: OpenApiSchema) -> Self {
		// OpenApiSchema is already utoipa's OpenApi, no conversion needed
		Self {
			openapi_spec: Arc::new(schema),
			spec_url: DEFAULT_SPEC_URL.to_string(),
		}
	}

	/// Override the OpenAPI specification URL referenced by Swagger UI
	///
	/// Defaults to `"/api/openapi.json"`.
	pub fn with_spec_url(mut self, spec_url: impl Into<String>) -> Self {
		self.spec_url = spec_url.into();
		self
	}

	/// Return the configured OpenAPI specification URL
	pub fn spec_url(&self) -> &str {
		&self.spec_url
	}

	/// Generate Swagger UI HTML
	///
	/// # Examples
	///
	/// ```ignore
	/// use reinhardt_rest::openapi::{OpenApiSchema, SwaggerUI};
	///
	/// let schema = OpenApiSchema::new("My API", "1.0.0");
	/// let swagger_ui = SwaggerUI::new(schema);
	/// let html = swagger_ui.render_html().unwrap();
	/// ```
	pub fn render_html(&self) -> SchemaResult<String> {
		// Render Swagger UI HTML using Tera template
		let context = SwaggerUITemplate {
			title: &self.openapi_spec.info.title,
			spec_url: &self.spec_url,
		};

		// Encode favicon as base64 for data URL embedding
		let favicon_base64 = STANDARD.encode(SWAGGER_FAVICON_PNG);

		let mut tera_context = tera::Context::new();
		tera_context.insert("title", &context.title);
		tera_context.insert("spec_url", &context.spec_url);
		tera_context.insert("favicon_base64", &favicon_base64);

		TEMPLATES
			.render("swagger_ui.tpl", &tera_context)
			.map_err(|e| super::SchemaError::InvalidSchema(format!("Template error: {}", e)))
	}
	/// Handle Swagger UI request
	///
	/// # Examples
	///
	/// ```ignore
	/// use reinhardt_rest::openapi::{OpenApiSchema, SwaggerUI};
	/// use reinhardt_apps::Request;
	///
	/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
	/// let schema = OpenApiSchema::new("My API", "1.0.0");
	/// let swagger_ui = SwaggerUI::new(schema);
	/// let request = Request::new(/* ... */);
	/// let response = swagger_ui.handle(request).await?;
	/// # Ok(())
	/// # }
	/// ```
	pub async fn handle(&self, request: Request) -> Result<Response> {
		let path = request.uri.path();

		match path {
			p if p == self.spec_url => {
				// Serve OpenAPI spec
				self.serve_openapi_spec().await
			}
			p if p.starts_with("/swagger-ui/") => {
				// Serve Swagger UI assets
				self.serve_swagger_asset(path).await
			}
			_ => Ok(Response::not_found()),
		}
	}
	/// Get the schema JSON
	///
	/// # Examples
	///
	/// ```ignore
	/// use reinhardt_rest::openapi::{OpenApiSchema, SwaggerUI};
	///
	/// let schema = OpenApiSchema::new("My API", "1.0.0");
	/// let swagger_ui = SwaggerUI::new(schema);
	/// let json = swagger_ui.schema_json().unwrap();
	/// ```
	pub fn schema_json(&self) -> SchemaResult<String> {
		Ok(serde_json::to_string_pretty(&*self.openapi_spec)?)
	}

	/// Serve Swagger UI assets
	async fn serve_swagger_asset(&self, _path: &str) -> Result<Response> {
		// Assets are served via CDN (unpkg.com)
		// No local asset serving needed
		Ok(Response::not_found())
	}

	/// Serve OpenAPI spec
	async fn serve_openapi_spec(&self) -> Result<Response> {
		let json = self.schema_json().map_err(|e| {
			reinhardt_core::exception::Error::Serialization(format!("Schema error: {}", e))
		})?;

		Ok(Response::ok()
			.with_body(json)
			.with_header("Content-Type", "application/json"))
	}
}

/// Redoc UI handler (alternative to Swagger UI)
///
/// This generates a complete Redoc HTML page with proper CDN links,
/// configuration options, and responsive design. Redoc provides a
/// three-panel documentation layout optimized for browsing large APIs.
pub struct RedocUI {
	openapi_spec: Arc<utoipa::openapi::OpenApi>,
	spec_url: String,
}

impl RedocUI {
	/// Create a new Redoc UI handler
	///
	/// # Examples
	///
	/// ```ignore
	/// use reinhardt_rest::openapi::{OpenApiSchema, RedocUI};
	///
	/// let schema = OpenApiSchema::new("My API", "1.0.0");
	/// let redoc_ui = RedocUI::new(schema);
	/// ```
	pub fn new(schema: OpenApiSchema) -> Self {
		// OpenApiSchema is already utoipa's OpenApi, no conversion needed
		Self {
			openapi_spec: Arc::new(schema),
			spec_url: DEFAULT_SPEC_URL.to_string(),
		}
	}

	/// Override the OpenAPI specification URL referenced by Redoc UI
	///
	/// Defaults to `"/api/openapi.json"`.
	pub fn with_spec_url(mut self, spec_url: impl Into<String>) -> Self {
		self.spec_url = spec_url.into();
		self
	}

	/// Return the configured OpenAPI specification URL
	pub fn spec_url(&self) -> &str {
		&self.spec_url
	}

	/// Generate Redoc HTML
	///
	/// # Examples
	///
	/// ```ignore
	/// use reinhardt_rest::openapi::{OpenApiSchema, RedocUI};
	///
	/// let schema = OpenApiSchema::new("My API", "1.0.0");
	/// let redoc_ui = RedocUI::new(schema);
	/// let html = redoc_ui.render_html().unwrap();
	/// ```
	pub fn render_html(&self) -> SchemaResult<String> {
		// Render Redoc UI HTML using Tera template
		let context = RedocUITemplate {
			title: &self.openapi_spec.info.title,
			spec_url: &self.spec_url,
		};

		// Encode favicon as base64 for data URL embedding
		let favicon_base64 = STANDARD.encode(REDOC_FAVICON_PNG);

		let mut tera_context = tera::Context::new();
		tera_context.insert("title", &context.title);
		tera_context.insert("spec_url", &context.spec_url);
		tera_context.insert("favicon_base64", &favicon_base64);

		TEMPLATES
			.render("redoc_ui.tpl", &tera_context)
			.map_err(|e| super::SchemaError::InvalidSchema(format!("Template error: {}", e)))
	}

	/// Handle Redoc request
	///
	/// # Examples
	///
	/// ```ignore
	/// use reinhardt_rest::openapi::{OpenApiSchema, RedocUI};
	/// use reinhardt_apps::Request;
	///
	/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
	/// let schema = OpenApiSchema::new("My API", "1.0.0");
	/// let redoc_ui = RedocUI::new(schema);
	/// let request = Request::new(/* ... */);
	/// let response = redoc_ui.handle(request).await?;
	/// # Ok(())
	/// # }
	/// ```
	pub async fn handle(&self, _request: Request) -> Result<Response> {
		let html = self.render_html().map_err(|e| {
			reinhardt_core::exception::Error::Serialization(format!("Schema error: {}", e))
		})?;

		Ok(Response::ok()
			.with_body(html)
			.with_header("Content-Type", "text/html; charset=utf-8"))
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::Info;
	use hyper::StatusCode;
	use rstest::rstest;
	use utoipa::openapi::PathsBuilder;

	fn create_test_schema() -> OpenApiSchema {
		let info = Info::new("Test API", "1.0.0");
		let paths = PathsBuilder::new().build();
		OpenApiSchema::new(info, paths)
	}

	#[rstest]
	fn test_swagger_ui_render_default_spec_url() {
		// Arrange
		let schema = create_test_schema();
		let ui = SwaggerUI::new(schema);

		// Act
		let html = ui.render_html().unwrap();

		// Assert
		assert_eq!(ui.spec_url(), "/api/openapi.json");
		assert!(html.contains("swagger-ui"));
		assert!(html.contains("Test API"));
		assert!(html.contains(r#"url: "/api/openapi.json""#));
	}

	#[rstest]
	fn test_swagger_ui_render_custom_spec_url() {
		// Arrange
		let schema = create_test_schema();
		let ui = SwaggerUI::new(schema).with_spec_url("/docs/openapi.json");

		// Act
		let html = ui.render_html().unwrap();

		// Assert
		assert_eq!(ui.spec_url(), "/docs/openapi.json");
		assert!(html.contains(r#"url: "/docs/openapi.json""#));
		assert!(!html.contains("/api/openapi.json"));
	}

	#[rstest]
	#[tokio::test]
	async fn test_swagger_ui_handle_default_spec_url() {
		// Arrange
		let schema = create_test_schema();
		let ui = SwaggerUI::new(schema);
		let request = Request::builder().uri("/api/openapi.json").build().unwrap();

		// Act
		let response = ui.handle(request).await.unwrap();

		// Assert
		assert_eq!(response.status, StatusCode::OK);
		let json: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
		assert_eq!(json["info"]["title"], "Test API");
	}

	#[rstest]
	#[tokio::test]
	async fn test_swagger_ui_handle_custom_spec_url() {
		// Arrange
		let schema = create_test_schema();
		let ui = SwaggerUI::new(schema).with_spec_url("/docs/openapi.json");
		let custom_req = Request::builder()
			.uri("/docs/openapi.json")
			.build()
			.unwrap();
		let default_req = Request::builder().uri("/api/openapi.json").build().unwrap();

		// Act
		let custom_resp = ui.handle(custom_req).await.unwrap();
		let default_resp = ui.handle(default_req).await.unwrap();

		// Assert
		assert_eq!(custom_resp.status, StatusCode::OK);
		let json: serde_json::Value = serde_json::from_slice(&custom_resp.body).unwrap();
		assert_eq!(json["info"]["title"], "Test API");
		assert_eq!(default_resp.status, StatusCode::NOT_FOUND);
	}

	#[rstest]
	fn test_redoc_render_default_spec_url() {
		// Arrange
		let schema = create_test_schema();
		let ui = RedocUI::new(schema);

		// Act
		let html = ui.render_html().unwrap();

		// Assert
		assert_eq!(ui.spec_url(), "/api/openapi.json");
		assert!(html.contains("redoc"));
		assert!(html.contains("Test API"));
		assert!(html.contains(r#"<redoc spec-url="/api/openapi.json"></redoc>"#));
	}

	#[rstest]
	fn test_redoc_render_custom_spec_url() {
		// Arrange
		let schema = create_test_schema();
		let ui = RedocUI::new(schema).with_spec_url("/docs/openapi.json");

		// Act
		let html = ui.render_html().unwrap();

		// Assert
		assert_eq!(ui.spec_url(), "/docs/openapi.json");
		assert!(html.contains(r#"<redoc spec-url="/docs/openapi.json"></redoc>"#));
		assert!(!html.contains("/api/openapi.json"));
	}

	#[rstest]
	fn test_schema_json() {
		// Arrange
		let schema = create_test_schema();
		let ui = SwaggerUI::new(schema);

		// Act
		let json = ui.schema_json().unwrap();

		// Assert
		let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
		assert_eq!(parsed["info"]["title"], "Test API");
		assert_eq!(parsed["info"]["version"], "1.0.0");
	}
}
