//! Authorization, issuance, and inspection rules.

use super::metadata_document::{
	ClientMetadataDocument, DocumentCache, MetadataDocumentClientPolicy, MetadataDocumentRejection,
	client_id_url, is_metadata_document_id, parse_document,
};
use super::store::{
	AuthorizationCommit, AuthorizedClient, ClientKind, ClientRegistration, CodeInspection,
	CodeRedemption, CodeRedemptionRequest, CodeRedemptionWithRefresh, DeviceApproval,
	DeviceDecisionCommit, DevicePoll, DeviceRedemption, DeviceRedemptionRequest, OAuthServerStore,
	PendingRecord, RefreshInspection, RefreshRotation, RefreshRotationRequest,
	ResourceRegistration, StoredCode, StoredDeviceAuthorization, StoredRefreshToken, StoredToken,
	StoredTokenFamily,
};
use crate::repository::UserRepository;
use argon2::Argon2;
use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use password_hash::{
	PasswordHash, PasswordHasher as _, PasswordVerifier as _, SaltString,
	rand_core::{OsRng, RngCore as _},
};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
	collections::HashSet,
	net::IpAddr,
	sync::Arc,
	time::{Duration, SystemTime, UNIX_EPOCH},
};
use url::Url;

/// Grant type URN of the RFC 8628 Device Authorization Grant.
pub(crate) const DEVICE_CODE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
/// Characters of a User Code: consonants only, so codes cannot spell words or confuse 0/O and 1/I.
const USER_CODE_ALPHABET: &[u8; 20] = b"BCDFGHJKLMNPQRSTVWXZ";
const USER_CODE_LEN: usize = 8;
/// Attempts to find an unused User Code before giving up with a server error.
const USER_CODE_ATTEMPTS: usize = 5;

pub(crate) struct CodeExchangeRequest<'a> {
	pub(crate) code: &'a str,
	pub(crate) client_id: &'a str,
	pub(crate) client_secret: Option<&'a str>,
	pub(crate) redirect_uri: &'a str,
	pub(crate) verifier: &'a str,
	pub(crate) resource: Option<&'a str>,
	pub(crate) ttl: Duration,
}

struct RefreshRequest<'a> {
	refresh_token: &'a str,
	client_id: &'a str,
	client_secret: Option<&'a str>,
	scope: Option<&'a str>,
	resource: Option<&'a str>,
	expect_oidc: bool,
	ttl: Duration,
}

pub(crate) struct PreparedAuthorization {
	pub(crate) pending: PendingRecord,
	pub(crate) code: Option<StoredCode>,
	pub(crate) redirect: String,
}

/// OAuth error returned by the protocol core.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum OAuthError {
	/// A parameter or request was malformed.
	InvalidRequest,
	/// Client authentication failed.
	InvalidClient,
	/// The client is not allowed to use the requested grant.
	UnauthorizedClient,
	/// A code or grant is invalid or expired.
	InvalidGrant,
	/// A scope is invalid or outside the client's allowlist.
	InvalidScope,
	/// A resource audience is invalid.
	InvalidTarget,
	/// The requested grant is not implemented.
	UnsupportedGrantType,
	/// The requested authorization response type is not implemented.
	UnsupportedResponseType,
	/// The authenticated user denied or cannot approve access.
	AccessDenied,
	/// Persistent storage or another internal operation failed.
	ServerError,
	/// Device Authorization Grant: the user has not decided yet; keep polling.
	AuthorizationPending,
	/// Device Authorization Grant: polling too fast, or too many Verification Page
	/// lookups for one browser session.
	SlowDown,
	/// Device Authorization Grant: the Device Code expired.
	ExpiredToken,
}
impl OAuthError {
	/// OAuth wire error code.
	pub fn as_str(self) -> &'static str {
		match self {
			Self::InvalidRequest => "invalid_request",
			Self::InvalidClient => "invalid_client",
			Self::UnauthorizedClient => "unauthorized_client",
			Self::InvalidGrant => "invalid_grant",
			Self::InvalidScope => "invalid_scope",
			Self::InvalidTarget => "invalid_target",
			Self::UnsupportedGrantType => "unsupported_grant_type",
			Self::UnsupportedResponseType => "unsupported_response_type",
			Self::AccessDenied => "access_denied",
			Self::ServerError => "server_error",
			Self::AuthorizationPending => "authorization_pending",
			Self::SlowDown => "slow_down",
			Self::ExpiredToken => "expired_token",
		}
	}
}
impl std::fmt::Display for OAuthError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str(self.as_str())
	}
}
impl std::error::Error for OAuthError {}

/// User or client on whose behalf a token was issued.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum TokenPrincipal {
	/// A delegated user principal.
	User(String),
	/// A client acting on its own behalf.
	Client(String),
}

/// Longest idle lifetime a refresh-token policy may grant.
const MAX_REFRESH_IDLE_TTL: Duration = Duration::from_secs(90 * 24 * 3600);
/// Longest absolute lifetime a refresh-token policy may grant.
const MAX_REFRESH_LIFETIME: Duration = Duration::from_secs(365 * 24 * 3600);

/// Lifetimes of refresh tokens issued by the Authorization Code grant.
///
/// A token family (the rotation chain started by one code redemption) expires when
/// either limit is reached: `idle_ttl` after the most recent refresh, or `max_lifetime`
/// after the code was redeemed. Rotation never extends `max_lifetime`.
///
/// Changing the policy is retroactive for idle expiry (each refresh uses the current
/// `idle_ttl`) but not for `max_lifetime`, which is fixed when the family is created.
/// To cut off existing families immediately, use [`OAuthServer::revoke_client`] or
/// [`OAuthServer::revoke_user`].
///
/// ```
/// use reinhardt_auth::oauth2_server::RefreshTokenPolicy;
/// use std::time::Duration;
///
/// let policy = RefreshTokenPolicy::new(
///     Duration::from_secs(7 * 24 * 3600),
///     Duration::from_secs(30 * 24 * 3600),
/// ).unwrap();
/// assert_eq!(policy.idle_ttl, Duration::from_secs(7 * 24 * 3600));
/// // The idle lifetime may not exceed the absolute lifetime.
/// assert!(RefreshTokenPolicy::new(Duration::from_secs(60), Duration::from_secs(30)).is_err());
/// ```
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct RefreshTokenPolicy {
	/// Lifetime of a refresh token since it was issued (at most 90 days).
	pub idle_ttl: Duration,
	/// Lifetime of a token family since its code was redeemed (at most 365 days).
	pub max_lifetime: Duration,
}
impl RefreshTokenPolicy {
	/// Create a policy. Both lifetimes must be non-zero, `idle_ttl` at most 90 days,
	/// `max_lifetime` at most 365 days, and `idle_ttl` no longer than `max_lifetime`.
	pub fn new(idle_ttl: Duration, max_lifetime: Duration) -> Result<Self, OAuthError> {
		let policy = Self {
			idle_ttl,
			max_lifetime,
		};
		policy.validate()?;
		Ok(policy)
	}
	fn validate(&self) -> Result<(), OAuthError> {
		if self.idle_ttl.as_secs() == 0
			|| self.max_lifetime.as_secs() == 0
			|| self.idle_ttl > MAX_REFRESH_IDLE_TTL
			|| self.max_lifetime > MAX_REFRESH_LIFETIME
			|| self.idle_ttl > self.max_lifetime
		{
			return Err(OAuthError::InvalidRequest);
		}
		Ok(())
	}
}
impl Default for RefreshTokenPolicy {
	/// Idle lifetime of 30 days and absolute lifetime of 90 days.
	fn default() -> Self {
		Self {
			idle_ttl: Duration::from_secs(30 * 24 * 3600),
			max_lifetime: Duration::from_secs(90 * 24 * 3600),
		}
	}
}

/// Protocol lifetimes and published endpoint URLs.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct OAuthServerConfig {
	/// Absolute HTTPS issuer, without a trailing slash.
	pub issuer: String,
	/// Absolute authorization endpoint URL.
	pub authorization_endpoint: String,
	/// Absolute token endpoint URL.
	pub token_endpoint: String,
	/// Absolute revocation endpoint URL.
	pub revocation_endpoint: String,
	/// Absolute introspection endpoint URL.
	pub introspection_endpoint: String,
	/// Lifetime of an authorization code (at most five minutes).
	pub code_ttl: Duration,
	/// Lifetime of a pending authorization (at most ten minutes).
	pub pending_ttl: Duration,
	/// Lifetime of an access token (at most one hour).
	pub token_ttl: Duration,
	/// Refresh-token lifetimes. `None` (the default) disables the `refresh_token` grant;
	/// clients must additionally opt in through `ClientRegistration::refresh_token`.
	pub refresh_tokens: Option<RefreshTokenPolicy>,
	/// RFC 8628 Device Authorization Grant settings; `None` disables the grant.
	pub device_authorization: Option<DeviceAuthorizationConfig>,
	/// What metadata-document clients may receive; `None` (the default) accepts only
	/// registered clients. Enable with [`OAuthServerConfig::with_metadata_document_clients`].
	pub metadata_document_clients: Option<MetadataDocumentClientPolicy>,
}

