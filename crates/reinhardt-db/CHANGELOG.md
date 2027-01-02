# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.4.0-alpha.25](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.4.0-alpha.24...reinhardt-db@v0.4.0-alpha.25) - 2027-01-02

### Changed

- refactor!(db): remove Operation::RunRust and RunCode and reject leftover RunRust sources

### Fixed

- *(db)* reject aliased RunRust struct paths in migration parsers and upgrader

## [0.4.0-alpha.24](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.4.0-alpha.23...reinhardt-db@v0.4.0-alpha.24) - 2027-01-01

### Added

- *(db)* add typed JSON key lookups, containment, ordering, and grouping
- *(db)* add PostgreSQL privilege migration operations

### Documentation

- restore the short intra-doc links

### Fixed

- *(db)* restore FieldRef::contains signature and expose FieldRef::json_contains
- *(query)* avoid panic in SQLite JSONPath formatting and cover DML guards
- *(db)* expose root array index method and document key vs index container semantics
- *(db)* keep grouped JSON queries model-shaped and validated
- *(query,db)* enforce privilege grantor/column checks and MySQL/PUBLIC validation
- *(query,db)* reconcile with develop/0.4.0 and fix RLS inline rendering, validation, and database_only
- *(db)* fix composite PK reload/upsert events, before_commit outcome, and ?Sized bounds
- *(core,db)* keep stream escape check across Poll::Pending, fix SemVer, and integrate with write events
- *(db)* reconcile develop/0.4.0, enforce transaction-escape on guard, and fix doc/error handling
- *(ci)* format shared develop sources and reconcile affected SQL fingerprints
- *(db)* compile advisory lock cancellation test fixtures
- *(db)* execute privilege changes as the checked object owner
- *(db)* rebuild rollback states of tables with deferrable foreign keys
- *(db)* carry relationship timing into generated migrations
- *(db)* reject deferrable constraints added to existing MySQL tables
- *(db,admin)* follow chained references to the declared column type

### Testing

- *(db)* add cross-backend JSON key lookup and EXPLAIN integration matrix
- *(db)* update JSON containment calls and cover ambiguous SQLite key rejection
- *(db)* cover JSON key vs index semantics and SQLite backslash/space keys
- *(db)* list Privilege in the exhaustive Operation match fixture
- *(db)* name the timing cases by absolute path
- *(migrations)* cover the unique index of self-references without pgvector

## [0.4.0-alpha.23](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.4.0-alpha.22...reinhardt-db@v0.4.0-alpha.23) - 2026-11-28

### Fixed

- *(deps)* remove legacy aws tls from the stable line

### Maintenance

- *(sync)* merge main into develop/0.4.0
- *(sync)* refresh develop/0.4.0 merge base

## [0.4.0-alpha.22](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.4.0-alpha.21...reinhardt-db@v0.4.0-alpha.22) - 2026-10-22

### Added

- *(macros,db)* [**breaking**] lead foreign keys with columns shared by both models

### Fixed

- *(deps)* remove legacy aws sdk tls transports

### Security

- Use the current AWS SDK HTTPS transport for DynamoDB without the legacy TLS dependency chain.

## [0.4.0-alpha.21](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.4.0-alpha.20...reinhardt-db@v0.4.0-alpha.21) - 2026-10-18

### Added

- *(query)* add owned SQLx argument adaptation
- *(query)* add checked numeric PostgreSQL epoch extraction
- *(db)* execute generated queries with native owned arguments
- *(db)* bind generated transaction queries and streams natively
- *(db)* bind generic ORM execution with native arguments
- *(db)* add constructors and builders for migration state and introspection types
- feat!(db): make migration operation and state types non-exhaustive

### Changed

- *(db)* consume generated content type arguments
- *(orm)* own generated async query arguments
- *(orm)* execute querysets with native generated arguments
- *(orm)* preserve native arguments through typed upserts
- *(orm)* retain native arguments in relationship accessors
- *(orm)* execute manager CRUD with native arguments
- *(orm)* bind bulk update CASE values natively
- *(orm)* bind native values for bulk model inserts
- *(auth)* bind native session persistence statements
- *(db)* bind native backend builder statements
- *(db)* bind backend insert statements
- *(db)* build typed MySQL insert ID operations
- *(db)* build typed Session model reads
- *(db)* generate session arguments from typed values

### Documentation

- *(orm)* reflow hybrid DML identifier quoting note
- *(orm)* note case-sensitive and MySQL quoting effects of DML identifiers

### Fixed

- *(db)* bypass incompatible PostgreSQL generated statement caches
- *(db)* build typed backend analysis statements
- *(db)* build portable case-insensitive filters
- *(db)* build typed inclusive range predicates
- *(db)* build typed legacy arithmetic expressions
- *(db)* bind legacy case conditions structurally
- *(db)* keep builder array validation available with postgres only
- *(db)* preserve array arguments for raw-only custom backends
- *(db)* truncate generated temporal arguments to microseconds

### Security

- *(orm)* quote identifiers in hybrid DML and bulk update builders

### Testing

- *(db)* refresh generated execution regression contracts
- *(db)* build introspection fixtures through constructors

### Breaking Changes

