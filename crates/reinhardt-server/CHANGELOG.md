# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.4.0-alpha.24](https://github.com/kent8192/reinhardt-web/compare/reinhardt-server@v0.4.0-alpha.23...reinhardt-server@v0.4.0-alpha.24) - 2026-12-31

### Added

- *(server)* run the request entry step on HttpServer and Http2Server
- *(server)* emit access logs on full send or abort and add AccessLogRenderer
- *(server)* register request span hooks on the HTTP servers
- *(server)* render gRPC access events and expose the entry config

### Changed

- *(server)* move accept retry state into a shared Acceptor

### Fixed

- *(server)* retry a failed accept in Http2Server and WebSocketServer
- *(server)* yield between immediate accept retries
- *(grpc,http,server)* enter rpc.request span during body polling, handle empty non-gRPC bodies, and guard colored tests
- *(http,server,commands,testkit)* redact error detail Display text, enable request span in default filter, and chunk/instrument response bodies
- *(server)* treat exact-length bodies as complete on drop without requiring trailing EOF poll
- *(ci)* format shared develop sources and reconcile affected SQL fingerprints

### Maintenance

- *(graphql,pages,server)* merge develop/0.4.0 and update helper SQL audit symbols

### Testing

- *(server)* release startup connections before exhausting descriptors
- *(server)* cover request ids on admission rejections, timeouts and CIDR trust
- *(server,graphql)* cover lazy handler futures and subscription cancellation

## [0.4.0-alpha.23](https://github.com/kent8192/reinhardt-web/compare/reinhardt-server@v0.4.0-alpha.22...reinhardt-server@v0.4.0-alpha.23) - 2026-11-28

### Added

- *(server)* configure request body budgets per HTTP listener

### Fixed

- *(server)* retry a failed accept instead of ending HttpServer
- *(server)* accept again at once after a per-connection accept error

### Testing

- *(server)* accept a reset connect when the server stops on accept failure

### Added

- `HttpServer::with_max_body_size` and `Http2Server::with_max_body_size` configure listener body budgets while preserving the 10 MiB default and per-request admission overrides. Oversized bodies receive HTTP 413 before handler execution.

## [0.4.0-alpha.22](https://github.com/kent8192/reinhardt-web/compare/reinhardt-server@v0.4.0-alpha.21...reinhardt-server@v0.4.0-alpha.22) - 2026-10-22

### Documentation

- update version references to v0.4.0
- update version references to v0.3.25

### Maintenance

- *(release)* target 0.3.24 instead of 0.4.0
- *(sync)* merge main into develop/0.4.0

### Security

- *(server)* keep the accepted peer address on HTTP/2 requests

## [0.4.0-alpha.21](https://github.com/kent8192/reinhardt-web/compare/reinhardt-server@v0.4.0-alpha.20...reinhardt-server@v0.4.0-alpha.21) - 2026-10-18

### Added

- *(server)* admit requests before body collection

### Changed

- *(server)* bundle HTTP/1.1 connection services into one value

### Maintenance

- *(sync)* merge main into develop/0.4.0

### Security

- *(server)* pass the accepted peer address to HTTP/2 requests

### Added

- Optional HTTP/1.1 and HTTP/2 request admission before body collection, with per-request size and receive-time limits and an owned guard.

## [0.4.0-alpha.18](https://github.com/kent8192/reinhardt-web/compare/reinhardt-server@v0.4.0-alpha.17...reinhardt-server@v0.4.0-alpha.18) - 2026-09-27

### Documentation

- update version references to v0.3.18
- update version references to v0.3.19
- update version references to v0.3.20

### Fixed

- *(http)* serve streaming bodies through native endpoints

### Maintenance

- merge main into develop/0.4.0

## [0.4.0-alpha.16](https://github.com/kent8192/reinhardt-web/compare/reinhardt-server@v0.4.0-alpha.15...reinhardt-server@v0.4.0-alpha.16) - 2026-09-23

### Added

- *(staticfiles)* unify pages and collected asset publication

### Fixed

- *(server)* install the exception handler on HttpServer
- *(urls)* defer unmatched route errors through middleware
- *(http)* inherit exception handlers in nested dispatch
- track exception handler invocation
- preserve dispatch errors for exception handlers
- *(http)* preserve routing context through middleware

### Maintenance

- *(sync)* merge main into develop/0.4.0

## [0.4.0-alpha.15](https://github.com/kent8192/reinhardt-web/compare/reinhardt-server@v0.4.0-alpha.14...reinhardt-server@v0.4.0-alpha.15) - 2026-09-10

### Documentation

- update version references to v0.3.14
- update version references to v0.3.15
- update version references to v0.3.16

### Maintenance

- chore!(sync): merge main into develop/0.4.0

## [0.4.0-alpha.11](https://github.com/kent8192/reinhardt-web/compare/reinhardt-server@v0.4.0-alpha.10...reinhardt-server@v0.4.0-alpha.11) - 2026-08-27