/// Settings of the RFC 8628 Device Authorization Grant.
///
/// Enable the grant with [`OAuthServerConfig::with_device_authorization`].
///
/// ```
/// use reinhardt_auth::oauth2_server::{DeviceAuthorizationConfig, OAuthServerConfig};
///
/// let config = OAuthServerConfig::new(
///     "https://auth.example.com",
///     "https://auth.example.com/oauth/authorize",
///     "https://auth.example.com/oauth/token",
///     "https://auth.example.com/oauth/revoke",
///     "https://auth.example.com/oauth/introspect",
/// ).unwrap()
/// .with_device_authorization(DeviceAuthorizationConfig::new(
///     "https://auth.example.com/oauth/device",
///     "https://auth.example.com/device",
/// )).unwrap();
/// assert!(config.device_authorization.is_some());
/// ```
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct DeviceAuthorizationConfig {
	/// Absolute device authorization endpoint URL, on the issuer origin.
	pub endpoint: String,
	/// Absolute URL of the host-owned Verification Page, on the issuer origin.
	pub verification_uri: String,
	/// Lifetime of a Device Authorization (1 to 1800 seconds).
	pub code_ttl: Duration,
	/// Initial minimum polling interval (1 to 60 seconds).
	pub poll_interval: Duration,
}
impl DeviceAuthorizationConfig {
	/// Construct settings with a ten-minute lifetime and a five-second polling interval.
	pub fn new(endpoint: &str, verification_uri: &str) -> Self {
		Self {
			endpoint: endpoint.to_owned(),
			verification_uri: verification_uri.to_owned(),
			code_ttl: Duration::from_secs(600),
			poll_interval: Duration::from_secs(5),
		}
	}
}
impl OAuthServerConfig {
	/// Construct defaults from an HTTPS issuer and explicit mounted URLs.
	pub fn new(
		issuer: &str,
		authorization_endpoint: &str,
		token_endpoint: &str,
		revocation_endpoint: &str,
		introspection_endpoint: &str,
	) -> Result<Self, OAuthError> {
		let config = Self {
			issuer: issuer.trim_end_matches('/').to_owned(),
			authorization_endpoint: authorization_endpoint.to_owned(),
			token_endpoint: token_endpoint.to_owned(),
			revocation_endpoint: revocation_endpoint.to_owned(),
			introspection_endpoint: introspection_endpoint.to_owned(),
			code_ttl: Duration::from_secs(300),
			pending_ttl: Duration::from_secs(600),
			token_ttl: Duration::from_secs(3600),
			refresh_tokens: None,
			device_authorization: None,
			metadata_document_clients: None,
		};
		if Url::parse(&config.issuer)
			.map_err(|_| OAuthError::InvalidRequest)?
			.scheme() != "https"
		{
			return Err(OAuthError::InvalidRequest);
		}
		config.validate()?;
		Ok(config)
	}
	/// Construct an explicit HTTP loopback issuer for development and tests.
	pub fn for_loopback_development(
		issuer: &str,
		authorization_endpoint: &str,
		token_endpoint: &str,
		revocation_endpoint: &str,
		introspection_endpoint: &str,
	) -> Result<Self, OAuthError> {
		let config = Self {
			issuer: issuer.trim_end_matches('/').to_owned(),
			authorization_endpoint: authorization_endpoint.to_owned(),
			token_endpoint: token_endpoint.to_owned(),
			revocation_endpoint: revocation_endpoint.to_owned(),
			introspection_endpoint: introspection_endpoint.to_owned(),
			code_ttl: Duration::from_secs(300),
			pending_ttl: Duration::from_secs(600),
			token_ttl: Duration::from_secs(3600),
			refresh_tokens: None,
			device_authorization: None,
			metadata_document_clients: None,
		};
		if Url::parse(&config.issuer)
			.map_err(|_| OAuthError::InvalidRequest)?
			.scheme() != "http"
		{
			return Err(OAuthError::InvalidRequest);
		}
		config.validate()?;
		Ok(config)
	}
	/// Enable the Device Authorization Grant and validate the resulting configuration.
	pub fn with_device_authorization(
		mut self,
		device_authorization: DeviceAuthorizationConfig,
	) -> Result<Self, OAuthError> {
		self.device_authorization = Some(device_authorization);
		self.validate()?;
		Ok(self)
	}
	/// Accept metadata-document clients under `policy` and validate the configuration.
	///
	/// Metadata then advertises `client_id_metadata_document_supported`. An authorization
	/// request whose `client_id` is an HTTPS URL that no administrator registered is
	/// resolved by fetching the client metadata document at that URL.
	pub fn with_metadata_document_clients(
		mut self,
		policy: MetadataDocumentClientPolicy,
	) -> Result<Self, OAuthError> {
		self.metadata_document_clients = Some(policy);
		self.validate()?;
		Ok(self)
	}
	/// RFC 8414 well-known metadata URL derived from the issuer.
	pub fn metadata_url(&self) -> Result<String, OAuthError> {
		self.validate()?;
		let issuer = Url::parse(&self.issuer).map_err(|_| OAuthError::InvalidRequest)?;
		let suffix = issuer.path().trim_start_matches('/');
		if suffix.is_empty() {
			Ok(format!(
				"{}/.well-known/oauth-authorization-server",
				issuer.origin().ascii_serialization()
			))
		} else {
			Ok(format!(
				"{}/.well-known/oauth-authorization-server/{suffix}",
				issuer.origin().ascii_serialization()
			))
		}
	}
	fn validate(&self) -> Result<(), OAuthError> {
		let issuer = Url::parse(&self.issuer).map_err(|_| OAuthError::InvalidRequest)?;
		if !(issuer.scheme() == "https"
			|| (issuer.scheme() == "http"
				&& matches!(
					issuer.host_str(),
					Some("localhost" | "127.0.0.1" | "::1" | "[::1]")
				))) || issuer.query().is_some()
			|| issuer.fragment().is_some()
			|| issuer.username() != ""
			|| issuer.password().is_some()
		{
			return Err(OAuthError::InvalidRequest);
		}
		let device = self.device_authorization.as_ref();
		for endpoint in [
			&self.authorization_endpoint,
			&self.token_endpoint,
			&self.revocation_endpoint,
			&self.introspection_endpoint,
		]
		.into_iter()
		.chain(device.map(|device| &device.endpoint))
		.chain(device.map(|device| &device.verification_uri))
		{
			let url = Url::parse(endpoint).map_err(|_| OAuthError::InvalidRequest)?;
			if url.scheme() != issuer.scheme()
				|| url.origin() != issuer.origin()
				|| !url.username().is_empty()
				|| url.password().is_some()
				|| url.query().is_some()
				|| url.fragment().is_some()
			{
				return Err(OAuthError::InvalidRequest);
			}
		}
		if self.code_ttl.as_secs() == 0
			|| self.code_ttl > Duration::from_secs(300)
			|| self.pending_ttl.as_secs() == 0
			|| self.pending_ttl > Duration::from_secs(600)
			|| self.token_ttl.as_secs() == 0
			|| self.token_ttl > Duration::from_secs(3600)
		{
			return Err(OAuthError::InvalidRequest);
		}
		if let Some(policy) = &self.refresh_tokens {
			policy.validate()?;
		}
		if let Some(policy) = &self.metadata_document_clients {
			validate_metadata_document_policy(policy)?;
		}
		if let Some(device) = device
			&& (device.code_ttl < Duration::from_secs(1)
				|| device.code_ttl > Duration::from_secs(1800)
				|| device.poll_interval < Duration::from_secs(1)
				|| device.poll_interval > Duration::from_secs(60))
		{
			return Err(OAuthError::InvalidRequest);
		}
		Ok(())
	}
}

/// Validated request shown to the host's login and consent UI.
///
/// The consent screen must show the client identifier and the host of `redirect_uri`
/// beside `client_name`, because the name is chosen by the client itself. When
/// `loopback_redirect` is true, any application on the user's device could be listening
/// on that address, so the screen should say so.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct PendingAuthorization {
	/// Opaque, one-time pending-request identifier.
	pub id: String,
	/// Registered client identifier.
	pub client_id: String,
	/// Registered redirect URI.
	pub redirect_uri: String,
	/// Requested scopes.
	pub scopes: Vec<String>,
	/// Resource audience.
	pub audience: String,
	/// PKCE S256 challenge.
	pub code_challenge: String,
	/// Client state, passed through unchanged.
	pub state: Option<String>,
	/// Display name of the client, if it has one. Self-asserted by the client.
	#[serde(default)]
	pub client_name: Option<String>,
	/// Whether the client identified itself with a client metadata document instead of
	/// an administrative registration.
	#[serde(default)]
	pub metadata_document_client: bool,
	/// Whether `redirect_uri` is a loopback redirect URI (`127.0.0.1`, `::1`, or
	/// `localhost` with any port).
	#[serde(default)]
	pub loopback_redirect: bool,
}

/// Device Authorization shown on the Verification Page for the user to approve or deny.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct PendingDeviceAuthorization {
	/// Opaque identifier to pass to `OAuthServer::complete_device_authorization`.
	/// It is neither the User Code nor the Device Code.
	pub id: String,
	/// Registered client identifier.
	pub client_id: String,
	/// Requested scopes.
	pub scopes: Vec<String>,
	/// Resource audience.
	pub audience: String,
}

/// RFC 8628 section 3.2 device authorization response.
#[derive(Clone, Debug, Serialize)]
#[non_exhaustive]
pub struct DeviceAuthorizationResponse {
	/// Secret the client presents while polling the token endpoint.
	pub device_code: String,
	/// Short code the user types on the Verification Page, formatted `XXXX-XXXX`.
	pub user_code: String,
	/// Verification Page URL.
	pub verification_uri: String,
	/// Verification Page URL with the User Code in the `user_code` query parameter.
	pub verification_uri_complete: String,
	/// Lifetime of the Device Code and User Code in seconds.
	pub expires_in: u64,
	/// Minimum seconds between polling requests.
	pub interval: u64,
}

/// Authorization query supplied by the browser.
#[derive(Clone, Debug)]
pub struct AuthorizationRequest {
	/// Client identifier.
	pub client_id: String,
	/// Registered redirect URI.
	pub redirect_uri: String,
	/// Response type; only `code` is supported.
	pub response_type: String,
	/// S256 challenge.
	pub code_challenge: String,
	/// Challenge method; only `S256` is supported.
	pub code_challenge_method: String,
	/// Space-separated scopes.
	pub scope: Option<String>,
	/// RFC 8707 resource indicator.
	pub resource: Option<String>,
	/// Opaque client state.
	pub state: Option<String>,
}

/// Why an authorization request was refused.
///
/// Returned by [`OAuthServer::begin_authorization_detailed`] and passed to
/// `OAuthConsentPresenter::present_error` when the error cannot be redirected to the
/// client.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct AuthorizationFailure {
	/// OAuth error code.
	pub error: OAuthError,
	/// Why a metadata-document client was refused, if that was the cause.
	pub rejection: Option<MetadataDocumentRejection>,
	/// Error redirect to a metadata-document client's validated redirect URI.
	pub(crate) redirect: Option<String>,
}
impl From<OAuthError> for AuthorizationFailure {
	fn from(error: OAuthError) -> Self {
		Self {
			error,
			rejection: None,
			redirect: None,
		}
	}
}
impl From<MetadataDocumentRejection> for AuthorizationFailure {
	fn from(rejection: MetadataDocumentRejection) -> Self {
		Self {
			error: rejection.error(),
			rejection: Some(rejection),
			redirect: None,
		}
	}
}

/// Host decision bound to the pending request and browser session.
#[derive(Clone, Debug)]
pub enum AuthorizationDecision {
	/// Approve for an authenticated active user and a subset of requested scopes.
	Approve {
		/// Authenticated user ID from the host.
		user_id: String,
		/// Scopes explicitly approved by the host.
		scopes: Vec<String>,
	},
	/// Deny access.
	Deny,
}

/// Token data returned only at issuance.
#[derive(Clone, Debug, Serialize)]
#[non_exhaustive]
pub struct IssuedToken {
	/// Opaque bearer token.
	pub access_token: String,
	/// Always `Bearer`.
	pub token_type: &'static str,
	/// Lifetime in seconds.
	pub expires_in: u64,
	/// Space-separated granted scopes.
	pub scope: String,
	/// Opaque refresh token; present only when the server policy and the client both
	/// opt in, and only for the Authorization Code grant and its refreshes.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub refresh_token: Option<String>,
}

/// Active token metadata; never includes the raw token.
#[derive(Clone, Debug, Serialize)]
#[non_exhaustive]
pub struct TokenInfo {
	/// Owning client.
	pub client_id: String,
	/// User or client principal.
	pub principal: TokenPrincipal,
	/// Granted scopes.
	pub scopes: Vec<String>,
	/// Single audience.
	pub audience: String,
	/// UNIX issuance time.
	pub issued_at: i64,
	/// UNIX expiry time.
	pub expires_at: i64,
	/// Client name recorded when the grant was approved. Self-asserted by the client,
	/// so show it beside `client_id`.
	pub client_name: Option<String>,
}
impl TokenInfo {
	/// Check whether the token includes the requested scope.
	pub fn has_scope(&self, scope: &str) -> bool {
		self.scopes.iter().any(|s| s == scope)
	}
}

