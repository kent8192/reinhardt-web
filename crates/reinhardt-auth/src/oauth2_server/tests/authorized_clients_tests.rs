//! Coverage for authorized-client listing and per-(user, client) revocation, as a store
//! contract run against every store and through `OAuthServer`.

use super::*;
use crate::oauth2_server::{
	AuthorizedClient, CodeRedemption, CodeRedemptionRequest, CodeRedemptionWithRefresh,
	RefreshInspection, RefreshRotation, RefreshRotationRequest, StoredCode, StoredRefreshToken,
	StoredToken, StoredTokenFamily,
};

const USER: &str = "user-a";
const OTHER_USER: &str = "user-b";
const CLIENT: &str = "client-a";
const OTHER_CLIENT: &str = "client-b";
const AUDIENCE: &str = "https://api.example";
const REDIRECT: &str = "https://client.example/callback";
const CHALLENGE: &str = "challenge";
/// Clock used for every store call; grants below expire well after it.
const NOW: i64 = 100;

/// One grant: a code redeemed into an access token and, optionally, a token family.
struct Grant {
	id: &'static str,
	code_digest: String,
	client: &'static str,
	user: &'static str,
	started_at: i64,
	name: Option<&'static str>,
	expires_at: i64,
}
impl Grant {
	fn new(id: &'static str, client: &'static str, user: &'static str) -> Self {
		Self {
			id,
			code_digest: format!("code-{id}"),
			client,
			user,
			started_at: 10,
			name: None,
			expires_at: 10_000,
		}
	}
	fn digest(&self, kind: &str) -> String {
		format!("{kind}-{}", self.id)
	}
	fn code(&self) -> StoredCode {
		StoredCode {
			digest: self.digest("code"),
			client_id: self.client.into(),
			redirect_uri: REDIRECT.into(),
			challenge: CHALLENGE.into(),
			user_id: self.user.into(),
			scopes: vec!["read".into()],
			audience: AUDIENCE.into(),
			oidc: false,
			client_name: self.name.map(str::to_owned),
			metadata_document_client: false,
			expires_at: self.expires_at,
			redeemed: false,
			replayed: false,
		}
	}
	fn access(&self, family: bool) -> StoredToken {
		StoredToken {
			digest: self.digest("access"),
			client_id: self.client.into(),
			principal: TokenPrincipal::User(self.user.into()),
			scopes: vec!["read".into()],
			audience: AUDIENCE.into(),
			issued_at: self.started_at,
			expires_at: self.expires_at,
			revoked: false,
			code_digest: Some(self.digest("code")),
			family_id: family.then(|| self.digest("family")),
			client_name: self.name.map(str::to_owned),
			metadata_document_client: false,
		}
	}
	fn redemption(&self, family: bool) -> CodeRedemptionRequest<'_> {
		CodeRedemptionRequest {
			digest: &self.code_digest,
			client_id: self.client,
			redirect_uri: REDIRECT,
			challenge: CHALLENGE,
			resource: None,
			expect_oidc: false,
			now: self.started_at,
			token: self.access(family),
		}
	}
	/// Store the code and redeem it into an access token and a token family.
	async fn start_family<S: OAuthServerStore + ?Sized>(&self, store: &S) {
		store.put_code(self.code()).await.unwrap();
		let outcome = store
			.redeem_code_and_store_tokens(CodeRedemptionWithRefresh {
				redemption: self.redemption(true),
				family: StoredTokenFamily {
					family_id: self.digest("family"),
					client_id: self.client.into(),
					user_id: self.user.into(),
					scopes: vec!["read".into()],
					audience: AUDIENCE.into(),
					code_digest: self.digest("code"),
					created_at: self.started_at,
					absolute_expires_at: self.expires_at,
					revoked: false,
					client_name: self.name.map(str::to_owned),
					metadata_document_client: false,
				},
				refresh_token: StoredRefreshToken {
					digest: self.digest("refresh"),
					family_id: self.digest("family"),
					parent_digest: None,
					issued_at: self.started_at,
					idle_expires_at: self.expires_at,
					rotated: false,
				},
			})
			.await
			.unwrap();
		assert!(matches!(outcome, CodeRedemption::Valid(_)));
	}
	/// Store the code and redeem it into an access token without a family.
	async fn start_token<S: OAuthServerStore + ?Sized>(&self, store: &S) {
		store.put_code(self.code()).await.unwrap();
		let outcome = store
			.redeem_code_and_store_token(self.redemption(false))
			.await
			.unwrap();
		assert!(matches!(outcome, CodeRedemption::Valid(_)));
	}
	/// Rotate the family's refresh token `step - 1` into `step` at time `at`.
	async fn rotate<S: OAuthServerStore + ?Sized>(
		&self,
		store: &S,
		step: u32,
		at: i64,
	) -> RefreshRotation {
		let presented = self.refresh_digest(step - 1);
		store
			.rotate_refresh_token(RefreshRotationRequest {
				presented_digest: &presented,
				client_id: self.client,
				now: at,
				replacement: StoredRefreshToken {
					digest: self.refresh_digest(step),
					family_id: self.digest("family"),
					parent_digest: Some(presented.clone()),
					issued_at: at,
					idle_expires_at: self.expires_at,
					rotated: false,
				},
				token: StoredToken {
					digest: format!("access-{}-{step}", self.id),
					issued_at: at,
					code_digest: None,
					..self.access(true)
				},
			})
			.await
			.unwrap()
	}
	fn refresh_digest(&self, step: u32) -> String {
		match step {
			0 => self.digest("refresh"),
			step => format!("refresh-{}-{step}", self.id),
		}
	}
}

fn listed(
	client_id: &str,
	name: Option<&str>,
	first: i64,
	refreshed: Option<i64>,
) -> AuthorizedClient {
	AuthorizedClient {
		client_id: client_id.into(),
		client_name: name.map(str::to_owned),
		first_authorized_at: first,
		last_refreshed_at: refreshed,
	}
}

