# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.4.0-alpha.24](https://github.com/kent8192/reinhardt-web/compare/reinhardt-auth@v0.4.0-alpha.23...reinhardt-auth@v0.4.0-alpha.24) - 2026-12-30

### Added

- *(auth)* [**breaking**] record client names and accept localhost loopback redirects
- *(auth)* [**breaking**] accept Client ID Metadata Document clients

### Documentation

- *(auth)* clarify loopback redirect port matching and merge develop/0.4.0

### Fixed

- *(auth)* keep OAuthServerConfig unwind-safe with a metadata-document policy
- *(auth)* name authorized clients by their latest grant and cover device revocation
- *(auth)* [**breaking**] fence in-flight authorizations against revoke_client and fix authorized_clients listing
- *(auth)* cache metadata documents only after trust check and harden parsing/cache expiry
- *(auth)* [**breaking**] persist issuing registration mechanism on OAuth2 grants
- *(auth)* redirect CIMD response_type errors after validation and retain families with live tokens during purge
- *(ci)* format shared develop sources and reconcile affected SQL fingerprints
- *(auth)* validate token column capacity and exact identity

### Maintenance

- *(sync)* merge main into develop/0.4.0

### Testing

- *(auth)* apply the trust policy to cached metadata documents
- *(auth)* expect all six OAuth server migrations
- *(auth)* clear cached PostgreSQL plans between token schemas

## [0.4.0-alpha.23](https://github.com/kent8192/reinhardt-web/compare/reinhardt-auth@v0.4.0-alpha.22...reinhardt-auth@v0.4.0-alpha.23) - 2026-11-28

### Added

- feat!(auth): support opt-in OIDC refresh token grants

### Documentation

- *(auth)* record OIDC response field migration in crate changelog

### Fixed

- *(auth)* persist OIDC refresh families in PostgreSQL
- *(auth)* revoke refresh families during OIDC account retirement
- *(auth)* enforce OIDC refresh profile and lifetime boundaries
- *(auth)* remove the unused p256 dependency

### Added

- **Breaking:** Opt-in OIDC refresh grants use the shared rotating OAuth token-family policy. `OidcTokenResponse` includes `refresh_token: Option<String>`; manually constructed response literals must add `refresh_token: None`. `OidcProvider::refresh` returns rotating access/refresh credentials without a new ID Token, while UserInfo preserves the published subject and authoritative account checks remain active.

### Fixed

- Allow opted-in OIDC code exchanges to persist rotating refresh-token families in PostgreSQL, matching the protocol and in-memory store while retaining profile, client, principal, scope, and audience binding checks.

## [0.4.0-alpha.22](https://github.com/kent8192/reinhardt-web/compare/reinhardt-auth@v0.4.0-alpha.21...reinhardt-auth@v0.4.0-alpha.22) - 2026-10-22

### Documentation

- update version references to v0.4.0
- update version references to v0.3.25

### Fixed

- *(auth)* [**breaking**] pin OAuth and OIDC endpoints per request
- *(auth)* [**breaking**] revalidate cookie sessions and enforce CSRF
- *(security)* [**breaking**] preserve configuration and typed values in hardening
- *(auth)* validate csrf only for authenticated sessions
- *(security)* reject non-global ipv6 and overlay identifiers
- *(auth)* bound oauth dns resolution within the request deadline
- *(security)* permit globally reachable IPv4 anycast exceptions
- *(security)* reject the non-global IPv4 relay anycast address
- *(auth)* accept NAT64 addresses that embed public IPv4

### Maintenance

- *(merge)* integrate main into security remediation branch
- *(release)* target 0.3.24 instead of 0.4.0
- *(sync)* merge main into develop/0.4.0

### Security

- *(auth)* enforce the session TTL in CookieSessionBackend

### Testing

- *(auth)* align OAuth mocks with configured token endpoints

## [0.4.0-alpha.21](https://github.com/kent8192/reinhardt-web/compare/reinhardt-auth@v0.4.0-alpha.20...reinhardt-auth@v0.4.0-alpha.21) - 2026-10-18

### Added

- feat!(auth): add RFC 8628 device authorization grant to oauth2_server

### Fixed

- *(auth)* conclude expired device polls and rate-limit user code lookups by address
- *(auth)* enforce audience allowlist and allow unscoped families on refresh
- *(auth)* deserialize before deleting in DatabaseSessionBackend::take
- *(auth)* serialize InMemorySessionBackend writes with take