/// Distributed rate-limiter contract for protocol endpoints.
#[async_trait]
pub trait OAuthRateLimiter: Send + Sync {
	/// Allow or reject an operation for a client/session key.
	async fn allow(&self, key: &str) -> bool;
}
/// Marker for a limiter whose counters are shared across server instances.
pub trait SharedOAuthRateLimiter: OAuthRateLimiter {}

/// Authorization server using an expiry- and principal-aware store.
pub struct OAuthServer {
	config: OAuthServerConfig,
	store: Arc<dyn OAuthServerStore>,
	users: Arc<dyn UserRepository>,
	limiter: Arc<dyn OAuthRateLimiter>,
	production: bool,
	/// Validated client metadata documents, reused while fresh.
	documents: DocumentCache,
}
impl OAuthServer {
	/// Validated configuration used by this server.
	pub fn config(&self) -> &OAuthServerConfig {
		&self.config
	}
	/// Development/test constructor; the store and limiter may be in-memory.
	pub fn for_development(
		config: OAuthServerConfig,
		store: Arc<dyn OAuthServerStore>,
		users: Arc<dyn UserRepository>,
		limiter: Arc<dyn OAuthRateLimiter>,
	) -> Result<Self, OAuthError> {
		config.validate()?;
		Ok(Self {
			config,
			store,
			users,
			limiter,
			production: false,
			documents: DocumentCache::default(),
		})
	}
	/// Production constructor requiring PostgreSQL and a host-provided shared limiter.
	#[cfg(all(feature = "database", feature = "postgres"))]
	pub fn for_production<L: SharedOAuthRateLimiter + 'static>(
		config: OAuthServerConfig,
		store: super::postgres::PostgresOAuthStore,
		users: Arc<dyn UserRepository>,
		limiter: Arc<L>,
	) -> Result<Self, OAuthError> {
		config.validate()?;
		if Url::parse(&config.issuer)
			.map_err(|_| OAuthError::InvalidRequest)?
			.scheme() != "https"
		{
			return Err(OAuthError::InvalidRequest);
		}
		Ok(Self {
			config,
			store: Arc::new(store),
			users,
			limiter,
			production: true,
			documents: DocumentCache::default(),
		})
	}
	/// Whether this server requires transport security for incoming requests.
	pub fn is_production(&self) -> bool {
		self.production
	}
	/// Rate-limit a public operation; key design is supplied by the host.
	pub async fn allow(&self, key: &str) -> bool {
		self.limiter.allow(key).await
	}
	/// Get a client for CORS and authorization checks.
	pub async fn client(&self, id: &str) -> Result<Option<ClientRegistration>, OAuthError> {
		self.store
			.client(id)
			.await
			.map_err(|_| OAuthError::ServerError)
	}
	/// Determine whether a browser origin is registered to an enabled public client.
	pub async fn allows_origin(&self, origin: &str) -> Result<bool, OAuthError> {
		Ok(self
			.store
			.public_client_for_origin(origin)
			.await
			.map_err(|_| OAuthError::ServerError)?
			.is_some())
	}
	/// Construct an OAuth error redirect only for a registered client and redirect URI.
	pub async fn authorization_error_redirect(
		&self,
		client_id: &str,
		redirect_uri: &str,
		state: Option<&str>,
		error: OAuthError,
	) -> Option<String> {
		let client = self.client(client_id).await.ok().flatten()?;
		if !client.enabled
			|| !client.authorization_code
			|| !client
				.redirect_uris
				.iter()
				.any(|uri| redirect_matches(uri, redirect_uri))
		{
			return None;
		}
		self.error_location(redirect_uri, state, error)
	}
	/// Authorization error redirect to an already validated redirect URI.
	pub(crate) fn error_location(
		&self,
		redirect_uri: &str,
		state: Option<&str>,
		error: OAuthError,
	) -> Option<String> {
		let mut url = Url::parse(redirect_uri).ok()?;
		url.query_pairs_mut().append_pair("error", error.as_str());
		if let Some(state) = state {
			url.query_pairs_mut().append_pair("state", state);
		}
		url.query_pairs_mut()
			.append_pair("iss", &self.config.issuer);
		Some(url.into())
	}
	/// Register a validated client; returns a newly generated secret for confidential clients.
	pub async fn register_client(
		&self,
		mut client: ClientRegistration,
	) -> Result<Option<String>, OAuthError> {
		validate_client_registration(&client, &self.config)?;
		let expected = self
			.store
			.client(&client.client_id)
			.await
			.map_err(|_| OAuthError::ServerError)?;
		for audience in &client.audiences {
			let resource = self
				.store
				.resource_for_audience(audience)
				.await
				.map_err(|_| OAuthError::ServerError)?;
			if !resource.is_some_and(|r| r.enabled) {
				return Err(OAuthError::InvalidTarget);
			}
		}
		let secret = if client.kind == ClientKind::Confidential {
			let raw = random_secret();
			client.secret_hash = Some(hash_password(&raw).await?);
			client.previous_secret_hash = None;
			client.previous_secret_expires_at = None;
			Some(raw)
		} else {
			client.secret_hash = None;
			client.previous_secret_hash = None;
			client.previous_secret_expires_at = None;
			None
		};
		let written = match expected {
			Some(expected) => self.store.compare_and_swap_client(&expected, client).await,
			None => self.store.insert_client_if_absent(client).await,
		}
		.map_err(|_| OAuthError::ServerError)?;
		if !written {
			return Err(OAuthError::ServerError);
		}
		Ok(secret)
	}
	/// Rotate a confidential client's secret; old credentials become invalid immediately.
	pub async fn rotate_client_secret(&self, id: &str) -> Result<String, OAuthError> {
		self.rotate_client_secret_with_overlap(id, Duration::ZERO)
			.await
	}
	/// Rotate a client secret with at most twenty-four hours of old-secret overlap.
	/// Concurrent administrative changes return `ServerError`; retry with fresh state.
	pub async fn rotate_client_secret_with_overlap(
		&self,
		id: &str,
		overlap: Duration,
	) -> Result<String, OAuthError> {
		if overlap > Duration::from_secs(24 * 3600) {
			return Err(OAuthError::InvalidRequest);
		}
		let expected = self.active_client(id).await?;
		let mut client = expected.clone();
		if client.kind != ClientKind::Confidential {
			return Err(OAuthError::InvalidClient);
		}
		let raw = random_secret();
		client.previous_secret_hash = if overlap.is_zero() {
			None
		} else {
			client.secret_hash.take()
		};
		client.previous_secret_expires_at = if overlap.is_zero() {
			None
		} else {
			Some(now() + overlap.as_secs() as i64)
		};
		client.secret_hash = Some(hash_password(&raw).await?);
		self.replace_client(&expected, client).await?;
		Ok(raw)
	}
	/// Immediately invalidate a previous client credential during rotation.
	pub async fn revoke_previous_client_secret(&self, id: &str) -> Result<(), OAuthError> {
		let expected = self.active_client(id).await?;
		let mut client = expected.clone();
		client.previous_secret_hash = None;
		client.previous_secret_expires_at = None;
		self.replace_client(&expected, client).await
	}
	/// Atomically disable a client and invalidate its pending requests, codes, tokens, and
	/// token families. Returns the number of newly revoked access tokens.
	pub async fn disable_client(&self, id: &str) -> Result<u64, OAuthError> {
		self.store
			.disable_client(id)
			.await
			.map_err(|_| OAuthError::ServerError)?
			.ok_or(OAuthError::InvalidClient)
	}
	async fn replace_client(
		&self,
		expected: &ClientRegistration,
		replacement: ClientRegistration,
	) -> Result<(), OAuthError> {
		if !self
			.store
			.compare_and_swap_client(expected, replacement)
			.await
			.map_err(|_| OAuthError::ServerError)?
		{
			return Err(OAuthError::ServerError);
		}
		Ok(())
	}
	/// Register a resource server and return its new introspection secret.
	pub async fn register_resource(
		&self,
		resource_id: &str,
		audience: &str,
	) -> Result<String, OAuthError> {
		let audience_url = Url::parse(audience).map_err(|_| OAuthError::InvalidRequest)?;
		let issuer_url = Url::parse(&self.config.issuer).map_err(|_| OAuthError::InvalidRequest)?;
		if resource_id.is_empty()
			|| audience.is_empty()
			|| !valid_resource_url(&audience_url)
			|| (audience_url.scheme() == "http" && issuer_url.scheme() != "http")
		{
			return Err(OAuthError::InvalidRequest);
		}
		let expected = self
			.store
			.resource(resource_id)
			.await
			.map_err(|_| OAuthError::ServerError)?;
		if expected.as_ref().is_some_and(|r| r.audience != audience) {
			return Err(OAuthError::InvalidRequest);
		}
		let raw = random_secret();
		let replacement = ResourceRegistration {
			resource_id: resource_id.to_owned(),
			audience: audience.to_owned(),
			secret_hash: hash_password(&raw).await?,
			enabled: true,
		};
		let written = match expected {
			Some(expected) => {
				self.store
					.compare_and_swap_resource(&expected, replacement)
					.await
			}
			None => self.store.insert_resource_if_absent(replacement).await,
		}
		.map_err(|_| OAuthError::ServerError)?;
		if !written {
			return Err(OAuthError::ServerError);
		}
		Ok(raw)
	}

	/// Rotate a resource server's introspection secret using an atomic snapshot check.
	/// A concurrent registration change returns `ServerError` without publishing a secret.
	pub async fn rotate_resource_secret(&self, id: &str) -> Result<String, OAuthError> {
		let expected = self
			.store
			.resource(id)
			.await
			.map_err(|_| OAuthError::ServerError)?
			.ok_or(OAuthError::InvalidClient)?;
		let raw = random_secret();
		let mut replacement = expected.clone();
		replacement.secret_hash = hash_password(&raw).await?;
		if !self
			.store
			.compare_and_swap_resource(&expected, replacement)
			.await
			.map_err(|_| OAuthError::ServerError)?
		{
			return Err(OAuthError::ServerError);
		}
		Ok(raw)
	}
	/// Validate a browser authorization request and persist a pending decision.
	///
	/// See [`OAuthServer::begin_authorization_detailed`] for the reason behind a refusal.
	pub async fn begin_authorization(
		&self,
		request: AuthorizationRequest,
		browser_session: &str,
	) -> Result<PendingAuthorization, OAuthError> {
		self.begin_authorization_inner(request, browser_session, false)
			.await
			.map_err(|failure| failure.error)
	}
	/// Like [`OAuthServer::begin_authorization`], but explain a refusal.
	///
	/// The failure carries the metadata-document rejection, if any, and whether the
	/// client and redirect URI were validated so the error may be redirected to it.
	pub async fn begin_authorization_detailed(
		&self,
		request: AuthorizationRequest,
		browser_session: &str,
	) -> Result<PendingAuthorization, AuthorizationFailure> {
		self.begin_authorization_inner(request, browser_session, false)
			.await
	}
	/// Begin an OIDC request while binding openid to the OIDC code endpoint.
	#[cfg(feature = "oidc-op")]
	pub(crate) async fn begin_oidc_authorization(
		&self,
		request: AuthorizationRequest,
		browser_session: &str,
	) -> Result<PendingAuthorization, OAuthError> {
		self.begin_authorization_inner(request, browser_session, true)
			.await
			.map_err(|failure| failure.error)
	}
	async fn begin_authorization_inner(
		&self,
		request: AuthorizationRequest,
		browser_session: &str,
		oidc: bool,
	) -> Result<PendingAuthorization, AuthorizationFailure> {
		if browser_session.is_empty() {
			return Err(OAuthError::InvalidRequest.into());
		}
		let revocation_generation = self
			.store
			.client_revocation_generation(&request.client_id)
			.await
			.map_err(|_| OAuthError::ServerError)?;
		let (client, document) = self.authorization_client(&request).await?;
		// The client and redirect URI are valid from here on, so a metadata-document
		// client's later errors may be redirected like a registered client's.
		let redirectable = |error: OAuthError| AuthorizationFailure {
			error,
			rejection: None,
			redirect: document.as_ref().and_then(|_| {
				self.error_location(&request.redirect_uri, request.state.as_deref(), error)
			}),
		};
		if request.response_type != "code" {
			return Err(redirectable(OAuthError::UnsupportedResponseType));
		}
		if request.code_challenge_method != "S256" || !valid_challenge(&request.code_challenge) {
			return Err(redirectable(OAuthError::InvalidRequest));
		}
		let scopes = choose_scopes(&client, request.scope.as_deref()).map_err(redirectable)?;
		if (oidc && (!client.oidc_enabled || scopes.len() != 1 || scopes[0] != "openid"))
			|| (!oidc && scopes.iter().any(|scope| scope == "openid"))
		{
			return Err(redirectable(OAuthError::InvalidScope));
		}
		let audience =
			choose_audience(&client, request.resource.as_deref()).map_err(redirectable)?;
		self.active_audience(&audience)
			.await
			.map_err(redirectable)?;
		let loopback_redirect = is_loopback_redirect(&request.redirect_uri);
		let (client_name, metadata_document_client) = match document {
			Some(document) => (Some(document.client_name), true),
			None => (client.client_name, false),
		};
		let pending = PendingAuthorization {
			id: random_secret(),
			client_id: client.client_id,
			redirect_uri: request.redirect_uri,
			scopes,
			audience,
			loopback_redirect,
			code_challenge: request.code_challenge,
			state: request.state,
			client_name,
			metadata_document_client,
		};
		let record = PendingRecord {
			request: pending.clone(),
			oidc,
			session_digest: digest(browser_session),
			expires_at: now() + self.config.pending_ttl.as_secs() as i64,
		};
		let stored = self
			.store
			.put_pending_if_generation(&pending.id, record, revocation_generation)
			.await
			.map_err(|_| AuthorizationFailure::from(OAuthError::ServerError))?;
		if !stored {
			return Err(if pending.metadata_document_client {
				MetadataDocumentRejection::NotTrusted.into()
			} else {
				OAuthError::InvalidClient.into()
			});
		}
		Ok(pending)
	}
	/// Resolve the requesting client and check the redirect URI against it.
	///
	/// Registered clients come first. An unregistered `https:` identifier is resolved as a
	/// metadata-document client when the policy allows them; its document is returned too.
	async fn authorization_client(
		&self,
		request: &AuthorizationRequest,
	) -> Result<(ClientRegistration, Option<ClientMetadataDocument>), AuthorizationFailure> {
		let registered = self
			.store
			.client(&request.client_id)
			.await
			.map_err(|_| OAuthError::ServerError)?;
		let (client, document, redirect_uris) =
			match (registered, &self.config.metadata_document_clients) {
				(Some(client), _) => {
					let redirect_uris = client.redirect_uris.clone();
					(client, None, redirect_uris)
				}
				(None, Some(policy)) if is_metadata_document_id(&request.client_id) => {
					let document = self.resolve_document(policy, &request.client_id).await?;
					let redirect_uris = document.redirect_uris.clone();
					(
						policy.registration(&request.client_id),
						Some(document),
						redirect_uris,
					)
				}
				(None, _) => return Err(OAuthError::InvalidClient.into()),
			};
		if !client.enabled {
			return Err(OAuthError::InvalidClient.into());
		}
		if !client.authorization_code {
			return Err(OAuthError::UnauthorizedClient.into());
		}
		if !redirect_uris
			.iter()
			.any(|uri| redirect_matches(uri, &request.redirect_uri))
		{
			return Err(match document {
				Some(_) => MetadataDocumentRejection::RedirectUriNotListed.into(),
				None => OAuthError::InvalidRequest.into(),
			});
		}
		Ok((client, document))
	}
	/// Fetch, validate, and trust-check the client metadata document for `client_id`,
	/// reusing a cached document while it is fresh.
	async fn resolve_document(
		&self,
		policy: &MetadataDocumentClientPolicy,
		client_id: &str,
	) -> Result<ClientMetadataDocument, MetadataDocumentRejection> {
		let url = client_id_url(client_id)?;
		let (document, freshly_fetched) = match self.documents.get(client_id) {
			Some(document) => (document, None),
			None => {
				let host = url.host_str().unwrap_or_default();
				if !self
					.limiter
					.allow(&format!("MetadataFetch:host:{host}"))
					.await
				{
					return Err(MetadataDocumentRejection::RateLimited);
				}
				let fetched = policy.fetcher.fetch(&url).await?;
				let document = parse_document(client_id, &fetched.body)?;
				let lifetime = fetched
					.freshness
					.map_or(Duration::ZERO, |fresh| fresh.min(policy.max_cache_lifetime));
				(document, Some(lifetime))
			}
		};
		if let Some(trust) = &policy.trust_policy
			&& !trust.trusts(&document).await
		{
			if freshly_fetched.is_none() {
				self.documents.remove(client_id);
			}
			return Err(MetadataDocumentRejection::NotTrusted);
		}
		if let Some(lifetime) = freshly_fetched {
			self.documents.put(&document, lifetime);
		}
		Ok(document)
	}
	/// Complete exactly one pending request. Failed persistence leaves it retryable.
	pub async fn complete_authorization(
		&self,
		pending_id: &str,
		browser_session: &str,
		decision: AuthorizationDecision,
	) -> Result<String, OAuthError> {
		let prepared = self
			.prepare_authorization(pending_id, browser_session, decision, false)
			.await?;
		if !self
			.store
			.complete_pending(AuthorizationCommit {
				pending: &prepared.pending,
				code: prepared.code.as_ref(),
				now: now(),
			})
			.await
			.map_err(|_| OAuthError::ServerError)?
		{
			return Err(OAuthError::InvalidGrant);
		}
		Ok(prepared.redirect)
	}
	/// Prepare OIDC approval without consuming either continuation or writing a code.
	#[cfg(feature = "oidc-op")]
	pub(crate) async fn prepare_oidc_authorization(
		&self,
		pending_id: &str,
		browser_session: &str,
		decision: AuthorizationDecision,
	) -> Result<PreparedAuthorization, OAuthError> {
		self.prepare_authorization(pending_id, browser_session, decision, true)
			.await
	}
	#[cfg(feature = "oidc-op")]
	pub(crate) fn store(&self) -> &dyn OAuthServerStore {
		self.store.as_ref()
	}
	async fn prepare_authorization(
		&self,
		pending_id: &str,
		browser_session: &str,
		decision: AuthorizationDecision,
		oidc: bool,
	) -> Result<PreparedAuthorization, OAuthError> {
		if browser_session.is_empty() {
			return Err(OAuthError::InvalidRequest);
		}
		let pending = self
			.store
			.pending(pending_id)
			.await
			.map_err(|_| OAuthError::ServerError)?
			.filter(|pending| {
				pending.request.id == pending_id
					&& pending.session_digest == digest(browser_session)
					&& pending.oidc == oidc
					&& pending.expires_at > now()
			})
			.ok_or(OAuthError::InvalidGrant)?;
		let request = &pending.request;
		let mut code = None;
		let client = self.active_known_client(&request.client_id).await?;
		// A metadata-document client's redirect URI was checked against its document when
		// the request began; the pending record binds it, so it is not fetched again.
		let redirect_allowed = if request.metadata_document_client {
			client.metadata_document
		} else {
			!client.metadata_document
				&& client
					.redirect_uris
					.iter()
					.any(|uri| redirect_matches(uri, &request.redirect_uri))
		};
		if !client.authorization_code || (oidc && !client.oidc_enabled) || !redirect_allowed {
			return Err(OAuthError::InvalidGrant);
		}
		let mut redirect =
			Url::parse(&request.redirect_uri).map_err(|_| OAuthError::InvalidRequest)?;
		match decision {
			AuthorizationDecision::Deny => {
				redirect
					.query_pairs_mut()
					.append_pair("error", "access_denied");
			}
			AuthorizationDecision::Approve { user_id, scopes } => {
				let user = self
					.users
					.get_user_by_id(&user_id)
					.await
					.map_err(|_| OAuthError::ServerError)?;
				if !user.is_some_and(|user| user.is_account_active() && user.is_authenticated()) {
					redirect
						.query_pairs_mut()
						.append_pair("error", "access_denied");
				} else {
					if !subset(&scopes, &request.scopes) {
						return Err(OAuthError::InvalidScope);
					}
					let raw = random_secret();
					code = Some(StoredCode {
						digest: digest(&raw),
						client_id: request.client_id.clone(),
						redirect_uri: request.redirect_uri.clone(),
						challenge: request.code_challenge.clone(),
						user_id,
						scopes,
						audience: request.audience.clone(),
						oidc,
						client_name: request.client_name.clone(),
						metadata_document_client: request.metadata_document_client,
						expires_at: now() + self.config.code_ttl.as_secs() as i64,
						redeemed: false,
						replayed: false,
					});
					redirect.query_pairs_mut().append_pair("code", &raw);
				}
			}
		}
		if let Some(state) = &request.state {
			redirect.query_pairs_mut().append_pair("state", state);
		}
		redirect
			.query_pairs_mut()
			.append_pair("iss", &self.config.issuer);
		Ok(PreparedAuthorization {
			pending,
			code,
			redirect: redirect.into(),
		})
	}
	/// Exchange a one-time code for an opaque access token.
	pub async fn exchange_code(
		&self,
		code: &str,
		client_id: &str,
		client_secret: Option<&str>,
		redirect_uri: &str,
		verifier: &str,
		resource: Option<&str>,
	) -> Result<IssuedToken, OAuthError> {
		self.exchange_code_inner(
			CodeExchangeRequest {
				code,
				client_id,
				client_secret,
				redirect_uri,
				verifier,
				resource,
				ttl: self.config.token_ttl,
			},
			false,
		)
		.await
		.map(|(token, _)| token)
	}
	/// Redeem an OIDC code with an OIDC-specific access-token lifetime.
	#[cfg(feature = "oidc-op")]
	pub(crate) async fn exchange_oidc_code(
		&self,
		request: CodeExchangeRequest<'_>,
	) -> Result<(IssuedToken, String), OAuthError> {
		if request.ttl.is_zero() || request.ttl > Duration::from_secs(3600) {
			return Err(OAuthError::InvalidRequest);
		}
		self.exchange_code_inner(request, true).await
	}
	/// Authenticate and inspect replay state before account/resource lookups or signing.
	pub(crate) async fn inspect_code_exchange(
		&self,
		request: &CodeExchangeRequest<'_>,
		expect_oidc: bool,
	) -> Result<(ClientRegistration, StoredCode), OAuthError> {
		let client = self
			.authenticate_client(request.client_id, request.client_secret)
			.await?;
		if !client.authorization_code
			|| (expect_oidc && (!client.oidc_enabled || client.kind != ClientKind::Confidential))
		{
			return Err(OAuthError::UnauthorizedClient);
		}
		if !valid_verifier(request.verifier) {
			return Err(OAuthError::InvalidGrant);
		}
		let record = self
			.store
			.inspect_code_for_exchange(CodeInspection {
				digest: &digest(request.code),
				client_id: request.client_id,
				redirect_uri: request.redirect_uri,
				challenge: &challenge(request.verifier),
				resource: request.resource,
				expect_oidc,
				now: now(),
			})
			.await
			.map_err(|_| OAuthError::ServerError)?
			.ok_or(OAuthError::InvalidGrant)?;
		if client.metadata_document != record.metadata_document_client {
			return Err(OAuthError::InvalidGrant);
		}
		Ok((client, record))
	}
	async fn exchange_code_inner(
		&self,
		request: CodeExchangeRequest<'_>,
		expect_oidc: bool,
	) -> Result<(IssuedToken, String), OAuthError> {
		let CodeExchangeRequest {
			code,
			client_id,
			client_secret: _,
			redirect_uri,
			verifier,
			resource,
			ttl,
		} = request;
		let (client, record) = self.inspect_code_exchange(&request, expect_oidc).await?;
		let code_digest = digest(code);
		self.active_audience(&record.audience).await?;
		let user = self
			.users
			.get_user_by_id(&record.user_id)
			.await
			.map_err(|_| OAuthError::ServerError)?;
		if !user.is_some_and(|user| user.is_account_active() && user.is_authenticated()) {
			return Err(OAuthError::InvalidGrant);
		}
		let raw = random_secret();
		let issued_at = now();
		// Both Code profiles may opt into the same rotating token-family contract.
		let refresh_policy = self
			.refresh_policy(&client)
			.filter(|_| client.refresh_token);
		let family_id = refresh_policy.map(|_| random_secret());
		let token = StoredToken {
			digest: digest(&raw),
			client_id: client.client_id.clone(),
			principal: TokenPrincipal::User(record.user_id.clone()),
			scopes: record.scopes.clone(),
			audience: record.audience.clone(),
			issued_at,
			expires_at: issued_at + ttl.as_secs() as i64,
			revoked: false,
			code_digest: Some(code_digest.clone()),
			family_id: family_id.clone(),
			client_name: record.client_name.clone(),
			metadata_document_client: record.metadata_document_client,
		};
		let redemption = CodeRedemptionRequest {
			digest: &code_digest,
			client_id,
			redirect_uri,
			challenge: &challenge(verifier),
			resource,
			expect_oidc,
			now: now(),
			token,
		};
		let (redeemed, raw_refresh) = match (refresh_policy, family_id) {
			(Some(policy), Some(family_id)) => {
				let absolute_expires_at = issued_at + policy.max_lifetime.as_secs() as i64;
				let raw_refresh = random_secret();
				let family = StoredTokenFamily {
					family_id: family_id.clone(),
					client_id: client.client_id.clone(),
					user_id: record.user_id.clone(),
					scopes: record.scopes.clone(),
					audience: record.audience.clone(),
					code_digest: code_digest.clone(),
					created_at: issued_at,
					absolute_expires_at,
					revoked: false,
					client_name: record.client_name.clone(),
					metadata_document_client: record.metadata_document_client,
				};
				let refresh_token = StoredRefreshToken {
					digest: digest(&raw_refresh),
					family_id,
					parent_digest: None,
					issued_at,
					idle_expires_at: (issued_at + policy.idle_ttl.as_secs() as i64)
						.min(absolute_expires_at),
					rotated: false,
				};
				let redeemed = self
					.store
					.redeem_code_and_store_tokens(CodeRedemptionWithRefresh {
						redemption,
						family,
						refresh_token,
					})
					.await;
				(redeemed, Some(raw_refresh))
			}
			_ => (
				self.store.redeem_code_and_store_token(redemption).await,
				None,
			),
		};
		let redeemed = redeemed.map_err(|_| OAuthError::ServerError)?;
		let CodeRedemption::Valid(record) = redeemed else {
			return Err(OAuthError::InvalidGrant);
		};
		Ok((
			IssuedToken {
				access_token: raw,
				token_type: "Bearer",
				expires_in: ttl.as_secs(),
				scope: record.scopes.join(" "),
				refresh_token: raw_refresh,
			},
			record.user_id,
		))
	}
	#[cfg(feature = "oidc-op")]
	pub(crate) async fn inspect_oidc_refresh(
		&self,
		refresh_token: &str,
		client_id: &str,
		client_secret: &str,
		userinfo: &str,
	) -> Result<String, OAuthError> {
		if self.config.refresh_tokens.is_none() {
			return Err(OAuthError::UnsupportedGrantType);
		}
		let client = self
			.authenticate_client(client_id, Some(client_secret))
			.await?;
		if !client.oidc_enabled || !client.refresh_token || !client.authorization_code {
			return Err(OAuthError::UnauthorizedClient);
		}
		match self
			.store
			.inspect_refresh_token(&digest(refresh_token), client_id, now())
			.await
			.map_err(|_| OAuthError::ServerError)?
		{
			RefreshInspection::Active(_, family)
				if family.audience == userinfo
					&& family.scopes == ["openid"]
					&& !family.metadata_document_client =>
			{
				if !self.refresh_family_has_profile(&family, true).await? {
					return Err(OAuthError::InvalidGrant);
				}
				Ok(family.user_id)
			}
			_ => Err(OAuthError::InvalidGrant),
		}
	}

	async fn refresh_family_has_profile(
		&self,
		family: &StoredTokenFamily,
		expect_oidc: bool,
	) -> Result<bool, OAuthError> {
		// The originating code persists for the family's lifetime and owns the
		// immutable issuing profile, including after code expiry and rotation.
		Ok(self
			.store
			.code(&family.code_digest)
			.await
			.map_err(|_| OAuthError::ServerError)?
			.is_some_and(|code| {
				code.oidc == expect_oidc
					&& code.metadata_document_client == family.metadata_document_client
			}))
	}

	#[cfg(feature = "oidc-op")]
	pub(crate) async fn refresh_oidc(
		&self,
		refresh_token: &str,
		client_id: &str,
		client_secret: &str,
		userinfo: &str,
		ttl: Duration,
	) -> Result<IssuedToken, OAuthError> {
		self.refresh_inner(RefreshRequest {
			refresh_token,
			client_id,
			client_secret: Some(client_secret),
			scope: Some("openid"),
			resource: Some(userinfo),
			expect_oidc: true,
			ttl,
		})
		.await
	}

	/// Exchange a refresh token for a new access token and a replacement refresh token.
	///
	/// Requires `OAuthServerConfig::refresh_tokens` and `ClientRegistration::refresh_token`.
	/// The client authenticates exactly as for the code grant. The presented token is
	/// consumed: presenting it again revokes the whole token family and every access token
	/// issued from it, so clients must serialize refreshes (for example with a file lock).
	/// `scope` may narrow the original grant but never widen it, and the issued scopes are
	/// further limited to the client's current scope allowlist. The family's audience must
	/// still be in the client's current audience allowlist. Expired, revoked, reused, and
	/// foreign tokens are all reported as `InvalidGrant`.
	/// OIDC-issued families require `OidcProvider::refresh`; this OAuth entry point
	/// rejects them using the originating code's persisted profile.
	pub async fn refresh(
		&self,
		refresh_token: &str,
		client_id: &str,
		client_secret: Option<&str>,
		scope: Option<&str>,
		resource: Option<&str>,
	) -> Result<IssuedToken, OAuthError> {
		self.refresh_inner(RefreshRequest {
			refresh_token,
			client_id,
			client_secret,
			scope,
			resource,
			expect_oidc: false,
			ttl: self.config.token_ttl,
		})
		.await
	}

	async fn refresh_inner(&self, request: RefreshRequest<'_>) -> Result<IssuedToken, OAuthError> {
		let RefreshRequest {
			refresh_token,
			client_id,
			client_secret,
			scope,
			resource,
			expect_oidc,
			ttl,
		} = request;
		if self.config.refresh_tokens.is_none()
			&& self
				.config
				.metadata_document_clients
				.as_ref()
				.is_none_or(|policy| policy.refresh_tokens.is_none())
		{
			return Err(OAuthError::UnsupportedGrantType);
		}
		let client = self.authenticate_client(client_id, client_secret).await?;
		let policy = self
			.refresh_policy(&client)
			.ok_or(OAuthError::UnsupportedGrantType)?;
		if !client.refresh_token
			|| !client.authorization_code
			|| (expect_oidc && !client.oidc_enabled)
		{
			return Err(OAuthError::UnauthorizedClient);
		}
		let presented = digest(refresh_token);
		let family = match self
			.store
			.inspect_refresh_token(&presented, client_id, now())
			.await
			.map_err(|_| OAuthError::ServerError)?
		{
			RefreshInspection::Active(_, family) => family,
			RefreshInspection::Reused { family_id } => {
				tracing::warn!(
					client_id,
					family_id,
					"refresh token reuse revoked its token family"
				);
				return Err(OAuthError::InvalidGrant);
			}
			RefreshInspection::Invalid => return Err(OAuthError::InvalidGrant),
		};
		if client.metadata_document != family.metadata_document_client {
			return Err(OAuthError::InvalidGrant);
		}
		if !self
			.refresh_family_has_profile(&family, expect_oidc)
			.await?
		{
			return Err(OAuthError::InvalidGrant);
		}
		if resource.is_some_and(|resource| resource != family.audience) {
			return Err(OAuthError::InvalidTarget);
		}
		if !client.audiences.contains(&family.audience) {
			return Err(OAuthError::InvalidGrant);
		}
		let requested = match scope {
			Some(raw) => {
				let requested: Vec<String> = raw.split(' ').map(str::to_owned).collect();
				if requested.iter().any(|scope| !valid_scope(scope))
					|| requested.iter().collect::<HashSet<_>>().len() != requested.len()
					|| !subset(&requested, &family.scopes)
				{
					return Err(OAuthError::InvalidScope);
				}
				requested
			}
			None => family.scopes.clone(),
		};
		let issued_scopes: Vec<String> = requested
			.into_iter()
			.filter(|scope| client.scopes.contains(scope))
			.collect();
		// A family granted without scopes keeps refreshing with none; a family whose
		// scopes the client may no longer use at all must not degrade to an unscoped token.
		if issued_scopes.is_empty() && !family.scopes.is_empty() {
			return Err(OAuthError::InvalidGrant);
		}
		let audience_enabled = self
			.store
			.resource_for_audience(&family.audience)
			.await
			.map_err(|_| OAuthError::ServerError)?
			.is_some_and(|resource| resource.enabled);
		if !audience_enabled {
			return Err(OAuthError::InvalidGrant);
		}
		let user = self
			.users
			.get_user_by_id(&family.user_id)
			.await
			.map_err(|_| OAuthError::ServerError)?;
		if !user.is_some_and(|user| user.is_account_active() && user.is_authenticated()) {
			return Err(OAuthError::InvalidGrant);
		}
		let raw_access = random_secret();
		let raw_refresh = random_secret();
		let issued_at = now();
		let replacement = StoredRefreshToken {
			digest: digest(&raw_refresh),
			family_id: family.family_id.clone(),
			parent_digest: Some(presented.clone()),
			issued_at,
			idle_expires_at: (issued_at + policy.idle_ttl.as_secs() as i64)
				.min(family.absolute_expires_at),
			rotated: false,
		};
		let token = StoredToken {
			digest: digest(&raw_access),
			client_id: client.client_id.clone(),
			principal: TokenPrincipal::User(family.user_id.clone()),
			scopes: issued_scopes.clone(),
			audience: family.audience.clone(),
			issued_at,
			expires_at: issued_at + ttl.as_secs() as i64,
			revoked: false,
			code_digest: None,
			family_id: Some(family.family_id.clone()),
			client_name: family.client_name.clone(),
			metadata_document_client: family.metadata_document_client,
		};
		match self
			.store
			.rotate_refresh_token(RefreshRotationRequest {
				presented_digest: &presented,
				client_id,
				now: issued_at,
				replacement,
				token,
			})
			.await
			.map_err(|_| OAuthError::ServerError)?
		{
			RefreshRotation::Rotated => Ok(IssuedToken {
				access_token: raw_access,
				token_type: "Bearer",
				expires_in: ttl.as_secs(),
				scope: issued_scopes.join(" "),
				refresh_token: Some(raw_refresh),
			}),
			RefreshRotation::Reused { family_id } => {
				tracing::warn!(
					client_id,
					family_id,
					"refresh token reuse revoked its token family"
				);
				Err(OAuthError::InvalidGrant)
			}
			RefreshRotation::Invalid => Err(OAuthError::InvalidGrant),
		}
	}
	/// Issue a Device Code and User Code for a device client (RFC 8628 section 3.1).
	///
	/// Authenticates the client like the token endpoint. Returns `InvalidRequest` when
	/// the Device Authorization Grant is not enabled in the server configuration,
	/// `UnauthorizedClient` for a client without the `device_code` flag and
	/// `InvalidScope` when `openid` is requested.
	pub async fn begin_device_authorization(
		&self,
		client_id: &str,
		client_secret: Option<&str>,
		scope: Option<&str>,
		resource: Option<&str>,
	) -> Result<DeviceAuthorizationResponse, OAuthError> {
		let device = self.device_config().ok_or(OAuthError::InvalidRequest)?;
		let client = self.authenticate_client(client_id, client_secret).await?;
		if !client.device_code {
			return Err(OAuthError::UnauthorizedClient);
		}
		let scopes = choose_scopes(&client, scope)?;
		if scopes.iter().any(|scope| scope == "openid") {
			return Err(OAuthError::InvalidScope);
		}
		let audience = choose_audience(&client, resource)?;
		self.active_audience(&audience).await?;
		let ttl = device.code_ttl.as_secs();
		let interval = device.poll_interval.as_secs();
		for _ in 0..USER_CODE_ATTEMPTS {
			let device_code = random_secret();
			let normalized = random_user_code();
			let user_code = format_user_code(&normalized);
			let issued_at = now();
			let record = StoredDeviceAuthorization {
				id: random_secret(),
				device_code_digest: digest(&device_code),
				user_code_digest: digest(&normalized),
				client_id: client.client_id.clone(),
				scopes: scopes.clone(),
				audience: audience.clone(),
				session_digest: None,
				status: super::store::DeviceAuthorizationStatus::Pending,
				user_id: None,
				approved_scopes: Vec::new(),
				token_digest: None,
				interval,
				last_polled_at: None,
				expires_at: issued_at + ttl as i64,
			};
			if !self
				.store
				.insert_device_authorization(record, issued_at)
				.await
				.map_err(|_| OAuthError::ServerError)?
			{
				continue;
			}
			let mut complete =
				Url::parse(&device.verification_uri).map_err(|_| OAuthError::ServerError)?;
			complete
				.query_pairs_mut()
				.append_pair("user_code", &user_code);
			return Ok(DeviceAuthorizationResponse {
				device_code,
				user_code,
				verification_uri: device.verification_uri.clone(),
				verification_uri_complete: complete.into(),
				expires_in: ttl,
				interval,
			});
		}
		Err(OAuthError::ServerError)
	}
	/// Resolve a User Code typed on the Verification Page and bind it to the browser session.
	///
	/// Every call counts against two rate limits checked before the code is examined:
	/// one keyed by the browser session (`DeviceVerification:session:<digest>`) and one
	/// keyed by the requester's address (`DeviceVerification:ip:<client_ip>`), which
	/// still applies when an attacker discards the session between guesses. Pass the
	/// address resolved through the host's trusted-proxy configuration. When either
	/// limit is exceeded the call returns [`OAuthError::SlowDown`].
	/// The first session to look up a User Code owns the Device Authorization; any
	/// other session receives `InvalidGrant`, as do malformed, unknown, expired,
	/// already decided, and invalidated codes. Repeating the lookup from the owning
	/// session returns the same [`PendingDeviceAuthorization`].
	///
	/// The host must show the client and scopes and require explicit confirmation
	/// before calling [`Self::complete_device_authorization`]; never approve
	/// automatically from `verification_uri_complete` (RFC 8628 section 5.4).
	pub async fn lookup_device_user_code(
		&self,
		user_code: &str,
		browser_session: &str,
		client_ip: IpAddr,
	) -> Result<PendingDeviceAuthorization, OAuthError> {
		self.device_config().ok_or(OAuthError::InvalidRequest)?;
		if browser_session.is_empty() {
			return Err(OAuthError::InvalidRequest);
		}
		let session_digest = digest(browser_session);
		// Both limits are consulted so every attempt counts against each key.
		let session_allowed = self
			.allow(&format!("DeviceVerification:session:{session_digest}"))
			.await;
		let source_allowed = self
			.allow(&format!("DeviceVerification:ip:{client_ip}"))
			.await;
		if !(session_allowed && source_allowed) {
			return Err(OAuthError::SlowDown);
		}
		let normalized = normalize_user_code(user_code).ok_or(OAuthError::InvalidGrant)?;
		let record = self
			.store
			.bind_device_user_code(&digest(&normalized), &session_digest, now())
			.await
			.map_err(|_| OAuthError::ServerError)?
			.ok_or(OAuthError::InvalidGrant)?;
		let client = self.active_client(&record.client_id).await?;
		if !client.device_code {
			return Err(OAuthError::InvalidGrant);
		}
		self.active_audience(&record.audience).await?;
		Ok(PendingDeviceAuthorization {
			id: record.id,
			client_id: record.client_id,
			scopes: record.scopes,
			audience: record.audience,
		})
	}
	/// Record the user's decision for a Device Authorization bound to this browser session.
	///
	/// Denial needs no user. Approval requires an existing, active, authenticated user;
	/// otherwise the Device Authorization is recorded as denied and the call succeeds,
	/// mirroring the code flow's `access_denied` redirect. Approved scopes must be a
	/// subset of the requested scopes (`InvalidScope`, record untouched). A record that
	/// is unbound, bound to another session, expired, or already decided yields
	/// `InvalidGrant`.
	pub async fn complete_device_authorization(
		&self,
		id: &str,
		browser_session: &str,
		decision: AuthorizationDecision,
	) -> Result<(), OAuthError> {
		self.device_config().ok_or(OAuthError::InvalidRequest)?;
		if browser_session.is_empty() {
			return Err(OAuthError::InvalidRequest);
		}
		let session_digest = digest(browser_session);
		let record = self
			.store
			.device_authorization_by_id(id)
			.await
			.map_err(|_| OAuthError::ServerError)?
			.filter(|record| {
				record.status == super::store::DeviceAuthorizationStatus::Pending
					&& record.session_digest.as_deref() == Some(session_digest.as_str())
					&& record.expires_at > now()
			})
			.ok_or(OAuthError::InvalidGrant)?;
		let client = self.active_client(&record.client_id).await?;
		if !client.device_code {
			return Err(OAuthError::InvalidGrant);
		}
		let approved = match decision {
			AuthorizationDecision::Deny => None,
			AuthorizationDecision::Approve { user_id, scopes } => {
				let user = self
					.users
					.get_user_by_id(&user_id)
					.await
					.map_err(|_| OAuthError::ServerError)?;
				if !user.is_some_and(|user| user.is_account_active() && user.is_authenticated()) {
					None
				} else if !subset(&scopes, &record.scopes) {
					return Err(OAuthError::InvalidScope);
				} else {
					Some((user_id, scopes))
				}
			}
		};
		let committed = self
			.store
			.decide_device_authorization(DeviceDecisionCommit {
				id: &record.id,
				session_digest: &session_digest,
				now: now(),
				approval: approved
					.as_ref()
					.map(|(user_id, scopes)| DeviceApproval { user_id, scopes }),
			})
			.await
			.map_err(|_| OAuthError::ServerError)?;
		if committed {
			Ok(())
		} else {
			Err(OAuthError::InvalidGrant)
		}
	}
	/// Exchange an approved Device Code for an opaque access token (RFC 8628 section 3.4).
	///
	/// Each call is one poll, evaluated atomically in the store. A redeemed Device Code
	/// reports `InvalidGrant` and revokes its token before any throttling. Otherwise an
	/// expired Device Code returns [`OAuthError::ExpiredToken`] without throttling; a
	/// poll sooner than the current interval after the previous one returns
	/// [`OAuthError::SlowDown`] and lengthens the interval by five seconds; later checks
	/// run in the order pending ([`OAuthError::AuthorizationPending`]), denial
	/// (`AccessDenied`), and approval.
	/// An unknown Device Code, or one issued to another client, is `InvalidGrant`.
	pub async fn exchange_device_code(
		&self,
		device_code: &str,
		client_id: &str,
		client_secret: Option<&str>,
	) -> Result<IssuedToken, OAuthError> {
		self.device_config()
			.ok_or(OAuthError::UnsupportedGrantType)?;
		let client = self.authenticate_client(client_id, client_secret).await?;
		if !client.device_code {
			return Err(OAuthError::UnauthorizedClient);
		}
		let device_code_digest = digest(device_code);
		let polled = self
			.store
			.poll_device_authorization(&device_code_digest, &client.client_id, now())
			.await
			.map_err(|_| OAuthError::ServerError)?;
		let record = match polled {
			DevicePoll::Approved(record) => *record,
			DevicePoll::SlowDown => return Err(OAuthError::SlowDown),
			DevicePoll::Expired => return Err(OAuthError::ExpiredToken),
			DevicePoll::Pending => return Err(OAuthError::AuthorizationPending),
			DevicePoll::Denied => return Err(OAuthError::AccessDenied),
			_ => return Err(OAuthError::InvalidGrant),
		};
		let user_id = record.user_id.clone().ok_or(OAuthError::ServerError)?;
		self.active_audience(&record.audience).await?;
		let user = self
			.users
			.get_user_by_id(&user_id)
			.await
			.map_err(|_| OAuthError::ServerError)?;
		if !user.is_some_and(|user| user.is_account_active() && user.is_authenticated()) {
			return Err(OAuthError::InvalidGrant);
		}
		let raw = random_secret();
		let issued_at = now();
		let ttl = self.config.token_ttl;
		let token = StoredToken {
			digest: digest(&raw),
			client_id: client.client_id.clone(),
			principal: TokenPrincipal::User(user_id),
			scopes: record.approved_scopes.clone(),
			audience: record.audience.clone(),
			issued_at,
			expires_at: issued_at + ttl.as_secs() as i64,
			revoked: false,
			code_digest: None,
			family_id: None,
			client_name: client.client_name.clone(),
			metadata_document_client: client.metadata_document,
		};
		let redeemed = self
			.store
			.redeem_device_authorization(DeviceRedemptionRequest {
				device_code_digest: &device_code_digest,
				client_id: &client.client_id,
				now: now(),
				token,
			})
			.await
			.map_err(|_| OAuthError::ServerError)?;
		let DeviceRedemption::Valid(record) = redeemed else {
			return Err(OAuthError::InvalidGrant);
		};
		Ok(IssuedToken {
			access_token: raw,
			token_type: "Bearer",
			expires_in: ttl.as_secs(),
			scope: record.approved_scopes.join(" "),
			refresh_token: None,
		})
	}
	fn device_config(&self) -> Option<&DeviceAuthorizationConfig> {
		self.config.device_authorization.as_ref()
	}
	/// Issue a client-credentials token for a confidential client.
	pub async fn client_credentials(
		&self,
		client_id: &str,
		secret: &str,
		scope: Option<&str>,
		resource: Option<&str>,
	) -> Result<IssuedToken, OAuthError> {
		let client = self.authenticate_client(client_id, Some(secret)).await?;
		if client.kind != ClientKind::Confidential || !client.client_credentials {
			return Err(OAuthError::UnauthorizedClient);
		}
		let scopes = choose_scopes(&client, scope)?;
		if scopes.iter().any(|scope| scope == "openid") {
			return Err(OAuthError::InvalidScope);
		}
		let audience = choose_audience(&client, resource)?;
		self.active_audience(&audience).await?;
		self.issue(
			&client,
			TokenPrincipal::Client(client_id.to_owned()),
			scopes,
			audience,
			None,
			self.config.token_ttl,
		)
		.await
	}
	async fn issue(
		&self,
		client: &ClientRegistration,
		principal: TokenPrincipal,
		scopes: Vec<String>,
		audience: String,
		code_digest: Option<String>,
		ttl: Duration,
	) -> Result<IssuedToken, OAuthError> {
		let raw = random_secret();
		let issued_at = now();
		self.store
			.put_token(StoredToken {
				digest: digest(&raw),
				client_id: client.client_id.clone(),
				principal,
				scopes: scopes.clone(),
				audience,
				issued_at,
				expires_at: issued_at + ttl.as_secs() as i64,
				revoked: false,
				code_digest,
				family_id: None,
				client_name: client.client_name.clone(),
				metadata_document_client: client.metadata_document,
			})
			.await
			.map_err(|_| OAuthError::ServerError)?;
		Ok(IssuedToken {
			access_token: raw,
			token_type: "Bearer",
			expires_in: ttl.as_secs(),
			scope: scopes.join(" "),
			refresh_token: None,
		})
	}
	/// Look up active token metadata. User tokens require an active account.
	pub async fn token_info(&self, token: &str) -> Result<Option<TokenInfo>, OAuthError> {
		let Some(record) = self
			.store
			.token(&digest(token))
			.await
			.map_err(|_| OAuthError::ServerError)?
		else {
			return Ok(None);
		};
		if record.revoked || record.expires_at <= now() {
			return Ok(None);
		}
		let resource = self
			.store
			.resource_for_audience(&record.audience)
			.await
			.map_err(|_| OAuthError::ServerError)?;
		if !self
			.known_client(&record.client_id)
			.await?
			.is_some_and(|c| {
				c.enabled && c.metadata_document == record.metadata_document_client
			})
			|| !resource.is_some_and(|r| r.enabled)
		{
			return Ok(None);
		}
		if let TokenPrincipal::User(ref id) = record.principal {
			let user = self
				.users
				.get_user_by_id(id)
				.await
				.map_err(|_| OAuthError::ServerError)?;
			if !user.is_some_and(|u| u.is_account_active() && u.is_authenticated()) {
				return Ok(None);
			}
		}
		Ok(Some(TokenInfo {
			client_id: record.client_id,
			principal: record.principal,
			scopes: record.scopes,
			audience: record.audience,
			issued_at: record.issued_at,
			expires_at: record.expires_at,
			client_name: record.client_name,
		}))
	}
	/// Revoke an access token or a refresh token, limited to its owning client.
	///
	/// Equivalent to [`OAuthServer::revoke_with_hint`] without a hint.
	pub async fn revoke(
		&self,
		token: &str,
		client_id: &str,
		secret: Option<&str>,
	) -> Result<(), OAuthError> {
		self.revoke_with_hint(token, client_id, secret, None).await
	}
	/// Revoke an access token or a refresh token, limited to its owning client.
	///
	/// `token_type_hint` is the RFC 7009 optional hint (`access_token` or `refresh_token`).
	/// It only chooses which kind is tried first; unknown values are ignored and both kinds
	/// are always tried. An access token is revoked on its own, while a refresh token
	/// (current or already rotated) revokes its whole token family together with every
	/// access token issued from it. A token owned by another client, or an unknown token,
	/// has no effect and still succeeds.
	pub async fn revoke_with_hint(
		&self,
		token: &str,
		client_id: &str,
		secret: Option<&str>,
		token_type_hint: Option<&str>,
	) -> Result<(), OAuthError> {
		self.authenticate_client(client_id, secret).await?;
		let digest = digest(token);
		let revoke_access = async {
			self.store
				.revoke_token(&digest, client_id)
				.await
				.map_err(|_| OAuthError::ServerError)
		};
		let revoke_family = async {
			self.store
				.revoke_refresh_family(&digest, client_id)
				.await
				.map(|_| ())
				.map_err(|_| OAuthError::ServerError)
		};
		if token_type_hint == Some("refresh_token") {
			revoke_family.await?;
			revoke_access.await
		} else {
			revoke_access.await?;
			revoke_family.await
		}
	}
	/// Inspect a token for an authenticated resource server and its audience.
	pub async fn introspect(
		&self,
		token: &str,
		resource_id: &str,
		secret: &str,
	) -> Result<Option<TokenInfo>, OAuthError> {
		let resource = self
			.store
			.resource(resource_id)
			.await
			.map_err(|_| OAuthError::ServerError)?
			.ok_or(OAuthError::InvalidClient)?;
		if !resource.enabled || !verify_password(secret, &resource.secret_hash).await? {
			return Err(OAuthError::InvalidClient);
		}
		Ok(self
			.token_info(token)
			.await?
			.filter(|info| info.audience == resource.audience))
	}
	/// Invalidate outstanding codes and revoke tokens and token families (so refresh tokens
	/// stop working) after a host account security event. Returns the number of newly
	/// revoked access tokens without retiring the user or OIDC subject.
	pub async fn revoke_user(&self, user_id: &str) -> Result<u64, OAuthError> {
		self.store
			.revoke_user(user_id)
			.await
			.map_err(|_| OAuthError::ServerError)
	}
	#[cfg(feature = "oidc-op")]
	pub(crate) async fn retire_user(&self, user_id: &str) -> Result<(), OAuthError> {
		self.store
			.retire_user(user_id)
			.await
			.map_err(|_| OAuthError::ServerError)
	}
	/// Revoke all tokens and token families issued to a client, and invalidate its
	/// pending authorizations, unredeemed codes, and unredeemed Device Authorizations, so
	/// no grant started before the call can still issue a token. Returns the number of
	/// newly revoked access tokens.
	///
	/// To cut off a metadata-document client for good, also refuse it in the
	/// [`ClientTrustPolicy`](super::ClientTrustPolicy); otherwise it can authorize again.
	pub async fn revoke_client(&self, client_id: &str) -> Result<u64, OAuthError> {
		self.store
			.revoke_client(client_id)
			.await
			.map_err(|_| OAuthError::ServerError)
	}
	/// List the clients `user_id` has authorized and that still hold live grants, for an
	/// account page where the user reviews and revokes them.
	///
	/// Fails with `ServerError` when the store does not support listing.
	pub async fn authorized_clients(
		&self,
		user_id: &str,
	) -> Result<Vec<AuthorizedClient>, OAuthError> {
		self.store
			.authorized_clients(user_id, now())
			.await
			.map_err(|_| OAuthError::ServerError)
	}
	/// Revoke one user's authorization of one client: its token families, access tokens,
	/// unredeemed codes, and approved Device Authorizations, in one atomic step. Other
	/// users and the client's registration are untouched, and the user may authorize the
	/// client again. Returns the number of newly revoked access tokens.
	///
	/// Fails with `ServerError` when the store does not support it.
	pub async fn revoke_authorization(
		&self,
		user_id: &str,
		client_id: &str,
	) -> Result<u64, OAuthError> {
		self.store
			.revoke_authorization(user_id, client_id)
			.await
			.map_err(|_| OAuthError::ServerError)
	}
	async fn active_client(&self, id: &str) -> Result<ClientRegistration, OAuthError> {
		self.store
			.client(id)
			.await
			.map_err(|_| OAuthError::ServerError)?
			.filter(|c| c.enabled)
			.ok_or(OAuthError::InvalidClient)
	}
	/// A registered client, or else the registration a metadata-document client is
	/// treated as having under the current policy. Never fetches a document.
	async fn known_client(&self, id: &str) -> Result<Option<ClientRegistration>, OAuthError> {
		if let Some(client) = self
			.store
			.client(id)
			.await
			.map_err(|_| OAuthError::ServerError)?
		{
			return Ok(Some(client));
		}
		Ok(self
			.config
			.metadata_document_clients
			.as_ref()
			.filter(|_| client_id_url(id).is_ok())
			.map(|policy| policy.registration(id)))
	}
	async fn active_known_client(&self, id: &str) -> Result<ClientRegistration, OAuthError> {
		self.known_client(id)
			.await?
			.filter(|c| c.enabled)
			.ok_or(OAuthError::InvalidClient)
	}
	/// Refresh lifetimes for `client`: the metadata-document client policy's own for
	/// metadata-document clients, the server-wide policy for registered clients.
	fn refresh_policy(&self, client: &ClientRegistration) -> Option<&RefreshTokenPolicy> {
		if client.metadata_document {
			self.config
				.metadata_document_clients
				.as_ref()
				.and_then(|policy| policy.refresh_tokens.as_ref())
		} else {
			self.config.refresh_tokens.as_ref()
		}
	}
	async fn active_audience(&self, audience: &str) -> Result<(), OAuthError> {
		let resource = self
			.store
			.resource_for_audience(audience)
			.await
			.map_err(|_| OAuthError::ServerError)?;
		if resource.is_some_and(|r| r.enabled) {
			Ok(())
		} else {
			Err(OAuthError::InvalidTarget)
		}
	}
	async fn authenticate_client(
		&self,
		id: &str,
		secret: Option<&str>,
	) -> Result<ClientRegistration, OAuthError> {
		let client = self.active_known_client(id).await?;
		match client.kind {
			ClientKind::Public if secret.is_none() => Ok(client),
			ClientKind::Confidential => {
				let (Some(raw), Some(hash)) = (secret, client.secret_hash.as_deref()) else {
					return Err(OAuthError::InvalidClient);
				};
				let current_matches = verify_password(raw, hash).await?;
				let previous_matches = if client
					.previous_secret_expires_at
					.is_some_and(|end| end > now())
				{
					match client.previous_secret_hash.as_deref() {
						Some(previous) => verify_password(raw, previous).await?,
						None => false,
					}
				} else {
					false
				};
				if current_matches || previous_matches {
					Ok(client)
				} else {
					Err(OAuthError::InvalidClient)
				}
			}
			_ => Err(OAuthError::InvalidClient),
		}
	}
}

