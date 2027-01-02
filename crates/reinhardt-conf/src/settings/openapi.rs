//! OpenAPI documentation endpoint configuration
//!
//! Provides composable OpenAPI documentation endpoint exposure settings as a
//! [`SettingsFragment`](crate::settings::fragment::SettingsFragment).
//!
//! `OpenApiSettings` controls only **documentation endpoint** HTTP exposure
//! mounted by the `runserver` command (`enabled`, `json_path`, `swagger_path`,
//! `redoc_path`). **API document** metadata (`title`, `version`, `description`,
//! `tags`, `servers`, `security_schemes`) is declared on the root router with
//! `OpenApiDocument`.
//!
//! # TOML Configuration
//!
//! ```toml
//! [openapi]
//! enabled = true
//! json_path = "/api/openapi.json"
//! swagger_path = "/api/docs"
//! redoc_path = "/api/redoc"
//! ```

use super::fragment::SettingsValidation;
use super::profile::Profile;
use super::validation::{ValidationError, ValidationResult};
use reinhardt_macros::settings;

/// OpenAPI documentation endpoint configuration fragment.
///
/// Controls **documentation endpoint** HTTP exposure mounted by the
/// `runserver` command. Maps to the `[openapi]` TOML section.
///
/// **API document** metadata (`title`, `version`, `description`, `tags`,
/// `servers`, `security_schemes`) is declared on the root router with
/// `OpenApiDocument` rather than in settings.
///
/// # Default Paths
///
/// - OpenAPI JSON: `/api/openapi.json`
/// - Swagger UI: `/api/docs`
/// - Redoc UI: `/api/redoc`
///
/// # Example
///
/// ```rust
/// use reinhardt_conf::settings::fragment::SettingsFragment;
/// use reinhardt_conf::settings::openapi::OpenApiSettings;
///
/// let settings = OpenApiSettings::default();
/// assert!(settings.enabled);
/// assert_eq!(OpenApiSettings::section(), "openapi");
/// ```
#[settings(fragment = true, section = "openapi", validate = false)]
#[non_exhaustive]
pub struct OpenApiSettings {
	/// Enable OpenAPI documentation endpoints (default: `true`).
	///
	/// Set to `false` to disable automatic endpoint mounting.
	/// This is equivalent to using the `--no-docs` command-line flag.
	#[serde(default = "default_true")]
	pub enabled: bool,

	/// OpenAPI JSON endpoint path (default: `"/api/openapi.json"`).
	///
	/// The path where the OpenAPI 3.0 JSON schema is served.
	#[serde(default = "default_json_path")]
	pub json_path: String,

	/// Swagger UI endpoint path (default: `"/api/docs"`).
	///
	/// The path where the interactive Swagger UI is served.
	#[serde(default = "default_swagger_path")]
	pub swagger_path: String,

	/// Redoc UI endpoint path (default: `"/api/redoc"`).
	///
	/// The path where the alternative Redoc UI is served.
	#[serde(default = "default_redoc_path")]
	pub redoc_path: String,
}

