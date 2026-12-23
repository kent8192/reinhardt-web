//! Security schemes declared in the OpenAPI document configuration.

/// A security scheme published under `components.securitySchemes`.
///
/// Operations reference schemes by the name they are declared under; see
/// [`OpenApiDocument::security_scheme`](super::OpenApiDocument::security_scheme).
///
/// # Examples
///
/// ```rust
/// use reinhardt_core::openapi_document::{ApiKeyLocation, SecurityScheme, SecuritySchemeKind};
///
/// let bearer = SecurityScheme::http_bearer().bearer_format("JWT");
/// assert!(matches!(
///     bearer.kind(),
///     SecuritySchemeKind::Http { scheme, bearer_format: Some(format) }
///         if scheme == "bearer" && format == "JWT"
/// ));
///
/// let api_key = SecurityScheme::api_key(ApiKeyLocation::Header, "X-API-Key")
///     .description("Issued from the dashboard");
/// assert_eq!(api_key.description_text(), Some("Issued from the dashboard"));
/// ```
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecurityScheme {
	kind: SecuritySchemeKind,
	description: Option<String>,
}

/// The kind of a [`SecurityScheme`].
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SecuritySchemeKind {
	/// HTTP authentication, such as `bearer` or `basic`.
	Http {
		/// HTTP authentication scheme name.
		scheme: String,
		/// Format of a bearer token, such as `JWT`.
		bearer_format: Option<String>,
	},
	/// An API key sent in a header, query parameter, or cookie.
	ApiKey {
		/// Where the key is sent.
		location: ApiKeyLocation,
		/// Name of the header, query parameter, or cookie.
		name: String,
	},
	/// OpenID Connect discovery.
	OpenIdConnect {
		/// OpenID Connect discovery URL.
		url: String,
	},
}

/// Where an API key is sent.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApiKeyLocation {
	/// A request header.
	Header,
	/// A query parameter.
	Query,
	/// A cookie.
	Cookie,
}

impl SecurityScheme {
	fn new(kind: SecuritySchemeKind) -> Self {
		Self {
			kind,
			description: None,
		}
	}

	/// HTTP bearer authentication.
	pub fn http_bearer() -> Self {
		Self::new(SecuritySchemeKind::Http {
			scheme: "bearer".to_string(),
			bearer_format: None,
		})
	}

	/// HTTP basic authentication.
	pub fn http_basic() -> Self {
		Self::new(SecuritySchemeKind::Http {
			scheme: "basic".to_string(),
			bearer_format: None,
		})
	}

	/// An API key sent at `location` under `name`.
	pub fn api_key(location: ApiKeyLocation, name: impl Into<String>) -> Self {
		Self::new(SecuritySchemeKind::ApiKey {
			location,
			name: name.into(),
		})
	}

	/// OpenID Connect with the discovery document at `url`.
	pub fn open_id_connect(url: impl Into<String>) -> Self {
		Self::new(SecuritySchemeKind::OpenIdConnect { url: url.into() })
	}

	/// Set the bearer token format. Only HTTP schemes have one; other kinds
	/// are returned unchanged.
	pub fn bearer_format(mut self, format: impl Into<String>) -> Self {
		if let SecuritySchemeKind::Http { bearer_format, .. } = &mut self.kind {
			*bearer_format = Some(format.into());
		}
		self
	}

	/// Set the description.
	pub fn description(mut self, description: impl Into<String>) -> Self {
		self.description = Some(description.into());
		self
	}

	/// The kind of the scheme.
	pub fn kind(&self) -> &SecuritySchemeKind {
		&self.kind
	}

	/// The description, if any.
	pub fn description_text(&self) -> Option<&str> {
		self.description.as_deref()
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use rstest::rstest;

	#[rstest]
	#[case::bearer(SecurityScheme::http_bearer(), "bearer")]
	#[case::basic(SecurityScheme::http_basic(), "basic")]
	fn http_schemes_name_their_scheme(#[case] scheme: SecurityScheme, #[case] expected: &str) {
		// Act
		let kind = scheme.kind();

		// Assert
		assert_eq!(
			kind,
			&SecuritySchemeKind::Http {
				scheme: expected.to_string(),
				bearer_format: None,
			}
		);
	}

	#[rstest]
	fn bearer_format_does_not_apply_to_api_keys() {
		// Arrange
		let scheme = SecurityScheme::api_key(ApiKeyLocation::Cookie, "session");

		// Act
		let scheme = scheme.bearer_format("JWT");

		// Assert
		assert_eq!(
			scheme.kind(),
			&SecuritySchemeKind::ApiKey {
				location: ApiKeyLocation::Cookie,
				name: "session".to_string(),
			}
		);
	}
}
