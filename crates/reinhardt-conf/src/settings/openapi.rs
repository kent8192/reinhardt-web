//! OpenAPI configuration fragment.
//!
//! Provides `OpenApiSettings`, a typed `SettingsFragment` mapped to the `[openapi]`
//! TOML section for application-owned configuration.
//!
//! # Behavior in 0.3.x
//!
//! In the `0.3.x` release line, neither `runserver` nor `OpenApiRouter` reads this
//! fragment. Applications that load `OpenApiSettings` must wire its values into
//! their own router or schema builder.
//!
//! Built-in documentation endpoints in `0.3.x` always use the fixed paths
//! `/api/openapi.json`, `/api/docs`, and `/api/redoc`. To disable automatic
//! mounting in `runserver`, pass the `--no-docs` CLI flag. To disable mounting
//! programmatically, call `OpenApiRouter::enabled(false)`.
//!
//! # TOML configuration
//!
//! ```toml
//! [openapi]
//! enabled = true
//! title = "My API"
//! version = "2.0.0"
//! swagger_path = "/api/swagger"
//! redoc_path = "/api/redoc"
//! json_path = "/api/openapi.json"
//! description = "API documentation"
//! ```

use reinhardt_macros::settings;

/// Typed `[openapi]` `SettingsFragment` for application-owned OpenAPI configuration.
///
/// Maps to the `[openapi]` TOML section and provides default values for endpoint
/// paths and schema metadata.
///
/// # Behavior in 0.3.x
///
/// In the `0.3.x` release line, neither `runserver` nor `OpenApiRouter` reads
/// `OpenApiSettings`. Built-in documentation endpoints always use the fixed paths
/// `/api/openapi.json`, `/api/docs`, and `/api/redoc`.
///
/// To disable automatic documentation mounting in `runserver`, pass the
/// `--no-docs` CLI flag. To disable mounting programmatically, call
/// `OpenApiRouter::enabled(false)`.
///
/// # Default field values
///
/// Calling `OpenApiSettings::default()` initializes each field as follows:
///
/// - `enabled` defaults to `true`
/// - `json_path` defaults to `"/api/openapi.json"`
/// - `swagger_path` defaults to `"/api/docs"`
/// - `redoc_path` defaults to `"/api/redoc"`
/// - `title` defaults to `"API Documentation"`
/// - `version` defaults to `"1.0.0"`
/// - `description` defaults to `None`
///
/// # Examples
///
/// ```rust
/// use reinhardt_conf::settings::openapi::OpenApiSettings;
/// use reinhardt_conf::settings::fragment::SettingsFragment;
///
/// let settings = OpenApiSettings::default();
/// assert!(settings.enabled);
/// assert_eq!(OpenApiSettings::section(), "openapi");
/// ```
#[settings(fragment = true, section = "openapi")]
#[non_exhaustive]
pub struct OpenApiSettings {
	/// Whether OpenAPI endpoints are enabled in application configuration.
	///
	/// Defaults to `true`. In `0.3.x`, neither `runserver` nor `OpenApiRouter`
	/// reads this field. Pass `--no-docs` to `runserver` or call
	/// `OpenApiRouter::enabled(false)` to disable built-in documentation mounting.
	#[serde(default = "default_true")]
	pub enabled: bool,

	/// Configured path for the OpenAPI JSON schema.
	///
	/// Defaults to `"/api/openapi.json"`. In `0.3.x`, built-in documentation
	/// endpoints ignore this field and always serve the schema at
	/// `/api/openapi.json`.
	#[serde(default = "default_json_path")]
	pub json_path: String,

	/// Configured path for Swagger UI.
	///
	/// Defaults to `"/api/docs"`. In `0.3.x`, built-in documentation endpoints
	/// ignore this field and always serve Swagger UI at `/api/docs`.
	#[serde(default = "default_swagger_path")]
	pub swagger_path: String,

	/// Configured path for Redoc UI.
	///
	/// Defaults to `"/api/redoc"`. In `0.3.x`, built-in documentation endpoints
	/// ignore this field and always serve Redoc UI at `/api/redoc`.
	#[serde(default = "default_redoc_path")]
	pub redoc_path: String,

	/// Configured API title for application-owned OpenAPI schema metadata.
	///
	/// Defaults to `"API Documentation"`. In `0.3.x`, neither `runserver` nor
	/// `OpenApiRouter` reads this field.
	#[serde(default = "default_title")]
	pub title: String,

	/// Configured API version for application-owned OpenAPI schema metadata.
	///
	/// Defaults to `"1.0.0"`. In `0.3.x`, neither `runserver` nor `OpenApiRouter`
	/// reads this field.
	#[serde(default = "default_version")]
	pub version: String,

	/// Optional API description for application-owned OpenAPI schema metadata.
	///
	/// Defaults to `None`. In `0.3.x`, neither `runserver` nor `OpenApiRouter`
	/// reads this field.
	#[serde(default)]
	pub description: Option<String>,
}