/// Listing summarizes only the user's live grants, per client.
async fn listing_summarizes_live_grants(store: &dyn OAuthServerStore) {
	// Arrange
	let first = Grant {
		name: Some("Client A"),
		..Grant::new("a1", CLIENT, USER)
	};
	first.start_family(store).await;
	assert!(matches!(
		first.rotate(store, 1, 20).await,
		RefreshRotation::Rotated
	));
	assert!(matches!(
		first.rotate(store, 2, 30).await,
		RefreshRotation::Rotated
	));
	Grant {
		started_at: 40,
		name: Some("Client A, renamed"),
		..Grant::new("a2", CLIENT, USER)
	}
	.start_family(store)
	.await;
	// A refresh of the older family after the newer one started keeps the newer name.
	assert!(matches!(
		first.rotate(store, 3, 50).await,
		RefreshRotation::Rotated
	));
	Grant {
		started_at: 15,
		..Grant::new("b1", OTHER_CLIENT, USER)
	}
	.start_token(store)
	.await;
	// Expired, revoked, other users' and client-principal grants are not listed.
	Grant {
		expires_at: NOW,
		..Grant::new("c1", "client-expired", USER)
	}
	.start_family(store)
	.await;
	let revoked = Grant::new("d1", "client-revoked", USER);
	revoked.start_token(store).await;
	store
		.revoke_token(&revoked.digest("access"), "client-revoked")
		.await
		.unwrap();
	Grant::new("e1", "client-other-user", OTHER_USER)
		.start_family(store)
		.await;
	store
		.put_token(StoredToken {
			principal: TokenPrincipal::Client(CLIENT.into()),
			code_digest: None,
			..Grant::new("f1", CLIENT, USER).access(false)
		})
		.await
		.unwrap();

	// Act
	let clients = store.authorized_clients(USER, NOW).await.unwrap();

	// Assert
	assert_eq!(
		clients,
		vec![
			listed(CLIENT, Some("Client A, renamed"), 10, Some(50)),
			listed(OTHER_CLIENT, None, 15, None),
		]
	);
	assert_eq!(
		store.authorized_clients("nobody", NOW).await.unwrap(),
		vec![]
	);
}

/// Revoking one (user, client) pair ends its families, tokens, and unredeemed codes, and
/// nothing else.
async fn revocation_ends_only_the_pair(store: &dyn OAuthServerStore) {
	// Arrange
	let pair = Grant::new("a1", CLIENT, USER);
	pair.start_family(store).await;
	assert!(matches!(
		pair.rotate(store, 1, 20).await,
		RefreshRotation::Rotated
	));
	let unredeemed = Grant::new("a2", CLIENT, USER);
	store.put_code(unredeemed.code()).await.unwrap();
	let other_client = Grant::new("b1", OTHER_CLIENT, USER);
	other_client.start_family(store).await;
	let other_user = Grant::new("c1", CLIENT, OTHER_USER);
	other_user.start_family(store).await;

	// Act
	let revoked = store.revoke_authorization(USER, CLIENT).await.unwrap();

	// Assert: the initial and the rotated access token were revoked.
	assert_eq!(revoked, 2);
	for digest in [pair.digest("access"), "access-a1-1".to_owned()] {
		assert!(store.token(&digest).await.unwrap().unwrap().revoked);
	}
	assert!(matches!(
		store
			.inspect_refresh_token(&pair.refresh_digest(1), CLIENT, NOW)
			.await
			.unwrap(),
		RefreshInspection::Invalid
	));
	let exchange = store
		.redeem_code_and_store_token(CodeRedemptionRequest {
			now: NOW,
			..unredeemed.redemption(false)
		})
		.await
		.unwrap();
	assert!(!matches!(exchange, CodeRedemption::Valid(_)));
	for grant in [&other_client, &other_user] {
		assert!(
			!store
				.token(&grant.digest("access"))
				.await
				.unwrap()
				.unwrap()
				.revoked
		);
		assert!(matches!(
			store
				.inspect_refresh_token(&grant.digest("refresh"), grant.client, NOW)
				.await
				.unwrap(),
			RefreshInspection::Active(..)
		));
	}
	assert_eq!(
		store.authorized_clients(USER, NOW).await.unwrap(),
		vec![listed(OTHER_CLIENT, None, 10, None)]
	);
	assert_eq!(store.revoke_authorization(USER, CLIENT).await.unwrap(), 0);
}

/// Revoking a client also invalidates its unredeemed codes.
async fn client_revocation_invalidates_unredeemed_codes(store: &dyn OAuthServerStore) {
	// Arrange
	let unredeemed = Grant::new("a1", CLIENT, USER);
	store.put_code(unredeemed.code()).await.unwrap();
	let other = Grant::new("b1", OTHER_CLIENT, USER);
	store.put_code(other.code()).await.unwrap();

	// Act
	store.revoke_client(CLIENT).await.unwrap();

	// Assert
	let revoked = store
		.redeem_code_and_store_token(unredeemed.redemption(false))
		.await
		.unwrap();
	let untouched = store
		.redeem_code_and_store_token(other.redemption(false))
		.await
		.unwrap();
	assert!(!matches!(revoked, CodeRedemption::Valid(_)));
	assert!(matches!(untouched, CodeRedemption::Valid(_)));
}

#[rstest]
#[tokio::test]
async fn memory_listing_summarizes_live_grants() {
	listing_summarizes_live_grants(&MemoryOAuthStore::new()).await;
}

#[rstest]
#[tokio::test]
async fn memory_revocation_ends_only_the_pair() {
	revocation_ends_only_the_pair(&MemoryOAuthStore::new()).await;
}

#[rstest]
#[tokio::test]
async fn memory_client_revocation_invalidates_unredeemed_codes() {
	client_revocation_invalidates_unredeemed_codes(&MemoryOAuthStore::new()).await;
}

/// The code flow for `client-a` as `user`, returning the issued token pair.
async fn authorize(server: &OAuthServer, user: &str) -> IssuedToken {
	let code = approve(server, user).await;
	server
		.exchange_code(&code, CLIENT, None, REDIRECT, verifier(), Some(AUDIENCE))
		.await
		.unwrap()
}

/// Approve a pending authorization for `client-a` and return the unredeemed code.
async fn approve(server: &OAuthServer, user: &str) -> String {
	let pending = server
		.begin_authorization(request(REDIRECT), "session")
		.await
		.unwrap();
	let location = server
		.complete_authorization(
			&pending.id,
			"session",
			AuthorizationDecision::Approve {
				user_id: user.into(),
				scopes: vec!["read".into()],
			},
		)
		.await
		.unwrap();
	url::Url::parse(&location)
		.unwrap()
		.query_pairs()
		.find(|(key, _)| key == "code")
		.unwrap()
		.1
		.into_owned()
}

async fn refreshing_server() -> OAuthServer {
	let mut config = config();
	let hour = std::time::Duration::from_secs(3600);
	config.refresh_tokens = Some(RefreshTokenPolicy::new(hour, 2 * hour).unwrap());
	let server = OAuthServer::for_development(
		config,
		Arc::new(MemoryOAuthStore::new()),
		Arc::new(SimpleUserRepository),
		Arc::new(AllowAll),
	)
	.unwrap();
	server
		.register_resource("resource-a", AUDIENCE)
		.await
		.unwrap();
	let mut registered = client(ClientKind::Public);
	registered.refresh_token = true;
	registered.client_name = Some("Client A".into());
	server.register_client(registered).await.unwrap();
	server
}

