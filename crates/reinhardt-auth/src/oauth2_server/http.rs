//! Routable HTTP endpoints for the OAuth server.

use super::protocol::{
	AuthorizationFailure, AuthorizationRequest, DEVICE_CODE_GRANT, OAuthError, OAuthServer,
	PendingAuthorization, TokenPrincipal,
};
use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use hyper::{Method, StatusCode};
use reinhardt_http::{Handler, Request, Response};
use serde_json::json;
use std::{collections::HashMap, sync::Arc};
use url::form_urlencoded;

/// Browser-session binding inserted into the request by host middleware.
#[derive(Clone, Debug)]
pub struct OAuthBrowserSession(pub String);

/// Host-owned login and consent presentation for a validated pending request.
#[async_trait]
pub trait OAuthConsentPresenter: Send + Sync {
	/// Present a pending request without approving it automatically.
	async fn present(
		&self,
		request: Request,
		pending: PendingAuthorization,
	) -> reinhardt_core::exception::Result<Response>;
	/// Present an authorization error that cannot be redirected to the client, such as
	/// an unknown client, a mismatched redirect URI, or a refused client metadata
	/// document (`failure.rejection`). The client never sees this page.
	///
	/// The default answers with the OAuth error as JSON.
	async fn present_error(
		&self,
		request: Request,
		failure: AuthorizationFailure,
	) -> reinhardt_core::exception::Result<Response> {
		let _ = request;
		Ok(oauth_error(
			failure.error,
			authorization_error_status(failure.error),
		))
	}
}

/// An OAuth endpoint to mount at the URL advertised in metadata.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub enum OAuthEndpoint {
	/// Browser authorization request.
	Authorization,
	/// Access-token issuance.
	Token,
	/// Client-owned token revocation.
	Revocation,
	/// Resource-server token introspection.
	Introspection,
	/// Authorization-server metadata.
	Metadata,
	/// RFC 8628 device authorization endpoint (POST, form-encoded, no CORS).
	///
	/// Answers HTTP 400 `invalid_request` while the server configuration has no
	/// `device_authorization` settings, so the grant stays off unless enabled.
	DeviceAuthorization,
}

