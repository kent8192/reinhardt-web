//! Coverage for metadata-document clients (Client ID Metadata Documents): identifier
//! and document validation, fetching, caching, trust, and their grants and tokens.

use super::super::metadata_document::{client_id_url, parse_document};
use super::*;
use hyper::{Method, StatusCode};
use reinhardt_http::{Handler, Request};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

const CLIENT_ID: &str = "https://app.example/oauth/client.json";
const MCP: &str = "https://mcp.example/mcp";
const LOOPBACK: &str = "http://127.0.0.1:3000/callback";

fn days(count: u64) -> Duration {
	Duration::from_secs(count * 24 * 3600)
}

/// A valid document for `CLIENT_ID`, with `changes` merged over its members.
fn document(changes: serde_json::Value) -> Vec<u8> {
	let mut body = serde_json::json!({
		"client_id": CLIENT_ID,
		"client_name": "Example MCP Client",
		"redirect_uris": [LOOPBACK, "http://localhost:3000/callback", "https://app.example/callback"],
		"grant_types": ["authorization_code", "refresh_token"],
		"response_types": ["code"],
		"token_endpoint_auth_method": "none",
	});
	for (key, value) in changes.as_object().unwrap() {
		if value.is_null() {
			body.as_object_mut().unwrap().remove(key);
		} else {
			body[key] = value.clone();
		}
	}
	serde_json::to_vec(&body).unwrap()
}

/// Serves fixed responses per URL and counts every fetch.
#[derive(Default)]
struct FakeFetcher {
	responses: Mutex<HashMap<String, Result<FetchedMetadataDocument, MetadataFetchError>>>,
	calls: AtomicUsize,
}
impl FakeFetcher {
	fn serving(body: Vec<u8>, freshness: Option<Duration>) -> Arc<Self> {
		let fetcher = Arc::new(Self::default());
		fetcher.respond(Ok(FetchedMetadataDocument::new(body, freshness)));
		fetcher
	}
	fn respond(&self, response: Result<FetchedMetadataDocument, MetadataFetchError>) {
		self.responses
			.lock()
			.unwrap()
			.insert(CLIENT_ID.to_owned(), response);
	}
	fn calls(&self) -> usize {
		self.calls.load(Ordering::SeqCst)
	}
}
#[async_trait]
impl MetadataFetcher for FakeFetcher {
	async fn fetch(&self, url: &url::Url) -> Result<FetchedMetadataDocument, MetadataFetchError> {
		self.calls.fetch_add(1, Ordering::SeqCst);
		self.responses
			.lock()
			.unwrap()
			.get(url.as_str())
			.cloned()
			.unwrap_or(Err(MetadataFetchError::UnexpectedStatus(404)))
	}
}

struct DenyHosts;
#[async_trait]
impl OAuthRateLimiter for DenyHosts {
	async fn allow(&self, key: &str) -> bool {
		!key.starts_with("MetadataFetch:host:")
	}
}