impl Default for OpenApiSettings {
	fn default() -> Self {
		Self {
			enabled: true,
			json_path: "/api/openapi.json".to_string(),
			swagger_path: "/api/docs".to_string(),
			redoc_path: "/api/redoc".to_string(),
			title: "API Documentation".to_string(),
			version: "1.0.0".to_string(),
			description: None,
		}
	}
}

// Default value functions for serde
fn default_true() -> bool {
	true
}

fn default_json_path() -> String {
	"/api/openapi.json".to_string()
}

fn default_swagger_path() -> String {
	"/api/docs".to_string()
}

fn default_redoc_path() -> String {
	"/api/redoc".to_string()
}

fn default_title() -> String {
	"API Documentation".to_string()
}

fn default_version() -> String {
	"1.0.0".to_string()
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::settings::fragment::SettingsFragment;
	use rstest::rstest;

	#[rstest]
	fn test_openapi_section_name() {
		// Arrange / Act
		let section = OpenApiSettings::section();

		// Assert
		assert_eq!(section, "openapi");
	}

	#[rstest]
	fn test_openapi_default_values() {
		// Arrange / Act
		let settings = OpenApiSettings::default();

		// Assert
		assert!(settings.enabled);
		assert_eq!(settings.json_path, "/api/openapi.json");
		assert_eq!(settings.swagger_path, "/api/docs");
		assert_eq!(settings.redoc_path, "/api/redoc");
		assert_eq!(settings.title, "API Documentation");
		assert_eq!(settings.version, "1.0.0");
		assert_eq!(settings.description, None);
	}

	#[rstest]
	fn test_openapi_serde_roundtrip() {
		// Arrange
		let original = OpenApiSettings {
			title: "My API".to_string(),
			version: "2.0.0".to_string(),
			description: Some("Custom API".to_string()),
			..Default::default()
		};

		// Act
		let json = serde_json::to_string(&original).unwrap();
		let deserialized: OpenApiSettings = serde_json::from_str(&json).unwrap();

		// Assert
		assert_eq!(deserialized.title, "My API");
		assert_eq!(deserialized.version, "2.0.0");
		assert_eq!(deserialized.description, Some("Custom API".to_string()));
		assert!(deserialized.enabled);
	}

	#[rstest]
	fn test_openapi_serde_missing_fields_use_defaults() {
		// Arrange
		let json = r#"{"title":"Test API"}"#;

		// Act
		let settings: OpenApiSettings = serde_json::from_str(json).unwrap();

		// Assert
		assert_eq!(settings.title, "Test API");
		assert_eq!(settings.version, "1.0.0");
		assert!(settings.enabled);
		assert_eq!(settings.json_path, "/api/openapi.json");
		assert_eq!(settings.swagger_path, "/api/docs");
		assert_eq!(settings.redoc_path, "/api/redoc");
		assert_eq!(settings.description, None);
	}

	#[rstest]
	fn test_openapi_toml_deserialization() {
		// Arrange
		let toml_str = r#"
enabled = true
title = "My REST API"
version = "3.0.0"
swagger_path = "/docs/swagger"
redoc_path = "/docs/redoc"
json_path = "/docs/openapi.json"
description = "Full API documentation"
"#;

		// Act
		let settings: OpenApiSettings = toml::from_str(toml_str).expect("failed to parse TOML");

		// Assert
		assert!(settings.enabled);
		assert_eq!(settings.title, "My REST API");
		assert_eq!(settings.version, "3.0.0");
		assert_eq!(settings.swagger_path, "/docs/swagger");
		assert_eq!(settings.redoc_path, "/docs/redoc");
		assert_eq!(settings.json_path, "/docs/openapi.json");
		assert_eq!(
			settings.description,
			Some("Full API documentation".to_string())
		);
	}

	#[rstest]
	fn test_openapi_toml_partial_uses_defaults() {
		// Arrange
		let toml_str = r#"
title = "Partial API"
"#;

		// Act
		let settings: OpenApiSettings = toml::from_str(toml_str).expect("failed to parse TOML");

		// Assert
		assert!(settings.enabled);
		assert_eq!(settings.title, "Partial API");
		assert_eq!(settings.version, "1.0.0");
		assert_eq!(settings.swagger_path, "/api/docs");
	}

	#[rstest]
	fn test_openapi_disabled() {
		// Arrange
		let json = r#"{"enabled":false}"#;

		// Act
		let settings: OpenApiSettings = serde_json::from_str(json).unwrap();

		// Assert
		assert!(!settings.enabled);
		assert_eq!(settings.title, "API Documentation");
	}

	#[rstest]
	fn test_has_openapi_settings_trait() {
		// Arrange
		struct Wrapper {
			openapi: OpenApiSettings,
		}

		impl HasOpenApiSettings for Wrapper {
			fn openapi(&self) -> &OpenApiSettings {
				&self.openapi
			}
		}

		let wrapper = Wrapper {
			openapi: OpenApiSettings {
				title: "Trait Test".to_string(),
				..Default::default()
			},
		};

		// Act
		let settings = wrapper.openapi();

		// Assert
		assert_eq!(settings.title, "Trait Test");
	}
}