#[rstest]
#[tokio::test]
async fn server_lists_and_revokes_one_users_authorization() {
	// Arrange
	let server = refreshing_server().await;
	let mine = authorize(&server, USER).await;
	let theirs = authorize(&server, OTHER_USER).await;
	let listed_before = server.authorized_clients(USER).await.unwrap();

	// Act
	let revoked = server.revoke_authorization(USER, CLIENT).await.unwrap();

	// Assert
	assert_eq!(listed_before.len(), 1);
	assert_eq!(listed_before[0].client_id, CLIENT);
	assert_eq!(listed_before[0].client_name.as_deref(), Some("Client A"));
	assert_eq!(listed_before[0].last_refreshed_at, None);
	assert_eq!(revoked, 1);
	assert!(
		server
			.token_info(&mine.access_token)
			.await
			.unwrap()
			.is_none()
	);
	assert_eq!(
		server
			.refresh(
				mine.refresh_token.as_deref().unwrap(),
				CLIENT,
				None,
				None,
				None
			)
			.await
			.unwrap_err(),
		OAuthError::InvalidGrant
	);
	assert!(
		server
			.token_info(&theirs.access_token)
			.await
			.unwrap()
			.is_some()
	);
	assert!(server.authorized_clients(USER).await.unwrap().is_empty());
	// The user may authorize the client again.
	let again = authorize(&server, USER).await;
	assert!(
		server
			.token_info(&again.access_token)
			.await
			.unwrap()
			.is_some()
	);
}

#[rstest]
#[tokio::test]
async fn client_revocation_leaves_no_grant_in_flight() {
	// Arrange: one pending authorization and one unredeemed code.
	let server = refreshing_server().await;
	let pending = server
		.begin_authorization(request(REDIRECT), "session")
		.await
		.unwrap();
	let code = approve(&server, USER).await;

	// Act
	server.revoke_client(CLIENT).await.unwrap();

	// Assert
	let completion = server
		.complete_authorization(
			&pending.id,
			"session",
			AuthorizationDecision::Approve {
				user_id: USER.into(),
				scopes: vec!["read".into()],
			},
		)
		.await;
	let exchange = server
		.exchange_code(&code, CLIENT, None, REDIRECT, verifier(), Some(AUDIENCE))
		.await;
	assert!(completion.is_err());
	assert_eq!(exchange.unwrap_err(), OAuthError::InvalidGrant);
}

async fn expired_family_with_live_access_token_preserves_client_name_and_ordering(
	store: &dyn OAuthServerStore,
) {
	// Arrange:
	// 1. Grant A (client-a): family expired at t=50 (< NOW=100), access token still live (t=10_000).
	let grant_a = Grant {
		started_at: 10,
		name: Some("Fresh Name"),
		..Grant::new("exp-a", CLIENT, USER)
	};
	store.put_code(grant_a.code()).await.unwrap();
	let outcome = store
		.redeem_code_and_store_tokens(CodeRedemptionWithRefresh {
			redemption: grant_a.redemption(true),
			family: StoredTokenFamily {
				family_id: grant_a.digest("family"),
				client_id: CLIENT.into(),
				user_id: USER.into(),
				scopes: vec!["read".into()],
				audience: AUDIENCE.into(),
				code_digest: grant_a.digest("code"),
				created_at: 10,
				absolute_expires_at: 50,
				revoked: false,
				client_name: Some("Fresh Name".into()),
				metadata_document_client: false,
			},
			refresh_token: StoredRefreshToken {
				digest: grant_a.digest("refresh"),
				family_id: grant_a.digest("family"),
				parent_digest: None,
				issued_at: 10,
				idle_expires_at: 50,
				rotated: false,
			},
		})
		.await
		.unwrap();
	assert!(matches!(outcome, CodeRedemption::Valid(_)));

	// 2. Grant B1 (client-b): older family created at t=10 ("Old Name"), rotated at t=50
	//    leaving a live access token issued at t=50, family expired at t=60 (< NOW=100).
	//    Grant B2 (client-b): newer live family created at t=40 ("New Name").
	//    The older family's t=50 access token must NOT overwrite B2's "New Name".
	let grant_b1 = Grant {
		started_at: 10,
		name: Some("Old Name"),
		expires_at: 60,
		..Grant::new("exp-b1", OTHER_CLIENT, USER)
	};
	grant_b1.start_family(store).await;
	let rotated = store
		.rotate_refresh_token(RefreshRotationRequest {
			presented_digest: &grant_b1.digest("refresh"),
			client_id: OTHER_CLIENT,
			now: 50,
			replacement: StoredRefreshToken {
				digest: grant_b1.digest("refresh-1"),
				family_id: grant_b1.digest("family"),
				parent_digest: Some(grant_b1.digest("refresh")),
				issued_at: 50,
				idle_expires_at: 60,
				rotated: false,
			},
			token: StoredToken {
				digest: grant_b1.digest("access-1"),
				client_id: OTHER_CLIENT.into(),
				principal: TokenPrincipal::User(USER.into()),
				scopes: vec!["read".into()],
				audience: AUDIENCE.into(),
				issued_at: 50,
				expires_at: 10_000,
				revoked: false,
				code_digest: Some(grant_b1.digest("code")),
				family_id: Some(grant_b1.digest("family")),
				client_name: Some("Old Name".into()),
				metadata_document_client: false,
			},
		})
		.await
		.unwrap();
	assert!(matches!(rotated, RefreshRotation::Rotated));

	let grant_b2 = Grant {
		started_at: 40,
		name: Some("New Name"),
		..Grant::new("live-b2", OTHER_CLIENT, USER)
	};
	grant_b2.start_family(store).await;

	// Act
	let listed = store.authorized_clients(USER, NOW).await.unwrap();

	// Assert
	assert_eq!(
		listed,
		vec![
			AuthorizedClient {
				client_id: CLIENT.into(),
				client_name: Some("Fresh Name".into()),
				first_authorized_at: 10,
				last_refreshed_at: None,
			},
			AuthorizedClient {
				client_id: OTHER_CLIENT.into(),
				client_name: Some("New Name".into()),
				first_authorized_at: 40,
				last_refreshed_at: None,
			},
		]
	);
}