struct TrustOnly(&'static str);
#[async_trait]
impl ClientTrustPolicy for TrustOnly {
	async fn trusts(&self, document: &ClientMetadataDocument) -> bool {
		document.client_id.starts_with(self.0)
	}
}

fn policy(fetcher: Arc<FakeFetcher>) -> MetadataDocumentClientPolicy {
	let mut policy = MetadataDocumentClientPolicy::new(fetcher, vec![MCP.into()]);
	policy.scopes = vec!["mcp".into(), "mcp:admin".into()];
	policy.default_scopes = vec!["mcp".into()];
	policy.refresh_tokens = Some(RefreshTokenPolicy::new(days(30), days(90)).unwrap());
	policy
}

fn family_clock() -> i64 {
	std::time::SystemTime::now()
		.duration_since(std::time::UNIX_EPOCH)
		.unwrap()
		.as_secs() as i64
}

struct Harness {
	server: Arc<OAuthServer>,
	store: Arc<MemoryOAuthStore>,
}

/// A server whose registered clients refresh for 7 days idle and 30 days absolute,
/// and whose metadata-document clients follow `policy`.
async fn harness_with(
	policy: Option<MetadataDocumentClientPolicy>,
	limiter: Arc<dyn OAuthRateLimiter>,
	store: Arc<MemoryOAuthStore>,
) -> Harness {
	let mut config = config();
	config.refresh_tokens = Some(RefreshTokenPolicy::new(days(7), days(30)).unwrap());
	if let Some(policy) = policy {
		config = config.with_metadata_document_clients(policy).unwrap();
	}
	let server = Arc::new(
		OAuthServer::for_development(
			config,
			store.clone(),
			Arc::new(SimpleUserRepository),
			limiter,
		)
		.unwrap(),
	);
	for (id, audience) in [("mcp", MCP), ("api", "https://api.example")] {
		if server.client("client-a").await.unwrap().is_none() {
			// Registration is idempotent per store; reuse resources across servers.
			let _ = server.register_resource(id, audience).await;
		}
	}
	if server.client("client-a").await.unwrap().is_none() {
		let mut registered = client(ClientKind::Public);
		registered.refresh_token = true;
		server.register_client(registered).await.unwrap();
	}
	Harness { server, store }
}

async fn harness(fetcher: Arc<FakeFetcher>) -> Harness {
	harness_with(
		Some(policy(fetcher)),
		Arc::new(AllowAll),
		Arc::new(MemoryOAuthStore::new()),
	)
	.await
}

fn cimd_request(redirect: &str) -> AuthorizationRequest {
	let mut input = request(redirect);
	input.client_id = CLIENT_ID.into();
	input.scope = Some("mcp".into());
	input.resource = Some(MCP.into());
	input
}

impl Harness {
	async fn begin(
		&self,
		input: AuthorizationRequest,
	) -> Result<PendingAuthorization, AuthorizationFailure> {
		self.server
			.begin_authorization_detailed(input, "session")
			.await
	}
	async fn rejection(&self, input: AuthorizationRequest) -> Option<MetadataDocumentRejection> {
		self.begin(input).await.unwrap_err().rejection
	}
	/// Idle and absolute lifetimes, in seconds, of the family behind `refresh_token`.
	async fn refresh_lifetime(&self, client_id: &str, refresh_token: &str) -> (i64, i64) {
		let digest = hex::encode(Sha256::digest(refresh_token.as_bytes()));
		let RefreshInspection::Active(token, family) = self
			.store
			.inspect_refresh_token(&digest, client_id, family_clock())
			.await
			.unwrap()
		else {
			panic!("expected an active refresh token");
		};
		(
			token.idle_expires_at - token.issued_at,
			family.absolute_expires_at - family.created_at,
		)
	}
	/// Run the code flow for `CLIENT_ID` and return the first token pair.
	async fn first_tokens(&self, scopes: &[&str]) -> IssuedToken {
		let mut input = cimd_request(LOOPBACK);
		input.scope = Some(scopes.join(" "));
		let pending = self.begin(input).await.unwrap();
		let location = self
			.server
			.complete_authorization(
				&pending.id,
				"session",
				AuthorizationDecision::Approve {
					user_id: "user-a".into(),
					scopes: scopes.iter().map(|s| (*s).to_owned()).collect(),
				},
			)
			.await
			.unwrap();
		let code = url::Url::parse(&location)
			.unwrap()
			.query_pairs()
			.find(|(key, _)| key == "code")
			.unwrap()
			.1
			.into_owned();
		self.server
			.exchange_code(&code, CLIENT_ID, None, LOOPBACK, verifier(), Some(MCP))
			.await
			.unwrap()
	}
}

#[rstest]
#[case::http("http://app.example/oauth/client.json")]
#[case::no_path("https://app.example")]
#[case::root_path("https://app.example/")]
#[case::fragment("https://app.example/client.json#x")]
#[case::userinfo("https://user@app.example/client.json")]
#[case::query("https://app.example/client.json?v=1")]
#[case::dot_segment("https://app.example/a/../client.json")]
#[case::uppercase_host("https://APP.example/client.json")]
#[case::default_port("https://app.example:443/client.json")]
#[case::not_a_url("https:client.json")]
fn client_id_url_rejects_non_canonical_or_unsafe_urls(#[case] client_id: &str) {
	assert_eq!(
		client_id_url(client_id).unwrap_err(),
		MetadataDocumentRejection::InvalidClientIdUrl
	);
}

#[rstest]
#[case::plain(CLIENT_ID)]
#[case::explicit_port("https://app.example:8443/client.json")]
fn client_id_url_accepts_https_document_urls(#[case] client_id: &str) {
	assert_eq!(client_id_url(client_id).unwrap().as_str(), client_id);
}

#[rstest]
fn client_id_url_rejects_identifiers_longer_than_2048_bytes() {
	let long = format!("https://app.example/{}", "a".repeat(2048));
	assert_eq!(
		client_id_url(&long).unwrap_err(),
		MetadataDocumentRejection::InvalidClientIdUrl
	);
}

#[rstest]
#[case::not_json(b"not json".to_vec(), MetadataDocumentRejection::InvalidJson)]
#[case::array(b"[]".to_vec(), MetadataDocumentRejection::InvalidJson)]
#[case::wrong_type(document(serde_json::json!({"redirect_uris": "x"})), MetadataDocumentRejection::InvalidJson)]
#[case::other_client(document(serde_json::json!({"client_id": "https://evil.example/c.json"})), MetadataDocumentRejection::ClientIdMismatch)]
#[case::missing_client(document(serde_json::json!({"client_id": null})), MetadataDocumentRejection::ClientIdMismatch)]
#[case::missing_name(document(serde_json::json!({"client_name": null})), MetadataDocumentRejection::InvalidClientName)]
#[case::blank_name(document(serde_json::json!({"client_name": " "})), MetadataDocumentRejection::InvalidClientName)]
#[case::control_name(document(serde_json::json!({"client_name": "a\u{1b}b"})), MetadataDocumentRejection::InvalidClientName)]
#[case::long_name(document(serde_json::json!({"client_name": "n".repeat(201)})), MetadataDocumentRejection::InvalidClientName)]
#[case::omitted_auth(document(serde_json::json!({"token_endpoint_auth_method": null})), MetadataDocumentRejection::UnsupportedAuthentication)]
#[case::secret_auth(document(serde_json::json!({"token_endpoint_auth_method": "client_secret_basic"})), MetadataDocumentRejection::UnsupportedAuthentication)]
#[case::key_auth(document(serde_json::json!({"token_endpoint_auth_method": "private_key_jwt"})), MetadataDocumentRejection::UnsupportedAuthentication)]
#[case::secret(document(serde_json::json!({"client_secret": "s3cret"})), MetadataDocumentRejection::ClientSecretPresent)]
#[case::no_redirects(document(serde_json::json!({"redirect_uris": null})), MetadataDocumentRejection::MissingRedirectUris)]
#[case::empty_redirects(document(serde_json::json!({"redirect_uris": []})), MetadataDocumentRejection::MissingRedirectUris)]
#[case::private_use_scheme(document(serde_json::json!({"redirect_uris": ["com.example.app:/callback"]})), MetadataDocumentRejection::InvalidRedirectUri)]
#[case::plain_http(document(serde_json::json!({"redirect_uris": ["http://app.example/callback"]})), MetadataDocumentRejection::InvalidRedirectUri)]
#[case::redirect_fragment(document(serde_json::json!({"redirect_uris": ["https://app.example/cb#x"]})), MetadataDocumentRejection::InvalidRedirectUri)]
#[case::no_code_grant(document(serde_json::json!({"grant_types": ["client_credentials"]})), MetadataDocumentRejection::UnsupportedGrantType)]
#[case::no_code_response(document(serde_json::json!({"response_types": ["token"]})), MetadataDocumentRejection::UnsupportedGrantType)]
fn invalid_documents_are_rejected_with_their_reason(
	#[case] body: Vec<u8>,
	#[case] expected: MetadataDocumentRejection,
) {
	assert_eq!(parse_document(CLIENT_ID, &body).unwrap_err(), expected);
}

#[rstest]
fn minimal_document_is_accepted_and_unknown_members_are_ignored() {
	// Arrange
	let body = document(serde_json::json!({
		"grant_types": null,
		"response_types": null,
		"logo_uri": "https://app.example/logo.png",
	}));

	// Act
	let parsed = parse_document(CLIENT_ID, &body).unwrap();

	// Assert
	assert_eq!(parsed.client_id, CLIENT_ID);
	assert_eq!(parsed.client_name, "Example MCP Client");
	assert_eq!(parsed.redirect_uris.len(), 3);
}

#[rstest]
#[case::unreachable(
	MetadataFetchError::Unreachable,
	MetadataDocumentRejection::Unreachable
)]
#[case::timeout(MetadataFetchError::Timeout, MetadataDocumentRejection::Timeout)]
#[case::too_large(MetadataFetchError::TooLarge, MetadataDocumentRejection::TooLarge)]
#[case::redirected(MetadataFetchError::Redirected, MetadataDocumentRejection::Redirected)]
#[case::status(
	MetadataFetchError::UnexpectedStatus(404),
	MetadataDocumentRejection::UnexpectedStatus(404)
)]
#[tokio::test]
async fn fetch_failures_refuse_the_client_with_their_reason(
	#[case] error: MetadataFetchError,
	#[case] expected: MetadataDocumentRejection,
) {
	// Arrange
	let fetcher = Arc::new(FakeFetcher::default());
	fetcher.respond(Err(error));
	let harness = harness(fetcher).await;

	// Act
	let failure = harness.begin(cimd_request(LOOPBACK)).await.unwrap_err();

	// Assert
	assert_eq!(failure.rejection, Some(expected));
	assert_eq!(failure.error, OAuthError::InvalidClient);
}

