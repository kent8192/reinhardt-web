# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.4.0-alpha.24](https://github.com/kent8192/reinhardt-web/compare/reinhardt-di-macros@v0.4.0-alpha.23...reinhardt-di-macros@v0.4.0-alpha.24) - 2026-12-30

### Fixed

- *(di-macros)* honor #[inject(cache = false)] and validate #[inject] options
- *(macros,di)* reject singleton cache=false contradiction, wire uncached registry fallback, and add runtime tests

## [0.4.0-alpha.21](https://github.com/kent8192/reinhardt-web/compare/reinhardt-di-macros@v0.4.0-alpha.20...reinhardt-di-macros@v0.4.0-alpha.21) - 2026-10-18

### Maintenance

- *(sync)* merge main into develop/0.4.0

## [0.4.0-alpha.19](https://github.com/kent8192/reinhardt-web/compare/reinhardt-di-macros@v0.4.0-alpha.18...reinhardt-di-macros@v0.4.0-alpha.19) - 2026-10-03

### Fixed

- *(di)* preserve provider function braces in cargo fix

### Maintenance

- chore!(sync): merge main into develop/0.4.0

## [0.4.0-alpha.2](https://github.com/kent8192/reinhardt-web/compare/reinhardt-di-macros@v0.4.0-alpha.1...reinhardt-di-macros@v0.4.0-alpha.2) - 2026-07-23

### Fixed

- *(di)* forward provider injection patterns

### Fixed

- Preserve mutable and destructured `#[inject]` provider parameter patterns.

## [0.4.0-alpha.1](https://github.com/kent8192/reinhardt-web/compare/reinhardt-di-macros@v0.3.2...reinhardt-di-macros@v0.4.0-alpha.1) - 2026-07-21

### Fixed

- *(release)* restore develop prerelease lifecycle

### Maintenance

- merge main into develop/0.4.0

## [0.3.21](https://github.com/kent8192/reinhardt-web/compare/reinhardt-di-macros@v0.3.20...reinhardt-di-macros@v0.3.21) - 2026-10-05

### Fixed

- *(di)* preserve provider function braces in cargo fix

## [0.3.0](https://github.com/kent8192/reinhardt-web/compare/reinhardt-di-macros@v0.2.0...reinhardt-di-macros@v0.3.0) - 2026-06-28

Stable release of `reinhardt-di-macros` for the Reinhardt 0.3.0 line. This
entry consolidates the 0.3.0 release-candidate series into one
stable release section.

### Migration Notes

- Review the root CHANGELOG and `instructions/MIGRATION_0.3.md` before upgrading from 0.2.x.

### Added

- feat!(di): introduce keyed injectable provider outputs
- *(di)* add wasm parity stubs for injectable macros

### Fixed

- *(di)* support trait-based inject wrapper resolution
- *(di)* preserve Depends inject fallback

## [0.2.0](https://github.com/kent8192/reinhardt-web/compare/reinhardt-di-macros@v0.1.3...reinhardt-di-macros@v0.2.0) - 2026-06-11

Stable release of `reinhardt-di-macros` for the Reinhardt 0.2.0 line. This
entry consolidates the 0.2.0 release-candidate series into one
stable release section.

### Migration Notes

- Update macro consumers to the `Depends<T>` dependency contract.
- See [`instructions/MIGRATION_0.2.md`](../../../instructions/MIGRATION_0.2.md) for the workspace migration checklist.

### Breaking Changes

- *(di)* [**breaking**] remove Injected and OptionalInjected (refs [[#4520](https://github.com/kent8192/reinhardt-web/issues/4520)](https://github.com/kent8192/reinhardt-web/issues/4520))

### Added

- *(di)* [**breaking**] remove Injected and OptionalInjected (refs [[#4520](https://github.com/kent8192/reinhardt-web/issues/4520)](https://github.com/kent8192/reinhardt-web/issues/4520))
- *(di)* add DependsResult and DependsOption sugar type aliases

### Changed

- *(di)* delete deprecated Injected<T> and OptionalInjected<T> types
- [**breaking**] align develop/0.2.0 with main, preserving 8 feature crates

### Fixed

- *(di)* resolve DependsResult/DependsOption field injection from registry
- *(ci)* recover develop release-plz prerelease

### Documentation

- *(release)* enforce public API doc coverage
- recommend Result return types for injectable factories

## [0.1.0](https://github.com/kent8192/reinhardt-web/compare/reinhardt-di-macros@v0.1.0-rc.30...reinhardt-di-macros@v0.1.0) - 2026-05-22

Initial stable release of `reinhardt-di-macros` as part of the
reinhardt-web 0.1.0 release. Provides the procedural macros that drive
the DI runtime: `#[inject]`, `#[injectable]`, `#[injectable_factory]`,
and `#[scope(...)]`.

For the workspace-wide release narrative, see the [root CHANGELOG](https://github.com/kent8192/reinhardt-web/blob/main/CHANGELOG.md#010---2026-05-22).
Per-prerelease history is in the [Release Discussions](https://github.com/kent8192/reinhardt-web/discussions/categories/release).

### Capabilities at 0.1.0

- **`Depends<T>`-typed `#[inject]` parameters** — the macro accepts
  `#[inject] Depends<T>` (the unified shape) and emits the right
  resolver call; legacy `Arc<T>` parameters were removed during the
  rc cycle.
- **`#[injectable]` with auto-Clone** — derives `Clone` for
  injectable types so the runtime can hand out cached copies without
  callers spelling out the bound.
- **`#[injectable_factory]` with `Depends<T>` support** — generates
  an `Injectable` impl that participates in registry lookup,
  forwards to `Injectable::inject()` for non-`Depends` params, and
  wraps factory bodies in a cycle-detection scope.
- **Qualified type-name registration** — emitted code registers
  qualified names with the registry, enabling
  `FrameworkTypeOverride` validation and richer diagnostics.
- **Single-attribute scope argument** — `(scope = "request")` is the
  canonical form; the older `#[scope(...)]` literal alternation is
  documented as deprecated in the rc cycle.
- **Compile-time hygiene** — rejects unknown macro arguments,
  validates type paths, generates names safely, and routes
  `async_trait` through reinhardt-core so users do not need to add
  the dependency themselves.

### Notable Breaking Changes

- **`#[inject]` parameter type unification** — see
  [#3628](https://github.com/kent8192/reinhardt-web/discussions/3628).
- **`Injected<T>` deprecated** — see
  [#3631](https://github.com/kent8192/reinhardt-web/discussions/3631).

### Migration Notes

See the [root CHANGELOG migration guide](https://github.com/kent8192/reinhardt-web/blob/main/CHANGELOG.md#migration-guide).
Macro-side changes are mostly mechanical (`Arc<T>` → `Depends<T>` on
`#[inject]` parameters and on `#[injectable_factory]` arguments); the
attribute-ordering requirement is documented in the crate's compile-fail
tests.