/// Reinhardt HTTP handler for one OAuth protocol endpoint.
pub struct OAuthHandler {
	/// Endpoint implemented by this handler.
	pub endpoint: OAuthEndpoint,
	server: Arc<OAuthServer>,
	presenter: Option<Arc<dyn OAuthConsentPresenter>>,
}
impl OAuthHandler {
	/// Create a handler for token, revocation, introspection, or metadata.
	pub fn new(server: Arc<OAuthServer>, endpoint: OAuthEndpoint) -> Self {
		Self {
			server,
			endpoint,
			presenter: None,
		}
	}
	/// Create an authorization handler with a host-owned login/consent presenter.
	pub fn authorization(
		server: Arc<OAuthServer>,
		presenter: Arc<dyn OAuthConsentPresenter>,
	) -> Self {
		Self {
			server,
			endpoint: OAuthEndpoint::Authorization,
			presenter: Some(presenter),
		}
	}
	async fn authorization_request(
		&self,
		request: Request,
	) -> reinhardt_core::exception::Result<Response> {
		if request.method != Method::GET {
			return Ok(method_not_allowed("GET"));
		}
		let Some(browser_session) = request.extensions.get::<OAuthBrowserSession>() else {
			return Ok(oauth_error(
				OAuthError::ServerError,
				StatusCode::INTERNAL_SERVER_ERROR,
			));
		};
		let Some(presenter) = &self.presenter else {
			return Ok(oauth_error(
				OAuthError::ServerError,
				StatusCode::INTERNAL_SERVER_ERROR,
			));
		};
		let params = match parse_params(request.uri.query().unwrap_or_default().as_bytes()) {
			Ok(p) => p,
			Err(e) => return Ok(oauth_error(e, StatusCode::BAD_REQUEST)),
		};
		let get = |name: &str| params.get(name).cloned().unwrap_or_default();
		let input = AuthorizationRequest {
			client_id: get("client_id"),
			redirect_uri: get("redirect_uri"),
			response_type: get("response_type"),
			code_challenge: get("code_challenge"),
			code_challenge_method: get("code_challenge_method"),
			scope: params.get("scope").cloned(),
			resource: params.get("resource").cloned(),
			state: params.get("state").cloned(),
		};
		let binding = browser_session.0.clone();
		match self
			.server
			.begin_authorization_detailed(input.clone(), &binding)
			.await
		{
			Ok(pending) => presenter.present(request, pending).await.map(no_store),
			Err(failure) => {
				let location = match failure.redirect.clone() {
					Some(location) => Some(location),
					None if failure.rejection.is_none() => {
						self.server
							.authorization_error_redirect(
								&input.client_id,
								&input.redirect_uri,
								input.state.as_deref(),
								failure.error,
							)
							.await
					}
					None => None,
				};
				if let Some(location) = location {
					Ok(redirect(&location))
				} else {
					if let Some(rejection) = failure.rejection {
						tracing::info!(
							client_id = %input.client_id,
							%rejection,
							"refused client metadata document"
						);
					}
					presenter
						.present_error(request, failure)
						.await
						.map(no_store)
				}
			}
		}
	}
	async fn token_request(&self, request: Request) -> Response {
		if request.method != Method::POST {
			return self
				.registered_origin(method_not_allowed("POST"), &request)
				.await;
		}
		let params = match form_params(&request) {
			Ok(p) => p,
			Err(e) => {
				return self
					.registered_origin(oauth_error(e, StatusCode::BAD_REQUEST), &request)
					.await;
			}
		};
		let credentials = match client_auth(&request, &params) {
			Ok(v) => v,
			Err(e) => {
				return self
					.registered_origin(oauth_error(e, error_status(e)), &request)
					.await;
			}
		};
		let (client_id, secret) = credentials;
		let cors_origin = match self.cors_origin(&request, &client_id).await {
			Ok(origin) => origin,
			Err(error) => return oauth_error(error, error_status(error)),
		};
		let response = match params.get("grant_type").map(String::as_str) {
			Some("authorization_code")
				if !["code", "redirect_uri", "code_verifier"]
					.iter()
					.all(|key| params.get(*key).is_some_and(|v| !v.is_empty())) =>
			{
				Err(OAuthError::InvalidRequest)
			}
			Some("authorization_code") => {
				self.server
					.exchange_code(
						params.get("code").map(String::as_str).unwrap_or_default(),
						&client_id,
						secret.as_deref(),
						params
							.get("redirect_uri")
							.map(String::as_str)
							.unwrap_or_default(),
						params
							.get("code_verifier")
							.map(String::as_str)
							.unwrap_or_default(),
						params.get("resource").map(String::as_str),
					)
					.await
			}
			Some(DEVICE_CODE_GRANT) if self.server.config().device_authorization.is_none() => {
				Err(OAuthError::UnsupportedGrantType)
			}
			Some(DEVICE_CODE_GRANT) => match params.get("device_code").filter(|v| !v.is_empty()) {
				Some(device_code) => {
					self.server
						.exchange_device_code(device_code, &client_id, secret.as_deref())
						.await
				}
				None => Err(OAuthError::InvalidRequest),
			},
			Some("client_credentials") => match secret.as_deref() {
				Some(secret) => {
					self.server
						.client_credentials(
							&client_id,
							secret,
							params.get("scope").map(String::as_str),
							params.get("resource").map(String::as_str),
						)
						.await
				}
				None => Err(OAuthError::InvalidClient),
			},
			Some("refresh_token") => match params.get("refresh_token") {
				Some(refresh_token) if !refresh_token.is_empty() => {
					self.server
						.refresh(
							refresh_token,
							&client_id,
							secret.as_deref(),
							params.get("scope").map(String::as_str),
							params.get("resource").map(String::as_str),
						)
						.await
				}
				_ => Err(OAuthError::InvalidRequest),
			},
			None => Err(OAuthError::InvalidRequest),
			Some(_) => Err(OAuthError::UnsupportedGrantType),
		};
		let response = match response {
			Ok(token) => json_response(StatusCode::OK, json!(token)),
			Err(error) => oauth_error(error, error_status(error)),
		};
		apply_cors(response, cors_origin.as_deref())
	}
	async fn device_authorization_request(&self, request: Request) -> Response {
		if request.method != Method::POST {
			return method_not_allowed("POST");
		}
		if self.server.config().device_authorization.is_none() {
			return oauth_error(OAuthError::InvalidRequest, StatusCode::BAD_REQUEST);
		}
		let params = match form_params(&request) {
			Ok(p) => p,
			Err(e) => return oauth_error(e, StatusCode::BAD_REQUEST),
		};
		let (client_id, secret) = match client_auth(&request, &params) {
			Ok(v) => v,
			Err(e) => return oauth_error(e, error_status(e)),
		};
		match self
			.server
			.begin_device_authorization(
				&client_id,
				secret.as_deref(),
				params.get("scope").map(String::as_str),
				params.get("resource").map(String::as_str),
			)
			.await
		{
			Ok(issued) => json_response(StatusCode::OK, json!(issued)),
			Err(error) => oauth_error(error, error_status(error)),
		}
	}
	async fn revocation_request(&self, request: Request) -> Response {
		if request.method != Method::POST {
			return self
				.registered_origin(method_not_allowed("POST"), &request)
				.await;
		}
		let params = match form_params(&request) {
			Ok(p) => p,
			Err(e) => {
				return self
					.registered_origin(oauth_error(e, StatusCode::BAD_REQUEST), &request)
					.await;
			}
		};
		let (client_id, secret) = match client_auth(&request, &params) {
			Ok(v) => v,
			Err(e) => {
				return self
					.registered_origin(oauth_error(e, error_status(e)), &request)
					.await;
			}
		};
		let token = params.get("token").map(String::as_str).unwrap_or_default();
		if token.is_empty() {
			return self
				.cors(
					oauth_error(OAuthError::InvalidRequest, StatusCode::BAD_REQUEST),
					&request,
					&client_id,
				)
				.await;
		}
		let cors_origin = match self.cors_origin(&request, &client_id).await {
			Ok(origin) => origin,
			Err(error) => return oauth_error(error, error_status(error)),
		};
		let response = match self
			.server
			.revoke_with_hint(
				token,
				&client_id,
				secret.as_deref(),
				params.get("token_type_hint").map(String::as_str),
			)
			.await
		{
			Ok(()) => no_store(Response::new(StatusCode::OK)),
			Err(error) => oauth_error(error, error_status(error)),
		};
		apply_cors(response, cors_origin.as_deref())
	}
	async fn introspection_request(&self, request: Request) -> Response {
		if request.method != Method::POST {
			return method_not_allowed("POST");
		}
		let params = match form_params(&request) {
			Ok(p) => p,
			Err(e) => return oauth_error(e, StatusCode::BAD_REQUEST),
		};
		if params.contains_key("client_id") || params.contains_key("client_secret") {
			return oauth_error(OAuthError::InvalidClient, StatusCode::UNAUTHORIZED);
		}
		let (resource_id, secret) = match basic_auth(&request) {
			Some(v) => v,
			None => return oauth_error(OAuthError::InvalidClient, StatusCode::UNAUTHORIZED),
		};
		let token = params.get("token").map(String::as_str).unwrap_or_default();
		if token.is_empty() {
			return oauth_error(OAuthError::InvalidRequest, StatusCode::BAD_REQUEST);
		}
		match self.server.introspect(token, &resource_id, &secret).await {
			Ok(Some(info)) => {
				let (sub, kind) = match info.principal {
					TokenPrincipal::User(id) => (id, "user"),
					TokenPrincipal::Client(id) => (id, "client"),
				};
				let mut body = json!({"active":true,"client_id":info.client_id,"sub":sub,"token_principal":kind,"scope":info.scopes.join(" "),"aud":info.audience,"iss":self.server.config().issuer,"iat":info.issued_at,"exp":info.expires_at,"token_type":"Bearer"});
				// RFC 7662 section 2.2 permits extension members; omit the name when unknown.
				if let Some(name) = info.client_name {
					body["client_name"] = json!(name);
				}
				json_response(StatusCode::OK, body)
			}
			Ok(None) => json_response(StatusCode::OK, json!({"active":false})),
			Err(error) => oauth_error(
				error,
				if error == OAuthError::InvalidClient {
					StatusCode::UNAUTHORIZED
				} else {
					StatusCode::INTERNAL_SERVER_ERROR
				},
			),
		}
	}
	async fn metadata_request(&self, request: Request) -> Response {
		if request.method != Method::GET {
			return method_not_allowed("GET");
		}
		let c = self.server.config();
		let mut grant_types = vec!["authorization_code", "client_credentials"];
		if c.refresh_tokens.is_some()
			|| c.metadata_document_clients
				.as_ref()
				.is_some_and(|policy| policy.refresh_tokens.is_some())
		{
			grant_types.push("refresh_token");
		}
		if c.device_authorization.is_some() {
			grant_types.push(DEVICE_CODE_GRANT);
		}
		let mut metadata = json!({"issuer":c.issuer,"authorization_endpoint":c.authorization_endpoint,"token_endpoint":c.token_endpoint,"revocation_endpoint":c.revocation_endpoint,"introspection_endpoint":c.introspection_endpoint,"response_types_supported":["code"],"grant_types_supported":grant_types,"token_endpoint_auth_methods_supported":["client_secret_basic","none"],"revocation_endpoint_auth_methods_supported":["client_secret_basic","none"],"introspection_endpoint_auth_methods_supported":["client_secret_basic"],"code_challenge_methods_supported":["S256"],"authorization_response_iss_parameter_supported":true});
		if let Some(device) = &c.device_authorization {
			metadata["device_authorization_endpoint"] = json!(device.endpoint);
		}
		if c.metadata_document_clients.is_some() {
			metadata["client_id_metadata_document_supported"] = json!(true);
		}
		let response = json_response(StatusCode::OK, metadata);
		self.registered_origin(response, &request).await
	}
	async fn registered_origin(&self, response: Response, request: &Request) -> Response {
		let Some(origin) = request.headers.get("origin").and_then(|h| h.to_str().ok()) else {
			return response;
		};
		if self.server.allows_origin(origin).await.unwrap_or(false) {
			response
				.with_header("Access-Control-Allow-Origin", origin)
				.with_header("Vary", "Origin")
		} else {
			response
		}
	}
	async fn preflight(&self, request: &Request) -> Response {
		let response = self
			.registered_origin(no_store(Response::new(StatusCode::NO_CONTENT)), request)
			.await;
		if response.headers.contains_key("Access-Control-Allow-Origin") {
			let methods = match self.endpoint {
				OAuthEndpoint::Token | OAuthEndpoint::Revocation => "POST, OPTIONS",
				OAuthEndpoint::Metadata => "GET, OPTIONS",
				OAuthEndpoint::Authorization => return method_not_allowed("GET"),
				OAuthEndpoint::Introspection | OAuthEndpoint::DeviceAuthorization => {
					return method_not_allowed("POST");
				}
			};
			response
				.with_header("Access-Control-Allow-Methods", methods)
				.with_header(
					"Access-Control-Allow-Headers",
					"Content-Type, Authorization",
				)
				.with_header("Access-Control-Max-Age", "600")
		} else {
			no_store(Response::new(StatusCode::FORBIDDEN))
		}
	}
	async fn cors_origin(
		&self,
		request: &Request,
		client_id: &str,
	) -> Result<Option<String>, OAuthError> {
		let Some(origin) = request.headers.get("origin").and_then(|h| h.to_str().ok()) else {
			return Ok(None);
		};
		let Some(client) = self.server.client(client_id).await? else {
			return Ok(None);
		};
		if client.kind == super::store::ClientKind::Public
			&& client.browser_origins.iter().any(|o| o == origin)
		{
			Ok(Some(origin.to_owned()))
		} else {
			Ok(None)
		}
	}
	async fn cors(&self, response: Response, request: &Request, client_id: &str) -> Response {
		let origin = self.cors_origin(request, client_id).await.unwrap_or(None);
		apply_cors(response, origin.as_deref())
	}
}
#[async_trait]
impl Handler for OAuthHandler {
	async fn handle(&self, request: Request) -> reinhardt_core::exception::Result<Response> {
		if self.server.is_production() && !request.is_secure() {
			return Ok(no_store(Response::new(StatusCode::BAD_REQUEST)));
		}
		let client_ip = request.get_client_ip();
		if self.server.is_production() && client_ip.is_none() {
			return Ok(no_store(Response::new(StatusCode::BAD_REQUEST)));
		}
		let key = format!(
			"{:?}:{}",
			self.endpoint,
			client_ip.map_or_else(|| "unknown".to_owned(), |ip| ip.to_string())
		);
		if !self.server.allow(&key).await {
			let response = no_store(Response::new(StatusCode::TOO_MANY_REQUESTS));
			return Ok(
				if matches!(
					self.endpoint,
					OAuthEndpoint::Token | OAuthEndpoint::Revocation | OAuthEndpoint::Metadata
				) {
					self.registered_origin(response, &request).await
				} else {
					response
				},
			);
		}
		if request.method == Method::OPTIONS
			&& matches!(
				self.endpoint,
				OAuthEndpoint::Token | OAuthEndpoint::Revocation | OAuthEndpoint::Metadata
			) {
			return Ok(self.preflight(&request).await);
		}
		Ok(match self.endpoint {
			OAuthEndpoint::Authorization => return self.authorization_request(request).await,
			OAuthEndpoint::DeviceAuthorization => self.device_authorization_request(request).await,
			OAuthEndpoint::Token => self.token_request(request).await,
			OAuthEndpoint::Revocation => self.revocation_request(request).await,
			OAuthEndpoint::Introspection => self.introspection_request(request).await,
			OAuthEndpoint::Metadata => self.metadata_request(request).await,
		})
	}
}
fn apply_cors(response: Response, origin: Option<&str>) -> Response {
	match origin {
		Some(origin) => response
			.with_header("Access-Control-Allow-Origin", origin)
			.with_header("Vary", "Origin"),
		None => response,
	}
}
fn error_status(error: OAuthError) -> StatusCode {
	match error {
		OAuthError::InvalidClient => StatusCode::UNAUTHORIZED,
		OAuthError::ServerError => StatusCode::INTERNAL_SERVER_ERROR,
		_ => StatusCode::BAD_REQUEST,
	}
}

