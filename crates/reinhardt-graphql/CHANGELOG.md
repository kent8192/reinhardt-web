# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.4.0-alpha.24](https://github.com/kent8192/reinhardt-web/compare/reinhardt-graphql@v0.4.0-alpha.23...reinhardt-graphql@v0.4.0-alpha.24) - 2026-12-31

### Documentation

- update version references to v0.3.26
- update version references to v0.3.27

### Maintenance

- *(sync)* merge main into develop/0.4.0

## [0.4.0-alpha.23](https://github.com/kent8192/reinhardt-web/compare/reinhardt-graphql@v0.4.0-alpha.22...reinhardt-graphql@v0.4.0-alpha.23) - 2026-11-28

### Fixed

- *(graphql)* remove the unused async-graphql-warp dependency

## [0.4.0-alpha.16](https://github.com/kent8192/reinhardt-web/compare/reinhardt-graphql@v0.4.0-alpha.15...reinhardt-graphql@v0.4.0-alpha.16) - 2026-09-23

### Documentation

- *(security)* document the 0.3.17 GraphQL compatibility exception
- update version references to v0.3.17

### Fixed

- fix!(graphql): validate operations after request preparation

### Maintenance

- *(sync)* merge main into develop/0.4.0

### Security

- *(graphql)* enforce gRPC operation classes

### Testing

- *(graphql)* initialize DI fixture registrations once

## [0.4.0-alpha.9](https://github.com/kent8192/reinhardt-web/compare/reinhardt-graphql@v0.4.0-alpha.8...reinhardt-graphql@v0.4.0-alpha.9) - 2026-08-23

### Documentation

- *(security)* define UI and transport boundaries
- *(security)* qualify remaining raw boundaries
- update version references to v0.3.9
- update version references to v0.3.10

### Fixed

- *(security)* qualify boundary control ownership
- *(security)* qualify boundary control ownership
- *(security)* qualify boundary control ownership

### Maintenance

- merge main into develop/0.4.0

## [0.4.0-alpha.2](https://github.com/kent8192/reinhardt-web/compare/reinhardt-graphql@v0.4.0-alpha.1...reinhardt-graphql@v0.4.0-alpha.2) - 2026-07-23

### Documentation

- *(di)* document mutable injection patterns

### Fixed

- *(di)* forward GraphQL and gRPC injection patterns
- *(di)* preserve handler injection argument order

## [0.4.0-alpha.1](https://github.com/kent8192/reinhardt-web/compare/reinhardt-graphql@v0.3.2...reinhardt-graphql@v0.4.0-alpha.1) - 2026-07-21

### Fixed

- *(release)* restore develop prerelease lifecycle

### Maintenance

- merge develop/0.4.0 into remove-anyhow branch

## [0.3.26](https://github.com/kent8192/reinhardt-web/compare/reinhardt-graphql@v0.3.25...reinhardt-graphql@v0.3.26) - 2026-12-15

### Fixed

- *(graphql)* remove the unused async-graphql-warp dependency

## [0.3.17](https://github.com/kent8192/reinhardt-web/compare/reinhardt-graphql@v0.3.16...reinhardt-graphql@v0.3.17) - 2026-09-13

### Documentation

- *(security)* document the 0.3.17 GraphQL compatibility exception

### Fixed

- fix!(graphql): validate operations after request preparation

### Security

- *(graphql)* enforce gRPC operation classes

### Testing

- *(graphql)* initialize DI fixture registrations once

### Security