- The migration enums `Operation`, `OperationStatement`, `Constraint`, `IndexType`, and `FieldType` are now `#[non_exhaustive]` (#6511). Existing variants remain constructible, so migration source files keep compiling, but downstream `match` expressions need a wildcard arm. When the caller interprets migrations, that arm should return an explicit unsupported-operation or unsupported-type error rather than silently skipping the value.
- The migration state, introspection, and registry structs `FieldState`, `ModelState`, `ProjectState`, `introspection::DatabaseSchema`, `TableInfo`, `ColumnInfo`, `ModelMetadata`, and `FieldMetadata` are now `#[non_exhaustive]` (#6511). Replace external struct literals with the constructors and builders: `FieldState::new(..).with_param(..)`, `ModelState::new(..).with_table_name(..).with_field(..)`, `ProjectState::new().with_model(..)`, `DatabaseSchema::new().with_table(..)`, `TableInfo::new(..).with_column(..)`, and `ColumnInfo::new(..).with_default(..)`. Struct update syntax (`..Default::default()`) does not bypass the restriction. Public fields remain readable and assignable, and JSON tags, field names, and migration-source round trips are unchanged.

## [0.4.0-alpha.20](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.4.0-alpha.19...reinhardt-db@v0.4.0-alpha.20) - 2026-10-06

### Documentation

- *(db)* clarify the insert builder NULL parameter contract

## [0.3.27](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.3.26...reinhardt-db@v0.3.27) - 2026-12-30

### Deprecated

- *(db)* deprecate RunRust and RunCode

### Fixed

- *(db)* reject RunRust migrations instead of recording them as applied
- *(db)* pre-validate RunRust batches, preserve .into() forms, and align to_reverse_sql

### Maintenance

- auto-fix fmt and clippy

### Testing

- *(db)* cover RunRust apply, plan, fake, and rollback behavior

## [0.3.26](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.3.25...reinhardt-db@v0.3.26) - 2026-12-15

### Fixed

- *(deps)* remove legacy aws tls from the stable line
- *(deps)* remove the AWS Smithy compatibility pin

### Fixed

- Use the current AWS HTTPS transport for DynamoDB without retaining the legacy rustls 0.21 client.

## [0.3.25](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.3.24...reinhardt-db@v0.3.25) - 2026-10-20

### Fixed

- *(db)* keep QuerySet UnwindSafe with structured join conditions

### Other

- resolve conflicts with upstream main
- resolve conflicts with origin/main

### Testing

- *(db)* expect grouped CASE operands on MySQL and SQLite

## [0.3.24](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.3.23...reinhardt-db@v0.3.24) - 2026-10-14

### Fixed

- *(db)* emit nullability changes in forward AlterColumn SQL
- *(db)* keep NOT NULL when AlterColumn demotes a primary key
- *(security)* [**breaking**] preserve configuration and typed values in hardening

### Maintenance

- *(merge)* integrate main into security remediation branch

### Fixed

- Accept current-directory components in relative upload directories while retaining parent traversal and filename restrictions.


## [0.3.22](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.3.21...reinhardt-db@v0.3.22) - 2026-10-06

### Fixed

- *(migrations)* render binary fields as bytea on PostgreSQL
- *(features)* forward postgres model macros through facade

## [0.3.21](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.3.20...reinhardt-db@v0.3.21) - 2026-10-05

### Documentation

- *(db)* update Django composite key comparison

### Fixed

- *(db)* bound generated foreign-key constraint names
- *(orm)* match every composite key component when updating
- *(commands)* preserve installed migration scope and history
- *(migrations)* preserve scoped model move history
- *(commands)* resolve conditional migration dependencies
- *(orm)* avoid RETURNING in MySQL bulk create
- *(orm)* apply field metadata to MySQL bulk inserts
- *(orm)* preserve MySQL datetime and JSON bindings
- *(orm)* preserve MySQL bulk row semantics
- *(db)* preserve wide Session integer values

### Maintenance

- merge main into installed app migration fix
- *(orm)* merge main into MySQL bulk insert repair
- *(db)* merge main into insert-select conflict fix
- *(db)* reconcile MySQL conflict validation with main

### Testing

- *(db)* align negated filter SQL expectations
- *(db)* align standalone predicate SQL expectations

### Fixed

- *(commands)* resolve conditional migration dependencies
- *(orm)* avoid RETURNING in MySQL bulk create
- *(orm)* apply field metadata to MySQL bulk inserts
- *(orm)* preserve MySQL datetime and JSON bindings
- *(orm)* preserve MySQL bulk row semantics
- *(db)* preserve wide Session integer values
- *(sync)* reconcile migration and query regressions
- *(db)* keep generated array conversion available in minimal builds
- *(db)* preserve query builder parameter variants
- *(migrations)* resolve SQL assets in filesystem repository reads
- *(migrations)* confine repository source identity scans

### Maintenance

- *(orm)* merge main into MySQL bulk insert repair
- *(db)* merge main into insert-select conflict fix
- *(db)* reconcile MySQL conflict validation with main
- *(sync)* merge main into develop/0.4.0
- reduce integration test build disk usage

### Testing

- *(db)* align standalone predicate SQL expectations
- *(db)* align integration expectations with generated bindings
- *(db)* gate zero-sentinel model fixtures on migrations

### Added

- PostgreSQL sequence options, literal schema identifiers, and structured identity definitions (#6506).
- Typed sequence/identity migration operations, app declarations, catalog comparison, source/JSON replay, and schema rollback.

### Fixed

- Native PostgreSQL NULL parameters infer their type from SQL context instead
  of declaring INT4, allowing nullable TIMESTAMPTZ and UUID inserts (#6631).

- Preserve targetless SQLite `ON CONFLICT DO UPDATE` in value and SELECT INSERT
  builders instead of silently issuing an ordinary INSERT. Targetless updates
  require SQLite 3.35.0 or later. Preserve `RETURNING` after the conflict action
  and disambiguate targetless SELECT sources, including compound queries.

- Preserve NULL element positions when decoding supported PostgreSQL scalar
  arrays, including the distinction between SQL NULL and empty arrays.
- Preserve unsigned composite primary keys instead of wrapping to a signed key
  or clamping to `i64::MAX`. PostgreSQL and SQLite reject overflow with a
  redacted type error before execution; MySQL binds the original `u64`.

### Breaking Changes

- `QueryValue::Null` no longer declares an INT4 PostgreSQL parameter. SQL that
  relied on that implicit type may need an explicit cast. For example,
  `SELECT $1 IS NULL` now returns SQLSTATE `42P18` when passed a NULL parameter.

- `Operation` gains `Sequence` and `Identity` variants. Exhaustive downstream matches need corresponding arms.
- `ProjectState`, catalog/schema structs, and column schema payloads gain metadata fields. Prefer constructors/builders over struct literals. Legacy column JSON/source remains readable.
- `QueryValue` adds seven `Nullable*Array(Vec<Option<T>>)` variants.
  Update exhaustive matches to handle the new variants. Existing non-nullable
  array constructors and payload types are unchanged.

- Add `QueryValue::Uint(u64)` for unsigned query parameters, including
  `LIMIT`/`OFFSET`. Exhaustive matches must handle the new variant. MySQL
  result values above `i64::MAX` now use `Uint` instead of decimal text.

### Migration guide

For native PostgreSQL queries with NULL parameters, provide a type through a
destination column, a typed expression, or a cast. Change `SELECT $1 IS NULL`
to `SELECT $1::INTEGER IS NULL` to preserve its previous integer context, or
cast to the intended type, such as `TIMESTAMPTZ` or `UUID`. This behavior takes
effect in the next 0.4.0 development release; no schema or data migration is
required. Queries whose destination columns already supply the type need no
changes.

Custom executors must bind unsigned values with their native driver codec or
check conversion to the backend's signed type and return
`DatabaseErrorKind::Type` on overflow. See the
[unsigned query value migration guide](../../docs/migration/0.4.0-unsigned-query-values.md)
for a checked conversion example. No schema or stored-key migration is needed.

## [0.4.0-alpha.19](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.4.0-alpha.18...reinhardt-db@v0.4.0-alpha.19) - 2026-10-03

### Fixed

- *(migrations)* accept literal string conversions
- *(orm)* match every composite key component when updating
- *(orm)* round-trip binary composite keys through viewsets
- *(macros)* preserve field policy metadata in composite keys

### Maintenance

- *(orm)* merge develop/0.4.0 into composite key codecs
- chore!(sync): merge main into develop/0.4.0
- *(sync)* merge main into develop/0.4.0

### Breaking Changes

- Preserve `i32` native query parameters as `QueryValue::Int32(i32)` so
  PostgreSQL resolves `integer` function overloads. Exhaustive `QueryValue`
  matches must handle the new variant. `QueryValue::from(i32)` and the Query
  value conversion paths now return `Int32`; use an `i64` or explicit
  `QueryValue::Int(i64)` to retain `bigint` binding. Result-row integer
  normalization is unchanged.

### Changed

- **Breaking:** Classify the `IntoPrimaryKey<T>` implementations for `String`
  and `&str` introduced by PR #6423 as source-breaking: they overlap with
  previously legal downstream text-key implementations and produce E0119.
  Generated relationship and Info builders continue to accept raw text keys.

### Migration guide

Before compiling against a revision containing PR #6423, remove downstream
`IntoPrimaryKey<LocalModel>` implementations for `String` and `&str` when the
model's primary key is `String`. Identity conversion is supplied by the
framework, so calls such as `builder.node("peer-001").finish()` keep working.
Move application-specific normalization or other conversion behavior to a
local newtype implementing `IntoPrimaryKey<LocalModel>` and pass that newtype to
the setter. No schema or stored-key migration is required.

The `reinhardt-db@v0.4.0-alpha.18` tag already contains the implementations;
this entry corrects their compatibility classification. See the
[complete migration guide](../../docs/migration/0.4.0-string-primary-key-conversions.md)
for before/after examples, the supported extension point, and design alternatives.

## [0.4.0-alpha.18](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.4.0-alpha.17...reinhardt-db@v0.4.0-alpha.18) - 2026-09-27

### Documentation

- update version references to v0.3.18
- update version references to v0.3.19
- update version references to v0.3.20
- *(db)* update Django composite key comparison

### Fixed

- *(db)* bound generated foreign-key constraint names

### Maintenance

- merge main into develop/0.4.0

## [0.4.0-alpha.17](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.4.0-alpha.16...reinhardt-db@v0.4.0-alpha.17) - 2026-09-25

### Fixed

- *(ci)* refresh standalone example dependencies
- *(commands)* address capability review findings
- *(commands)* resolve follow-up capability review

## [0.4.0-alpha.16](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.4.0-alpha.15...reinhardt-db@v0.4.0-alpha.16) - 2026-09-23

### Fixed

- *(db)* reload get-or-create winners after alternate unique races
- *(deps)* constrain incompatible AWS Smithy releases

### Testing

- *(db)* standardize race recovery tests

## [0.4.0-alpha.15](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.4.0-alpha.14...reinhardt-db@v0.4.0-alpha.15) - 2026-09-10

### Added

- *(db)* upgrade legacy migration sources

### Maintenance

- chore!(sync): merge main into develop/0.4.0

### Testing

- *(migrations)* enforce exact source upgrade assertions

## [0.4.0-alpha.14](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.4.0-alpha.13...reinhardt-db@v0.4.0-alpha.14) - 2026-09-07

### Fixed

- *(ci)* use spaces in database error doc example
- *(deps)* remove resolved tinyvec compatibility pins

### Maintenance

- merge develop/0.4.0 into constraint violation design
- merge develop/0.4.0 into ModelForm contract branch

### Testing

- pin tinyvec 1.12.0 in isolated consumer fixtures

### Testing

- *(db)* remove obsolete tinyvec version pins from isolated consumer fixtures

### Changed

- Version generated migration sources with `// reinhardt-migration-source: 1`
  and emit constructors/builders for framework-owned migration values.
- Validate marked source syntax, reject cfg-gated entrypoints with differing
  semantics, and preserve UTF-8 BOM prefixes during source upgrades.
- Mark `Migration`, `PartitionDef`, `InterleaveSpec`, `ColumnDefinition`,
  `GeneratedColumnDefinition`, and `BulkLoadOptions` as non-exhaustive. Replace
  direct struct literals with their constructors/builders.

### Migration guide

Run `reinhardt-admin migrations upgrade-source migrations` before updating the
framework dependency. Use `--check` in CI to reject unconverted sources; the
command is offline and preserves custom spans. Legacy struct fields with
attributes are rejected instead of being rewritten without their conditional
semantics. The generated-source builder APIs remain supported through the next
breaking boundary.

## [0.4.0-alpha.11](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.4.0-alpha.10...reinhardt-db@v0.4.0-alpha.11) - 2026-08-27

### Documentation

- update version references to v0.3.13

### Fixed

- *(db)* remove redundant rustdoc link target

### Maintenance

- merge main into develop/0.4.0

## [0.4.0-alpha.10](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.4.0-alpha.9...reinhardt-db@v0.4.0-alpha.10) - 2026-08-25

### Fixed

- *(migrations)* preserve declarative partial indexes
- *(migrations)* preserve partial index metadata
- *(migrations)* preserve partial index definitions
- *(migrations)* preserve index rollback metadata
- *(db)* preserve legacy index replay semantics
- *(db)* preserve vector index replacement rollback

### Maintenance

- merge main into develop/0.4.0

### Testing

- *(db)* align migration compatibility contracts

## [0.3.18](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.3.17...reinhardt-db@v0.3.18) - 2026-09-16

### Fixed

- *(deps)* constrain AWS Smithy releases on the stable line

## [0.3.16](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.3.15...reinhardt-db@v0.3.16) - 2026-09-08

### Maintenance

- update Cargo.toml dependencies

## [0.3.15](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.3.14...reinhardt-db@v0.3.15) - 2026-09-01

### Maintenance

- update Cargo.toml dependencies

## [0.3.14](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.3.13...reinhardt-db@v0.3.14) - 2026-08-29

### Maintenance

- update Cargo.toml dependencies

## [0.3.13](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.3.12...reinhardt-db@v0.3.13) - 2026-08-27

### Fixed

- *(db)* remove redundant rustdoc link target

## [0.3.12](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.3.11...reinhardt-db@v0.3.12) - 2026-08-25

### Maintenance

- update Cargo.toml dependencies

## [0.3.11](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.3.10...reinhardt-db@v0.3.11) - 2026-08-24

### Fixed

- *(migrations)* preserve default foreign-key indexes
- *(migrations)* satisfy clippy for index registration
- *(migrations)* preserve foreign-key index state
- *(db)* preserve replayed index semantics
- *(db)* preserve advanced index migration state
- *(db)* preserve named index migration semantics
- *(db)* preserve named index replay semantics
- *(db)* preserve index metadata during replay
- *(db)* stabilize unique constraint replay
- *(db)* close post-merge migration review findings

## [0.4.0-alpha.9](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.4.0-alpha.8...reinhardt-db@v0.4.0-alpha.9) - 2026-08-23

### Documentation

- *(views)* explain request-scoped model viewsets
- update version references to v0.3.9
- update version references to v0.3.10
- *(security)* document stable advisory fixes

### Fixed

- *(db)* parse viewset primary keys into typed filters
- *(db)* preserve typed aliases in route filters
- *(db)* reject lossy Any query bindings
- *(db)* execute querysets through Session
- *(db)* decode auto fields with field context
- *(db)* preserve temporal precision in session lists
- *(orm)* close request-scoping review gaps
- *(orm)* bind scoped mutations atomically
- *(orm)* bind scoped mutations atomically
- *(orm)* preserve typed field metadata
- *(orm)* preserve typed field metadata
- *(orm)* preserve safe query boundaries
- *(orm)* track new objects and decimal keys
- *(orm)* reject incomplete primary-key updates
- *(orm)* preserve insert and float semantics
- *(views)* normalize custom manager filter columns
- *(orm)* preserve typed insert values
- *(orm)* retain assigned natural primary keys
- *(views)* normalize scoped manager querysets
- *(query)* preserve empty scope negation
- *(orm)* preserve mapped array values
- *(orm)* preserve scoped field types and hstore writes
- *(orm)* preserve scoped and declared field types
- *(orm)* preserve generated keys and type bindings
- *(views)* preserve scoped annotation fields
- *(orm)* preserve declared array element types
- *(views)* preserve subquery scope fields
- *(views)* preserve correlated scope fields
- *(db)* rewrite correlated arrays and scopes
- *(views)* harden scoped field mapping
- *(views)* preserve model-shaped scoped querysets
- *(orm)* preserve typed array and foreign-key values
- *(orm)* preserve model session query state
- *(orm)* close request scoping review edge cases
- *(orm)* simplify generated primary-key skip condition
- *(orm)* compile test-only filter helpers under cfg(test)
- *(orm)* reject tautological WHERE on delete and update
- *(orm)* treat empty NOT IN as tautological WHERE
- *(security)* parameterize legacy Q filters
- fix!(security): document Q filter migration
- *(orm)* preserve scoped queryset constraints

### Maintenance

- auto-fix fmt and clippy
- auto-fix fmt and clippy
- merge main into develop/0.4.0

### Testing

- *(ci)* align request-scoping regression expectations
- *(orm)* expect quoted identifiers in Q::to_sql assertions

## [0.4.0-alpha.8](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.4.0-alpha.7...reinhardt-db@v0.4.0-alpha.8) - 2026-08-22

### Documentation

- *(db)* remove redundant rustdoc link targets
- *(db)* restore rustdoc targets that do not resolve locally

### Fixed

- *(db)* execute scoped querysets through sessions
- *(db)* preserve typed temporal query values
- *(orm)* close request-scoping review gaps
- *(orm)* lock scoped mutation rows
- *(orm)* lock scoped mutation rows
- *(orm)* preserve typed field metadata
- *(orm)* preserve typed field metadata
- *(orm)* preserve scoped primary-key types
- *(orm)* parse displayed timestamp keys
- *(orm)* secure session-backed scoped reads
- *(orm)* use backend-safe mutation rechecks
- *(orm)* preserve typed manual primary keys
- *(orm)* avoid unsupported MySQL lock targets
- *(db)* avoid MySQL nullable relation locks
- *(db)* decode offset-free ISO timestamps
- *(db)* preserve mysql recheck locks
- *(orm)* lock scoped subqueries and classify datetime keys
- *(views)* serialize scoped subquery mutations
- *(orm)* serialize scoped join mutations
- *(orm)* reject unsafe mutation scopes
- *(orm)* render scope subqueries per backend
- *(orm)* preserve backend derived sources and lock guards
- *(orm)* support derived sources in session queries
- *(orm)* harden scoped model query locks
- *(orm)* allow prefetch-only model querysets
- *(orm)* close scoped query edge cases
- *(orm)* close request scoping review edge cases
- *(orm)* gate unused model select helper behind tests

### Styling

- *(orm)* format join alias collection

### Testing

- *(db)* use rstest for timestamp regression

## [0.4.0-alpha.7](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.4.0-alpha.6...reinhardt-db@v0.4.0-alpha.7) - 2026-08-19

### Documentation

- update version references to v0.3.3
- update version references to v0.3.6
- update version references to v0.3.7
- update version references to v0.3.8

### Fixed

- *(orm)* bind explicit queryset parameters
- *(orm)* reject oversized queryset bind values
- *(orm)* keep UUID-looking filters as text
- *(orm)* bind typed temporal filter values
- *(orm)* retain UUID filter bindings
- *(orm)* preserve UUID primary key bindings
- *(db)* preserve primary key binding types
- *(db)* preserve composite model primary keys
- *(db)* support scalar primary key filters
- *(db)* preserve custom primary key lookups
- *(db)* retain numeric custom primary key filters
- *(db)* retain primary key fallback for aliases
- *(model)* preserve string primary key bindings
- *(orm)* preserve manual numeric primary key bindings
- *(orm)* retain primary key newtype compatibility
- *(orm)* bind many-to-many query values
- *(orm)* preserve many-to-many key types
- *(db)* update stale Jsonb test references

### Maintenance

- merge main into primary key binding fix
- merge main into develop/0.4.0

### Security

- *(orm)* preserve exact custom primary key bindings

### Testing

- *(db)* use rstest for numeric primary key fallback
- *(migrations)* cover operation token generation
- *(migrations)* cover remaining token branches
- *(orm)* cover typed query compilation
- *(orm)* cover custom manager contracts
- *(orm)* make custom manager defer observable
- *(db)* cover backend boundaries
- *(orm)* cover field deconstruction
- *(orm)* preserve related field case
- *(orm)* gate SQLite custom manager tests
- *(db)* cover pool contracts
- *(db)* assert connection timeout builder
- *(orm)* make pagination assertion deterministic
- *(db)* cover Codecov-reported ORM lines
- *(db)* cover aggregate expression branches
- *(db)* exercise pool event logger
- *(db)* cover migration AST parser
- *(db)* cover field migration operation paths
- *(db)* cover introspection parser branches
- *(db)* cover AST parser fallback

## [0.4.0-alpha.6](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.4.0-alpha.5...reinhardt-db@v0.4.0-alpha.6) - 2026-08-06

### Documentation

- *(release)* restore coherent alpha.3 references

## [0.4.0-alpha.5](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.4.0-alpha.4...reinhardt-db@v0.4.0-alpha.5) - 2026-08-05

### Fixed

- *(db)* align relationship imports with generated fields

### Other

- sync develop/0.4.0 and resolve review feedback

## [0.4.0-alpha.4](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.4.0-alpha.3...reinhardt-db@v0.4.0-alpha.4) - 2026-08-04

### Added

- *(migrations)* add strict squash catalog
- *(migrations)* make squash optimization barrier-aware
- *(migrations)* render and safely write squash sources

### Changed

- *(db)* accept dynamic ORM executors

### Documentation

- *(db)* document atomic transaction outcomes
- *(migrations)* document squash app validation
- *(commands)* document safe migration squashing
- *(commands)* clarify squash cleanup failures
- *(inspectdb)* describe unique target relationships

### Fixed

- *(forms)* harden generated form persistence semantics
- *(db)* preserve naive timestamp wall-clock values
- *(forms)* complete model-backed form submission
- *(forms)* harden native model form decoding
- *(db)* preserve naive datetime query parameters
- *(forms)* prevent duplicate MySQL form inserts
- *(forms)* prevent duplicate create retries
- *(forms)* defer uncertain generated keys
- *(forms)* synchronize defaults and persistence state
- *(forms)* synchronize transaction-backed form state
- *(forms)* preserve transactional retry semantics
- *(forms)* preserve inline uncertain create state
- *(db)* scope atomic outcomes to savepoints
- *(db)* decode MySQL UTC fields with model metadata
- *(forms)* preserve nested form retries
- *(forms)* align native form validation
- *(db)* read PostgreSQL naive migration timestamps
- *(forms)* address model form review feedback
- *(pgvector)* preserve vector index metadata
- *(orm)* preserve typed vector NULL bindings
- *(ci)* repair pgvector test coverage
- *(pgvector)* close migration and binding gaps
- *(migrations)* harden squash catalog validation
- *(migrations)* refine squash range boundaries
- *(migrations)* preserve squash alter boundaries
- *(migrations)* harden squash source persistence
- *(migrations)* validate rendered source payloads
- *(migrations)* reject root identity changes
- *(migrations)* verify root snapshot identity
- *(migrations)* reject lossy strict parsing
- *(migrations)* validate squash root before writes
- *(migrations)* strictly parse nested column payloads
- *(db)* make squash operation parsing lossless
- *(db)* validate nested squash domain metadata
- *(migrations)* reject duplicate strict fields
- *(db)* parse legacy migration metadata and serial fields
- *(db)* use explicit empty segment check
- *(db)* mark standard alter-column rendering as supported
- *(migrations)* harden squash range resolution
- *(migrations)* validate squash execution contracts
- *(migrations)* ignore Rust module files
- *(migrations)* preserve RunRust source operations
- *(migrations)* validate migration directory identity
- *(migrations)* omit selected swappable dependencies
- *(migrations)* preserve public source operations
- *(migrations)* validate squash dependency context
- *(migrations)* preserve squash dependency semantics
- *(migrations)* harden squash generation
- *(migrations)* preserve squash dependency semantics
- *(migrations)* honor replacement execution
- *(migrations)* normalize squash dependencies
- *(migrations)* preserve squash reduction barriers
- *(migrations)* resolve replacement state history
- *(migrations)* normalize replacement histories
- *(migrations)* preserve replacement history semantics
- *(migrations)* resolve nested replacement histories
- *(migrations)* retain replacement rollback order
- *(migrations)* reconcile nested replacement histories
- *(migrations)* preserve replacement ancestry
- *(migrations)* preserve CreateTable backend options
- *(migrations)* complete squash history reconciliation
- *(migrations)* handle squash review edge cases
- *(migrations)* cover squash review edge cases
- *(migrations)* preserve partial squash ordering
- *(ci)* restore test fixture and lint compliance
- *(migrations)* restore public squash range construction
- *(migrations)* cover nested replacement histories
- *(migrations)* preserve squash source semantics
- *(migrations)* reject non-portable swappable squashes
- *(migrations)* address visibility review feedback
- *(orm)* reload composite MySQL upserts by lookup
- *(orm)* gate MySQL reload on generated primary key
- *(migrations)* validate replacement sets before adoption
- *(inspectdb)* preserve unique target relationships

### Maintenance

- *(pgvector)* propagate native vector feature flags

### Other

- sync develop/0.4.0 into pgvector branch
- sync develop/0.4.0 into pgvector branch
- integrate develop migration updates

### Styling

- *(migrations)* format squash execution tests
- *(migrations)* simplify dependency collection

### Testing

- *(migrations)* align strict parser diagnostic
- *(migrations)* verify backend option rendering
- *(migrations)* correct optional dependency assertions
- *(orm)* mark upsert fixture fields as generated
- *(migrations)* align SQL fixtures with safe rendering
- *(inspectdb)* cover unique relationship variants
- *(migrations)* assert complete MySQL table comment SQL

### Breaking Changes

- Replace the string-map `Manager::get_or_create` API and remove
  `get_or_create_with_conn`, `get_or_create_queries`, and `get_or_create_sql`.
  Use the typed `get_or_create` and `update_or_create` builders with generated
  model field accessors; caller-owned update/create execution requires a
  write-intent `AtomicTransaction`.
- Typed upsert builders now require model-generated `field_*()` accessors.
  The safe `FieldRef::new` constructor remains available for validated,
  lower-level dynamic filtering, but its unverified result cannot be supplied
  to proof-requiring APIs.

## [0.4.0-alpha.2](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.4.0-alpha.1...reinhardt-db@v0.4.0-alpha.2) - 2026-07-23

### Added

- *(db)* [**breaking**] add Copy-safe injected connection handles

### Documentation

- *(db)* update database engine examples

### Fixed

- *(db)* restore URL-based backend owner connection

## [0.4.0-alpha.1](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.3.2...reinhardt-db@v0.4.0-alpha.1) - 2026-07-21

### Added

- *(db)* add typed JSON model fields

### Fixed

- *(db)* normalize gb freephone numbers
- *(db)* normalize phone dialing variants
- *(db)* bind typed JSON scalars as JSON
- *(db)* address typed JSON review feedback
- *(db)* preserve typed JSON values across ORM paths
- *(db)* preserve JSON provenance across backend paths
- *(testkit)* preserve model schema metadata
- *(db)* avoid reconnecting initialized global database
- *(db)* harden typed relation traversal
- *(orm)* close typed relation traversal gaps
- *(orm)* support manual relation targets
- *(orm)* harden typed relation query SQL
- *(orm)* map typed relation columns
- *(orm)* align typed relation join aliases
- *(db)* qualify annotations after relation joins
- *(db)* qualify typed relation query clauses
- *(db)* harden typed relation query rendering
- *(db)* rebase typed relation query aliases
- *(db)* validate typed relation load paths
- *(db)* preserve typed eager load query semantics
- *(orm)* rebase aliases after manual joins
- *(db)* make aggregate field mapping explicit
- *(db)* preserve count wildcard with relation joins
- *(orm)* reserve typed relation aliases
- *(orm)* guard composite typed relation paths
- *(migrations)* preserve model table identity
- *(build)* remove cfg alias macro semicolons
- *(migrations)* preserve renamed table identity
- *(migrations)* retain FK creates after table renames
- *(migrations)* preserve create model table names
- *(commands)* scope global migration validation
- *(migrations)* preserve physical model state
- *(migrations)* handle moved model table ownership in PR 5673
- *(ci)* restore merged ORM compatibility
- *(db)* preserve typed ORM values
- preserve structured database errors
- *(pages)* resolve server function set review findings
- *(db)* update legacy executor test errors
- restore atomic ORM release compatibility
- *(orm)* decode string decimals as floating values
- *(release)* restore develop prerelease lifecycle
- *(ci)* stabilize release test failures

### Maintenance

- merge latest main into develop forward-merge
- *(auth)* merge develop into password policy branch
- merge latest develop changes into typed JSON PR
- merge develop/0.4.0 into typed traversal branch
- refresh main forward merge from develop/0.4.0
- merge develop/0.4.0 into table-name branch

### Other

- resolve develop/0.4.0 into model enum fields
- integrate latest enum field branch updates
- sync develop/0.4.0 into server function set

### Styling

- *(db)* format query annotation rendering

### Testing

- *(db)* preserve migration model identity on table rename
- *(migrations)* retain unrelated m2m constraints

### Added

- Add typed `UniqueFieldRef` descriptors for compile-time model and lookup-value
  matching, sealed against arbitrary downstream field-name construction by
  model-owned indexed proofs.
- Add executor-aware queryset and model operations plus backend-aware
  transaction executor behavior, including MySQL mutation paths that do not
  depend on `RETURNING`.
## [0.3.10](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.3.9...reinhardt-db@v0.3.10) - 2026-08-22

### Security

- Bind legacy `Q` filter values as query parameters instead of embedding them
  in SQL ([GHSA-qx87-hrqm-qqhj](https://github.com/kent8192/reinhardt-web/security/advisories/GHSA-qx87-hrqm-qqhj)).

### Testing

- *(orm)* expect quoted identifiers in Q::to_sql assertions

## [0.3.9](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.3.8...reinhardt-db@v0.3.9) - 2026-08-21

### Documentation

- *(views)* explain request-scoped model viewsets

### Fixed

- *(db)* parse viewset primary keys into typed filters
- *(db)* preserve typed aliases in route filters
- *(db)* reject lossy Any query bindings
- *(db)* execute querysets through Session
- *(db)* decode auto fields with field context
- *(db)* preserve temporal precision in session lists
- *(orm)* close request-scoping review gaps
- *(orm)* bind scoped mutations atomically
- *(orm)* bind scoped mutations atomically
- *(orm)* preserve typed field metadata
- *(orm)* preserve typed field metadata
- *(orm)* preserve safe query boundaries
- *(orm)* track new objects and decimal keys
- *(orm)* reject incomplete primary-key updates
- *(orm)* preserve insert and float semantics
- *(views)* normalize custom manager filter columns
- *(orm)* preserve typed insert values
- *(orm)* retain assigned natural primary keys
- *(views)* normalize scoped manager querysets
- *(query)* preserve empty scope negation
- *(orm)* preserve mapped array values
- *(orm)* preserve scoped field types and hstore writes
- *(orm)* preserve scoped and declared field types
- *(orm)* preserve generated keys and type bindings
- *(views)* preserve scoped annotation fields
- *(orm)* preserve declared array element types
- *(views)* preserve subquery scope fields
- *(views)* preserve correlated scope fields
- *(db)* rewrite correlated arrays and scopes
- *(views)* harden scoped field mapping
- *(views)* preserve model-shaped scoped querysets
- *(orm)* preserve typed array and foreign-key values
- *(orm)* preserve model session query state
- *(orm)* close request scoping review edge cases
- *(orm)* simplify generated primary-key skip condition
- *(orm)* compile test-only filter helpers under cfg(test)
- *(orm)* reject tautological WHERE on delete and update
- *(orm)* treat empty NOT IN as tautological WHERE

### Security

- Track new session objects independently from primary-key presence so
  create operations cannot update existing rows
  ([GHSA-f8j7-3v5h-j8pg](https://github.com/kent8192/reinhardt-web/security/advisories/GHSA-f8j7-3v5h-j8pg)).

### Maintenance

- auto-fix fmt and clippy
- auto-fix fmt and clippy

### Testing

- *(ci)* align request-scoping regression expectations

## [0.3.8](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.3.7...reinhardt-db@v0.3.8) - 2026-08-16

### Testing

- *(db)* cover aggregate expression branches
- *(db)* exercise pool event logger
- *(db)* cover migration AST parser
- *(db)* cover field migration operation paths
- *(db)* cover introspection parser branches
- *(db)* cover AST parser fallback

## [0.3.7](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.3.6...reinhardt-db@v0.3.7) - 2026-08-12

### Fixed

- *(orm)* bind many-to-many query values
- *(orm)* preserve many-to-many key types

### Testing

- *(migrations)* cover operation token generation
- *(migrations)* cover remaining token branches
- *(orm)* cover typed query compilation
- *(orm)* cover custom manager contracts
- *(orm)* make custom manager defer observable
- *(db)* cover backend boundaries
- *(orm)* cover field deconstruction
- *(orm)* preserve related field case
- *(orm)* gate SQLite custom manager tests
- *(db)* cover pool contracts
- *(db)* assert connection timeout builder
- *(orm)* make pagination assertion deterministic
- *(db)* cover Codecov-reported ORM lines

## [0.3.6](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.3.5...reinhardt-db@v0.3.6) - 2026-08-04

### Fixed

- *(orm)* preserve manual numeric primary key bindings
- *(orm)* retain primary key newtype compatibility

### Maintenance

- merge main into primary key binding fix

### Security

- *(orm)* preserve exact custom primary key bindings

## [0.3.5](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.3.4...reinhardt-db@v0.3.5) - 2026-08-02

### Maintenance

- update Cargo.toml dependencies

## [0.3.4](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.3.3...reinhardt-db@v0.3.4) - 2026-07-30

### Fixed

- *(orm)* preserve typed keys in manager deletion

## [0.3.3](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.3.2...reinhardt-db@v0.3.3) - 2026-07-28

### Fixed

- *(orm)* bind explicit queryset parameters
- *(orm)* reject oversized queryset bind values
- *(orm)* keep UUID-looking filters as text
- *(orm)* bind typed temporal filter values
- *(orm)* retain UUID filter bindings
- *(orm)* preserve UUID primary key bindings
- *(db)* preserve primary key binding types
- *(db)* preserve composite model primary keys
- *(db)* support scalar primary key filters
- *(db)* preserve custom primary key lookups
- *(db)* retain numeric custom primary key filters
- *(db)* retain primary key fallback for aliases
- *(model)* preserve string primary key bindings

### Testing

- *(db)* use rstest for numeric primary key fallback

## [0.3.2](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.3.1...reinhardt-db@v0.3.2) - 2026-07-14

### Fixed

- *(orm)* preserve custom manager backend semantics

### Maintenance

- merge main into custom manager hooks branch

### Security

- *(orm)* enforce custom manager write hooks

## [0.3.1](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.3.0...reinhardt-db@v0.3.1) - 2026-07-04

### Added

- *(db)* add scoped n+1 query detection

### Fixed

- *(db)* avoid listener map guards across awaits
- *(db)* address n+1 detector review gaps

## [0.3.0](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.2.0...reinhardt-db@v0.3.0) - 2026-06-28

Stable release of `reinhardt-db` for the Reinhardt 0.3.0 line. This
entry consolidates the 0.3.0 release-candidate series into one
stable release section.

### Migration Notes

- Review the root CHANGELOG and `instructions/MIGRATION_0.3.md` before upgrading from 0.2.x.

### Added

- *(orm)* add QuerySet conditional partial updates

### Fixed

- *(db)* replay foreign key constraints and defaults
- *(db)* apply alter column defaults in migrations
- *(migrations)* handle field changes on renamed models
- *(migrations)* address autodetector review gaps
- *(todo-check)* clear public api audit markers
- *(db)* serialize CockroachDB migrations
- *(tutorial)* suppress basis runtime drift
- *(db)* suppress replayed migration drift
- add wasm safe model metadata substrate

### Performance

- *(db)* reduce pool acquire overhead
- *(db)* speed up migration graph topological sort

### Testing

- *(migrations)* tighten autodetector assertions

### Maintenance

- merge main into develop/0.3.0
- migrate Rust toolchain to 1.96.0

## [0.2.0](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.1.3...reinhardt-db@v0.2.0) - 2026-06-11

Stable release of `reinhardt-db` for the Reinhardt 0.2.0 line. This
entry consolidates the 0.2.0 release-candidate series into one
stable release section.

### Migration Notes

- Update query/filter calls to the single-argument `Filter` contract and review generated migration diffs.
- Handle reverse migration SQL as `Vec<String>` where rollback may need multiple statements.
- See [`instructions/MIGRATION_0.2.md`](../../instructions/MIGRATION_0.2.md) for the workspace migration checklist.

### Breaking Changes

- **`FieldMetadata` gains type-safe `nullable: bool` field** ([#4439](https://github.com/kent8192/reinhardt-web/issues/4439)).
  `is_nullable()` reads the struct field. `with_nullable()` sets it as
  the canonical source of truth. `with_param("null", ...)` still works
  (auto-syncs the struct field) but should migrate to `with_nullable()`.
  `to_model_state()` no longer copies `"null"` into `FieldState.params`.
- *(db,macros)* [**breaking**] unify custom managers with Model::objects() ([[#3984](https://github.com/kent8192/reinhardt-web/issues/3984)](https://github.com/kent8192/reinhardt-web/issues/3984))
- *(model)* [**breaking**] make new an alias for build

### Added

- *(orm)* add Django-like lookup helpers
- *(orm)* support composite filter combinators
- *(db)* introduce type-safe nullable field on FieldMetadata
- *(db,macros)* [**breaking**] unify custom managers with Model::objects() ([[#3984](https://github.com/kent8192/reinhardt-web/issues/3984)](https://github.com/kent8192/reinhardt-web/issues/3984))
- *(model)* [**breaking**] make new an alias for build

### Changed

- [**breaking**] align develop/0.2.0 with main, preserving 8 feature crates

### Removed

- **`DatabaseConnection::get_database_url_from_env_or_settings(base_dir)`**
  (deprecated since `0.1.0-rc.29`) — removed per STABILITY_POLICY § SP-4
  and umbrella Issue [#4520](https://github.com/kent8192/reinhardt-web/issues/4520).
  The function reloaded `settings/<profile>.toml` from disk on every
  call, duplicating the framework's settings-loading logic. Use
  `DatabaseConnection::database_url_from(settings, env_override)` with
  a pre-built `ProjectSettings` instead.

#### BREAKING CHANGES

- **`DatabaseConnection::get_database_url_from_env_or_settings(base_dir)`**
  (deprecated since `0.1.0-rc.29`) — removed per STABILITY_POLICY § SP-4
  and umbrella Issue [#4520](https://github.com/kent8192/reinhardt-web/issues/4520).
  The function reloaded `settings/<profile>.toml` from disk on every
  call, duplicating the framework's settings-loading logic. Use
  `DatabaseConnection::database_url_from(settings, env_override)` with
  a pre-built `ProjectSettings` instead.

In-tree test deleted: `crates/reinhardt-db/tests/database_url_loader_interpolation.rs`.

Note: this PR keeps the consumer in `reinhardt-commands/src/builtin.rs`
(`get_database_url_from_settings`) unchanged. That helper still
references the removed entry point and will be migrated in a
follow-up `chore(commands)!: replace get_database_url_from_settings with
database_url_from` PR.

See [`instructions/MIGRATION_0.2.md`](../../instructions/MIGRATION_0.2.md#reinhardt-db)
for the migration guide.

### Fixed

- *(orm)* address lookup review edge cases
- *(db)* align LIKE escape SQL expectations
- *(db)* qualify Manager in rustdoc examples and add missing Objects type
- *(docs)* resolve remaining cross-crate intra-doc link errors
- repair release examples tests

- *(ci)* pin broken upstream transitive releases
- address CodeRabbit dependency gate review
- *(db)* address CodeRabbit review on CHANGELOG and with_param normalization
- *(ci)* recover develop release-plz prerelease

### Performance

- atomize facade dependency feature gates
- trim standard facade feature dependencies

### Documentation

- *(reinhardt-db)* fix QuerySet doctests for single-argument filter() API
- *(reinhardt-db)* qualify Filter path in with_db doctests

### Styling

- apply formatter fixes across workspace
- apply rustfmt to non-DSL files on develop/0.2.0

### Maintenance

- *(examples)* remove examples-twitter

## [0.1.0](https://github.com/kent8192/reinhardt-web/compare/reinhardt-db@v0.1.0-rc.30...reinhardt-db@v0.1.0) - 2026-05-22

Initial stable release of `reinhardt-db` as part of the reinhardt-web
0.1.0 release. `reinhardt-db` is the Django-style database layer for
the framework, providing an async ORM, schema migrations, a connection
pool, and a unified backend abstraction over PostgreSQL, MySQL,
SQLite, and CockroachDB.

For the workspace-wide release narrative (Highlights, Breaking
Changes, Migration Guide), see the [root CHANGELOG](https://github.com/kent8192/reinhardt-web/blob/main/CHANGELOG.md#010---2026-05-22).
Per-prerelease history is preserved in the
[Release Discussions](https://github.com/kent8192/reinhardt-web/discussions/categories/release).

### Capabilities at 0.1.0

- **Multi-backend support** — First-class support for PostgreSQL,
  MySQL, SQLite, and CockroachDB through a single async `sqlx`-backed
  connection abstraction. Backend-specific quirks (CockroachDB
  sentinel-row locks, SQLite `INTEGER PRIMARY KEY AUTOINCREMENT`,
  MySQL `MODIFY COLUMN`) are handled internally so application code
  stays portable.
- **Type-safe async ORM** — `#[model]`-driven model definitions with
  `QuerySet` filtering, `Manager` / `CustomManager` traits for custom
  query entry points, eager-loaded relations, and full Many-to-Many
  accessors with deterministic through-table naming. Built on top of
  `reinhardt-query` so no raw SQL strings appear in application code.
- **Django-style migrations** — `makemigrations` autodetector that
  diffs model state against the live database schema and emits typed
  migration operations including `CreateCompositePrimaryKey`,
  `SetAutoIncrementValue`, constraint diffs, and per-backend
  `ALTER COLUMN TYPE` dispatch. Migration conflict detection generates
  merge migration names automatically.
- **Connection pooling** — Pluggable pool implementation with
  `ManuallyDrop`-protected `PooledConnection` semantics, poison-safe
  lock recovery, and a `FilesystemSource` migration loader that warns
  rather than panics on missing migration directories.
- **NoSQL ODM scaffolding** — Optional `nosql` features expose a
  `Document` trait, `Repository<T>` for type-safe CRUD, and a builder-
  pattern `IndexModel`. Backends are gated behind individual features
  (`mongodb`, `redis`, `cassandra`, `dynamodb`, `neo4j`) so the
  default build remains SQL-only.
- **Configuration from `ProjectSettings`** — `database_url_from`
  accepts any type implementing `HasCoreSettings`, so connection
  strings are resolved through the typed-TOML settings pipeline
  instead of bare `env::var` calls. `DATABASE_URL` is opted into
  TOML interpolation explicitly.
- **SQL-injection-safe identifiers** — All identifier emission routes
  through `pg_escape`-style quoting (centralised in `crate::naming`),
  `BatchInsertBuilder` and `ON CONFLICT` quote column names, and
  `BatchUpdateBuilder`'s previously-injection-vulnerable methods were
  removed before stable.
- **UUID v7 by default** — Generated UUIDs use v7 across the crate
  for time-ordered primary keys.

### Notable Breaking Changes

- **`ProjectSettings` replaces `env::var`** ([#4295](https://github.com/kent8192/reinhardt-web/discussions/4295))
  — `commands` and `db` no longer read `DATABASE_URL` via `std::env`;
  pass a `&dyn HasCoreSettings` (or call `database_url_from`) so
  typed TOML interpolation governs the value.
- **`unique_together` propagates into `ModelMetadata`** ([#4027](https://github.com/kent8192/reinhardt-web/discussions/4027))
  — the autodetector now consumes `unique_together`, so existing
  migrations regenerate. Diff once, commit the regeneration.
- **SQL-injection-vulnerable `BatchUpdateBuilder` methods removed**
  — APIs that interpolated identifiers without quoting are gone.
  Switch to the parameterised builder methods.

### Migration Notes

- **DATABASE_URL via settings**: Replace
  `std::env::var("DATABASE_URL")` call sites with
  `reinhardt_db::database_url_from(settings)`; declare a
  `database_url` field on your settings struct (or rely on the
  default TOML key) and remove the explicit `env::var` import.
- **Regenerate migrations**: After upgrading, run `makemigrations`
  once on each app — `unique_together` and constraint diffs will
  appear as new migration files. Apply with `migrate`.
- **Audit raw-SQL call sites**: If you constructed `BatchUpdateBuilder`
  arguments by hand, replace removed methods with the parameterised
  builder; refer to the
  [reinhardt-query docs](https://docs.rs/reinhardt-query) for the
  current safe API.
