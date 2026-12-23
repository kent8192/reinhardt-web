//! Client ID Metadata Document support.
//!
//! A metadata-document client identifies itself with an HTTPS URL that serves its own
//! client metadata document (`draft-ietf-oauth-client-id-metadata-document-00`, as
//! referenced by MCP 2026-07-28). The document names the client and lists its redirect
//! URIs, but it grants nothing: every privilege comes from the host's
//! [`MetadataDocumentClientPolicy`].
//!
//! The library validates the client identifier URL before anything is fetched and
//! validates the document afterwards. The host-supplied [`MetadataFetcher`] only moves
//! bytes, under the host's network rules.

use super::protocol::{OAuthError, RefreshTokenPolicy, valid_client_name, validate_redirect};
use super::store::{ClientKind, ClientRegistration};
use async_trait::async_trait;
use serde::Deserialize;
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use url::Url;

/// Longest client identifier URL, in bytes, that the server will resolve.
pub(crate) const MAX_CLIENT_ID_URL_BYTES: usize = 2048;
/// Validated documents kept per server instance; further documents are not cached.
const CACHE_CAPACITY: usize = 1024;

/// Retrieves a client metadata document under the host's network rules.
///
/// The library has already validated the URL when `fetch` is called, and validates the
/// returned body afterwards. An implementation decides only whether the document may be
/// reached. It must:
///
/// - connect only to addresses the host allows (normally public addresses), checking
///   the address it actually connects to so that DNS rebinding cannot bypass the check;
/// - bound the request with a timeout and the response with a size cap;
/// - never follow redirects, and treat every status other than `200 OK` as a failure.
///
/// Report the HTTP freshness lifetime of the response (from `Cache-Control` or
/// `Expires`) so the server can cache the validated document; `None` disables caching.
#[async_trait]
pub trait MetadataFetcher: Send + Sync {
	/// Fetch the document served at `url`.
	async fn fetch(&self, url: &Url) -> Result<FetchedMetadataDocument, MetadataFetchError>;
}

/// Raw response of a successful metadata-document fetch.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct FetchedMetadataDocument {
	/// Response body, expected to be a JSON object.
	pub body: Vec<u8>,
	/// HTTP freshness lifetime of the response, if it may be cached.
	pub freshness: Option<Duration>,
}
impl FetchedMetadataDocument {
	/// Describe a fetched body and its HTTP freshness lifetime.
	pub fn new(body: impl Into<Vec<u8>>, freshness: Option<Duration>) -> Self {
		Self {
			body: body.into(),
			freshness,
		}
	}
}

/// Why a [`MetadataFetcher`] could not return a document.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum MetadataFetchError {
	/// The host's network rules refuse the address, or the connection failed.
	Unreachable,
	/// The fetch did not finish within the host's timeout.
	Timeout,
	/// The response exceeded the host's size cap.
	TooLarge,
	/// The server answered with a redirect, which is never followed.
	Redirected,
	/// The server answered with a status other than `200 OK`.
	UnexpectedStatus(u16),
}

/// Decides which metadata-document clients the host accepts at all.
///
/// It runs at every authorization request, after the document has been validated.
/// Without a trust policy every valid document is accepted. To stop a client that was
/// already authorized, refuse it here and call `OAuthServer::revoke_client`.
#[async_trait]
pub trait ClientTrustPolicy: Send + Sync {
	/// Whether the client described by `document` may ask for authorization.
	async fn trusts(&self, document: &ClientMetadataDocument) -> bool;
}

/// A validated client metadata document.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct ClientMetadataDocument {
	/// The document's URL, which is also the client identifier.
	pub client_id: String,
	/// Display name the client states about itself.
	pub client_name: String,
	/// Redirect URIs the client accepts, each a loopback redirect URI or HTTPS.
	pub redirect_uris: Vec<String>,
}