#[rstest]
#[case::ip_literal_other_port("http://127.0.0.1:49152/callback")]
#[case::localhost("http://localhost:3000/callback")]
#[case::https("https://app.example/callback")]
#[tokio::test]
async fn listed_redirects_start_a_pending_authorization_for_consent(#[case] redirect: &str) {
	// Arrange
	let harness = harness(FakeFetcher::serving(document(serde_json::json!({})), None)).await;

	// Act
	let pending = harness.begin(cimd_request(redirect)).await.unwrap();

	// Assert
	assert!(pending.metadata_document_client);
	assert_eq!(pending.client_name.as_deref(), Some("Example MCP Client"));
	assert_eq!(pending.client_id, CLIENT_ID);
	assert_eq!(pending.scopes, vec!["mcp".to_owned()]);
	assert_eq!(pending.audience, MCP);
	assert_eq!(pending.loopback_redirect, redirect.starts_with("http:"));
}

#[rstest]
#[tokio::test]
async fn unlisted_redirect_is_refused_without_redirecting() {
	// Arrange
	let harness = harness(FakeFetcher::serving(document(serde_json::json!({})), None)).await;

	// Act
	let failure = harness
		.begin(cimd_request("https://evil.example/callback"))
		.await
		.unwrap_err();

	// Assert
	assert_eq!(
		failure.rejection,
		Some(MetadataDocumentRejection::RedirectUriNotListed)
	);
	assert_eq!(failure.error, OAuthError::InvalidRequest);
	assert!(failure.redirect.is_none());
}