impl OpenApiSettings {
	/// Setting keys accepted inside an `[openapi]` section.
	pub const ACCEPTED_KEYS: &'static [&'static str] =
		&["enabled", "json_path", "swagger_path", "redoc_path"];

	/// Removed API document metadata keys that are rejected in `[openapi]` sections.
	///
	/// Declare API document metadata on the root router with `OpenApiDocument` instead.
	pub const REMOVED_METADATA_KEYS: &'static [&'static str] = &["title", "version", "description"];

	/// Validate and normalize a single OpenAPI documentation endpoint path.
	///
	/// Rejects empty strings, paths without a leading `/`, the root path `/`,
	/// empty segments (`//`), dot segments (`.` or `..`, including
	/// percent-encoded forms), query/fragment/template/whitespace/control
	/// characters, and any characters or percent-encodings outside valid
	/// RFC 3986 URI path segments. Strips a single trailing `/` when present.
	pub fn normalize_endpoint_path(field: &str, raw: &str) -> Result<String, ValidationError> {
		if raw.is_empty() {
			return Err(ValidationError::InvalidValue {
				key: field.to_string(),
				message: "endpoint path must not be empty".to_string(),
			});
		}

		if !raw.starts_with('/') {
			return Err(ValidationError::InvalidValue {
				key: field.to_string(),
				message: "endpoint path must start with `/`".to_string(),
			});
		}

		if raw == "/" || raw.chars().all(|c| c == '/') {
			return Err(ValidationError::InvalidValue {
				key: field.to_string(),
				message: "endpoint path must not be the root path `/`".to_string(),
			});
		}

		if raw.contains("//") {
			return Err(ValidationError::InvalidValue {
				key: field.to_string(),
				message: "endpoint path must not contain empty segments (`//`)".to_string(),
			});
		}

		if raw
			.chars()
			.any(|c| matches!(c, '?' | '#' | '{' | '}') || c.is_whitespace() || c.is_control())
		{
			return Err(ValidationError::InvalidValue {
				key: field.to_string(),
				message: "endpoint path must not contain query, fragment, template, whitespace, or control characters".to_string(),
			});
		}

		if has_dot_segment(raw) {
			return Err(ValidationError::InvalidValue {
				key: field.to_string(),
				message: "endpoint path must not contain dot segments (`.` or `..`)".to_string(),
			});
		}

		if !has_valid_uri_path_chars(raw) {
			return Err(ValidationError::InvalidValue {
				key: field.to_string(),
				message: "endpoint path contains unsupported URI path characters or invalid percent-encoding".to_string(),
			});
		}

		Ok(raw.strip_suffix('/').unwrap_or(raw).to_string())
	}

	/// Validate and normalize `(json_path, swagger_path, redoc_path)`.
	///
	/// Returns an error if any path is invalid or if any two endpoints resolve
	/// to the same normalized path.
	pub fn normalized_paths(&self) -> Result<(String, String, String), ValidationError> {
		let json = Self::normalize_endpoint_path("openapi.json_path", &self.json_path)?;
		let swagger = Self::normalize_endpoint_path("openapi.swagger_path", &self.swagger_path)?;
		let redoc = Self::normalize_endpoint_path("openapi.redoc_path", &self.redoc_path)?;

		if json == swagger {
			return Err(ValidationError::Constraint(format!(
				"openapi.json_path and openapi.swagger_path must not resolve to the same path `{json}`"
			)));
		}

		if json == redoc {
			return Err(ValidationError::Constraint(format!(
				"openapi.json_path and openapi.redoc_path must not resolve to the same path `{json}`"
			)));
		}

		if swagger == redoc {
			return Err(ValidationError::Constraint(format!(
				"openapi.swagger_path and openapi.redoc_path must not resolve to the same path `{swagger}`"
			)));
		}

		Ok((json, swagger, redoc))
	}

	/// Validate a raw JSON table representing an `[openapi]` settings section.
	///
	/// Rejects non-object values, removed document-metadata keys (`title`,
	/// `version`, `description`) with migration guidance pointing to
	/// `OpenApiDocument`, and any unknown keys.
	pub fn validate_raw_section(section_name: &str, value: &serde_json::Value) -> ValidationResult {
		let Some(map) = value.as_object() else {
			return Err(ValidationError::InvalidValue {
				key: section_name.to_string(),
				message: "expected a table/object".to_string(),
			});
		};

		for key in map.keys() {
			if Self::REMOVED_METADATA_KEYS.contains(&key.as_str()) {
				return Err(ValidationError::InvalidValue {
					key: format!("{section_name}.{key}"),
					message: format!(
						"`[{section_name}].{key}` is no longer supported in settings; declare API document metadata on the root router with `OpenApiDocument::new().{key}(...)`"
					),
				});
			}

			if !Self::ACCEPTED_KEYS.contains(&key.as_str()) {
				return Err(ValidationError::InvalidValue {
					key: format!("{section_name}.{key}"),
					message: format!(
						"unknown setting `[{section_name}].{key}`; expected one of: enabled, json_path, swagger_path, redoc_path"
					),
				});
			}
		}

		Ok(())
	}
}

impl SettingsValidation for OpenApiSettings {
	fn validate(&self, _profile: &Profile) -> ValidationResult {
		self.normalized_paths().map(|_| ())
	}
}