async fn idle_expired_family_is_excluded_from_authorized_clients(store: &dyn OAuthServerStore) {
	// Arrange:
	// 1. client-a: idle_expires_at=50 <= NOW < absolute_expires_at=10_000, access token expired (50).
	let idle_dead = Grant {
		started_at: 10,
		name: Some("Idle Dead"),
		expires_at: 50,
		..Grant::new("idle-dead", CLIENT, USER)
	};
	store.put_code(idle_dead.code()).await.unwrap();
	let outcome = store
		.redeem_code_and_store_tokens(CodeRedemptionWithRefresh {
			redemption: idle_dead.redemption(true),
			family: StoredTokenFamily {
				family_id: idle_dead.digest("family"),
				client_id: CLIENT.into(),
				user_id: USER.into(),
				scopes: vec!["read".into()],
				audience: AUDIENCE.into(),
				code_digest: idle_dead.digest("code"),
				created_at: 10,
				absolute_expires_at: 10_000,
				revoked: false,
				client_name: Some("Idle Dead".into()),
				metadata_document_client: false,
			},
			refresh_token: StoredRefreshToken {
				digest: idle_dead.digest("refresh"),
				family_id: idle_dead.digest("family"),
				parent_digest: None,
				issued_at: 10,
				idle_expires_at: 50,
				rotated: false,
			},
		})
		.await
		.unwrap();
	assert!(matches!(outcome, CodeRedemption::Valid(_)));

	// 2. client-b: idle_expires_at=50 <= NOW < absolute_expires_at=10_000, access token still live (10_000).
	let idle_with_live_token = Grant {
		started_at: 20,
		name: Some("Still Live Token"),
		expires_at: 10_000,
		..Grant::new("idle-live", OTHER_CLIENT, USER)
	};
	store.put_code(idle_with_live_token.code()).await.unwrap();
	let outcome = store
		.redeem_code_and_store_tokens(CodeRedemptionWithRefresh {
			redemption: idle_with_live_token.redemption(true),
			family: StoredTokenFamily {
				family_id: idle_with_live_token.digest("family"),
				client_id: OTHER_CLIENT.into(),
				user_id: USER.into(),
				scopes: vec!["read".into()],
				audience: AUDIENCE.into(),
				code_digest: idle_with_live_token.digest("code"),
				created_at: 20,
				absolute_expires_at: 10_000,
				revoked: false,
				client_name: Some("Still Live Token".into()),
				metadata_document_client: false,
			},
			refresh_token: StoredRefreshToken {
				digest: idle_with_live_token.digest("refresh"),
				family_id: idle_with_live_token.digest("family"),
				parent_digest: None,
				issued_at: 20,
				idle_expires_at: 50,
				rotated: false,
			},
		})
		.await
		.unwrap();
	assert!(matches!(outcome, CodeRedemption::Valid(_)));

	// Act
	let listed = store.authorized_clients(USER, NOW).await.unwrap();

	// Assert: idle-expired client-a is omitted; client-b stays listed via its live access token.
	assert_eq!(
		listed,
		vec![AuthorizedClient {
			client_id: OTHER_CLIENT.into(),
			client_name: Some("Still Live Token".into()),
			first_authorized_at: 20,
			last_refreshed_at: None,
		}]
	);
}

#[rstest]
#[tokio::test]
async fn memory_expired_family_with_live_access_token_preserves_client_name_and_ordering() {
	let store = MemoryOAuthStore::new();
	expired_family_with_live_access_token_preserves_client_name_and_ordering(&store).await;
}

#[rstest]
#[tokio::test]
async fn memory_idle_expired_family_is_excluded_from_authorized_clients() {
	let store = MemoryOAuthStore::new();
	idle_expired_family_is_excluded_from_authorized_clients(&store).await;
}

struct AudiencePauseStore {
	inner: Arc<dyn OAuthServerStore>,
	paused: std::sync::atomic::AtomicBool,
	entered: Arc<tokio::sync::Notify>,
	proceed: Arc<tokio::sync::Notify>,
}

#[async_trait]
impl OAuthServerStore for AudiencePauseStore {
	async fn insert_client_if_absent(&self, client: ClientRegistration) -> Result<bool, String> {
		self.inner.insert_client_if_absent(client).await
	}
	async fn insert_resource_if_absent(
		&self,
		resource: ResourceRegistration,
	) -> Result<bool, String> {
		self.inner.insert_resource_if_absent(resource).await
	}
	async fn compare_and_swap_resource(
		&self,
		expected: &ResourceRegistration,
		replacement: ResourceRegistration,
	) -> Result<bool, String> {
		self.inner
			.compare_and_swap_resource(expected, replacement)
			.await
	}
	async fn put_client(&self, client: ClientRegistration) -> Result<(), String> {
		self.inner.put_client(client).await
	}
	async fn compare_and_swap_client(
		&self,
		expected: &ClientRegistration,
		replacement: ClientRegistration,
	) -> Result<bool, String> {
		self.inner
			.compare_and_swap_client(expected, replacement)
			.await
	}
	async fn disable_client(&self, client_id: &str) -> Result<Option<u64>, String> {
		self.inner.disable_client(client_id).await
	}
	async fn client(&self, client_id: &str) -> Result<Option<ClientRegistration>, String> {
		self.inner.client(client_id).await
	}
	async fn public_client_for_origin(
		&self,
		origin: &str,
	) -> Result<Option<ClientRegistration>, String> {
		self.inner.public_client_for_origin(origin).await
	}
	async fn put_resource(&self, resource: ResourceRegistration) -> Result<(), String> {
		self.inner.put_resource(resource).await
	}
	async fn resource(&self, resource_id: &str) -> Result<Option<ResourceRegistration>, String> {
		self.inner.resource(resource_id).await
	}
	async fn resource_for_audience(
		&self,
		audience: &str,
	) -> Result<Option<ResourceRegistration>, String> {
		if !self.paused.swap(true, std::sync::atomic::Ordering::SeqCst) {
			self.entered.notify_one();
			self.proceed.notified().await;
		}
		self.inner.resource_for_audience(audience).await
	}
	async fn put_pending(&self, id: &str, pending: PendingRecord) -> Result<(), String> {
		self.inner.put_pending(id, pending).await
	}
	async fn client_revocation_generation(&self, client_id: &str) -> Result<i64, String> {
		self.inner.client_revocation_generation(client_id).await
	}
	async fn put_pending_if_generation(
		&self,
		id: &str,
		pending: PendingRecord,
		expected_generation: i64,
	) -> Result<bool, String> {
		self.inner
			.put_pending_if_generation(id, pending, expected_generation)
			.await
	}
	async fn pending(&self, id: &str) -> Result<Option<PendingRecord>, String> {
		self.inner.pending(id).await
	}
	async fn complete_pending(&self, request: AuthorizationCommit<'_>) -> Result<bool, String> {
		self.inner.complete_pending(request).await
	}
	async fn take_pending(
		&self,
		id: &str,
		session_digest: &str,
		oidc: bool,
		now: i64,
	) -> Result<Option<PendingRecord>, String> {
		self.inner.take_pending(id, session_digest, oidc, now).await
	}
	async fn put_code(&self, code: StoredCode) -> Result<(), String> {
		self.inner.put_code(code).await
	}
	async fn code(&self, digest: &str) -> Result<Option<StoredCode>, String> {
		self.inner.code(digest).await
	}
	async fn inspect_code_for_exchange(
		&self,
		request: CodeInspection<'_>,
	) -> Result<Option<StoredCode>, String> {
		self.inner.inspect_code_for_exchange(request).await
	}
	async fn redeem_code_and_store_token(
		&self,
		request: CodeRedemptionRequest<'_>,
	) -> Result<CodeRedemption, String> {
		self.inner.redeem_code_and_store_token(request).await
	}
	async fn put_token(&self, token: StoredToken) -> Result<(), String> {
		self.inner.put_token(token).await
	}
	async fn token(&self, digest: &str) -> Result<Option<StoredToken>, String> {
		self.inner.token(digest).await
	}
	async fn revoke_token(&self, digest: &str, client_id: &str) -> Result<(), String> {
		self.inner.revoke_token(digest, client_id).await
	}
	async fn revoke_user(&self, user_id: &str) -> Result<u64, String> {
		self.inner.revoke_user(user_id).await
	}
	async fn retire_user(&self, user_id: &str) -> Result<(), String> {
		self.inner.retire_user(user_id).await
	}
	async fn revoke_client(&self, client_id: &str) -> Result<u64, String> {
		self.inner.revoke_client(client_id).await
	}
}