### Documentation

- update version references to v0.3.12
- update version references to v0.3.13

### Maintenance

- merge main into develop/0.4.0

## [0.4.0-alpha.9](https://github.com/kent8192/reinhardt-web/compare/reinhardt-server@v0.4.0-alpha.8...reinhardt-server@v0.4.0-alpha.9) - 2026-08-23

### Documentation

- update version references to v0.3.9
- update version references to v0.3.10

### Maintenance

- merge main into develop/0.4.0

## [0.3.25](https://github.com/kent8192/reinhardt-web/compare/reinhardt-server@v0.3.24...reinhardt-server@v0.3.25) - 2026-10-20

### Security

- *(server)* keep the accepted peer address on HTTP/2 requests


## [0.3.21](https://github.com/kent8192/reinhardt-web/compare/reinhardt-server@v0.3.20...reinhardt-server@v0.3.21) - 2026-10-05

### Fixed

- *(http)* serve streaming bodies through native endpoints

## [0.3.18](https://github.com/kent8192/reinhardt-web/compare/reinhardt-server@v0.3.17...reinhardt-server@v0.3.18) - 2026-09-16

### Fixed

- *(server)* install the exception handler on HttpServer
- *(urls)* defer unmatched route errors through middleware
- *(http)* inherit exception handlers in nested dispatch
- track exception handler invocation
- preserve dispatch errors for exception handlers
- *(http)* preserve routing context through middleware

## [0.3.16](https://github.com/kent8192/reinhardt-web/compare/reinhardt-server@v0.3.15...reinhardt-server@v0.3.16) - 2026-09-08

### Maintenance

- update Cargo.toml dependencies

## [0.3.15](https://github.com/kent8192/reinhardt-web/compare/reinhardt-server@v0.3.14...reinhardt-server@v0.3.15) - 2026-09-01

### Maintenance

- update Cargo.toml dependencies

## [0.3.14](https://github.com/kent8192/reinhardt-web/compare/reinhardt-server@v0.3.13...reinhardt-server@v0.3.14) - 2026-08-29

### Maintenance

- update Cargo.toml dependencies

## [0.3.13](https://github.com/kent8192/reinhardt-web/compare/reinhardt-server@v0.3.12...reinhardt-server@v0.3.13) - 2026-08-27

### Maintenance

- update Cargo.toml dependencies

## [0.3.12](https://github.com/kent8192/reinhardt-web/compare/reinhardt-server@v0.3.11...reinhardt-server@v0.3.12) - 2026-08-25

### Maintenance

- update Cargo.toml dependencies

## [0.3.11](https://github.com/kent8192/reinhardt-web/compare/reinhardt-server@v0.3.10...reinhardt-server@v0.3.11) - 2026-08-24

### Maintenance

- update Cargo.toml dependencies

## [0.4.0-alpha.7](https://github.com/kent8192/reinhardt-web/compare/reinhardt-server@v0.4.0-alpha.6...reinhardt-server@v0.4.0-alpha.7) - 2026-08-19

### Documentation

- update version references to v0.3.3
- update version references to v0.3.4
- update version references to v0.3.5
- update version references to v0.3.6
- update version references to v0.3.7
- update version references to v0.3.8

### Maintenance

- merge main into develop/0.4.0

## [0.4.0-alpha.6](https://github.com/kent8192/reinhardt-web/compare/reinhardt-server@v0.4.0-alpha.5...reinhardt-server@v0.4.0-alpha.6) - 2026-08-06

### Documentation

- *(release)* restore coherent alpha.3 references

## [0.4.0-alpha.1](https://github.com/kent8192/reinhardt-web/compare/reinhardt-server@v0.3.2...reinhardt-server@v0.4.0-alpha.1) - 2026-07-21

### Fixed

- *(release)* restore develop prerelease lifecycle

### Maintenance

- merge main into develop/0.4.0
- merge develop/0.4.0 into remove-anyhow branch
## [0.3.10](https://github.com/kent8192/reinhardt-web/compare/reinhardt-server@v0.3.9...reinhardt-server@v0.3.10) - 2026-08-22

### Maintenance

- update Cargo.toml dependencies

## [0.3.9](https://github.com/kent8192/reinhardt-web/compare/reinhardt-server@v0.3.8...reinhardt-server@v0.3.9) - 2026-08-21

### Maintenance

- update Cargo.toml dependencies

## [0.3.8](https://github.com/kent8192/reinhardt-web/compare/reinhardt-server@v0.3.7...reinhardt-server@v0.3.8) - 2026-08-16

### Maintenance

- update Cargo.toml dependencies

## [0.3.7](https://github.com/kent8192/reinhardt-web/compare/reinhardt-server@v0.3.6...reinhardt-server@v0.3.7) - 2026-08-12