- [**breaking**] **0.3.17 security exception:** Enforce gRPC operation classes
  on the final document after schema extensions prepare and parse the request.
  Build custom schemas with `GraphQLGrpcService::schema_builder` before calling
  `GraphQLGrpcService::new`, which now panics for unguarded schemas. Invalid
  subscription requests report stream status errors before resolver creation.
  See the [0.3.17 migration guide](https://github.com/kent8192/reinhardt-web/blob/main/instructions/MIGRATION_0.3.17.md)
  for the required changes and the scope of this patch compatibility exception.

## [0.3.9](https://github.com/kent8192/reinhardt-web/compare/reinhardt-graphql@v0.3.8...reinhardt-graphql@v0.3.9) - 2026-08-21

### Documentation

- *(security)* define UI and transport boundaries
- *(security)* qualify remaining raw boundaries

### Fixed

- *(security)* qualify boundary control ownership
- *(security)* qualify boundary control ownership
- *(security)* qualify boundary control ownership

## [0.3.0](https://github.com/kent8192/reinhardt-web/compare/reinhardt-graphql@v0.2.2...reinhardt-graphql@v0.3.0) - 2026-06-28

Stable release of `reinhardt-graphql` for the Reinhardt 0.3.0 line. This
entry consolidates the 0.3.0 release-candidate series into one
stable release section.

### Migration Notes

- Review the root CHANGELOG and `instructions/MIGRATION_0.3.md` before upgrading from 0.2.x.

### Maintenance

- merge main into develop/0.3.0

## [0.2.2](https://github.com/kent8192/reinhardt-web/compare/reinhardt-graphql@v0.2.1...reinhardt-graphql@v0.2.2) - 2026-06-25

### Documentation

- update version references to v0.2.1

## [0.2.0](https://github.com/kent8192/reinhardt-web/compare/reinhardt-graphql@v0.1.3...reinhardt-graphql@v0.2.0) - 2026-06-11

Stable release of `reinhardt-graphql` for the Reinhardt 0.2.0 line. This
entry consolidates the 0.2.0 release-candidate series into one
stable release section.

### Migration Notes

- Review the breaking changes listed below before upgrading from 0.1.x.
- See the root CHANGELOG and `instructions/MIGRATION_0.2.md` for cross-crate migration guidance.

### Changed

- [**breaking**] align develop/0.2.0 with main, preserving 8 feature crates

### Fixed

- *(ci)* recover develop release-plz prerelease

## [0.1.0](https://github.com/kent8192/reinhardt-web/compare/reinhardt-graphql@v0.1.0-rc.30...reinhardt-graphql@v0.1.0) - 2026-05-22

Initial stable release of `reinhardt-graphql` as part of the
reinhardt-web 0.1.0 release. Wires an async-graphql-based server into
reinhardt-web's routing, dependency injection, and per-request scope
model.

For the workspace-wide release narrative, see the [root CHANGELOG](https://github.com/kent8192/reinhardt-web/blob/main/CHANGELOG.md#010---2026-05-22).
Per-prerelease history is in the [Release Discussions](https://github.com/kent8192/reinhardt-web/discussions/categories/release).

### Capabilities at 0.1.0

- **GraphQL handlers with DI** — handler macros fork the
  `InjectionContext` per request, so resolvers can declare
  `Depends<T>` parameters and obtain request-scoped services without
  smuggling state through `async_graphql::Context`.
- **Query complexity & depth limits** — `QueryLimits` enforces field
  counts (with inline-fragment and block-string awareness),
  validates names by Unicode scalar count, and exits counting paths
  early on multi-byte input.
- **Subscription backpressure** — subscriptions propagate stream
  errors to GraphQL clients instead of silently dropping them, and
  carry backpressure on subscription channels.
- **Resilient runtime locks** — `RwLock` use was migrated off raw
  `unwrap()` to a poison-recovery pattern centralised in a logging
  helper, so a single panicked task no longer poisons the server.
- **Reinhardt facade re-exports** — base async-graphql types are
  re-exported through the reinhardt facade, so user crates can take
  a single workspace dependency.
- **UUID v7 by default** — generated identifiers in graphql-touching
  paths follow the workspace-wide migration to UUID v7 (with v4
  retained for security-sensitive tokens).

### Notable Breaking Changes

- **`Injected<T>` deprecated** ([#3631](https://github.com/kent8192/reinhardt-web/discussions/3631))
  — resolver injection sites move to `Depends<T>` and lose the
  implicit `Clone` bound.

### Migration Notes

See the [root CHANGELOG migration guide](https://github.com/kent8192/reinhardt-web/blob/main/CHANGELOG.md#migration-guide)
for the DI changes. GraphQL-specific resolvers require no further
rewrite: existing async-graphql schemas continue to work; only
`Injected<T>` → `Depends<T>` at resolver entry points needs to
be applied.