#[rstest]
#[tokio::test]
async fn trust_policy_refuses_untrusted_clients() {
	// Arrange
	let fetcher = FakeFetcher::serving(document(serde_json::json!({})), None);
	let mut policy = policy(fetcher);
	policy.trust_policy = Some(Arc::new(TrustOnly("https://trusted.example/")));
	let harness = harness_with(
		Some(policy),
		Arc::new(AllowAll),
		Arc::new(MemoryOAuthStore::new()),
	)
	.await;

	// Act
	let rejection = harness.rejection(cimd_request(LOOPBACK)).await;

	// Assert
	assert_eq!(rejection, Some(MetadataDocumentRejection::NotTrusted));
}

/// Trusts every client until `deny` is set.
#[derive(Default)]
struct Switchable {
	deny: std::sync::atomic::AtomicBool,
}
#[async_trait]
impl ClientTrustPolicy for Switchable {
	async fn trusts(&self, _: &ClientMetadataDocument) -> bool {
		!self.deny.load(Ordering::SeqCst)
	}
}

#[rstest]
#[tokio::test]
async fn trust_policy_applies_to_cached_documents() {
	// Arrange: the first request caches the document for a minute.
	let fetcher = FakeFetcher::serving(
		document(serde_json::json!({})),
		Some(Duration::from_secs(60)),
	);
	let trust = Arc::new(Switchable::default());
	let mut policy = policy(fetcher.clone());
	policy.trust_policy = Some(trust.clone());
	let harness = harness_with(
		Some(policy),
		Arc::new(AllowAll),
		Arc::new(MemoryOAuthStore::new()),
	)
	.await;
	harness.begin(cimd_request(LOOPBACK)).await.unwrap();
	trust.deny.store(true, Ordering::SeqCst);

	// Act
	let rejection = harness.rejection(cimd_request(LOOPBACK)).await;

	// Assert
	assert_eq!(rejection, Some(MetadataDocumentRejection::NotTrusted));
	assert_eq!(fetcher.calls(), 1);
}

#[rstest]
#[tokio::test]
async fn per_host_fetch_limit_refuses_before_fetching() {
	// Arrange
	let fetcher = FakeFetcher::serving(document(serde_json::json!({})), None);
	let harness = harness_with(
		Some(policy(fetcher.clone())),
		Arc::new(DenyHosts),
		Arc::new(MemoryOAuthStore::new()),
	)
	.await;

	// Act
	let rejection = harness.rejection(cimd_request(LOOPBACK)).await;

	// Assert
	assert_eq!(rejection, Some(MetadataDocumentRejection::RateLimited));
	assert_eq!(fetcher.calls(), 0);
}

#[rstest]
#[case::fresh(Some(Duration::from_secs(60)), 1)]
#[case::no_cache_headers(None, 2)]
#[case::zero_freshness(Some(Duration::ZERO), 2)]
#[tokio::test]
async fn validated_documents_are_reused_only_while_fresh(
	#[case] freshness: Option<Duration>,
	#[case] expected_fetches: usize,
) {
	// Arrange
	let fetcher = FakeFetcher::serving(document(serde_json::json!({})), freshness);
	let harness = harness(fetcher.clone()).await;

	// Act
	harness.begin(cimd_request(LOOPBACK)).await.unwrap();
	harness.begin(cimd_request(LOOPBACK)).await.unwrap();

	// Assert
	assert_eq!(fetcher.calls(), expected_fetches);
}