### Maintenance

- update Cargo.toml dependencies

## [0.3.6](https://github.com/kent8192/reinhardt-web/compare/reinhardt-server@v0.3.5...reinhardt-server@v0.3.6) - 2026-08-04

### Maintenance

- update Cargo.toml dependencies

## [0.3.5](https://github.com/kent8192/reinhardt-web/compare/reinhardt-server@v0.3.4...reinhardt-server@v0.3.5) - 2026-08-02

### Maintenance

- update Cargo.toml dependencies

## [0.3.4](https://github.com/kent8192/reinhardt-web/compare/reinhardt-server@v0.3.3...reinhardt-server@v0.3.4) - 2026-07-30

### Maintenance

- update Cargo.toml dependencies

## [0.3.3](https://github.com/kent8192/reinhardt-web/compare/reinhardt-server@v0.3.2...reinhardt-server@v0.3.3) - 2026-07-28

### Maintenance

- update Cargo.toml dependencies

## [0.3.2](https://github.com/kent8192/reinhardt-web/compare/reinhardt-server@v0.3.1...reinhardt-server@v0.3.2) - 2026-07-14

### Fixed

- *(ci)* allow intentional dependency-version duplicates

## [0.3.0](https://github.com/kent8192/reinhardt-web/compare/reinhardt-server@v0.2.0...reinhardt-server@v0.3.0) - 2026-06-28

Stable release of `reinhardt-server` for the Reinhardt 0.3.0 line. This
crate moves with the coordinated Reinhardt 0.3.0 release train.

### Migration Notes

- Review the root CHANGELOG and `instructions/MIGRATION_0.3.md` before upgrading from 0.2.x.

### Maintenance

- align crate release metadata with the Reinhardt 0.3.0 stable release train.

## [0.2.0](https://github.com/kent8192/reinhardt-web/compare/reinhardt-server@v0.1.3...reinhardt-server@v0.2.0) - 2026-06-11

Stable release of `reinhardt-server` for the Reinhardt 0.2.0 line. This
entry consolidates the 0.2.0 release-candidate series into one
stable release section.

### Migration Notes

- Review the breaking changes listed below before upgrading from 0.1.x.
- See the root CHANGELOG and `instructions/MIGRATION_0.2.md` for cross-crate migration guidance.

### Added

- *(server)* add RateLimitSettings fragment

### Changed

- [**breaking**] align develop/0.2.0 with main, preserving 8 feature crates

### Deprecated

- *(server)* deprecate RateLimitConfig in favor of RateLimitSettings

### Fixed

- *(ci)* recover develop release-plz prerelease

### Performance

- atomize facade dependency feature gates

### Maintenance

- update Cargo.toml dependencies
- add reinhardt-conf and serde deps for rate-limit settings

## [0.1.0](https://github.com/kent8192/reinhardt-web/compare/reinhardt-server@v0.1.0-rc.30...reinhardt-server@v0.1.0) - 2026-05-22

Initial stable release of `reinhardt-server` as part of the
reinhardt-web 0.1.0 release. The hyper-based HTTP server launcher that
wires routers, middleware, and the request-scoped DI container into a
production-ready listener.

For the workspace-wide release narrative, see the [root CHANGELOG](https://github.com/kent8192/reinhardt-web/blob/main/CHANGELOG.md#010---2026-05-22).
Per-prerelease history is in the [Release Discussions](https://github.com/kent8192/reinhardt-web/discussions/categories/release).

### Capabilities at 0.1.0

- **Hyper-based listener** — Drives the assembled router and middleware
  chain over hyper, with sensible defaults and a reduced Tokio feature
  surface; the build profile uses `debug=1` to keep compile times
  manageable without losing essential symbols.
- **Hardened error responses** — All server-level errors flow through
  `SafeErrorResponse` so stack traces and internal details never leak
  to clients.
- **Sliding-window rate limiting** — Built-in rate limiter applies a
  sliding window and evicts stale entries periodically; trusted-proxy
  validation gates `X-Forwarded-For` so request IP attribution stays
  honest behind load balancers.
- **Body-size and decompression guardrails** — Request body size
  limits and decompression-bomb prevention sit in front of the
  middleware chain, so malicious payloads are rejected before they
  reach handlers.
- **Reduced log surface** — WebSocket logging verbosity is dialled
  back so the access log does not exfiltrate payload data.

### Notable Breaking Changes

This crate's API surface stabilized incrementally during the rc
cycle; cross-crate breaking changes are catalogued in the
[Breaking Changes Discussions](https://github.com/kent8192/reinhardt-web/discussions/categories/breaking-changes).

### Migration Notes

This is the first stable release, so there is no prior stable version
to migrate from. See the [root CHANGELOG](https://github.com/kent8192/reinhardt-web/blob/main/CHANGELOG.md#010---2026-05-22)
for the cross-crate migration guide.