/// Check a metadata-document client policy as strictly as a client registration.
fn validate_metadata_document_policy(
	policy: &MetadataDocumentClientPolicy,
) -> Result<(), OAuthError> {
	if policy.audiences.is_empty()
		|| policy.audiences.iter().any(|a| !valid_resource_uri(a))
		|| policy
			.default_audience
			.as_ref()
			.is_some_and(|a| !policy.audiences.contains(a))
		|| policy
			.scopes
			.iter()
			.any(|s| !valid_scope(s) || s == "openid")
		|| policy.scopes.iter().collect::<HashSet<_>>().len() != policy.scopes.len()
		|| !subset(&policy.default_scopes, &policy.scopes)
		|| policy.max_cache_lifetime.is_zero()
	{
		return Err(OAuthError::InvalidRequest);
	}
	if let Some(refresh) = &policy.refresh_tokens {
		refresh.validate()?;
	}
	Ok(())
}

fn validate_client_registration(
	client: &ClientRegistration,
	config: &OAuthServerConfig,
) -> Result<(), OAuthError> {
	if client.client_id.is_empty()
		|| !(client.authorization_code || client.client_credentials || client.device_code)
		|| (client.device_code && config.device_authorization.is_none())
		|| (client.kind == ClientKind::Public && client.client_credentials)
		|| (client.refresh_token && !client.authorization_code)
		|| (client.kind != ClientKind::Public && !client.browser_origins.is_empty())
		|| (client.oidc_enabled
			&& (client.kind != ClientKind::Confidential
				|| !client.authorization_code
				|| !client.scopes.iter().any(|scope| scope == "openid")))
		|| !subset(&client.default_scopes, &client.scopes)
		|| client.scopes.iter().any(|s| !valid_scope(s))
		|| client.scopes.iter().collect::<HashSet<_>>().len() != client.scopes.len()
		|| client
			.default_audience
			.as_ref()
			.is_some_and(|a| !client.audiences.contains(a))
		|| client.audiences.is_empty()
		|| client.audiences.iter().any(|a| !valid_resource_uri(a))
	{
		return Err(OAuthError::InvalidRequest);
	}
	if client.authorization_code && client.redirect_uris.is_empty() {
		return Err(OAuthError::InvalidRequest);
	}
	if client
		.client_name
		.as_deref()
		.is_some_and(|name| !valid_client_name(name))
	{
		return Err(OAuthError::InvalidRequest);
	}
	for redirect in &client.redirect_uris {
		validate_redirect(redirect)?;
	}
	for origin in &client.browser_origins {
		let url = Url::parse(origin).map_err(|_| OAuthError::InvalidRequest)?;
		let loopback_http = Url::parse(&config.issuer)
			.is_ok_and(|issuer| issuer.scheme() == "http")
			&& url.scheme() == "http"
			&& valid_resource_url(&url);
		if (url.scheme() != "https" && !loopback_http)
			|| url.origin().ascii_serialization() != *origin
			|| url.username() != ""
			|| url.password().is_some()
		{
			return Err(OAuthError::InvalidRequest);
		}
	}
	Ok(())
}
/// Generate a User Code as eight uniformly distributed alphabet characters.
fn random_user_code() -> String {
	// 240 is the largest multiple of the alphabet size that fits in a byte; rejecting
	// larger samples avoids modulo bias.
	let limit = 256 - 256 % USER_CODE_ALPHABET.len();
	let mut code = String::with_capacity(USER_CODE_LEN);
	let mut buffer = [0u8; 16];
	while code.len() < USER_CODE_LEN {
		OsRng.fill_bytes(&mut buffer);
		for &byte in &buffer {
			if (byte as usize) < limit && code.len() < USER_CODE_LEN {
				code.push(USER_CODE_ALPHABET[byte as usize % USER_CODE_ALPHABET.len()] as char);
			}
		}
	}
	code
}
/// Display a normalized User Code as `XXXX-XXXX`.
fn format_user_code(normalized: &str) -> String {
	let (head, tail) = normalized.split_at(USER_CODE_LEN / 2);
	format!("{head}-{tail}")
}
/// Normalize typed input: uppercase, drop `-` and whitespace, and require exactly
/// eight alphabet characters.
fn normalize_user_code(input: &str) -> Option<String> {
	// Bound the work done for oversized input before examining it.
	if input.len() > 64 {
		return None;
	}
	let normalized: String = input
		.chars()
		.filter(|c| *c != '-' && !c.is_whitespace())
		.map(|c| c.to_ascii_uppercase())
		.collect();
	(normalized.len() == USER_CODE_LEN
		&& normalized.bytes().all(|c| USER_CODE_ALPHABET.contains(&c)))
	.then_some(normalized)
}
fn valid_resource_uri(value: &str) -> bool {
	Url::parse(value).is_ok_and(|url| valid_resource_url(&url))
}