#[rstest]
#[tokio::test]
async fn cache_lifetime_never_exceeds_the_policy_cap() {
	// Arrange: the response claims a year of freshness, the policy allows 20 ms.
	let fetcher = FakeFetcher::serving(document(serde_json::json!({})), Some(days(365)));
	let mut policy = policy(fetcher.clone());
	policy.max_cache_lifetime = Duration::from_millis(20);
	let harness = harness_with(
		Some(policy),
		Arc::new(AllowAll),
		Arc::new(MemoryOAuthStore::new()),
	)
	.await;

	// Act
	harness.begin(cimd_request(LOOPBACK)).await.unwrap();
	harness.begin(cimd_request(LOOPBACK)).await.unwrap();
	tokio::time::sleep(Duration::from_millis(40)).await;
	harness.begin(cimd_request(LOOPBACK)).await.unwrap();

	// Assert
	assert_eq!(fetcher.calls(), 2);
}

#[rstest]
#[tokio::test]
async fn refused_documents_are_not_cached() {
	// Arrange
	let fetcher = Arc::new(FakeFetcher::default());
	fetcher.respond(Err(MetadataFetchError::Timeout));
	let harness = harness(fetcher.clone()).await;
	harness.begin(cimd_request(LOOPBACK)).await.unwrap_err();
	fetcher.respond(Ok(FetchedMetadataDocument::new(
		document(serde_json::json!({})),
		Some(Duration::from_secs(60)),
	)));

	// Act
	let retried = harness.begin(cimd_request(LOOPBACK)).await;

	// Assert
	assert!(retried.is_ok());
	assert_eq!(fetcher.calls(), 2);
}

#[rstest]
#[tokio::test]
async fn untrusted_document_is_not_cached_and_updated_document_succeeds_immediately() {
	struct TrustApprovedName;
	#[async_trait]
	impl ClientTrustPolicy for TrustApprovedName {
		async fn trusts(&self, document: &ClientMetadataDocument) -> bool {
			document.client_name == "Approved Client"
		}
	}

	// Arrange: v1 carries a long cache lifetime but is rejected by trust policy.
	let fetcher = FakeFetcher::serving(
		document(serde_json::json!({"client_name": "Untrusted Client"})),
		Some(Duration::from_secs(60)),
	);
	let mut policy = policy(fetcher.clone());
	policy.trust_policy = Some(Arc::new(TrustApprovedName));
	let harness = harness_with(
		Some(policy),
		Arc::new(AllowAll),
		Arc::new(MemoryOAuthStore::new()),
	)
	.await;

	let first = harness
		.server
		.begin_authorization_detailed(cimd_request(LOOPBACK), "session")
		.await
		.unwrap_err();
	assert_eq!(first.rejection, Some(MetadataDocumentRejection::NotTrusted));
	assert_eq!(fetcher.calls(), 1);

	// Act: publisher updates the document to a trusted name; retry must refetch.
	fetcher.respond(Ok(FetchedMetadataDocument::new(
		document(serde_json::json!({"client_name": "Approved Client"})),
		Some(Duration::from_secs(60)),
	)));
	let second = harness
		.server
		.begin_authorization_detailed(cimd_request(LOOPBACK), "session")
		.await;

	// Assert
	assert!(second.is_ok());
	assert_eq!(fetcher.calls(), 2);
}

#[rstest]
fn null_client_secret_member_is_rejected() {
	let body = serde_json::to_vec(&serde_json::json!({
		"client_id": CLIENT_ID,
		"client_name": "Example MCP Client",
		"redirect_uris": [LOOPBACK],
		"token_endpoint_auth_method": "none",
		"client_secret": serde_json::Value::Null,
	}))
	.unwrap();
	assert_eq!(
		parse_document(CLIENT_ID, &body).unwrap_err(),
		MetadataDocumentRejection::ClientSecretPresent
	);
}

#[rstest]
#[tokio::test]
async fn registered_client_with_the_same_identifier_takes_precedence() {
	// Arrange
	let fetcher = FakeFetcher::serving(document(serde_json::json!({})), None);
	let harness = harness(fetcher.clone()).await;
	let mut pinned = client(ClientKind::Public);
	pinned.client_id = CLIENT_ID.into();
	pinned.redirect_uris = vec!["https://pinned.example/callback".into()];
	pinned.audiences = vec![MCP.into()];
	pinned.default_audience = Some(MCP.into());
	pinned.scopes = vec!["mcp".into()];
	pinned.default_scopes = vec!["mcp".into()];
	harness.server.register_client(pinned).await.unwrap();

	// Act
	let pending = harness
		.begin(cimd_request("https://pinned.example/callback"))
		.await
		.unwrap();

	// Assert
	assert!(!pending.metadata_document_client);
	assert_eq!(fetcher.calls(), 0);
}

