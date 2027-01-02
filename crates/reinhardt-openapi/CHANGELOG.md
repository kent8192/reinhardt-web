# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.4.0-alpha.25](https://github.com/kent8192/reinhardt-web/compare/reinhardt-openapi@v0.4.0-alpha.24...reinhardt-openapi@v0.4.0-alpha.25) - 2027-01-02

### Added

- *(openapi)* add OpenApiEndpoints and configurable OpenApiRouter paths

### Fixed

- *(conf,openapi,commands)* reject dot segments, keep root defaults, and exclude docs from SPA
- *(conf,openapi,rest)* validate OpenAPI URI path chars and escape template URLs

## [0.4.0-alpha.24](https://github.com/kent8192/reinhardt-web/compare/reinhardt-openapi@v0.4.0-alpha.23...reinhardt-openapi@v0.4.0-alpha.24) - 2027-01-01

### Added

- feat!(openapi): generate documents from the mounted route topology
- *(openapi)* document mounted ViewSet actions
- *(urls)* serve and document ViewSet PATCH and custom actions

### Documentation

- *(openapi)* document generation from mounted routes

### Fixed

- *(openapi,macros)* preserve lazy OpenApiRouter delegation and add dyn Handler regressions

### Maintenance

- merge feat/issue-6990-openapi-document-metadata to pick up ViewSet actions

### Performance

- *(openapi)* avoid double-boxing passthrough requests in OpenApiRouter::handle

### Testing

- *(openapi,macros)* document unsafe and lint exceptions in handler tests

## [0.4.0-alpha.1](https://github.com/kent8192/reinhardt-web/compare/reinhardt-openapi@v0.3.2...reinhardt-openapi@v0.4.0-alpha.1) - 2026-07-21

### Fixed

- *(release)* restore develop prerelease lifecycle

## [0.3.0](https://github.com/kent8192/reinhardt-web/compare/reinhardt-openapi@v0.2.0...reinhardt-openapi@v0.3.0) - 2026-06-28

Stable release of `reinhardt-openapi` for the Reinhardt 0.3.0 line. This
crate moves with the coordinated Reinhardt 0.3.0 release train.

### Migration Notes

- Review the root CHANGELOG and `instructions/MIGRATION_0.3.md` before upgrading from 0.2.x.

### Maintenance

- align crate release metadata with the Reinhardt 0.3.0 stable release train.

## [0.2.0](https://github.com/kent8192/reinhardt-web/compare/reinhardt-openapi@v0.1.3...reinhardt-openapi@v0.2.0) - 2026-06-11

Stable release of `reinhardt-openapi` for the Reinhardt 0.2.0 line. This
entry consolidates the 0.2.0 release-candidate series into one
stable release section.

### Migration Notes

- Follow the `reinhardt-rest` settings-fragment migration for OpenAPI configuration.
- See [`instructions/MIGRATION_0.2.md`](../../instructions/MIGRATION_0.2.md) for the workspace migration checklist.

### Changed

- [**breaking**] align develop/0.2.0 with main, preserving 8 feature crates

### Fixed

- *(ci)* recover develop release-plz prerelease

## [0.1.0](https://github.com/kent8192/reinhardt-web/compare/reinhardt-openapi@v0.1.0-rc.30...reinhardt-openapi@v0.1.0) - 2026-05-22

Initial stable release of `reinhardt-openapi` as part of the
reinhardt-web 0.1.0 release. Extracted from `reinhardt-rest` to break
the urls ↔ rest circular dependency, this crate hosts the
`OpenApiRouter` wrapper that mounts Swagger UI, Redoc, and the
generated OpenAPI JSON document onto any router.

For the workspace-wide release narrative, see the [root CHANGELOG](https://github.com/kent8192/reinhardt-web/blob/main/CHANGELOG.md#010---2026-05-22).
Per-prerelease history is in the [Release Discussions](https://github.com/kent8192/reinhardt-web/discussions/categories/release).

### Capabilities at 0.1.0

- **`OpenApiRouter` wrapper** — Wraps any router with automatic OpenAPI
  documentation endpoints; implements both the framework `Handler` and
  `Router` traits so it composes inside `#[routes]` functions.
- **Swagger UI, Redoc, and JSON endpoints** — Ships
  `/api/docs` (Swagger UI), `/api/redoc` (Redoc), and
  `/api/openapi.json` (the generated spec) out of the box.
- **Opt-in documentation exposure** — An `enabled` flag plus an
  optional auth guard control whether the docs endpoints are mounted
  in a given environment, so production deployments can hide the spec.
- **Hardened response surface** — Documentation endpoints carry the
  framework's security-header set, and `OpenApiRouter::wrap` returns a
  `Result` instead of panicking when configuration is invalid.

### Notable Breaking Changes

This crate's API surface stabilized incrementally during the rc
cycle. Cross-crate breaking changes are catalogued in the [Breaking
Changes Discussions](https://github.com/kent8192/reinhardt-web/discussions/categories/breaking-changes).

### Migration Notes

This is the first stable release, so there is no prior stable version
to migrate from. See the [root CHANGELOG](https://github.com/kent8192/reinhardt-web/blob/main/CHANGELOG.md#010---2026-05-22)
for the cross-crate migration guide.