fn parse_params(bytes: &[u8]) -> Result<HashMap<String, String>, OAuthError> {
	let input = std::str::from_utf8(bytes).map_err(|_| OAuthError::InvalidRequest)?;
	let mut out = HashMap::new();
	for (key, value) in form_urlencoded::parse(input.as_bytes()) {
		if out.insert(key.into_owned(), value.into_owned()).is_some() {
			return Err(OAuthError::InvalidRequest);
		}
	}
	Ok(out)
}
fn form_params(request: &Request) -> Result<HashMap<String, String>, OAuthError> {
	if !request
		.headers
		.get("content-type")
		.and_then(|h| h.to_str().ok())
		.is_some_and(|v| {
			v.split(';').next().is_some_and(|mime| {
				mime.trim()
					.eq_ignore_ascii_case("application/x-www-form-urlencoded")
			})
		}) {
		return Err(OAuthError::InvalidRequest);
	}
	if request.body().len() > 16384 {
		return Err(OAuthError::InvalidRequest);
	}
	parse_params(request.body())
}
fn basic_auth(request: &Request) -> Option<(String, String)> {
	let header = request.headers.get("authorization")?.to_str().ok()?;
	let (scheme, value) = header.split_once(' ')?;
	if !scheme.eq_ignore_ascii_case("Basic") {
		return None;
	}
	let raw = STANDARD.decode(value).ok()?;
	let raw = std::str::from_utf8(&raw).ok()?;
	let (id, secret) = raw.split_once(':')?;
	let decode = |v: &str| {
		form_urlencoded::parse(format!("v={v}").as_bytes())
			.next()
			.map(|(_, v)| v.into_owned())
	};
	Some((decode(id)?, decode(secret)?))
}
fn client_auth(
	request: &Request,
	params: &HashMap<String, String>,
) -> Result<(String, Option<String>), OAuthError> {
	if request.headers.contains_key("authorization") {
		if params.contains_key("client_id") || params.contains_key("client_secret") {
			return Err(OAuthError::InvalidRequest);
		}
		let (id, secret) = basic_auth(request).ok_or(OAuthError::InvalidClient)?;
		Ok((id, Some(secret)))
	} else {
		if params.contains_key("client_secret") {
			return Err(OAuthError::InvalidClient);
		}
		Ok((
			params
				.get("client_id")
				.cloned()
				.ok_or(OAuthError::InvalidClient)?,
			None,
		))
	}
}
fn no_store(response: Response) -> Response {
	response
		.with_header("Cache-Control", "no-store")
		.with_header("Pragma", "no-cache")
}
fn json_response(status: StatusCode, value: serde_json::Value) -> Response {
	no_store(
		Response::new(status)
			.with_json(&value)
			.expect("serializing a JSON value cannot fail"),
	)
}
fn authorization_error_status(error: OAuthError) -> StatusCode {
	if error == OAuthError::ServerError {
		StatusCode::INTERNAL_SERVER_ERROR
	} else {
		StatusCode::BAD_REQUEST
	}
}
fn oauth_error(error: OAuthError, status: StatusCode) -> Response {
	let response = json_response(status, json!({"error":error.as_str()}));
	if error == OAuthError::InvalidClient {
		response.with_header("WWW-Authenticate", "Basic realm=\"oauth\"")
	} else {
		response
	}
}
fn redirect(location: &str) -> Response {
	no_store(Response::new(StatusCode::FOUND).with_header("Location", location))
}
fn method_not_allowed(allowed: &'static str) -> Response {
	no_store(Response::new(StatusCode::METHOD_NOT_ALLOWED).with_header("Allow", allowed))
}

#[cfg(test)]
mod status_tests {
	use super::*;
	use rstest::rstest;

	#[rstest]
	#[case(OAuthError::InvalidRequest, StatusCode::BAD_REQUEST)]
	#[case(OAuthError::InvalidClient, StatusCode::UNAUTHORIZED)]
	#[case(OAuthError::ServerError, StatusCode::INTERNAL_SERVER_ERROR)]
	#[case(OAuthError::AuthorizationPending, StatusCode::BAD_REQUEST)]
	#[case(OAuthError::SlowDown, StatusCode::BAD_REQUEST)]
	#[case(OAuthError::ExpiredToken, StatusCode::BAD_REQUEST)]
	fn oauth_errors_use_their_http_status(#[case] error: OAuthError, #[case] expected: StatusCode) {
		assert_eq!(error_status(error), expected);
	}
}