### Maintenance

- *(sync)* merge main into develop/0.4.0

### Security

- *(auth)* enforce the session TTL in CookieSessionBackend

## [0.4.0-alpha.20](https://github.com/kent8192/reinhardt-web/compare/reinhardt-auth@v0.4.0-alpha.19...reinhardt-auth@v0.4.0-alpha.20) - 2026-10-06

### Changed

- *(auth)* simplify mock authentication result types

### Fixed

- *(auth)* validate params feature combinations
- *(auth)* gate optional integration test targets

### Maintenance

- *(sync)* merge main into develop/0.4.0

## [0.4.0-alpha.18](https://github.com/kent8192/reinhardt-web/compare/reinhardt-auth@v0.4.0-alpha.17...reinhardt-auth@v0.4.0-alpha.18) - 2026-09-27

### Documentation

- update version references to v0.3.18
- update version references to v0.3.19
- update version references to v0.3.20
- *(auth)* clarify legacy OAuth2 helper scope
- *(auth)* clarify OAuth2 helper scope and validation
- *(auth)* complete OAuth setup and token docs
- *(auth)* align OAuth2 module catalog wording

### Fixed

- *(auth)* accept array audiences in OIDC ID tokens

### Maintenance

- merge main into develop/0.4.0

### Security

- *(auth)* validate azp on multi-audience ID tokens

## [0.4.0-alpha.17](https://github.com/kent8192/reinhardt-web/compare/reinhardt-auth@v0.4.0-alpha.16...reinhardt-auth@v0.4.0-alpha.17) - 2026-09-25

### Added

- *(auth)* add OAuth authorization and token core
- *(auth)* persist OAuth state in PostgreSQL
- *(auth)* expose OAuth HTTP protocol handlers
- *(auth)* isolate OIDC grants in the OAuth server
- *(auth)* persist OIDC subjects and signing-key state
- *(auth)* serve OIDC code flow and provider metadata

### Changed

- *(auth)* group code exchange parameters

### Documentation

- *(auth)* explain OAuth server setup and migration
- *(auth)* show OAuth handler routing
- *(auth)* [**breaking**] document OAuth server migration
- *(auth)* explain OIDC issuer integration and key operations
- *(auth)* document atomic code exchange and OIDC state maintenance

### Fixed

- *(auth)* validate legacy OAuth codes and stop refresh issuance
- *(auth)* [**breaking**] bind OAuth continuations and token issuance to validated state
- *(auth)* [**breaking**] bind OIDC continuations to sessions and retire accounts atomically
- *(auth)* reject case-variant HTTP resource audiences
- *(auth)* align OIDC HTTP responses with protocol requirements
- *(auth)* revoke OIDC tokens on expired code replay
- *(auth)* reject subsecond OIDC token lifetimes
- *(auth)* [**breaking**] make authorization lifecycle transitions atomic
- *(auth)* [**breaking**] resolve resource rotation and OIDC review findings
- *(auth)* correct OAuth and OIDC endpoint error responses
- *(auth)* move OIDC RSA signing to blocking workers
- *(auth)* [**breaking**] reject conflicting OAuth registrations atomically

### Maintenance

- *(auth)* merge updated OAuth server foundation

### Styling

- *(auth)* format OIDC integration test assertion

### Testing

- *(auth)* cover OAuth grants and replay boundaries
- *(auth)* verify OAuth migration rollback
- *(auth)* verify OIDC flows with an independent RP and PostgreSQL
- *(auth)* cover OIDC HTTPS and client IP behind trusted proxies

### Added

- Add routable OAuth 2.0 Authorization Code with PKCE `S256` and Client Credentials endpoints, PostgreSQL-backed state, token revocation, introspection, and server metadata.

### Breaking Changes

- Legacy `OAuth2Authentication` helpers now require a registered client, an allowed authorization-code grant, and an exact redirect URI before issuing a code. In-memory access-token lookup enforces expiry, and code exchange no longer returns an unusable refresh token. The new server does not import legacy codes, tokens, or client registrations. These changes prevent unregistered redirects, expired-token acceptance, and promises of a refresh flow that does not exist.

**Migration:** Apply `PostgresOAuthStore::migration()` in the host's Reinhardt migration graph, register resource audiences, and recreate clients with explicit grants, redirect URIs, scopes, audiences, browser origins, and new secrets. For example, after constructing `server: OAuthServer`:

