//! Coverage for what consent screens and resource servers learn about a client:
//! `localhost` loopback redirects, the recorded client name, and consent information.

use super::*;
use bytes::Bytes;
use hyper::{Method, StatusCode};
use reinhardt_http::{Handler, Request};
use std::time::Duration;

const CLIENT_NAME: &str = "Example MCP Client";
const LOCALHOST_REDIRECT: &str = "http://localhost:3000/callback";

/// A public client named `CLIENT_NAME` whose only loopback redirect uses `localhost`.
fn named_client() -> ClientRegistration {
	let mut registration = client(ClientKind::Public);
	registration.client_name = Some(CLIENT_NAME.into());
	registration.refresh_token = true;
	registration.redirect_uris = vec![
		"https://client.example/callback".into(),
		LOCALHOST_REDIRECT.into(),
	];
	registration
}

async fn named_server() -> (Arc<OAuthServer>, Arc<MemoryOAuthStore>) {
	let mut config = config();
	config.refresh_tokens = Some(
		RefreshTokenPolicy::new(Duration::from_secs(3600), Duration::from_secs(7200)).unwrap(),
	);
	let store = Arc::new(MemoryOAuthStore::new());
	let server = Arc::new(
		OAuthServer::for_development(
			config,
			store.clone(),
			Arc::new(SimpleUserRepository),
			Arc::new(AllowAll),
		)
		.unwrap(),
	);
	server
		.register_resource("resource-a", "https://api.example")
		.await
		.unwrap();
	server.register_client(named_client()).await.unwrap();
	(server, store)
}

/// Approve `redirect` for `user-a` and return the authorization code.
async fn approved_code(server: &OAuthServer, redirect: &str) -> String {
	let pending = server
		.begin_authorization(request(redirect), "session")
		.await
		.unwrap();
	let location = server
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
	url::Url::parse(&location)
		.unwrap()
		.query_pairs()
		.find(|(key, _)| key == "code")
		.unwrap()
		.1
		.into_owned()
}

#[rstest]
#[case::other_port("http://localhost:49152/callback", true)]
#[case::registered_port("http://localhost:3000/callback", true)]
#[case::omitted_port("http://localhost/callback", false)]
#[case::other_path("http://localhost:49152/other", false)]
#[case::added_query("http://localhost:49152/callback?x=1", false)]
#[case::ip_literal_is_another_host("http://127.0.0.1:49152/callback", false)]
#[case::https_is_not_loopback("https://localhost:49152/callback", false)]
#[tokio::test]
async fn localhost_loopback_redirect_varies_only_its_port(
	#[case] redirect: &str,
	#[case] accepted: bool,
) {
	// Arrange
	let (server, _) = named_server().await;

	// Act
	let result = server
		.begin_authorization(request(redirect), "session")
		.await;

	// Assert
	assert_eq!(result.is_ok(), accepted, "{redirect}");
}

#[rstest]
#[case::empty("")]
#[case::blank("   ")]
#[case::control_character("Example\u{7}Client")]
#[case::newline("Example\nClient")]
#[case::too_long(&"n".repeat(201))]
#[tokio::test]
async fn registration_rejects_unsafe_client_names(#[case] name: &str) {
	// Arrange
	let server = server();
	server
		.register_resource("resource-a", "https://api.example")
		.await
		.unwrap();
	let mut registration = client(ClientKind::Public);
	registration.client_name = Some(name.into());

	// Act
	let result = server.register_client(registration).await;

	// Assert
	assert_eq!(result.unwrap_err(), OAuthError::InvalidRequest);
}

#[rstest]
#[tokio::test]
async fn registration_accepts_a_client_name_of_the_maximum_length() {
	// Arrange
	let server = server();
	server
		.register_resource("resource-a", "https://api.example")
		.await
		.unwrap();
	let mut registration = client(ClientKind::Public);
	registration.client_name = Some("n".repeat(200));

	// Act
	let result = server.register_client(registration).await;

	// Assert
	assert!(result.is_ok());
	assert_eq!(
		server
			.client("client-a")
			.await
			.unwrap()
			.unwrap()
			.client_name
			.unwrap()
			.chars()
			.count(),
		200
	);
}