#[rstest]
#[case::not_https("client-unknown")]
#[case::metadata_disabled(CLIENT_ID)]
#[tokio::test]
async fn unregistered_identifiers_without_a_document_are_unknown_clients(#[case] client_id: &str) {
	// Arrange: no metadata-document policy at all for the second case.
	let fetcher = FakeFetcher::serving(document(serde_json::json!({})), None);
	let policy = (client_id != CLIENT_ID).then(|| policy(fetcher.clone()));
	let harness = harness_with(
		policy,
		Arc::new(AllowAll),
		Arc::new(MemoryOAuthStore::new()),
	)
	.await;
	let mut input = cimd_request(LOOPBACK);
	input.client_id = client_id.into();

	// Act
	let failure = harness.begin(input).await.unwrap_err();

	// Assert
	assert_eq!(failure.error, OAuthError::InvalidClient);
	assert_eq!(failure.rejection, None);
	assert_eq!(fetcher.calls(), 0);
}

#[rstest]
#[case::openid(Some("openid"))]
#[case::unknown_scope(Some("write"))]
#[tokio::test]
async fn later_errors_redirect_to_the_validated_redirect_uri(#[case] scope: Option<&str>) {
	// Arrange
	let harness = harness(FakeFetcher::serving(document(serde_json::json!({})), None)).await;
	let mut input = cimd_request(LOOPBACK);
	input.scope = scope.map(str::to_owned);

	// Act
	let failure = harness.begin(input).await.unwrap_err();

	// Assert
	assert_eq!(failure.error, OAuthError::InvalidScope);
	let location = url::Url::parse(failure.redirect.as_deref().unwrap()).unwrap();
	assert!(location.as_str().starts_with(LOOPBACK));
	let pairs: HashMap<_, _> = location.query_pairs().into_owned().collect();
	assert_eq!(pairs["error"], "invalid_scope");
	assert_eq!(pairs["state"], "state-1");
	assert_eq!(pairs["iss"], "https://auth.example");
}

#[rstest]
#[tokio::test]
async fn unsupported_response_type_redirects_after_validating_metadata_document_client() {
	// Arrange
	let harness = harness(FakeFetcher::serving(document(serde_json::json!({})), None)).await;
	let mut input = cimd_request(LOOPBACK);
	input.response_type = "token".into();

	// Act
	let failure = harness.begin(input).await.unwrap_err();

	// Assert
	assert_eq!(failure.error, OAuthError::UnsupportedResponseType);
	assert_eq!(failure.rejection, None);
	let location = url::Url::parse(failure.redirect.as_deref().unwrap()).unwrap();
	assert!(location.as_str().starts_with(LOOPBACK));
	let pairs: HashMap<_, _> = location.query_pairs().into_owned().collect();
	assert_eq!(pairs["error"], "unsupported_response_type");
	assert_eq!(pairs["state"], "state-1");
	assert_eq!(pairs["iss"], "https://auth.example");
}

#[rstest]
#[tokio::test]
async fn code_flow_issues_audience_bound_tokens_with_the_document_name() {
	// Arrange
	let harness = harness(FakeFetcher::serving(document(serde_json::json!({})), None)).await;

	// Act
	let issued = harness.first_tokens(&["mcp"]).await;
	let refreshed = harness
		.server
		.refresh(
			issued.refresh_token.as_deref().unwrap(),
			CLIENT_ID,
			None,
			None,
			None,
		)
		.await
		.unwrap();

	// Assert
	for token in [&issued.access_token, &refreshed.access_token] {
		let info = harness.server.token_info(token).await.unwrap().unwrap();
		assert_eq!(info.client_id, CLIENT_ID);
		assert_eq!(info.audience, MCP);
		assert_eq!(info.scopes, vec!["mcp".to_owned()]);
		assert_eq!(info.client_name.as_deref(), Some("Example MCP Client"));
		assert_eq!(info.principal, TokenPrincipal::User("user-a".into()));
	}
}

#[rstest]
#[tokio::test]
async fn refresh_lifetimes_follow_the_registration_mechanism() {
	// Arrange
	let harness = harness(FakeFetcher::serving(document(serde_json::json!({})), None)).await;
	let document_tokens = harness.first_tokens(&["mcp"]).await;
	let pending = harness
		.server
		.begin_authorization(request("https://client.example/callback"), "session")
		.await
		.unwrap();
	let location = harness
		.server
		.complete_authorization(
			&pending.id,
			"session",
			AuthorizationDecision::Approve {
				user_id: "user-a".into(),
				scopes: vec!["read".into()],
			},
		)
		.await
		.unwrap();
	let code = url::Url::parse(&location)
		.unwrap()
		.query_pairs()
		.find(|(key, _)| key == "code")
		.unwrap()
		.1
		.into_owned();
	let registered_tokens = harness
		.server
		.exchange_code(
			&code,
			"client-a",
			None,
			"https://client.example/callback",
			verifier(),
			Some("https://api.example"),
		)
		.await
		.unwrap();

	// Act
	let document_lifetime = harness
		.refresh_lifetime(CLIENT_ID, &document_tokens.refresh_token.unwrap())
		.await;
	let registered_lifetime = harness
		.refresh_lifetime("client-a", &registered_tokens.refresh_token.unwrap())
		.await;

	// Assert: 30 d / 90 d for the document client, 7 d / 30 d for the registered client.
	let secs = |d: u64| d as i64 * 24 * 3600;
	assert_eq!(document_lifetime, (secs(30), secs(90)));
	assert_eq!(registered_lifetime, (secs(7), secs(30)));
}