fn valid_resource_url(url: &Url) -> bool {
	(url.scheme() == "https"
		|| (url.scheme() == "http"
			&& matches!(
				url.host_str(),
				Some("localhost" | "127.0.0.1" | "::1" | "[::1]")
			))) && url.host_str().is_some()
		&& url.fragment().is_none()
		&& url.username().is_empty()
		&& url.password().is_none()
}
pub(super) fn validate_redirect(value: &str) -> Result<(), OAuthError> {
	let url = Url::parse(value).map_err(|_| OAuthError::InvalidRequest)?;
	if url.fragment().is_some() || url.username() != "" || url.password().is_some() {
		return Err(OAuthError::InvalidRequest);
	}
	match url.scheme() {
		"https" if url.host_str().is_some() => Ok(()),
		"http" if is_loopback_host(url.host_str()) => Ok(()),
		"http" => Err(OAuthError::InvalidRequest),
		scheme
			if scheme.contains('.')
				&& url.host_str().is_none()
				&& value.starts_with(&format!("{scheme}:/"))
				&& !value.starts_with(&format!("{scheme}://")) =>
		{
			Ok(())
		}
		_ => Err(OAuthError::InvalidRequest),
	}
}
/// Longest client name, in characters, that a registration or document may state.
const MAX_CLIENT_NAME_CHARS: usize = 200;