/// What every metadata-document client may receive.
///
/// Enable metadata-document clients with
/// [`OAuthServerConfig::with_metadata_document_clients`](super::OAuthServerConfig::with_metadata_document_clients).
/// They may use the Authorization Code grant with PKCE, and refresh tokens when
/// `refresh_tokens` is set; never Client Credentials, the Device Authorization Grant,
/// or OpenID Connect. Every refresh rechecks the current policy, so narrowing it applies
/// to existing token families, and removing it makes their tokens inactive.
///
/// ```
/// use async_trait::async_trait;
/// use reinhardt_auth::oauth2_server::{
///     FetchedMetadataDocument, MetadataDocumentClientPolicy, MetadataFetchError,
///     MetadataFetcher,
/// };
/// use std::sync::Arc;
/// use url::Url;
///
/// struct Unreachable;
/// #[async_trait]
/// impl MetadataFetcher for Unreachable {
///     async fn fetch(&self, _: &Url) -> Result<FetchedMetadataDocument, MetadataFetchError> {
///         Err(MetadataFetchError::Unreachable)
///     }
/// }
///
/// let mut policy = MetadataDocumentClientPolicy::new(
///     Arc::new(Unreachable),
///     vec!["https://deploy.example/mcp".into()],
/// );
/// policy.scopes = vec!["mcp".into()];
/// assert_eq!(policy.default_audience.as_deref(), Some("https://deploy.example/mcp"));
/// ```
#[derive(Clone)]
#[non_exhaustive]
pub struct MetadataDocumentClientPolicy {
	/// Resource audiences a metadata-document client may request.
	pub audiences: Vec<String>,
	/// Audience used when the request names no resource.
	pub default_audience: Option<String>,
	/// Scopes a metadata-document client may request.
	pub scopes: Vec<String>,
	/// Scopes used when the request names none.
	pub default_scopes: Vec<String>,
	/// Refresh-token lifetimes for metadata-document clients; `None` issues no refresh
	/// tokens to them. Independent of `OAuthServerConfig::refresh_tokens`.
	pub refresh_tokens: Option<RefreshTokenPolicy>,
	/// Longest time a validated document is reused, however long the HTTP response
	/// says it stays fresh (24 hours by default).
	pub max_cache_lifetime: Duration,
	/// Retrieves documents under the host's network rules.
	pub fetcher: Arc<dyn MetadataFetcher>,
	/// Optional rule for which clients are accepted at all.
	pub trust_policy: Option<Arc<dyn ClientTrustPolicy>>,
}
impl MetadataDocumentClientPolicy {
	/// Allow `audiences`, using the first as the default, with no scopes, no refresh
	/// tokens, a 24-hour cache cap, and no trust policy.
	pub fn new(fetcher: Arc<dyn MetadataFetcher>, audiences: Vec<String>) -> Self {
		Self {
			default_audience: audiences.first().cloned(),
			audiences,
			default_scopes: Vec::new(),
			scopes: Vec::new(),
			refresh_tokens: None,
			max_cache_lifetime: Duration::from_secs(24 * 3600),
			fetcher,
			trust_policy: None,
		}
	}
	/// The registration every metadata-document client is treated as having.
	pub(crate) fn registration(&self, client_id: &str) -> ClientRegistration {
		let mut registration = ClientRegistration::new(client_id, ClientKind::Public);
		registration.authorization_code = true;
		registration.refresh_token = self.refresh_tokens.is_some();
		registration.scopes = self.scopes.clone();
		registration.default_scopes = self.default_scopes.clone();
		registration.audiences = self.audiences.clone();
		registration.default_audience = self.default_audience.clone();
		registration.metadata_document = true;
		registration
	}
}
// The policy holds trait objects without unwind-safety bounds, which would remove
// `UnwindSafe` and `RefUnwindSafe` from `OAuthServerConfig`. The policy is read-only
// configuration with no state that a panic could leave half-updated, so asserting both
// keeps the configuration types usable across `catch_unwind` as before.
impl std::panic::UnwindSafe for MetadataDocumentClientPolicy {}
impl std::panic::RefUnwindSafe for MetadataDocumentClientPolicy {}

impl fmt::Debug for MetadataDocumentClientPolicy {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("MetadataDocumentClientPolicy")
			.field("audiences", &self.audiences)
			.field("default_audience", &self.default_audience)
			.field("scopes", &self.scopes)
			.field("default_scopes", &self.default_scopes)
			.field("refresh_tokens", &self.refresh_tokens)
			.field("max_cache_lifetime", &self.max_cache_lifetime)
			.field("trust_policy", &self.trust_policy.is_some())
			.finish_non_exhaustive()
	}
}