async fn in_flight_begin_authorization_is_fenced_against_revoke_client(
	first_store: Arc<dyn OAuthServerStore>,
	second_store: Arc<dyn OAuthServerStore>,
) {
	use crate::oauth2_server::{
		ClientMetadataDocument, ClientTrustPolicy, FetchedMetadataDocument,
		MetadataDocumentClientPolicy, MetadataDocumentRejection, MetadataFetchError,
		MetadataFetcher,
	};
	use std::sync::atomic::{AtomicBool, Ordering};

	const CIMD_ID: &str = "https://cimd.example/oauth/client.json";
	const CIMD_REDIRECT: &str = "https://cimd.example/callback";

	struct StaticFetcher;
	#[async_trait]
	impl MetadataFetcher for StaticFetcher {
		async fn fetch(
			&self,
			_url: &url::Url,
		) -> Result<FetchedMetadataDocument, MetadataFetchError> {
			let body = serde_json::to_vec(&serde_json::json!({
				"client_id": CIMD_ID,
				"client_name": "In-Flight CIMD",
				"redirect_uris": [CIMD_REDIRECT],
				"token_endpoint_auth_method": "none",
				"grant_types": ["authorization_code"],
				"response_types": ["code"],
			}))
			.unwrap();
			Ok(FetchedMetadataDocument::new(body, None))
		}
	}

	struct ToggleTrust(Arc<AtomicBool>);
	#[async_trait]
	impl ClientTrustPolicy for ToggleTrust {
		async fn trusts(&self, _document: &ClientMetadataDocument) -> bool {
			self.0.load(Ordering::SeqCst)
		}
	}

	let trusted = Arc::new(AtomicBool::new(true));
	let entered = Arc::new(tokio::sync::Notify::new());
	let proceed = Arc::new(tokio::sync::Notify::new());
	let paused_store = Arc::new(AudiencePauseStore {
		inner: first_store,
		paused: AtomicBool::new(false),
		entered: entered.clone(),
		proceed: proceed.clone(),
	});

	let mut policy =
		MetadataDocumentClientPolicy::new(Arc::new(StaticFetcher), vec![AUDIENCE.into()]);
	policy.scopes = vec!["read".into()];
	policy.default_scopes = vec!["read".into()];
	policy.trust_policy = Some(Arc::new(ToggleTrust(trusted.clone())));
	let mut cfg = config();
	cfg.metadata_document_clients = Some(policy);

	let node_a = Arc::new(
		OAuthServer::for_development(
			cfg.clone(),
			paused_store,
			Arc::new(SimpleUserRepository),
			Arc::new(AllowAll),
		)
		.unwrap(),
	);
	let node_b = OAuthServer::for_development(
		cfg,
		second_store,
		Arc::new(SimpleUserRepository),
		Arc::new(AllowAll),
	)
	.unwrap();
	node_a
		.register_resource("resource-a", AUDIENCE)
		.await
		.unwrap();

	let cimd_request = || AuthorizationRequest {
		client_id: CIMD_ID.into(),
		redirect_uri: CIMD_REDIRECT.into(),
		..request(CIMD_REDIRECT)
	};

	// Act 1: start begin_authorization on node A; pause after trust_policy passed.
	let in_flight = tokio::spawn({
		let node_a = node_a.clone();
		let req = cimd_request();
		async move { node_a.begin_authorization_detailed(req, "session").await }
	});
	entered.notified().await;

	// While node A is paused, deny trust and revoke the client on node B.
	trusted.store(false, Ordering::SeqCst);
	node_b.revoke_client(CIMD_ID).await.unwrap();
	proceed.notify_one();

	// Assert 1: node A's in-flight begin_authorization is refused by the generation fence.
	let failure = in_flight.await.unwrap().unwrap_err();
	assert_eq!(
		failure.rejection,
		Some(MetadataDocumentRejection::NotTrusted)
	);

	// Act 2: re-allow trust; a new authorization captures the incremented generation and succeeds.
	trusted.store(true, Ordering::SeqCst);
	let fresh = node_a
		.begin_authorization_detailed(cimd_request(), "session")
		.await
		.unwrap();
	assert_eq!(fresh.client_id, CIMD_ID);
}

#[rstest]
#[tokio::test]
async fn memory_in_flight_begin_authorization_is_fenced_against_revoke_client() {
	let store: Arc<dyn OAuthServerStore> = Arc::new(MemoryOAuthStore::new());
	in_flight_begin_authorization_is_fenced_against_revoke_client(store.clone(), store).await;
}

const MECHANISM_CIMD_ID: &str = "https://cimd-override.example/oauth/client.json";
const MECHANISM_CIMD_REDIRECT: &str = "https://cimd-override.example/callback";

struct MechanismTestFetcher;

#[async_trait]
impl crate::oauth2_server::MetadataFetcher for MechanismTestFetcher {
	async fn fetch(
		&self,
		_url: &url::Url,
	) -> Result<
		crate::oauth2_server::FetchedMetadataDocument,
		crate::oauth2_server::MetadataFetchError,
	> {
		let body = serde_json::to_vec(&serde_json::json!({
			"client_id": MECHANISM_CIMD_ID,
			"client_name": "CIMD Client",
			"redirect_uris": [MECHANISM_CIMD_REDIRECT],
			"token_endpoint_auth_method": "none",
			"grant_types": ["authorization_code", "refresh_token"],
			"response_types": ["code"],
		}))
		.unwrap();
		Ok(crate::oauth2_server::FetchedMetadataDocument::new(
			body, None,
		))
	}
}