#[rstest]
#[case::localhost(LOCALHOST_REDIRECT, true)]
#[case::https("https://client.example/callback", false)]
#[tokio::test]
async fn pending_authorization_describes_the_client_for_consent(
	#[case] redirect: &str,
	#[case] loopback: bool,
) {
	// Arrange
	let (server, _) = named_server().await;

	// Act
	let pending = server
		.begin_authorization(request(redirect), "session")
		.await
		.unwrap();

	// Assert
	assert_eq!(pending.client_name.as_deref(), Some(CLIENT_NAME));
	assert!(!pending.metadata_document_client);
	assert_eq!(pending.loopback_redirect, loopback);
}

#[rstest]
#[tokio::test]
async fn tokens_keep_the_client_name_approved_by_the_user() {
	// Arrange: approve while the client is named, then rename it.
	let (server, store) = named_server().await;
	let code = approved_code(&server, LOCALHOST_REDIRECT).await;
	let mut renamed = store.client("client-a").await.unwrap().unwrap();
	renamed.client_name = Some("Renamed Client".into());
	store.put_client(renamed).await.unwrap();

	// Act
	let first = server
		.exchange_code(
			&code,
			"client-a",
			None,
			LOCALHOST_REDIRECT,
			verifier(),
			Some("https://api.example"),
		)
		.await
		.unwrap();
	let refreshed = server
		.refresh(
			first.refresh_token.as_deref().unwrap(),
			"client-a",
			None,
			None,
			None,
		)
		.await
		.unwrap();

	// Assert: both the code's token and the family's later token carry the approved name.
	for token in [&first.access_token, &refreshed.access_token] {
		let info = server.token_info(token).await.unwrap().unwrap();
		assert_eq!(info.client_name.as_deref(), Some(CLIENT_NAME));
	}
}

#[rstest]
#[tokio::test]
async fn client_credentials_tokens_carry_the_registered_client_name() {
	// Arrange
	let server = server();
	server
		.register_resource("resource-a", "https://api.example")
		.await
		.unwrap();
	let mut registration = client(ClientKind::Confidential);
	registration.client_name = Some("Billing Worker".into());
	let secret = server.register_client(registration).await.unwrap().unwrap();

	// Act
	let issued = server
		.client_credentials("client-a", &secret, None, None)
		.await
		.unwrap();

	// Assert
	let info = server
		.token_info(&issued.access_token)
		.await
		.unwrap()
		.unwrap();
	assert_eq!(info.client_name.as_deref(), Some("Billing Worker"));
}

/// Introspect `token` through the mounted handler with the resource server's credential.
async fn introspect(server: &Arc<OAuthServer>, secret: &str, token: &str) -> serde_json::Value {
	use base64::Engine as _;
	let credential =
		base64::engine::general_purpose::STANDARD.encode(format!("resource-a:{secret}"));
	let response = OAuthHandler::new(server.clone(), OAuthEndpoint::Introspection)
		.handle(
			Request::builder()
				.method(Method::POST)
				.uri("/oauth/introspect")
				.header("authorization", format!("Basic {credential}"))
				.header("content-type", "application/x-www-form-urlencoded")
				.body(Bytes::from(format!("token={token}")))
				.build()
				.unwrap(),
		)
		.await
		.unwrap();
	assert_eq!(response.status, StatusCode::OK);
	serde_json::from_slice(&response.body).unwrap()
}

#[rstest]
#[case::named(Some("Billing Worker"))]
#[case::unnamed(None)]
#[tokio::test]
async fn introspection_reports_the_client_name_only_when_known(#[case] name: Option<&str>) {
	// Arrange
	let server = Arc::new(server());
	let resource_secret = server
		.register_resource("resource-a", "https://api.example")
		.await
		.unwrap();
	let mut registration = client(ClientKind::Confidential);
	registration.client_name = name.map(str::to_owned);
	let secret = server.register_client(registration).await.unwrap().unwrap();
	let issued = server
		.client_credentials("client-a", &secret, None, None)
		.await
		.unwrap();

	// Act
	let body = introspect(&server, &resource_secret, &issued.access_token).await;

	// Assert
	assert_eq!(body["active"], true);
	assert_eq!(body["aud"], "https://api.example");
	match name {
		Some(name) => assert_eq!(body["client_name"], name),
		None => assert!(body.get("client_name").is_none()),
	}
}