/// Why an authorization request from a metadata-document client was refused.
///
/// Passed to `OAuthConsentPresenter::present_error` so the host can explain the
/// refusal on its own error page. It never reaches the client.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum MetadataDocumentRejection {
	/// The client identifier is not an acceptable HTTPS document URL.
	InvalidClientIdUrl,
	/// Too many documents were fetched from the client identifier's host.
	RateLimited,
	/// The fetcher could not reach the document.
	Unreachable,
	/// The fetch timed out.
	Timeout,
	/// The document exceeded the fetcher's size cap.
	TooLarge,
	/// The document URL answered with a redirect.
	Redirected,
	/// The document URL answered with a status other than `200 OK`.
	UnexpectedStatus(u16),
	/// The document is not a JSON object of the expected shape.
	InvalidJson,
	/// The document's `client_id` differs from its URL.
	ClientIdMismatch,
	/// `client_name` is missing, empty, too long, or contains control characters.
	InvalidClientName,
	/// `token_endpoint_auth_method` is missing or is not `none`.
	UnsupportedAuthentication,
	/// The document contains a `client_secret`.
	ClientSecretPresent,
	/// `redirect_uris` is missing or empty.
	MissingRedirectUris,
	/// A listed redirect URI is neither a loopback redirect URI nor HTTPS.
	InvalidRedirectUri,
	/// `grant_types` or `response_types` exclude the authorization code flow.
	UnsupportedGrantType,
	/// The request's `redirect_uri` is not listed in the document.
	RedirectUriNotListed,
	/// The host's trust policy refused the client.
	NotTrusted,
}
impl MetadataDocumentRejection {
	/// OAuth error code reported for this rejection.
	pub(crate) fn error(self) -> OAuthError {
		match self {
			Self::RedirectUriNotListed => OAuthError::InvalidRequest,
			_ => OAuthError::InvalidClient,
		}
	}
}
impl From<MetadataFetchError> for MetadataDocumentRejection {
	fn from(error: MetadataFetchError) -> Self {
		match error {
			MetadataFetchError::Unreachable => Self::Unreachable,
			MetadataFetchError::Timeout => Self::Timeout,
			MetadataFetchError::TooLarge => Self::TooLarge,
			MetadataFetchError::Redirected => Self::Redirected,
			MetadataFetchError::UnexpectedStatus(status) => Self::UnexpectedStatus(status),
		}
	}
}
impl fmt::Display for MetadataDocumentRejection {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::InvalidClientIdUrl => f.write_str("client_id is not an acceptable HTTPS URL"),
			Self::RateLimited => f.write_str("too many metadata documents fetched from this host"),
			Self::Unreachable => f.write_str("client metadata document is unreachable"),
			Self::Timeout => f.write_str("client metadata document fetch timed out"),
			Self::TooLarge => f.write_str("client metadata document is too large"),
			Self::Redirected => f.write_str("client metadata document URL redirects"),
			Self::UnexpectedStatus(status) => {
				write!(f, "client metadata document URL answered HTTP {status}")
			}
			Self::InvalidJson => f.write_str("client metadata document is not valid JSON"),
			Self::ClientIdMismatch => {
				f.write_str("client metadata document names another client_id")
			}
			Self::InvalidClientName => f.write_str("client_name is missing or invalid"),
			Self::UnsupportedAuthentication => {
				f.write_str("token_endpoint_auth_method must be \"none\"")
			}
			Self::ClientSecretPresent => f.write_str("client metadata document contains a secret"),
			Self::MissingRedirectUris => f.write_str("redirect_uris is missing or empty"),
			Self::InvalidRedirectUri => f.write_str("redirect_uris must be loopback or HTTPS URIs"),
			Self::UnsupportedGrantType => {
				f.write_str("client metadata document excludes the authorization code flow")
			}
			Self::RedirectUriNotListed => {
				f.write_str("redirect_uri is not listed in the client metadata document")
			}
			Self::NotTrusted => f.write_str("client is not trusted by this server"),
		}
	}
}

/// Whether `client_id` should be resolved as a metadata-document client. Identifiers
/// that do not start with `https:` are treated as unknown registered clients instead.
pub(crate) fn is_metadata_document_id(client_id: &str) -> bool {
	client_id
		.get(..6)
		.is_some_and(|scheme| scheme.eq_ignore_ascii_case("https:"))
}

