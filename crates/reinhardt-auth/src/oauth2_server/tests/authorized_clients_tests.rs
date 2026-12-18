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