#[rstest]
#[tokio::test]
async fn refresh_rechecks_the_current_policy() {
	// Arrange: issue under a policy with two scopes, then narrow it on a new server.
	let fetcher = FakeFetcher::serving(document(serde_json::json!({})), None);
	let store = Arc::new(MemoryOAuthStore::new());
	let wide = harness_with(
		Some(policy(fetcher.clone())),
		Arc::new(AllowAll),
		store.clone(),
	)
	.await;
	let issued = wide.first_tokens(&["mcp", "mcp:admin"]).await;
	let mut narrow_policy = policy(fetcher);
	narrow_policy.scopes = vec!["mcp".into()];
	let narrow = harness_with(Some(narrow_policy), Arc::new(AllowAll), store).await;

	// Act
	let refreshed = narrow
		.server
		.refresh(
			issued.refresh_token.as_deref().unwrap(),
			CLIENT_ID,
			None,
			None,
			None,
		)
		.await
		.unwrap();

	// Assert
	assert_eq!(refreshed.scope, "mcp");
}

#[rstest]
#[tokio::test]
async fn removing_the_policy_deactivates_metadata_document_tokens() {
	// Arrange
	let fetcher = FakeFetcher::serving(document(serde_json::json!({})), None);
	let store = Arc::new(MemoryOAuthStore::new());
	let enabled = harness_with(Some(policy(fetcher)), Arc::new(AllowAll), store.clone()).await;
	let issued = enabled.first_tokens(&["mcp"]).await;
	let disabled = harness_with(None, Arc::new(AllowAll), store).await;

	// Act
	let info = disabled
		.server
		.token_info(&issued.access_token)
		.await
		.unwrap();
	let refreshed = disabled
		.server
		.refresh(
			issued.refresh_token.as_deref().unwrap(),
			CLIENT_ID,
			None,
			None,
			None,
		)
		.await;

	// Assert
	assert!(info.is_none());
	assert_eq!(refreshed.unwrap_err(), OAuthError::InvalidClient);
}

#[rstest]
#[tokio::test]
async fn metadata_document_clients_cannot_use_client_credentials() {
	// Arrange
	let harness = harness(FakeFetcher::serving(document(serde_json::json!({})), None)).await;

	// Act
	let result = harness
		.server
		.client_credentials(CLIENT_ID, "guess", None, Some(MCP))
		.await;

	// Assert
	assert_eq!(result.unwrap_err(), OAuthError::InvalidClient);
}

#[rstest]
#[case::no_audiences(|p: &mut MetadataDocumentClientPolicy| p.audiences.clear())]
#[case::foreign_default(|p: &mut MetadataDocumentClientPolicy| p.default_audience = Some("https://other.example".into()))]
#[case::openid(|p: &mut MetadataDocumentClientPolicy| p.scopes.push("openid".into()))]
#[case::default_outside_scopes(|p: &mut MetadataDocumentClientPolicy| p.default_scopes = vec!["write".into()])]
#[case::zero_cache(|p: &mut MetadataDocumentClientPolicy| p.max_cache_lifetime = Duration::ZERO)]
fn invalid_policies_are_rejected(#[case] change: fn(&mut MetadataDocumentClientPolicy)) {
	// Arrange
	let mut policy = policy(Arc::new(FakeFetcher::default()));
	change(&mut policy);

	// Act
	let result = config().with_metadata_document_clients(policy);

	// Assert
	assert_eq!(result.unwrap_err(), OAuthError::InvalidRequest);
}

/// Records every failure handed to the presenter.
#[derive(Default)]
struct RecordingPresenter {
	failures: Mutex<Vec<AuthorizationFailure>>,
}
#[async_trait]
impl OAuthConsentPresenter for RecordingPresenter {
	async fn present(
		&self,
		_: Request,
		pending: PendingAuthorization,
	) -> reinhardt_core::exception::Result<reinhardt_http::Response> {
		reinhardt_http::Response::ok().with_json(&pending)
	}
	async fn present_error(
		&self,
		_: Request,
		failure: AuthorizationFailure,
	) -> reinhardt_core::exception::Result<reinhardt_http::Response> {
		self.failures.lock().unwrap().push(failure);
		Ok(reinhardt_http::Response::new(
			StatusCode::UNPROCESSABLE_ENTITY,
		))
	}
}