/// A client name must be non-empty, free of control characters, and short enough that
/// a consent screen cannot be filled with it.
pub(crate) fn valid_client_name(name: &str) -> bool {
	!name.trim().is_empty()
		&& !name.chars().any(char::is_control)
		&& name.chars().count() <= MAX_CLIENT_NAME_CHARS
}
/// Hosts whose `http` redirects reach the user's own device. RFC 8252 section 8.3
/// does not recommend `localhost`, but MCP clients publish it, so it shares the rule.
fn is_loopback_host(host: Option<&str>) -> bool {
	matches!(host, Some("127.0.0.1" | "[::1]" | "::1" | "localhost"))
}
/// Whether a redirect URI is an `http` loopback redirect URI.
fn is_loopback_redirect(value: &str) -> bool {
	Url::parse(value).is_ok_and(|url| url.scheme() == "http" && is_loopback_host(url.host_str()))
}
fn redirect_matches(registered: &str, supplied: &str) -> bool {
	if registered == supplied {
		return true;
	}
	let (Ok(a), Ok(b)) = (Url::parse(registered), Url::parse(supplied)) else {
		return false;
	};
	if a.scheme() != "http"
		|| b.scheme() != "http"
		|| !is_loopback_host(a.host_str())
		|| a.host_str() != b.host_str()
		|| b.port().is_none()
	{
		return false;
	}
	let mut canonical = b;
	canonical.set_port(a.port()).is_ok() && canonical.as_str() == registered
}
fn choose_scopes(
	client: &ClientRegistration,
	raw: Option<&str>,
) -> Result<Vec<String>, OAuthError> {
	let scopes = match raw {
		Some(s) => {
			if s.is_empty() {
				return Err(OAuthError::InvalidScope);
			}
			s.split(' ').map(str::to_owned).collect()
		}
		None => client.default_scopes.clone(),
	};
	if !subset(&scopes, &client.scopes)
		|| scopes.iter().any(|s| !valid_scope(s))
		|| scopes.iter().collect::<HashSet<_>>().len() != scopes.len()
	{
		return Err(OAuthError::InvalidScope);
	}
	Ok(scopes)
}
fn choose_audience(client: &ClientRegistration, raw: Option<&str>) -> Result<String, OAuthError> {
	let selected = raw
		.or(client.default_audience.as_deref())
		.ok_or(OAuthError::InvalidTarget)?;
	if !client.audiences.iter().any(|a| a == selected) {
		return Err(OAuthError::InvalidTarget);
	}
	Ok(selected.to_owned())
}
fn subset(values: &[String], allowed: &[String]) -> bool {
	values.iter().all(|v| allowed.contains(v))
}
fn valid_scope(scope: &str) -> bool {
	!scope.is_empty()
		&& scope
			.bytes()
			.all(|c| (0x21..=0x7e).contains(&c) && c != b'"' && c != b'\\')
}
fn valid_challenge(value: &str) -> bool {
	value.len() == 43
		&& value
			.bytes()
			.all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}