/// Validate a client identifier as a document URL (draft -00 section 3).
///
/// The identifier must already be in its canonical serialization, which rejects dot
/// segments, default ports, and case or encoding variants that would otherwise be
/// normalized into a different string than the document's `client_id`.
pub(crate) fn client_id_url(client_id: &str) -> Result<Url, MetadataDocumentRejection> {
	let invalid = MetadataDocumentRejection::InvalidClientIdUrl;
	if client_id.len() > MAX_CLIENT_ID_URL_BYTES {
		return Err(invalid);
	}
	let url = Url::parse(client_id).map_err(|_| invalid)?;
	if url.scheme() != "https"
		|| url.host_str().is_none()
		|| !url.username().is_empty()
		|| url.password().is_some()
		|| url.query().is_some()
		|| url.fragment().is_some()
		|| url.path() == "/"
		|| url.as_str() != client_id
	{
		return Err(invalid);
	}
	Ok(url)
}

fn member_present<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
	serde::de::IgnoredAny::deserialize(deserializer).map(|_| true)
}

#[derive(Deserialize)]
struct RawDocument {
	client_id: Option<String>,
	client_name: Option<String>,
	redirect_uris: Option<Vec<String>>,
	token_endpoint_auth_method: Option<String>,
	#[serde(default, deserialize_with = "member_present")]
	client_secret: bool,
	grant_types: Option<Vec<String>>,
	response_types: Option<Vec<String>>,
}

/// Validate a fetched document for `client_id` (draft -00 section 4 and MCP 2026-07-28).
pub(crate) fn parse_document(
	client_id: &str,
	body: &[u8],
) -> Result<ClientMetadataDocument, MetadataDocumentRejection> {
	use MetadataDocumentRejection as R;
	let raw: RawDocument = serde_json::from_slice(body).map_err(|_| R::InvalidJson)?;
	if raw.client_id.as_deref() != Some(client_id) {
		return Err(R::ClientIdMismatch);
	}
	let client_name = raw
		.client_name
		.filter(|name| valid_client_name(name))
		.ok_or(R::InvalidClientName)?;
	// RFC 7591 defaults an omitted method to client_secret_basic, which needs a secret.
	if raw.token_endpoint_auth_method.as_deref() != Some("none") {
		return Err(R::UnsupportedAuthentication);
	}
	if raw.client_secret {
		return Err(R::ClientSecretPresent);
	}
	let redirect_uris = raw
		.redirect_uris
		.filter(|uris| !uris.is_empty())
		.ok_or(R::MissingRedirectUris)?;
	// MCP requires loopback or HTTPS redirects, so private-use schemes are refused.
	if redirect_uris.iter().any(|uri| {
		validate_redirect(uri).is_err()
			|| !Url::parse(uri).is_ok_and(|url| matches!(url.scheme(), "https" | "http"))
	}) {
		return Err(R::InvalidRedirectUri);
	}
	if raw
		.grant_types
		.is_some_and(|grants| !grants.iter().any(|grant| grant == "authorization_code"))
		|| raw
			.response_types
			.is_some_and(|types| !types.iter().any(|kind| kind == "code"))
	{
		return Err(R::UnsupportedGrantType);
	}
	Ok(ClientMetadataDocument {
		client_id: client_id.to_owned(),
		client_name,
		redirect_uris,
	})
}

/// Validated documents of one server instance, each kept until its freshness ends.
#[derive(Default)]
pub(crate) struct DocumentCache {
	entries: Mutex<HashMap<String, (ClientMetadataDocument, Instant)>>,
}
impl DocumentCache {
	pub(crate) fn get(&self, client_id: &str) -> Option<ClientMetadataDocument> {
		let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
		entries
			.get(client_id)
			.filter(|(_, expires)| *expires > Instant::now())
			.map(|(document, _)| document.clone())
	}
	/// Keep `document` for `lifetime`. A full cache first drops expired entries and
	/// otherwise leaves the document uncached rather than evicting a fresh one.
	pub(crate) fn put(&self, document: &ClientMetadataDocument, lifetime: Duration) {
		if lifetime.is_zero() {
			return;
		}
		let now = Instant::now();
		let Some(expires) = now.checked_add(lifetime) else {
			return;
		};
		let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
		if entries.len() >= CACHE_CAPACITY {
			entries.retain(|_, (_, expires)| *expires > now);
		}
		if entries.len() < CACHE_CAPACITY || entries.contains_key(&document.client_id) {
			entries.insert(document.client_id.clone(), (document.clone(), expires));
		}
	}
	pub(crate) fn remove(&self, client_id: &str) {
		let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
		entries.remove(client_id);
	}
}