fn mechanism_server(store: Arc<dyn OAuthServerStore>, enable_cimd: bool) -> OAuthServer {
	use crate::oauth2_server::MetadataDocumentClientPolicy;
	let hour = std::time::Duration::from_secs(3600);
	let mut cfg = config();
	cfg.refresh_tokens = Some(RefreshTokenPolicy::new(hour, 2 * hour).unwrap());
	if enable_cimd {
		let mut policy = MetadataDocumentClientPolicy::new(
			Arc::new(MechanismTestFetcher),
			vec![AUDIENCE.into()],
		);
		policy.scopes = vec!["read".into()];
		policy.default_scopes = vec!["read".into()];
		policy.refresh_tokens = Some(RefreshTokenPolicy::new(2 * hour, 4 * hour).unwrap());
		cfg.metadata_document_clients = Some(policy);
	}
	OAuthServer::for_development(
		cfg,
		store,
		Arc::new(SimpleUserRepository),
		Arc::new(AllowAll),
	)
	.unwrap()
}

async fn authorize_https_client(server: &OAuthServer, expect_cimd: bool) -> IssuedToken {
	let req = AuthorizationRequest {
		client_id: MECHANISM_CIMD_ID.into(),
		redirect_uri: MECHANISM_CIMD_REDIRECT.into(),
		..request(MECHANISM_CIMD_REDIRECT)
	};
	let pending = server
		.begin_authorization_detailed(req, "session")
		.await
		.unwrap();
	assert_eq!(pending.metadata_document_client, expect_cimd);
	let location = server
		.complete_authorization(
			&pending.id,
			"session",
			AuthorizationDecision::Approve {
				user_id: USER.into(),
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
	server
		.exchange_code(
			&code,
			MECHANISM_CIMD_ID,
			None,
			MECHANISM_CIMD_REDIRECT,
			verifier(),
			Some(AUDIENCE),
		)
		.await
		.unwrap()
}

fn overriding_registration() -> ClientRegistration {
	let mut reg = ClientRegistration::new(MECHANISM_CIMD_ID, ClientKind::Public);
	reg.authorization_code = true;
	reg.refresh_token = true;
	reg.redirect_uris = vec![MECHANISM_CIMD_REDIRECT.into()];
	reg.scopes = vec!["read".into()];
	reg.default_scopes = vec!["read".into()];
	reg.audiences = vec![AUDIENCE.into()];
	reg.default_audience = Some(AUDIENCE.into());
	reg.client_name = Some("Registered Override".into());
	reg
}

async fn cimd_grants_fail_closed_after_same_id_registration_and_policy_removal(
	store: Arc<dyn OAuthServerStore>,
) {
	// Arrange: issue CIMD access + refresh tokens for MECHANISM_CIMD_ID.
	let cimd_server = mechanism_server(store.clone(), true);
	cimd_server
		.register_resource("resource-a", AUDIENCE)
		.await
		.unwrap();
	let cimd_tokens = authorize_https_client(&cimd_server, true).await;
	assert!(
		cimd_server
			.token_info(&cimd_tokens.access_token)
			.await
			.unwrap()
			.is_some()
	);

	// Act 1: install explicit public registration with the same HTTPS ID while CIMD is still on.
	cimd_server
		.register_client(overriding_registration())
		.await
		.unwrap();

	// Assert 1: old CIMD grants fail closed on mode mismatch even before policy removal.
	assert!(
		cimd_server
			.token_info(&cimd_tokens.access_token)
			.await
			.unwrap()
			.is_none()
	);
	assert_eq!(
		cimd_server
			.refresh(
				cimd_tokens.refresh_token.as_deref().unwrap(),
				MECHANISM_CIMD_ID,
				None,
				None,
				None,
			)
			.await
			.unwrap_err(),
		OAuthError::InvalidGrant
	);

	// Act 2: disable CIMD policy completely; keep server-wide registered refresh policy enabled.
	let registered_only = mechanism_server(store, false);

	// Assert 2: old CIMD access token remains inactive and old CIMD refresh is rejected.
	assert!(
		registered_only
			.token_info(&cimd_tokens.access_token)
			.await
			.unwrap()
			.is_none()
	);
	assert_eq!(
		registered_only
			.refresh(
				cimd_tokens.refresh_token.as_deref().unwrap(),
				MECHANISM_CIMD_ID,
				None,
				None,
				None,
			)
			.await
			.unwrap_err(),
		OAuthError::InvalidGrant
	);

	// Assert 3: newly authorized registered grant under the same ID works for introspection & refresh.
	let registered_tokens = authorize_https_client(&registered_only, false).await;
	assert!(
		registered_only
			.token_info(&registered_tokens.access_token)
			.await
			.unwrap()
			.is_some()
	);
	let refreshed = registered_only
		.refresh(
			registered_tokens.refresh_token.as_deref().unwrap(),
			MECHANISM_CIMD_ID,
			None,
			None,
			None,
		)
		.await
		.unwrap();
	assert!(
		registered_only
			.token_info(&refreshed.access_token)
			.await
			.unwrap()
			.is_some()
	);
}

struct ClientHidingStore {
	inner: Arc<dyn OAuthServerStore>,
	hide_client: std::sync::atomic::AtomicBool,
}

#[async_trait]
impl OAuthServerStore for ClientHidingStore {
	async fn insert_client_if_absent(&self, client: ClientRegistration) -> Result<bool, String> {
		self.inner.insert_client_if_absent(client).await
	}
	async fn insert_resource_if_absent(
		&self,
		resource: ResourceRegistration,
	) -> Result<bool, String> {
		self.inner.insert_resource_if_absent(resource).await
	}
	async fn compare_and_swap_resource(
		&self,
		expected: &ResourceRegistration,
		replacement: ResourceRegistration,
	) -> Result<bool, String> {
		self.inner
			.compare_and_swap_resource(expected, replacement)
			.await
	}
	async fn put_client(&self, client: ClientRegistration) -> Result<(), String> {
		self.inner.put_client(client).await
	}
	async fn compare_and_swap_client(
		&self,
		expected: &ClientRegistration,
		replacement: ClientRegistration,
	) -> Result<bool, String> {
		self.inner
			.compare_and_swap_client(expected, replacement)
			.await
	}
	async fn disable_client(&self, client_id: &str) -> Result<Option<u64>, String> {
		self.inner.disable_client(client_id).await
	}
	async fn client(&self, client_id: &str) -> Result<Option<ClientRegistration>, String> {
		if self.hide_client.load(std::sync::atomic::Ordering::SeqCst) {
			return Ok(None);
		}
		self.inner.client(client_id).await
	}
	async fn public_client_for_origin(
		&self,
		origin: &str,
	) -> Result<Option<ClientRegistration>, String> {
		self.inner.public_client_for_origin(origin).await
	}
	async fn put_resource(&self, resource: ResourceRegistration) -> Result<(), String> {
		self.inner.put_resource(resource).await
	}
	async fn resource(&self, resource_id: &str) -> Result<Option<ResourceRegistration>, String> {
		self.inner.resource(resource_id).await
	}
	async fn resource_for_audience(
		&self,
		audience: &str,
	) -> Result<Option<ResourceRegistration>, String> {
		self.inner.resource_for_audience(audience).await
	}
	async fn put_pending(&self, id: &str, pending: PendingRecord) -> Result<(), String> {
		self.inner.put_pending(id, pending).await
	}
	async fn client_revocation_generation(&self, client_id: &str) -> Result<i64, String> {
		self.inner.client_revocation_generation(client_id).await
	}
	async fn put_pending_if_generation(
		&self,
		id: &str,
		pending: PendingRecord,
		expected_generation: i64,
	) -> Result<bool, String> {
		self.inner
			.put_pending_if_generation(id, pending, expected_generation)
			.await
	}
	async fn pending(&self, id: &str) -> Result<Option<PendingRecord>, String> {
		self.inner.pending(id).await
	}
	async fn complete_pending(&self, request: AuthorizationCommit<'_>) -> Result<bool, String> {
		self.inner.complete_pending(request).await
	}
	async fn take_pending(
		&self,
		id: &str,
		session_digest: &str,
		oidc: bool,
		now: i64,
	) -> Result<Option<PendingRecord>, String> {
		self.inner.take_pending(id, session_digest, oidc, now).await
	}
	async fn put_code(&self, code: StoredCode) -> Result<(), String> {
		self.inner.put_code(code).await
	}
	async fn code(&self, digest: &str) -> Result<Option<StoredCode>, String> {
		self.inner.code(digest).await
	}
	async fn inspect_code_for_exchange(
		&self,
		request: CodeInspection<'_>,
	) -> Result<Option<StoredCode>, String> {
		self.inner.inspect_code_for_exchange(request).await
	}
	async fn redeem_code_and_store_token(
		&self,
		request: CodeRedemptionRequest<'_>,
	) -> Result<CodeRedemption, String> {
		self.inner.redeem_code_and_store_token(request).await
	}
	async fn redeem_code_and_store_tokens(
		&self,
		request: CodeRedemptionWithRefresh<'_>,
	) -> Result<CodeRedemption, String> {
		self.inner.redeem_code_and_store_tokens(request).await
	}
	async fn inspect_refresh_token(
		&self,
		digest: &str,
		client_id: &str,
		now: i64,
	) -> Result<RefreshInspection, String> {
		self.inner
			.inspect_refresh_token(digest, client_id, now)
			.await
	}
	async fn rotate_refresh_token(
		&self,
		request: RefreshRotationRequest<'_>,
	) -> Result<RefreshRotation, String> {
		self.inner.rotate_refresh_token(request).await
	}
	async fn revoke_refresh_family(&self, digest: &str, client_id: &str) -> Result<bool, String> {
		self.inner.revoke_refresh_family(digest, client_id).await
	}
	async fn put_token(&self, token: StoredToken) -> Result<(), String> {
		self.inner.put_token(token).await
	}
	async fn token(&self, digest: &str) -> Result<Option<StoredToken>, String> {
		self.inner.token(digest).await
	}
	async fn revoke_token(&self, digest: &str, client_id: &str) -> Result<(), String> {
		self.inner.revoke_token(digest, client_id).await
	}
	async fn revoke_user(&self, user_id: &str) -> Result<u64, String> {
		self.inner.revoke_user(user_id).await
	}
	async fn retire_user(&self, user_id: &str) -> Result<(), String> {
		self.inner.retire_user(user_id).await
	}
	async fn revoke_client(&self, client_id: &str) -> Result<u64, String> {
		self.inner.revoke_client(client_id).await
	}
}

#[rstest]
#[tokio::test]
async fn memory_cimd_grants_fail_closed_after_same_id_registration_and_policy_removal() {
	let store: Arc<dyn OAuthServerStore> = Arc::new(MemoryOAuthStore::new());
	cimd_grants_fail_closed_after_same_id_registration_and_policy_removal(store).await;
}

#[rstest]
#[tokio::test]
async fn memory_registered_grants_fail_closed_after_registration_removal_under_cimd() {
	// Arrange: register HTTPS client ID and issue a registered grant while CIMD is enabled.
	let wrapped = Arc::new(ClientHidingStore {
		inner: Arc::new(MemoryOAuthStore::new()),
		hide_client: std::sync::atomic::AtomicBool::new(false),
	});
	let server = mechanism_server(wrapped.clone(), true);
	server
		.register_resource("resource-a", AUDIENCE)
		.await
		.unwrap();
	server
		.register_client(overriding_registration())
		.await
		.unwrap();
	let registered_tokens = authorize_https_client(&server, false).await;

	// Act: remove the explicit registration while CIMD policy remains enabled.
	wrapped
		.hide_client
		.store(true, std::sync::atomic::Ordering::SeqCst);

	// Assert: old registered grant fails closed; newly authorized CIMD grant succeeds.
	assert!(
		server
			.token_info(&registered_tokens.access_token)
			.await
			.unwrap()
			.is_none()
	);
	assert_eq!(
		server
			.refresh(
				registered_tokens.refresh_token.as_deref().unwrap(),
				MECHANISM_CIMD_ID,
				None,
				None,
				None,
			)
			.await
			.unwrap_err(),
		OAuthError::InvalidGrant
	);
	let cimd_tokens = authorize_https_client(&server, true).await;
	assert!(
		server
			.token_info(&cimd_tokens.access_token)
			.await
			.unwrap()
			.is_some()
	);
}

#[cfg(feature = "database")]
mod postgres {
	use super::*;
	use crate::oauth2_server::PostgresOAuthStore;
	use reinhardt_db::backends::DatabaseConnection;
	use reinhardt_db::migrations::DatabaseMigrationExecutor;
	use sqlx::PgPool;
	use testcontainers::{ContainerAsync, ImageExt, runners::AsyncRunner};
	use testcontainers_modules::postgres::Postgres;

	/// A migrated database with two store instances, like two server nodes.
	struct Database {
		_container: ContainerAsync<Postgres>,
		first: PostgresOAuthStore,
		second: PostgresOAuthStore,
	}

	#[rstest::fixture]
	async fn database() -> Database {
		let container = Postgres::default()
			.with_tag("17-alpine")
			.start()
			.await
			.expect("PostgreSQL container");
		let port = container.get_host_port_ipv4(5432).await.unwrap();
		let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
		let connection = DatabaseConnection::connect_postgres(&url).await.unwrap();
		DatabaseMigrationExecutor::new(connection)
			.apply_migrations(&PostgresOAuthStore::migrations())
			.await
			.unwrap();
		Database {
			_container: container,
			first: PostgresOAuthStore::new(PgPool::connect(&url).await.unwrap()),
			second: PostgresOAuthStore::new(PgPool::connect(&url).await.unwrap()),
		}
	}

	#[rstest]
	#[tokio::test]
	async fn postgres_listing_summarizes_live_grants(#[future] database: Database) {
		listing_summarizes_live_grants(&database.await.first).await;
	}

	#[rstest]
	#[tokio::test]
	async fn postgres_revocation_ends_only_the_pair(#[future] database: Database) {
		revocation_ends_only_the_pair(&database.await.first).await;
	}

	#[rstest]
	#[tokio::test]
	async fn postgres_client_revocation_invalidates_unredeemed_codes(#[future] database: Database) {
		client_revocation_invalidates_unredeemed_codes(&database.await.first).await;
	}

	#[rstest]
	#[tokio::test]
	async fn postgres_expired_family_with_live_access_token_preserves_client_name_and_ordering(
		#[future] database: Database,
	) {
		let database = database.await;
		expired_family_with_live_access_token_preserves_client_name_and_ordering(&database.first)
			.await;

		// Purging at NOW must retain the expired families that still have live access tokens
		// so `authorized_clients` keeps ranking by the original approval timestamp.
		database.first.purge_expired(NOW).await.unwrap();
		let listed_after_purge = database.first.authorized_clients(USER, NOW).await.unwrap();
		assert_eq!(
			listed_after_purge,
			vec![
				AuthorizedClient {
					client_id: CLIENT.into(),
					client_name: Some("Fresh Name".into()),
					first_authorized_at: 10,
					last_refreshed_at: None,
				},
				AuthorizedClient {
					client_id: OTHER_CLIENT.into(),
					client_name: Some("New Name".into()),
					first_authorized_at: 40,
					last_refreshed_at: None,
				},
			]
		);
	}

	#[rstest]
	#[tokio::test]
	async fn postgres_idle_expired_family_is_excluded_from_authorized_clients(
		#[future] database: Database,
	) {
		idle_expired_family_is_excluded_from_authorized_clients(&database.await.first).await;
	}

	#[rstest]
	#[tokio::test]
	async fn postgres_in_flight_begin_authorization_is_fenced_against_revoke_client(
		#[future] database: Database,
	) {
		let database = database.await;
		in_flight_begin_authorization_is_fenced_against_revoke_client(
			Arc::new(database.first.clone()),
			Arc::new(database.second.clone()),
		)
		.await;
	}

	#[rstest]
	#[tokio::test]
	async fn postgres_cimd_grants_fail_closed_after_same_id_registration_and_policy_removal(
		#[future] database: Database,
	) {
		let database = database.await;
		cimd_grants_fail_closed_after_same_id_registration_and_policy_removal(Arc::new(
			database.first.clone(),
		))
		.await;
	}

	#[rstest]
	#[tokio::test]
	async fn postgres_registered_grants_fail_closed_after_registration_removal_under_cimd(
		#[future] database: Database,
	) {
		// Arrange: register HTTPS client ID and issue a registered grant while CIMD is enabled.
		let database = database.await;
		let server = mechanism_server(Arc::new(database.first.clone()), true);
		server
			.register_resource("resource-a", AUDIENCE)
			.await
			.unwrap();
		server
			.register_client(overriding_registration())
			.await
			.unwrap();
		let registered_tokens = authorize_https_client(&server, false).await;

		// Act: delete the registered client row in PostgreSQL while CIMD remains enabled.
		sqlx::query("DELETE FROM oauth_server_clients WHERE client_id = $1")
			.bind(MECHANISM_CIMD_ID)
			.execute(database.first.pool())
			.await
			.unwrap();

		// Assert: old registered grant fails closed; newly authorized CIMD grant succeeds.
		assert!(
			server
				.token_info(&registered_tokens.access_token)
				.await
				.unwrap()
				.is_none()
		);
		assert_eq!(
			server
				.refresh(
					registered_tokens.refresh_token.as_deref().unwrap(),
					MECHANISM_CIMD_ID,
					None,
					None,
					None,
				)
				.await
				.unwrap_err(),
			OAuthError::InvalidGrant
		);
		let cimd_tokens = authorize_https_client(&server, true).await;
		assert!(
			server
				.token_info(&cimd_tokens.access_token)
				.await
				.unwrap()
				.is_some()
		);
	}

	#[rstest]
	#[tokio::test]
	async fn postgres_client_revocation_deletes_pending_authorizations(
		#[future] database: Database,
	) {
		// Arrange: a pending authorization stored by a server on this database.
		let database = database.await;
		let store = Arc::new(database.first.clone());
		let server = OAuthServer::for_development(
			config(),
			store.clone(),
			Arc::new(SimpleUserRepository),
			Arc::new(AllowAll),
		)
		.unwrap();
		server
			.register_resource("resource-a", AUDIENCE)
			.await
			.unwrap();
		server
			.register_client(client(ClientKind::Public))
			.await
			.unwrap();
		let pending = server
			.begin_authorization(request(REDIRECT), "session")
			.await
			.unwrap();

		// Act
		database.second.revoke_client(CLIENT).await.unwrap();

		// Assert
		assert!(store.pending(&pending.id).await.unwrap().is_none());
	}

	#[rstest]
	#[tokio::test]
	async fn concurrent_refresh_does_not_survive_revocation(#[future] database: Database) {
		// Arrange: eight families, each refreshed on one node while the pair is revoked
		// on the other, so both orders of the race are exercised.
		let database = database.await;
		let grants: Vec<Grant> = ["r0", "r1", "r2", "r3", "r4", "r5", "r6", "r7"]
			.into_iter()
			.map(|id| Grant::new(id, CLIENT, USER))
			.collect();
		for grant in &grants {
			grant.start_family(&database.first).await;
		}
		let mut racers = tokio::task::JoinSet::new();
		for grant in grants {
			let store = database.first.clone();
			racers.spawn(async move { grant.rotate(&store, 1, 20).await });
		}
		let revoker = database.second.clone();
		let revocation =
			tokio::spawn(async move { revoker.revoke_authorization(USER, CLIENT).await });

		// Act
		while let Some(outcome) = racers.join_next().await {
			let outcome = outcome.unwrap();
			assert!(matches!(
				outcome,
				RefreshRotation::Rotated | RefreshRotation::Invalid
			));
		}
		revocation.await.unwrap().unwrap();

		// Assert: every access token of the pair is revoked, whichever side won.
		let live: i64 = sqlx::query_scalar(
			"SELECT count(*) FROM oauth_server_tokens WHERE user_id = $1 AND NOT revoked",
		)
		.bind(USER)
		.fetch_one(database.first.pool())
		.await
		.unwrap();
		assert_eq!(live, 0);
		assert!(
			database
				.first
				.authorized_clients(USER, NOW)
				.await
				.unwrap()
				.is_empty()
		);
	}
}
