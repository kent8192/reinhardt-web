# Changelog

All notable changes to `reinhardt-query` will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.4.0-alpha.24](https://github.com/kent8192/reinhardt-web/compare/reinhardt-query@v0.4.0-alpha.23...reinhardt-query@v0.4.0-alpha.24) - 2026-12-30

### Added

- *(query)* add JSON key extraction, containment, regex, and NULLS order rendering
- *(query)* [**breaking**] add column privileges and ALTER DEFAULT PRIVILEGES builders

### Documentation

- *(query)* stop linking to a private method from public docs

### Fixed

- *(query)* restrict JSON array index to usize and reject ambiguous SQLite key paths
- *(query)* avoid panic in SQLite JSONPath formatting and cover DML guards
- *(query)* guard PostgreSQL and MySQL JSON path steps by container type
- *(query)* align JSON key reads and containment across backends
- *(query,db)* enforce privilege grantor/column checks and MySQL/PUBLIC validation
- *(query,db)* reconcile with develop/0.4.0 and fix RLS inline rendering, validation, and database_only
- *(db)* reconcile develop/0.4.0, enforce transaction-escape on guard, and fix doc/error handling
- *(query)* borrow CaseStatement else_clause with as_ref instead of as_deref
- *(query,server)* terminate CASE line comments, test public SQL/policy boundary, and wrap HTTP/2 client task in RAII guard
- *(query)* terminate custom SQL line comments at fragment boundaries and use shared pg fixture
- *(query)* honor SQLite bracket/backtick identifiers, PG dollar-quote boundaries, and MySQL template splits
- *(query)* keep SQLite and MySQL line comments open on bare CR and use shared sqlite_ddl fixture
- *(query)* preserve enclosing custom lexical context and scan templates incrementally
- *(query)* share mutable custom SQL lexical state across nested templates and quote boundaries
- *(query)* propagate enclosing custom SQL lexical state into subquery writers
- *(query)* preserve in-comment template annotations and MySQL grouped trailing comments
- *(query)* share full lexical scanner across PostgreSQL subquery offsets and recursive SELECT arms
- *(query)* preserve PostgreSQL escape-string mode across newline continuations

### Maintenance

- *(query)* merge develop/0.4.0 and reconcile SQL inventory after [[#7070](https://github.com/kent8192/reinhardt-web/issues/7070)](https://github.com/kent8192/reinhardt-web/issues/7070) and [[#7073](https://github.com/kent8192/reinhardt-web/issues/7073)](https://github.com/kent8192/reinhardt-web/issues/7073)

### Testing

- *(query)* align SQL comment fencing regression expectations

## [0.4.0-alpha.23](https://github.com/kent8192/reinhardt-web/compare/reinhardt-query@v0.4.0-alpha.22...reinhardt-query@v0.4.0-alpha.23) - 2026-11-28

### Fixed

- *(query)* represent explicit column nullability changes
- *(query)* preserve type-free CockroachDB alterations
- *(query)* expose executable CockroachDB alteration batches

### Maintenance

- *(sync)* merge main into develop/0.4.0

## [0.4.0-alpha.22](https://github.com/kent8192/reinhardt-web/compare/reinhardt-query@v0.4.0-alpha.21...reinhardt-query@v0.4.0-alpha.22) - 2026-10-22

### Documentation

- update version references to v0.4.0
- update version references to v0.3.25

### Fixed

- *(orm)* [**breaking**] prevent SQL structure injection from query inputs

### Maintenance

- *(release)* target 0.3.24 instead of 0.4.0
- *(sync)* merge main into develop/0.4.0

### Other

- resolve conflicts with origin/main

## [0.4.0-alpha.21](https://github.com/kent8192/reinhardt-web/compare/reinhardt-query@v0.4.0-alpha.20...reinhardt-query@v0.4.0-alpha.21) - 2026-10-18

### Added

- feat!(query): make sequence definition types non-exhaustive

### Fixed

- *(query)* preserve MySQL and SQLite boolean grouping

### Maintenance

- *(sync)* merge main into develop/0.4.0

### Breaking Changes

- `SequenceOption` and `OwnedBy` are now `#[non_exhaustive]` (#6511). Existing variants remain constructible, but downstream `match` expressions must add a wildcard arm; interpreters should return an explicit unsupported-option error from that arm instead of skipping the value. `SequenceDef` is also marked `#[non_exhaustive]`; its fields were already crate-private, so construction through `SequenceDef::new` and its builder methods is unchanged.

## [0.4.0-alpha.20](https://github.com/kent8192/reinhardt-web/compare/reinhardt-query@v0.4.0-alpha.19...reinhardt-query@v0.4.0-alpha.20) - 2026-10-06

### Added

- *(query)* add typed MySQL index column prefixes

### Fixed

- *(orm)* preserve MySQL bulk row semantics
- *(query)* preserve MySQL and SQLite arithmetic grouping
- *(query)* terminate line comments in arithmetic groups
- *(query)* terminate MySQL hash comments in arithmetic groups

### Maintenance

- *(sync)* merge main into develop/0.4.0

### Added

- PostgreSQL sequence options, literal schema identifiers, and structured identity definitions (#6506).

### Breaking Changes

- `SequenceOption` gains `AsType`/`StartWith`; `OwnedBy` gains `SchemaColumn`. Exhaustive downstream matches need corresponding arms.

## [0.4.0-alpha.19](https://github.com/kent8192/reinhardt-web/compare/reinhardt-query@v0.4.0-alpha.18...reinhardt-query@v0.4.0-alpha.19) - 2026-10-03

### Fixed

- *(query)* preserve PostgreSQL expression grouping
- *(query)* preserve custom predicate grouping
- *(query)* terminate line comments before predicate parentheses
- *(query)* preserve standalone current of predicates

### Maintenance

- *(query)* integrate main rendering fixes
- merge main into custom predicate fix
- *(sync)* merge main into develop/0.4.0

## [0.3.25](https://github.com/kent8192/reinhardt-web/compare/reinhardt-query@v0.3.24...reinhardt-query@v0.3.25) - 2026-10-20

### Other

- resolve conflicts with origin/main

## [0.3.24](https://github.com/kent8192/reinhardt-web/compare/reinhardt-query@v0.3.23...reinhardt-query@v0.3.24) - 2026-10-14

### Fixed

- *(orm)* [**breaking**] prevent SQL structure injection from query inputs


## [0.3.21](https://github.com/kent8192/reinhardt-web/compare/reinhardt-query@v0.3.20...reinhardt-query@v0.3.21) - 2026-10-05

### Added

- *(query)* add typed MySQL index column prefixes

### Documentation

- *(query)* split database and maintenance support rows
- *(query)* correct database DDL backend support

### Fixed

- *(query)* preserve quoted SQL during parameter inlining
- *(query)* apply MySQL line comment rules during inlining
- *(query)* preserve build overrides when inlining values
- *(query)* respect backend syntax during parameter inlining
- *(query)* preserve postgres backtick operators
- *(query)* preserve PostgreSQL expression grouping
- *(query)* preserve custom predicate grouping
- *(query)* terminate line comments before predicate parentheses
- *(query)* preserve standalone current of predicates
- *(orm)* preserve MySQL bulk row semantics
- *(query)* preserve MySQL and SQLite arithmetic grouping
- *(query)* terminate line comments in arithmetic groups
- *(query)* terminate MySQL hash comments in arithmetic groups

### Maintenance

- *(query)* integrate main rendering fixes
- merge main into custom predicate fix

### Added

- `OnConflict::new()` and `Default` construct a targetless `DO NOTHING` clause.
- The non-exhaustive `SimpleExpr` enum includes `LikeWithEscape`, used by
  `starts_with`, `ends_with`, and `contains` for backend-aware escape rendering.

### Fixed

- Empty conflict-column iterators render `ON CONFLICT DO NOTHING` on PostgreSQL
  and SQLite instead of invalid empty parentheses. PostgreSQL rejects targetless
  `DO UPDATE` clauses during rendering.

## [0.4.0-alpha.18](https://github.com/kent8192/reinhardt-web/compare/reinhardt-query@v0.4.0-alpha.17...reinhardt-query@v0.4.0-alpha.18) - 2026-09-27

### Documentation

- update version references to v0.3.18
- update version references to v0.3.19
- update version references to v0.3.20
- *(query)* split database and maintenance support rows
- *(query)* correct database DDL backend support

### Fixed

- *(query)* preserve quoted SQL during parameter inlining
- *(query)* apply MySQL line comment rules during inlining
- *(query)* preserve build overrides when inlining values
- *(query)* respect backend syntax during parameter inlining
- *(query)* preserve postgres backtick operators

### Maintenance

- merge main into develop/0.4.0

## [0.4.0-alpha.9](https://github.com/kent8192/reinhardt-web/compare/reinhardt-query@v0.4.0-alpha.8...reinhardt-query@v0.4.0-alpha.9) - 2026-08-23

### Documentation

- update version references to v0.3.9
- update version references to v0.3.10

### Fixed

- *(orm)* bind scoped mutations atomically
- *(orm)* preserve declared array element types
- *(orm)* preserve model session query state

### Maintenance

- merge main into develop/0.4.0

## [0.4.0-alpha.8](https://github.com/kent8192/reinhardt-web/compare/reinhardt-query@v0.4.0-alpha.7...reinhardt-query@v0.4.0-alpha.8) - 2026-08-22

### Fixed

- *(orm)* lock scoped mutation rows

## [0.4.0-alpha.7](https://github.com/kent8192/reinhardt-web/compare/reinhardt-query@v0.4.0-alpha.6...reinhardt-query@v0.4.0-alpha.7) - 2026-08-19

### Documentation

- update version references to v0.3.3
- update version references to v0.3.4
- update version references to v0.3.5
- update version references to v0.3.6
- update version references to v0.3.7
- update version references to v0.3.8

### Maintenance

- merge main into develop/0.4.0

### Testing

- *(query)* cover MySQL event builders
- *(query)* cover qualified tuple references
- *(query)* cover remaining reference helpers
- *(query)* cover builder defaults and iterators
- *(query)* cover remaining pure builders

## [0.4.0-alpha.6](https://github.com/kent8192/reinhardt-web/compare/reinhardt-query@v0.4.0-alpha.5...reinhardt-query@v0.4.0-alpha.6) - 2026-08-06

### Documentation

- *(release)* restore coherent alpha.3 references

## [0.4.0-alpha.4](https://github.com/kent8192/reinhardt-web/compare/reinhardt-query@v0.4.0-alpha.3...reinhardt-query@v0.4.0-alpha.4) - 2026-08-04

### Added

- *(db)* add backend-aware QuerySet explain

### Fixed

- *(pgvector)* preserve vector index metadata
- *(db)* preserve queryset semantics in explain
- *(db)* preserve safe explain plans
- *(db)* harden backend-aware explain
- *(db)* validate explain backend capabilities
- *(query)* validate explain backend capabilities
- *(query)* allow typed LIKE explain predicates
- *(query)* validate explain query shapes
- *(query)* harden explain validation
- *(query)* preserve MySQL explain syntax
- *(query)* harden backend explain rendering
- *(query)* preserve structural explain annotations
- *(query)* reject invalid explain expression shapes
- *(ci)* repair all-feature unit regressions
- *(query)* satisfy WASM backend validation lint

### Maintenance

- *(pgvector)* propagate native vector feature flags

### Other

- sync develop/0.4.0 into pgvector branch
- sync develop/0.4.0 into queryset explain

## [0.4.0-alpha.1](https://github.com/kent8192/reinhardt-web/compare/reinhardt-query@v0.3.2...reinhardt-query@v0.4.0-alpha.1) - 2026-07-21

### Fixed

- *(db)* alias renamed executor return columns
- resolve server function set review findings
- *(release)* restore develop prerelease lifecycle

### Maintenance

- merge main into develop/0.4.0
- merge develop/0.4.0 into server function set branch
## [0.3.9](https://github.com/kent8192/reinhardt-web/compare/reinhardt-query@v0.3.8...reinhardt-query@v0.3.9) - 2026-08-21

### Fixed

- *(orm)* bind scoped mutations atomically
- *(orm)* preserve declared array element types
- *(orm)* preserve model session query state

## [0.3.8](https://github.com/kent8192/reinhardt-web/compare/reinhardt-query@v0.3.7...reinhardt-query@v0.3.8) - 2026-08-16

### Testing

- *(query)* cover MySQL event builders
- *(query)* cover qualified tuple references
- *(query)* cover remaining reference helpers
- *(query)* cover builder defaults and iterators
- *(query)* cover remaining pure builders

## [0.3.0](https://github.com/kent8192/reinhardt-web/compare/reinhardt-query@v0.2.0...reinhardt-query@v0.3.0) - 2026-06-28

Stable release of `reinhardt-query` for the Reinhardt 0.3.0 line. This
entry consolidates the 0.3.0 release-candidate series into one
stable release section.

### Migration Notes

- Review the root CHANGELOG and `instructions/MIGRATION_0.3.md` before upgrading from 0.2.x.

### Fixed

- *(todo-check)* clear public api audit markers

## [0.2.0](https://github.com/kent8192/reinhardt-web/compare/reinhardt-query@v0.1.3...reinhardt-query@v0.2.0) - 2026-06-11

Stable release of `reinhardt-query` for the Reinhardt 0.2.0 line. This
entry consolidates the 0.2.0 release-candidate series into one
stable release section.

### Migration Notes

- Replace `SeaRc<T>` with `SharedRc<T>` and move call sites to the 0.2 filter-builder API.
- See [`instructions/MIGRATION_0.2.md`](../../instructions/MIGRATION_0.2.md) for the workspace migration checklist.

### Breaking Changes

- *(query)* [**breaking**] remove SeaRc type alias (refs [[#4520](https://github.com/kent8192/reinhardt-web/issues/4520)](https://github.com/kent8192/reinhardt-web/issues/4520))

### Added

- *(query)* [**breaking**] remove SeaRc type alias (refs [[#4520](https://github.com/kent8192/reinhardt-web/issues/4520)](https://github.com/kent8192/reinhardt-web/issues/4520))

### Changed

- [**breaking**] align develop/0.2.0 with main, preserving 8 feature crates

### Removed

- **`SeaRc<T>` type alias** (`src/types/iden.rs`, deprecated since
  `0.1.0-rc.16`) — removed per STABILITY_POLICY § SP-4. Use
  [`SharedRc`](src/types/iden.rs) directly instead, which expands to
  `Arc<T>` with the `thread-safe` feature and `Rc<T>` without it. The
  `pub use iden::SeaRc;` re-export in `src/types.rs` is also dropped.

  Refs umbrella Issue
  [#4520](https://github.com/kent8192/reinhardt-web/issues/4520).
  See [`instructions/MIGRATION_0.2.md`](../../instructions/MIGRATION_0.2.md#reinhardt-query)
  for the migration guide.

#### BREAKING CHANGES

- **`SeaRc<T>` type alias** (`src/types/iden.rs`, deprecated since
  `0.1.0-rc.16`) — removed per STABILITY_POLICY § SP-4. Use
  [`SharedRc`](src/types/iden.rs) directly instead, which expands to
  `Arc<T>` with the `thread-safe` feature and `Rc<T>` without it. The
  `pub use iden::SeaRc;` re-export in `src/types.rs` is also dropped.

  Refs umbrella Issue
  [#4520](https://github.com/kent8192/reinhardt-web/issues/4520).
  See [`instructions/MIGRATION_0.2.md`](../../instructions/MIGRATION_0.2.md#reinhardt-query)
  for the migration guide.

### Fixed

- *(ci)* recover develop release-plz prerelease

### Documentation

- *(query)* document SeaRc removal in CHANGELOG and migration guide (refs [[#4520](https://github.com/kent8192/reinhardt-web/issues/4520)](https://github.com/kent8192/reinhardt-web/issues/4520))

## [0.1.0](https://github.com/kent8192/reinhardt-web/compare/reinhardt-query@v0.1.0-rc.30...reinhardt-query@v0.1.0) - 2026-05-22

Initial stable release of `reinhardt-query` as part of the
reinhardt-web 0.1.0 release. `reinhardt-query` is the in-house
SQL query builder that backs `reinhardt-db`; it produces backend-
specific SQL (PostgreSQL, MySQL, SQLite) for DML, DDL, and DCL
statements without exposing applications to raw strings.

For the workspace-wide release narrative (Highlights, Breaking
Changes, Migration Guide), see the [root CHANGELOG](https://github.com/kent8192/reinhardt-web/blob/main/CHANGELOG.md#010---2026-05-22).
Per-prerelease history is preserved in the
[Release Discussions](https://github.com/kent8192/reinhardt-web/discussions/categories/release).

### Capabilities at 0.1.0

- **Typed query AST** — `Iden`, `IdenStatic`, `ColumnRef`, `TableRef`,
  `Value`, `Expr`, `SimpleExpr`, `Condition`, and `CaseStatement`
  form a fully typed expression algebra. The `Value` enum covers 20+
  variants (signed and unsigned integer widths, bytes, optional types)
  and integrates with `chrono`, `uuid`, `serde_json`, `rust_decimal`,
  and `bigdecimal` through feature flags.
- **DML builders** — `SelectStatement`, `InsertStatement`,
  `UpdateStatement`, and `DeleteStatement` with JOINs (INNER / LEFT /
  RIGHT / FULL OUTER / CROSS), GROUP BY, HAVING, DISTINCT (plus
  `DISTINCT ON` for PostgreSQL and `DISTINCT ROW` for MySQL), set
  operations (UNION / INTERSECT / EXCEPT), CTEs (`WITH RECURSIVE`
  included), window functions with frame clauses, and lock clauses
  (`FOR UPDATE`, `FOR SHARE`, …). `INSERT … FROM SELECT` is supported.
- **DDL builders** — `CreateTableStatement`,
  `AlterTableStatement` (ADD / DROP / RENAME COLUMN, ADD / DROP
  CONSTRAINT, RENAME TABLE), `DropTableStatement`,
  `CreateIndexStatement` (UNIQUE, partial `WHERE`, USING method), and
  `DropIndexStatement`. `ColumnType` covers 30+ SQL types and
  `IndexMethod` covers BTree / Hash / Gist / Gin / Brin / FullText /
  Spatial.
- **Full DCL surface** — GRANT / REVOKE for object privileges
  (16 privilege types, 15 object types, `WITH GRANT OPTION`,
  `GRANTED BY`, CASCADE), role membership (`WITH ADMIN OPTION`,
  `ADMIN OPTION FOR`), CREATE / DROP / ALTER ROLE and USER, and
  session management (`SET ROLE`, `RESET ROLE`,
  `SET DEFAULT ROLE`). PostgreSQL and MySQL are fully supported;
  SQLite panics with descriptive messages where DCL doesn't apply.
- **NoSQL Redis command builder** — Optional `nosql-redis` feature
  exposes typed builders for the Redis RESP command set, including a
  typestate-protected `ZAddBuilder` (`only_if_greater` /
  `only_if_less`) and a compile-fail trybuild suite to keep the API
  honest.
- **Pluggable backends** — `PostgresQueryBuilder`,
  `MySqlQueryBuilder`, and `SqliteQueryBuilder` implement the
  `QueryBuilder` trait so the same AST renders to backend-appropriate
  SQL (placeholder syntax, identifier quoting, `||` vs `CONCAT`,
  `NULLS FIRST/LAST` handling). All identifier emission is
  injection-safe: identifiers and values are escaped through
  `SqlWriter` helpers shared across statements.
- **Derive macros** — Optional `derive` feature pulls in
  `reinhardt-query-macros` for `#[derive(Iden)]`, accepting
  struct-level `#[iden]` attributes and emitting per-variant
  `Iden` impls (including the special `Table` variant).
- **`Rc` / `Arc` switch via `thread-safe`** — The `thread-safe`
  feature flips `DynIden` from `Rc`-based to `Arc`-based so the
  builder can be shared across threads when required (used by
  `reinhardt-db`).
- **`#[non_exhaustive]` future-proofing** — `Privilege` and
  `ObjectType` are `#[non_exhaustive]` so future variants can be
  added without a breaking-change wave.

### Notable Breaking Changes

- **Empty-string validation standardised across DCL** ([0.1.0-alpha.3](https://github.com/kent8192/reinhardt-web/blob/main/crates/reinhardt-query/CHANGELOG.md))
  — every DCL statement now rejects empty role / user / object names
  uniformly. Callers that previously passed `""` will see an
  `Err(...)` instead of malformed SQL.

### Migration Notes

- **DCL string validation**: Audit code paths that construct DCL
  statements from user input — empty strings now produce `Err`. Wrap
  inputs in `if name.is_empty()` guards before invoking the builder
  if you previously relied on permissive behaviour.
- **Renamed `SeaRc` → `SharedRc`**: The old `SeaRc` alias is
  deprecated. Update imports to `SharedRc`; the deprecated alias is
  kept for one release cycle.
- **Renamed Redis builder methods**: `ZAddBuilder::gt` / `lt` were
  renamed to `only_if_greater` / `only_if_less` for self-documenting
  intent.