impl Default for OpenApiSettings {
	fn default() -> Self {
		Self {
			enabled: true,
			json_path: default_json_path(),
			swagger_path: default_swagger_path(),
			redoc_path: default_redoc_path(),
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

fn has_dot_segment(path: &str) -> bool {
	let trimmed = path.strip_suffix('/').unwrap_or(path);
	trimmed[1..].split('/').any(is_dot_segment)
}

fn is_dot_segment(segment: &str) -> bool {
	let bytes = segment.as_bytes();
	let mut normalized = Vec::with_capacity(bytes.len());
	let mut idx = 0;
	while idx < bytes.len() {
		if idx + 2 < bytes.len()
			&& bytes[idx] == b'%'
			&& bytes[idx + 1] == b'2'
			&& matches!(bytes[idx + 2], b'e' | b'E')
		{
			normalized.push(b'.');
			idx += 3;
		} else {
			normalized.push(bytes[idx]);
			idx += 1;
		}
	}
	normalized.as_slice() == b"." || normalized.as_slice() == b".."
}

fn has_valid_uri_path_chars(path: &str) -> bool {
	let bytes = path.as_bytes();
	let mut idx = 0;
	while idx < bytes.len() {
		match bytes[idx] {
			b'/'
			| b'A'..=b'Z'
			| b'a'..=b'z'
			| b'0'..=b'9'
			| b'-'
			| b'.'
			| b'_'
			| b'~'
			| b'!'
			| b'$'
			| b'&'
			| b'\''
			| b'('
			| b')'
			| b'*'
			| b'+'
			| b','
			| b';'
			| b'='
			| b':'
			| b'@' => {
				idx += 1;
			}
			b'%' => {
				if idx + 2 >= bytes.len() {
					return false;
				}
				let (Some(hi), Some(lo)) = (hex_nibble(bytes[idx + 1]), hex_nibble(bytes[idx + 2]))
				else {
					return false;
				};
				let decoded = (hi << 4) | lo;
				if matches!(decoded, 0x00..=0x1F | 0x7F | b'/' | b'\\') {
					return false;
				}
				idx += 3;
			}
			_ => return false,
		}
	}
	true
}

fn hex_nibble(byte: u8) -> Option<u8> {
	match byte {
		b'0'..=b'9' => Some(byte - b'0'),
		b'a'..=b'f' => Some(byte - b'a' + 10),
		b'A'..=b'F' => Some(byte - b'A' + 10),
		_ => None,
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::settings::fragment::SettingsFragment;
	use rstest::rstest;
	use serde_json::json;

	#[rstest]
	fn test_openapi_default_values() {
		// Arrange / Act
		let settings = OpenApiSettings::default();

		// Assert
		assert!(settings.enabled);
		assert_eq!(settings.json_path, "/api/openapi.json");
		assert_eq!(settings.swagger_path, "/api/docs");
		assert_eq!(settings.redoc_path, "/api/redoc");
	}

	#[rstest]
	fn test_openapi_serde_roundtrip() {
		// Arrange
		let original = OpenApiSettings {
			enabled: true,
			json_path: "/docs/openapi.json".to_string(),
			swagger_path: "/docs/swagger".to_string(),
			redoc_path: "/docs/redoc".to_string(),
		};

		// Act
		let json = serde_json::to_string(&original).unwrap();
		let deserialized: OpenApiSettings = serde_json::from_str(&json).unwrap();

		// Assert
		assert!(deserialized.enabled);
		assert_eq!(deserialized.json_path, "/docs/openapi.json");
		assert_eq!(deserialized.swagger_path, "/docs/swagger");
		assert_eq!(deserialized.redoc_path, "/docs/redoc");
	}

	#[rstest]
	fn test_openapi_serde_missing_fields_use_defaults() {
		// Arrange
		let json = r#"{"swagger_path":"/custom/docs"}"#;

		// Act
		let settings: OpenApiSettings = serde_json::from_str(json).unwrap();

		// Assert
		assert!(settings.enabled);
		assert_eq!(settings.json_path, "/api/openapi.json");
		assert_eq!(settings.swagger_path, "/custom/docs");
		assert_eq!(settings.redoc_path, "/api/redoc");
	}

	#[rstest]
	fn test_openapi_toml_deserialization() {
		// Arrange
		let toml_str = r#"
enabled = true
swagger_path = "/docs/swagger"
redoc_path = "/docs/redoc"
json_path = "/docs/openapi.json"
"#;

		// Act
		let settings: OpenApiSettings = toml::from_str(toml_str).expect("failed to parse TOML");

		// Assert
		assert!(settings.enabled);
		assert_eq!(settings.swagger_path, "/docs/swagger");
		assert_eq!(settings.redoc_path, "/docs/redoc");
		assert_eq!(settings.json_path, "/docs/openapi.json");
	}

	#[rstest]
	fn test_openapi_toml_partial_uses_defaults() {
		// Arrange
		let toml_str = r#"
redoc_path = "/custom/redoc"
"#;

		// Act
		let settings: OpenApiSettings = toml::from_str(toml_str).expect("failed to parse TOML");

		// Assert
		assert!(settings.enabled);
		assert_eq!(settings.json_path, "/api/openapi.json");
		assert_eq!(settings.swagger_path, "/api/docs");
		assert_eq!(settings.redoc_path, "/custom/redoc");
	}

	#[rstest]
	fn test_openapi_disabled() {
		// Arrange
		let json = r#"{"enabled":false}"#;

		// Act
		let settings: OpenApiSettings = serde_json::from_str(json).unwrap();

		// Assert
		assert!(!settings.enabled);
		assert_eq!(settings.json_path, "/api/openapi.json");
		assert_eq!(settings.swagger_path, "/api/docs");
		assert_eq!(settings.redoc_path, "/api/redoc");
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
				swagger_path: "/internal/docs".to_string(),
				..Default::default()
			},
		};

		// Act
		let settings = wrapper.openapi();

		// Assert
		assert_eq!(settings.swagger_path, "/internal/docs");
		assert_eq!(settings.json_path, "/api/openapi.json");
	}

	#[cfg(feature = "settings")]
	#[rstest]
	fn test_openapi_reexports_from_root_and_prelude() {
		// Arrange
		let root_settings = crate::OpenApiSettings::default();
		let prelude_settings = crate::settings::prelude::OpenApiSettings::default();

		struct Holder(crate::OpenApiSettings);
		impl crate::HasOpenApiSettings for Holder {
			fn openapi(&self) -> &crate::OpenApiSettings {
				&self.0
			}
		}

		let holder = Holder(prelude_settings);

		// Act
		let accessed: &crate::settings::prelude::OpenApiSettings =
			<Holder as crate::settings::prelude::HasOpenApiSettings>::openapi(&holder);

		// Assert
		assert_eq!(accessed.json_path, root_settings.json_path);
		assert_eq!(accessed.swagger_path, root_settings.swagger_path);
		assert_eq!(accessed.redoc_path, root_settings.redoc_path);
	}

	#[rstest]
	#[case("/docs/swagger/", "/docs/swagger")]
	#[case("/docs/", "/docs")]
	#[case("/api/openapi.json", "/api/openapi.json")]
	#[case("/docs/openapi.json", "/docs/openapi.json")]
	fn test_normalize_endpoint_path_valid(#[case] raw: &str, #[case] expected: &str) {
		// Arrange
		let field = "openapi.swagger_path";

		// Act
		let normalized = OpenApiSettings::normalize_endpoint_path(field, raw).unwrap();

		// Assert
		assert_eq!(normalized, expected);
	}

	#[rstest]
	#[case("", "endpoint path must not be empty")]
	#[case("api/docs", "endpoint path must start with `/`")]
	#[case("/", "endpoint path must not be the root path `/`")]
	#[case("///", "endpoint path must not be the root path `/`")]
	#[case("/api//docs", "endpoint path must not contain empty segments (`//`)")]
	#[case("/api/docs//", "endpoint path must not contain empty segments (`//`)")]
	#[case(
		"/docs/../openapi.json",
		"endpoint path must not contain dot segments (`.` or `..`)"
	)]
	#[case("/./docs", "endpoint path must not contain dot segments (`.` or `..`)")]
	#[case("/docs/.", "endpoint path must not contain dot segments (`.` or `..`)")]
	#[case(
		"/docs/..",
		"endpoint path must not contain dot segments (`.` or `..`)"
	)]
	#[case(
		"/docs/%2e%2e/openapi.json",
		"endpoint path must not contain dot segments (`.` or `..`)"
	)]
	#[case(
		"/docs/%2E/openapi.json",
		"endpoint path must not contain dot segments (`.` or `..`)"
	)]
	#[case(
		"/docs/.%2e/openapi.json",
		"endpoint path must not contain dot segments (`.` or `..`)"
	)]
	#[case(
		"/docs/%2e./openapi.json",
		"endpoint path must not contain dot segments (`.` or `..`)"
	)]
	#[case(
		"/api/docs?x=1",
		"endpoint path must not contain query, fragment, template, whitespace, or control characters"
	)]
	#[case(
		"/api/docs#frag",
		"endpoint path must not contain query, fragment, template, whitespace, or control characters"
	)]
	#[case(
		"/api/{id}",
		"endpoint path must not contain query, fragment, template, whitespace, or control characters"
	)]
	#[case(
		"/api/docs}",
		"endpoint path must not contain query, fragment, template, whitespace, or control characters"
	)]
	#[case(
		"/api/ docs",
		"endpoint path must not contain query, fragment, template, whitespace, or control characters"
	)]
	#[case(
		"/api/docs\t",
		"endpoint path must not contain query, fragment, template, whitespace, or control characters"
	)]
	#[case(
		"/api/docs\n",
		"endpoint path must not contain query, fragment, template, whitespace, or control characters"
	)]
	#[case(
		"/api/docs\0",
		"endpoint path must not contain query, fragment, template, whitespace, or control characters"
	)]
	#[case(
		"/docs/a\"b.json",
		"endpoint path contains unsupported URI path characters or invalid percent-encoding"
	)]
	#[case(
		"/docs/a<b.json",
		"endpoint path contains unsupported URI path characters or invalid percent-encoding"
	)]
	#[case(
		"/docs/a>b.json",
		"endpoint path contains unsupported URI path characters or invalid percent-encoding"
	)]
	#[case(
		"/docs/a\\b.json",
		"endpoint path contains unsupported URI path characters or invalid percent-encoding"
	)]
	#[case(
		"/docs/100%.json",
		"endpoint path contains unsupported URI path characters or invalid percent-encoding"
	)]
	#[case(
		"/docs/%2g.json",
		"endpoint path contains unsupported URI path characters or invalid percent-encoding"
	)]
	#[case(
		"/docs%2fopenapi.json",
		"endpoint path contains unsupported URI path characters or invalid percent-encoding"
	)]
	#[case(
		"/docs%5copenapi.json",
		"endpoint path contains unsupported URI path characters or invalid percent-encoding"
	)]
	#[case(
		"/docs%00openapi.json",
		"endpoint path contains unsupported URI path characters or invalid percent-encoding"
	)]
	#[case(
		"/docs/仕様.json",
		"endpoint path contains unsupported URI path characters or invalid percent-encoding"
	)]
	fn test_normalize_endpoint_path_rejects_invalid(
		#[case] raw: &str,
		#[case] expected_message: &str,
	) {
		// Arrange
		let field = "openapi.swagger_path";

		// Act
		let err = OpenApiSettings::normalize_endpoint_path(field, raw).unwrap_err();

		// Assert
		match err {
			ValidationError::InvalidValue { key, message } => {
				assert_eq!(key, field);
				assert_eq!(message, expected_message);
			}
			other => panic!("expected ValidationError::InvalidValue, got {other:?}"),
		}
	}

	#[rstest]
	fn test_normalized_paths_trims_trailing_slashes_and_allows_parent_child() {
		// Arrange
		let settings = OpenApiSettings {
			enabled: true,
			json_path: "/docs/openapi.json/".to_string(),
			swagger_path: "/docs/".to_string(),
			redoc_path: "/docs/redoc/".to_string(),
		};

		// Act
		let paths = settings.normalized_paths().unwrap();
		let dev_valid =
			<OpenApiSettings as SettingsValidation>::validate(&settings, &Profile::Development);
		let prod_valid =
			<OpenApiSettings as SettingsFragment>::validate(&settings, &Profile::Production);

		// Assert
		assert_eq!(
			paths,
			(
				"/docs/openapi.json".to_string(),
				"/docs".to_string(),
				"/docs/redoc".to_string(),
			)
		);
		assert!(dev_valid.is_ok());
		assert!(prod_valid.is_ok());
	}

	#[rstest]
	#[case(
		"/api/docs",
		"/api/docs",
		"/api/redoc",
		"openapi.json_path and openapi.swagger_path must not resolve to the same path `/api/docs`"
	)]
	#[case(
		"/api/docs",
		"/api/docs/",
		"/api/redoc",
		"openapi.json_path and openapi.swagger_path must not resolve to the same path `/api/docs`"
	)]
	#[case(
		"/api/redoc",
		"/api/docs",
		"/api/redoc/",
		"openapi.json_path and openapi.redoc_path must not resolve to the same path `/api/redoc`"
	)]
	#[case(
		"/api/openapi.json",
		"/api/docs",
		"/api/docs/",
		"openapi.swagger_path and openapi.redoc_path must not resolve to the same path `/api/docs`"
	)]
	fn test_normalized_paths_rejects_duplicates(
		#[case] json_path: &str,
		#[case] swagger_path: &str,
		#[case] redoc_path: &str,
		#[case] expected_message: &str,
	) {
		// Arrange
		let settings = OpenApiSettings {
			enabled: true,
			json_path: json_path.to_string(),
			swagger_path: swagger_path.to_string(),
			redoc_path: redoc_path.to_string(),
		};

		// Act
		let paths_err = settings.normalized_paths().unwrap_err();
		let validate_err =
			<OpenApiSettings as SettingsFragment>::validate(&settings, &Profile::Development)
				.unwrap_err();

		// Assert
		match paths_err {
			ValidationError::Constraint(message) => assert_eq!(message, expected_message),
			other => panic!("expected ValidationError::Constraint, got {other:?}"),
		}
		match validate_err {
			ValidationError::Constraint(message) => assert_eq!(message, expected_message),
			other => panic!("expected ValidationError::Constraint, got {other:?}"),
		}
	}

	#[rstest]
	fn test_validate_raw_section_accepts_valid_keys() {
		// Arrange
		let raw = json!({
			"enabled": true,
			"json_path": "/api/openapi.json",
			"swagger_path": "/api/docs",
			"redoc_path": "/api/redoc"
		});

		// Act
		let result = OpenApiSettings::validate_raw_section("openapi", &raw);

		// Assert
		assert!(result.is_ok());
	}

	#[rstest]
	fn test_validate_raw_section_accepts_empty_table() {
		// Arrange
		let raw = json!({});

		// Act
		let result = OpenApiSettings::validate_raw_section("openapi", &raw);

		// Assert
		assert!(result.is_ok());
	}

	#[rstest]
	#[case(json!("not-an-object"))]
	#[case(json!(["enabled"]))]
	#[case(json!(true))]
	#[case(json!(42))]
	#[case(json!(null))]
	fn test_validate_raw_section_rejects_non_object(#[case] raw: serde_json::Value) {
		// Arrange / Act
		let err = OpenApiSettings::validate_raw_section("openapi", &raw).unwrap_err();

		// Assert
		match err {
			ValidationError::InvalidValue { key, message } => {
				assert_eq!(key, "openapi");
				assert_eq!(message, "expected a table/object");
			}
			other => panic!("expected ValidationError::InvalidValue, got {other:?}"),
		}
	}

	#[rstest]
	#[case("title")]
	#[case("version")]
	#[case("description")]
	fn test_validate_raw_section_rejects_removed_metadata_keys(#[case] removed_key: &str) {
		// Arrange
		let mut map = serde_json::Map::new();
		map.insert(removed_key.to_string(), json!("value"));
		let raw = serde_json::Value::Object(map);

		// Act
		let err = OpenApiSettings::validate_raw_section("openapi", &raw).unwrap_err();

		// Assert
		match err {
			ValidationError::InvalidValue { key, message } => {
				assert_eq!(key, format!("openapi.{removed_key}"));
				assert_eq!(
					message,
					format!(
						"`[openapi].{removed_key}` is no longer supported in settings; declare API document metadata on the root router with `OpenApiDocument::new().{removed_key}(...)`"
					)
				);
			}
			other => panic!("expected ValidationError::InvalidValue, got {other:?}"),
		}
	}

	#[rstest]
	fn test_validate_raw_section_rejects_unknown_key() {
		// Arrange
		let raw = json!({
			"enabled": true,
			"docs_url": "/docs"
		});

		// Act
		let err = OpenApiSettings::validate_raw_section("openapi", &raw).unwrap_err();

		// Assert
		match err {
			ValidationError::InvalidValue { key, message } => {
				assert_eq!(key, "openapi.docs_url");
				assert_eq!(
					message,
					"unknown setting `[openapi].docs_url`; expected one of: enabled, json_path, swagger_path, redoc_path"
				);
			}
			other => panic!("expected ValidationError::InvalidValue, got {other:?}"),
		}
	}
}