fn valid_verifier(value: &str) -> bool {
	(43..=128).contains(&value.len())
		&& value
			.bytes()
			.all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.' | b'_' | b'~'))
}
pub(super) fn challenge(verifier: &str) -> String {
	URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}
fn digest(value: &str) -> String {
	hex::encode(Sha256::digest(value.as_bytes()))
}
fn random_secret() -> String {
	let mut bytes = [0u8; 32];
	rand::rng().fill_bytes(&mut bytes);
	URL_SAFE_NO_PAD.encode(bytes)
}
fn now() -> i64 {
	SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.unwrap_or_default()
		.as_secs() as i64
}
async fn hash_password(value: &str) -> Result<String, OAuthError> {
	let value = value.to_owned();
	tokio::task::spawn_blocking(move || {
		Argon2::default()
			.hash_password(value.as_bytes(), &SaltString::generate(&mut OsRng))
			.map(|hash| hash.to_string())
			.map_err(|_| OAuthError::ServerError)
	})
	.await
	.map_err(|_| OAuthError::ServerError)?
}
async fn verify_password(value: &str, hash: &str) -> Result<bool, OAuthError> {
	let value = value.to_owned();
	let hash = hash.to_owned();
	tokio::task::spawn_blocking(move || {
		PasswordHash::new(&hash).is_ok_and(|parsed| {
			Argon2::default()
				.verify_password(value.as_bytes(), &parsed)
				.is_ok()
		})
	})
	.await
	.map_err(|_| OAuthError::ServerError)
}