fn authorize_request(input: &AuthorizationRequest) -> Request {
	let query = url::form_urlencoded::Serializer::new(String::new())
		.append_pair("client_id", &input.client_id)
		.append_pair("redirect_uri", &input.redirect_uri)
		.append_pair("response_type", &input.response_type)
		.append_pair("code_challenge", &input.code_challenge)
		.append_pair("code_challenge_method", &input.code_challenge_method)
		.append_pair("scope", input.scope.as_deref().unwrap_or_default())
		.append_pair("resource", input.resource.as_deref().unwrap_or_default())
		.append_pair("state", input.state.as_deref().unwrap_or_default())
		.finish();
	let request = Request::builder()
		.uri(format!("/oauth/authorize?{query}"))
		.build()
		.unwrap();
	request
		.extensions
		.insert(OAuthBrowserSession("session".into()));
	request
}

#[rstest]
#[tokio::test]
async fn authorization_endpoint_hands_refusals_to_the_presenter() {
	// Arrange
	let fetcher = Arc::new(FakeFetcher::default());
	fetcher.respond(Err(MetadataFetchError::TooLarge));
	let harness = harness(fetcher).await;
	let presenter = Arc::new(RecordingPresenter::default());
	let handler = OAuthHandler::authorization(harness.server.clone(), presenter.clone());

	// Act
	let response = handler
		.handle(authorize_request(&cimd_request(LOOPBACK)))
		.await
		.unwrap();

	// Assert
	assert_eq!(response.status, StatusCode::UNPROCESSABLE_ENTITY);
	assert_eq!(response.headers.get("cache-control").unwrap(), "no-store");
	let failures = presenter.failures.lock().unwrap();
	assert_eq!(failures.len(), 1);
	assert_eq!(
		failures[0].rejection,
		Some(MetadataDocumentRejection::TooLarge)
	);
}

#[rstest]
#[tokio::test]
async fn authorization_endpoint_redirects_errors_after_validation() {
	// Arrange
	let harness = harness(FakeFetcher::serving(document(serde_json::json!({})), None)).await;
	let presenter = Arc::new(RecordingPresenter::default());
	let handler = OAuthHandler::authorization(harness.server.clone(), presenter.clone());
	let mut input = cimd_request(LOOPBACK);
	input.scope = Some("write".into());

	// Act
	let response = handler.handle(authorize_request(&input)).await.unwrap();

	// Assert
	assert_eq!(response.status, StatusCode::FOUND);
	let location = response.headers.get("location").unwrap().to_str().unwrap();
	assert!(location.starts_with(LOOPBACK));
	assert!(location.contains("error=invalid_scope"));
	assert!(presenter.failures.lock().unwrap().is_empty());
}

#[rstest]
#[tokio::test]
async fn default_presenter_keeps_the_json_error_response() {
	// Arrange
	let fetcher = Arc::new(FakeFetcher::default());
	fetcher.respond(Err(MetadataFetchError::Unreachable));
	let harness = harness(fetcher).await;
	let handler =
		OAuthHandler::authorization(harness.server.clone(), Arc::new(super::PresentPending));

	// Act
	let response = handler
		.handle(authorize_request(&cimd_request(LOOPBACK)))
		.await
		.unwrap();

	// Assert
	assert_eq!(response.status, StatusCode::BAD_REQUEST);
	let body: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
	assert_eq!(body["error"], "invalid_client");
}

#[rstest]
#[case::enabled(true)]
#[case::disabled(false)]
#[tokio::test]
async fn metadata_advertises_support_only_when_enabled(#[case] enabled: bool) {
	// Arrange
	let fetcher = Arc::new(FakeFetcher::default());
	let mut config = config();
	if enabled {
		config = config
			.with_metadata_document_clients(policy(fetcher))
			.unwrap();
	}
	let server = Arc::new(
		OAuthServer::for_development(
			config,
			Arc::new(MemoryOAuthStore::new()),
			Arc::new(SimpleUserRepository),
			Arc::new(AllowAll),
		)
		.unwrap(),
	);

	// Act
	let response = OAuthHandler::new(server, OAuthEndpoint::Metadata)
		.handle(
			Request::builder()
				.method(Method::GET)
				.uri("/.well-known/oauth-authorization-server")
				.build()
				.unwrap(),
		)
		.await
		.unwrap();

	// Assert
	let body: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
	assert_eq!(
		body.get("client_id_metadata_document_supported"),
		enabled.then_some(&serde_json::Value::Bool(true))
	);
	let refresh_advertised = body["grant_types_supported"]
		.as_array()
		.unwrap()
		.iter()
		.any(|grant| grant == "refresh_token");
	assert_eq!(refresh_advertised, enabled);
	assert_eq!(body["authorization_response_iss_parameter_supported"], true);
}

#[rstest]
fn server_configuration_stays_unwind_safe() {
	fn assert_unwind_safe<T: std::panic::UnwindSafe + std::panic::RefUnwindSafe>() {}
	assert_unwind_safe::<OAuthServerConfig>();
	assert_unwind_safe::<MetadataDocumentClientPolicy>();
}