```rust
use reinhardt_auth::oauth2_server::{ClientKind, ClientRegistration};

let resource_secret = server.register_resource("api", "https://api.example").await?;
let client_secret = server.register_client(ClientRegistration {
    client_id: "client-a".into(),
    kind: ClientKind::Confidential,
    secret_hash: None,
    previous_secret_hash: None,
    previous_secret_expires_at: None,
    oidc_enabled: false,
    authorization_code: true,
    client_credentials: false,
    redirect_uris: vec!["https://client.example/callback".into()],
    scopes: vec!["read".into()],
    default_scopes: vec!["read".into()],
    audiences: vec!["https://api.example".into()],
    default_audience: Some("https://api.example".into()),
    browser_origins: vec![],
    enabled: true,
}).await?;
// Deliver both generated secrets to their respective operators once.
```

Mount the `OAuthHandler` authorization and token endpoints, then have clients use PKCE `S256`. Users must authorize again because legacy codes and tokens are not imported. See [OAuth2 Authorization Server](README.md#oauth2-authorization-server) for setup and routing examples. The legacy helper types remain available; no removal date is scheduled.

## [0.4.0-alpha.15](https://github.com/kent8192/reinhardt-web/compare/reinhardt-auth@v0.4.0-alpha.14...reinhardt-auth@v0.4.0-alpha.15) - 2026-09-10

### Documentation

- update version references to v0.3.14
- update version references to v0.3.15
- update version references to v0.3.16

### Maintenance

- chore!(sync): merge main into develop/0.4.0

## [0.4.0-alpha.12](https://github.com/kent8192/reinhardt-web/compare/reinhardt-auth@v0.4.0-alpha.11...reinhardt-auth@v0.4.0-alpha.12) - 2026-08-30

### Added

- *(auth)* add contextual OAuth state records
- *(auth)* add browser-bound OAuth context flow

### Documentation

- document contextual OAuth state features

### Maintenance

- merge main into develop/0.4.0

## [0.4.0-alpha.9](https://github.com/kent8192/reinhardt-web/compare/reinhardt-auth@v0.4.0-alpha.8...reinhardt-auth@v0.4.0-alpha.9) - 2026-08-23

### Documentation

- *(security)* define data and identity boundaries
- *(security)* qualify remaining raw boundaries
- *(security)* qualify auth and vault boundaries
- *(security)* document secret and csrf boundaries
- update version references to v0.3.9
- update version references to v0.3.10

### Fixed

- *(security)* qualify boundary control ownership
- *(security)* qualify boundary control ownership

### Maintenance

- merge main into develop/0.4.0

## [0.4.0-alpha.7](https://github.com/kent8192/reinhardt-web/compare/reinhardt-auth@v0.4.0-alpha.6...reinhardt-auth@v0.4.0-alpha.7) - 2026-08-19

### Documentation

- update version references to v0.3.7
- update version references to v0.3.8

### Fixed

- *(auth)* validate session accounts before authorization

### Maintenance

- auto-fix fmt and clippy
- merge main into develop/0.4.0

### Security

- *(auth)* restore JWT secret wrapper
- *(auth)* preserve JWT secret field compatibility

### Styling

- *(auth)* format macro helper

### Testing

- *(settings)* move JWT secret contract integration
- *(auth)* cover guard proc macro

## [0.4.0-alpha.6](https://github.com/kent8192/reinhardt-web/compare/reinhardt-auth@v0.4.0-alpha.5...reinhardt-auth@v0.4.0-alpha.6) - 2026-08-06

### Documentation

- *(release)* restore coherent alpha.3 references

## [0.4.0-alpha.3](https://github.com/kent8192/reinhardt-web/compare/reinhardt-auth@v0.4.0-alpha.2...reinhardt-auth@v0.4.0-alpha.3) - 2026-07-27

### Fixed

- *(auth)* use injected connection for session reads

## [0.4.0-alpha.2](https://github.com/kent8192/reinhardt-web/compare/reinhardt-auth@v0.4.0-alpha.1...reinhardt-auth@v0.4.0-alpha.2) - 2026-07-23

### Added

- *(db)* [**breaking**] add Copy-safe injected connection handles

### Fixed

- *(db)* restore URL-based backend owner connection

## [0.4.0-alpha.1](https://github.com/kent8192/reinhardt-web/compare/reinhardt-auth@v0.3.2...reinhardt-auth@v0.4.0-alpha.1) - 2026-07-21

### Changed

- *(orm)* migrate callers to explicit ORM executors

### Fixed

- *(release)* restore develop prerelease lifecycle

### Maintenance

- merge main into develop/0.4.0
- merge anyhow removal into atomic transactions

## [0.3.25](https://github.com/kent8192/reinhardt-web/compare/reinhardt-auth@v0.3.24...reinhardt-auth@v0.3.25) - 2026-10-20

### Security

- *(auth)* enforce the session TTL in CookieSessionBackend

## [0.3.24](https://github.com/kent8192/reinhardt-web/compare/reinhardt-auth@v0.3.23...reinhardt-auth@v0.3.24) - 2026-10-14

### Fixed

- *(auth)* [**breaking**] pin OAuth and OIDC endpoints per request
- *(auth)* [**breaking**] revalidate cookie sessions and enforce CSRF
- *(security)* [**breaking**] preserve configuration and typed values in hardening
- *(auth)* validate csrf only for authenticated sessions
- *(security)* reject non-global ipv6 and overlay identifiers
- *(auth)* bound oauth dns resolution within the request deadline
- *(security)* permit globally reachable IPv4 anycast exceptions
- *(security)* reject the non-global IPv4 relay anycast address
- *(auth)* accept NAT64 addresses that embed public IPv4

### Maintenance

- *(merge)* integrate main into security remediation branch

### Testing

- *(auth)* align OAuth mocks with configured token endpoints

### Fixed

- Reject the non-global `192.88.99.2` relay anycast address for literal and DNS-resolved OAuth/OIDC destinations.

- Bound OAuth endpoint DNS resolution by the connection deadline and include it in the request budget.

- Reject non-global and overlay IPv6 assignments for OAuth requests while retaining routable special-purpose locator exceptions.

- Decline anonymous and expired sessions before enforcing session-authentication CSRF checks.

- Share custom CSRF headers with session authentication and configure token issuance for custom session cookies.


## [0.3.21](https://github.com/kent8192/reinhardt-web/compare/reinhardt-auth@v0.3.20...reinhardt-auth@v0.3.21) - 2026-10-05

### Changed

- *(auth)* simplify mock authentication result types

### Documentation

- *(auth)* clarify legacy OAuth2 helper scope
- *(auth)* clarify OAuth2 helper scope and validation
- *(auth)* complete OAuth setup and token docs
- *(auth)* align OAuth2 module catalog wording
- *(auth)* remove redundant permission context link target

### Fixed

- *(auth)* validate params feature combinations
- *(auth)* gate optional integration test targets

## [0.3.20](https://github.com/kent8192/reinhardt-web/compare/reinhardt-auth@v0.3.19...reinhardt-auth@v0.3.20) - 2026-09-25

### Fixed

- *(auth)* accept array audiences in OIDC ID tokens

### Security

- *(auth)* validate azp on multi-audience ID tokens

## [0.3.14](https://github.com/kent8192/reinhardt-web/compare/reinhardt-auth@v0.3.13...reinhardt-auth@v0.3.14) - 2026-08-29

### Added

- *(auth)* add contextual OAuth state records
- *(auth)* add browser-bound OAuth context flow

### Documentation

- document contextual OAuth state features

## [0.3.9](https://github.com/kent8192/reinhardt-web/compare/reinhardt-auth@v0.3.8...reinhardt-auth@v0.3.9) - 2026-08-21

### Documentation

- *(security)* define data and identity boundaries
- *(security)* qualify remaining raw boundaries
- *(security)* qualify auth and vault boundaries
- *(security)* document secret and csrf boundaries

### Fixed

- *(security)* qualify boundary control ownership
- *(security)* qualify boundary control ownership

## [0.3.8](https://github.com/kent8192/reinhardt-web/compare/reinhardt-auth@v0.3.7...reinhardt-auth@v0.3.8) - 2026-08-16

### Maintenance

- auto-fix fmt and clippy

### Styling

- *(auth)* format macro helper

### Testing

- *(auth)* cover guard proc macro

## [0.3.7](https://github.com/kent8192/reinhardt-web/compare/reinhardt-auth@v0.3.6...reinhardt-auth@v0.3.7) - 2026-08-12

### Fixed

- *(auth)* validate session accounts before authorization

## [0.3.6](https://github.com/kent8192/reinhardt-web/compare/reinhardt-auth@v0.3.5...reinhardt-auth@v0.3.6) - 2026-08-04

### Security

- *(auth)* restore JWT secret wrapper
- *(auth)* preserve JWT secret field compatibility

### Testing

- *(settings)* move JWT secret contract integration

### Security

- *(auth)* preserve the public JWT secret string API while classifying and redacting it as a secret

## [0.3.3](https://github.com/kent8192/reinhardt-web/compare/reinhardt-auth@v0.3.2...reinhardt-auth@v0.3.3) - 2026-07-28

### Fixed

- *(auth)* use injected connection for session reads
- *(auth)* use injected connection for session cleanup reads
- *(auth)* count prefixed sessions in database

### Testing

- *(auth)* cover injected session connections in integration

## [0.3.2](https://github.com/kent8192/reinhardt-web/compare/reinhardt-auth@v0.3.1...reinhardt-auth@v0.3.2) - 2026-07-14

### Fixed

- *(auth)* constrain generic OIDC discovery endpoints
- *(auth)* reject generic OIDC endpoint redirects
- *(auth)* redact jwt settings secrets

## [0.3.0](https://github.com/kent8192/reinhardt-web/compare/reinhardt-auth@v0.2.0...reinhardt-auth@v0.3.0) - 2026-06-28

Stable release of `reinhardt-auth` for the Reinhardt 0.3.0 line. This
entry consolidates the 0.3.0 release-candidate series into one
stable release section.

### Migration Notes

- Review the root CHANGELOG and `instructions/MIGRATION_0.3.md` before upgrading from 0.2.x.

### Changed

- [**breaking**] remove 0.3 deprecated public APIs

### Removed

- **BREAKING**: Removed the 0.2 compatibility extractor `AuthUser<U>`.
  Use `CurrentUser<U>` for full authenticated-user extraction.

### Fixed

- *(ci)* pin brotli allocator dependency

## [0.2.0](https://github.com/kent8192/reinhardt-web/compare/reinhardt-auth@v0.1.3...reinhardt-auth@v0.2.0) - 2026-06-11

Stable release of `reinhardt-auth` for the Reinhardt 0.2.0 line. This
entry consolidates the 0.2.0 release-candidate series into one
stable release section.

### Migration Notes

- Replace old auth user traits and fixture types with `AuthIdentity`, `BaseUser` / `FullUser`, `PermissionsMixin`, and application-owned `#[user]` models.
- Use `CurrentUser<U>` as the canonical extractor; `AuthUser<U>` is only a deprecated compatibility wrapper.
- See [`instructions/MIGRATION_0.2.md`](../../instructions/MIGRATION_0.2.md) for the workspace migration checklist.

### Breaking Changes

- *(auth)* [**breaking**] migrate internal consumers from removed User/SimpleUser types
- *(auth)* [**breaking**] remove RC-deprecated CurrentUser, DefaultUser, and User trait (refs [[#4520](https://github.com/kent8192/reinhardt-web/issues/4520)](https://github.com/kent8192/reinhardt-web/issues/4520), closes [[#4652](https://github.com/kent8192/reinhardt-web/issues/4652)](https://github.com/kent8192/reinhardt-web/issues/4652))
- *(db,macros)* [**breaking**] unify custom managers with Model::objects() ([[#3984](https://github.com/kent8192/reinhardt-web/issues/3984)](https://github.com/kent8192/reinhardt-web/issues/3984))
- *(model)* [**breaking**] make new an alias for build

### Added

- *(auth)* [**breaking**] remove RC-deprecated CurrentUser, DefaultUser, and User trait (refs [[#4520](https://github.com/kent8192/reinhardt-web/issues/4520)](https://github.com/kent8192/reinhardt-web/issues/4520), closes [[#4652](https://github.com/kent8192/reinhardt-web/issues/4652)](https://github.com/kent8192/reinhardt-web/issues/4652))
- *(db,macros)* [**breaking**] unify custom managers with Model::objects() ([[#3984](https://github.com/kent8192/reinhardt-web/issues/3984)](https://github.com/kent8192/reinhardt-web/issues/3984))
- *(model)* [**breaking**] make new an alias for build
- *(auth)* add settings fragments for session, jwt, token rotation

### Changed

- *(auth)* make CurrentUser canonical extractor
- [**breaking**] align develop/0.2.0 with main, preserving 8 feature crates

### Deprecated

- *(auth)* deprecate SessionConfig, JwtConfig, TokenRotationConfig

### Removed

- **`CurrentUser<U>` struct** (`src/current_user.rs`, deprecated
  `0.1.0-rc.12`) — entire module removed. Use the canonical
  `AuthUser<U>` extractor (`src/auth_user.rs`) directly. Closes
  Issue #4652.

  Note: `CurrentUser` could **not** be retained as a type alias
  (the original plan in #4652) because its on-the-wire shape
  (`Option<U>` + `Option<Uuid>`) differs from `AuthUser`'s
  tuple-struct shape — a type alias would break pattern-matching
  call sites. Migration is therefore a struct-replacement rather
  than a no-op alias.
- **`DefaultUser` struct** (`src/default_user.rs`, deprecated
  `0.1.0-rc.15`) — entire module removed. Define your own user type
  with the `#[user]` attribute macro.
- **`User` trait + `SimpleUser` + `AnonymousUser`** (`src/core/user.rs`,
  deprecated `0.1.0-rc.15`) — entire module removed. Use
  `AuthIdentity` + `BaseUser` / `FullUser` + `PermissionsMixin`
  instead.

#### BREAKING CHANGES

Removed all 3 RC-deprecated APIs from `reinhardt-auth` per
STABILITY_POLICY § SP-4 (umbrella Issue
[#4520](https://github.com/kent8192/reinhardt-web/issues/4520)) plus
closed companion Issue
[#4652](https://github.com/kent8192/reinhardt-web/issues/4652).

- **`CurrentUser<U>` struct** (`src/current_user.rs`, deprecated
  `0.1.0-rc.12`) — entire module removed. Use the canonical
  `AuthUser<U>` extractor (`src/auth_user.rs`) directly. Closes
  Issue #4652.

  Note: `CurrentUser` could **not** be retained as a type alias
  (the original plan in #4652) because its on-the-wire shape
  (`Option<U>` + `Option<Uuid>`) differs from `AuthUser`'s
  tuple-struct shape — a type alias would break pattern-matching
  call sites. Migration is therefore a struct-replacement rather
  than a no-op alias.

- **`DefaultUser` struct** (`src/default_user.rs`, deprecated
  `0.1.0-rc.15`) — entire module removed. Define your own user type
  with the `#[user]` attribute macro.

- **`User` trait + `SimpleUser` + `AnonymousUser`** (`src/core/user.rs`,
  deprecated `0.1.0-rc.15`) — entire module removed. Use
  `AuthIdentity` + `BaseUser` / `FullUser` + `PermissionsMixin`
  instead.

### Fixed

- stop implicit openapi schema macro output
- *(auth)* [**breaking**] migrate internal consumers from removed User/SimpleUser types
- *(auth)* replace InternalUser in UserManager public API with ManagedUser
- *(macros)* suppress missing_docs on generated Info companion types
- address CodeRabbit dependency gate review
- *(ci)* recover develop release-plz prerelease
- *(auth)* address CodeRabbit review feedback
- *(auth,urls,pages)* remove stale references and fix latent clippy lints
- *(ci)* update test snapshots and assertions for v0.2.0 breaking changes

### Performance

- atomize facade dependency feature gates

### Documentation

- *(release)* enforce public API doc coverage
- *(auth)* update core.rs and lib.rs doc references for removed types
- *(di,auth)* fix rustdoc link warnings on nightly

### Styling

- apply formatter fixes across workspace

### Maintenance

- *(auth)* add reinhardt-conf dependency for settings fragments

### Testing

- *(auth)* remove time-based permission clock flake

### Known consumer migration follow-up

This PR removes the symbols from `reinhardt-auth` itself. Workspace
consumers that still reference the removed types — including
`reinhardt-middleware`, `reinhardt-rest`, `reinhardt-http`,
`reinhardt-views`, the `examples-tutorial-basis` app (per #4652's
companion-PR section), and the workspace facade `reinhardt-web` — will
need a coordinated migration in a follow-up PR. CI on this PR is
expected to fail compilation on those crates until the follow-up lands.

See [`instructions/MIGRATION_0.2.md`](../../instructions/MIGRATION_0.2.md#reinhardt-auth)
for the migration guide.

## [0.1.0](https://github.com/kent8192/reinhardt-web/compare/reinhardt-auth@v0.1.0-rc.30...reinhardt-auth@v0.1.0) - 2026-05-22

Initial stable release of `reinhardt-auth` as part of the
reinhardt-web 0.1.0 release. This crate ships the
authentication / authorization surface — JWT, cookie sessions,
OAuth2 / OIDC, pluggable user managers, and Django-style
permission guards — that powers both `reinhardt-admin` and
end-user apps.

For the workspace-wide release narrative, see the [root CHANGELOG](https://github.com/kent8192/reinhardt-web/blob/main/CHANGELOG.md#010---2026-05-22).
Per-prerelease history is in the [Release Discussions](https://github.com/kent8192/reinhardt-web/discussions/categories/release).

### Capabilities at 0.1.0

- **JWT, sessions, and storage backends** — `JwtSessionBackend`
  with a `JwtError` enum that rejects expired tokens by default,
  cookie session backend with HMAC signed via the server secret,
  `CacheSessionBackend`, a database token storage with an O(1)
  SHA-256 digest index, and pluggable session storage
  (file / cookie / `redis-sessions`).
- **OAuth2 and OIDC** — `GenericOidcProvider` for arbitrary OIDC
  IdPs (in addition to GitHub / Google / etc.), HTTPS enforced
  on every OAuth2 / OIDC endpoint URL, `client_id` validated
  against the authorization code on exchange, and a GitHub
  `/user` transform that normalises responses into
  `StandardClaims`.
- **User and superuser management** — `AuthIdentity` trait
  (replaces the deprecated `User` trait), `Group` and
  `AuthPermission` ORM models, `GroupManager` integrated with
  `PermissionsMixin`, `SuperuserInit` trait + `SuperuserCreator`
  registry with `inventory` auto-registration for
  `#[user(full = true)]` + `#[model]` types.
- **Extractors and DI** — `AuthInfo` lightweight extractor,
  `AuthUser<U>` tuple-struct extractor, `CurrentUser` DI binding,
  and a `validate_auth_extractors` startup validation pass that
  fails closed when a route declares `AuthUser<U>` without a
  matching DI binding.
- **Permission guards** — `Guard<P>` runtime type with `Public`,
  `All`, `Any`, `Not` combinators, plus a `guard!()` proc macro
  whose winnow-based parser compiles permission expressions at
  attribute-expansion time.
- **Hardened defaults** — argon2 password hashing, constant-time
  comparison everywhere a token meets a secret, session
  rotation on login to defeat session fixation, and TOTP
  algorithm / proxy trust hardening for SSO flows.

### Notable Breaking Changes

- **OAuth2 `exchange_code` redirect URI** ([#3609](https://github.com/kent8192/reinhardt-web/discussions/3609)) — `exchange_code()` now requires the callback URL as its fourth argument, so the IdP-side `redirect_uri` is verified server-side.
- **`User` trait deprecated** in favour of `AuthIdentity`; `DefaultUser` carries the same deprecation. Update extractors and ORM bindings to the new trait.
- **JWT default rejects expired tokens** — the `JwtError` enum surfaces `Expired` distinctly from `Invalid`; callers that previously swallowed expiry must update their error matching.
- **`#[user(...)]` macro contract change** — the macro now emits a `BaseUserManager` impl and requires an explicit `LABEL` on the `AppLabel` implementor; fixtures and integration tests that need to supply their own manager must opt out via the macro attribute.
- **`Mutex` migration** — internal `std::Mutex` replaced with `tokio::Mutex` to prevent async deadlocks; downstream code that held the lock across an `.await` should re-verify boundaries.

### Migration Notes

- Pass the `redirect_uri` as the fourth argument to every
  `OAuth2Provider::exchange_code` call (covered in
  [#3609](https://github.com/kent8192/reinhardt-web/discussions/3609)).
- Migrate `#[user]`-annotated types to declare an explicit
  `LABEL` constant on their `AppLabel` impl; integration test
  fixtures that previously relied on a manual manager should
  opt out of the auto-emitted `BaseUserManager` impl.
- Replace `Injected<T>` / `OptionalInjected<T>` in auth wiring
  with `Depends<T>` / `Option<Depends<T>>` per [#3631](https://github.com/kent8192/reinhardt-web/discussions/3631).
- For the workspace-wide migration narrative, see the [root CHANGELOG](https://github.com/kent8192/reinhardt-web/blob/main/CHANGELOG.md#010---2026-05-22).
