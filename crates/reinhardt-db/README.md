# reinhardt-db

Django-style database layer for Reinhardt framework

## Overview

`reinhardt-db` provides a comprehensive database layer for Reinhardt applications, inspired by Django's ORM with powerful features for database abstraction, object-relational mapping, migrations, and connection pooling.

This crate provides a comprehensive database layer organized into multiple modules to deliver a unified database experience.

File and image fields accept a single filename component and a relative upload
directory; path separators, parent traversal, and absolute paths are rejected
before storage is written. `QuerySet::values` accepts column names and the
supported `COUNT`, `SUM`, `AVG`, `MIN`, and `MAX` aggregate forms. Other
projection text is treated as an identifier, never as executable SQL. Use an
explicit raw-query interface for trusted custom SQL.

`InsertBuilder::value` accepts `QueryValue::Now` as a database current-time
expression. PostgreSQL, MySQL, and SQLite render it as `CURRENT_TIMESTAMP`.
Rows containing `Now` use a typed `INSERT ... SELECT` source: current time and
SQL `NULL` consume no bind arguments, and other values keep their column order.

## Features

### Implemented ✓

This crate provides the following modules:

- **ORM**: Object-Relational Mapping system
  - Django-inspired Model trait
  - QuerySet API for chainable queries
  - Field types (AutoField, CharField, IntegerField, DateTimeField, etc.)
  - Timestamped and SoftDeletable traits
  - Relationship management
  - Validators and choices

- **Migrations**: Schema migration system
  - Automatic migration generation from model changes
  - Initial `CreateTable` operations follow foreign-key order from field metadata
  - Generated foreign-key names, including many-to-many intermediate tables, fit
    PostgreSQL's 63-byte identifier limit. Longer names retain a UTF-8-safe prefix
    and a deterministic 64-bit hash of the full name, preventing collisions from
    backend truncation. Names already within the limit and explicitly named
    constraints are unchanged. Existing migration files are not rewritten;
    regenerate unapplied migrations with oversized generated names.
  - Forward and backward migrations
  - PostgreSQL and CockroachDB `AlterColumn` rollback restores the previous
    database default, including removing a newly added sequence default. Changed
    defaults are removed before reverting the type and restored afterward.
    Generated migration files preserve every historical field type, including
    nested arrays, enum/set values, and relationship metadata.
  - Schema versioning and dependency management
  - Migration operations (CreateModel, AddField, AlterField, etc.)
  - State management and autodetection
  - Automatic non-unique indexes for default-indexed foreign-key ID columns
  - CockroachDB concurrent migrator serialization with a sentinel-row lock
  - **State Loader** (`MigrationStateLoader`): Django-style state reconstruction
    - Build `ProjectState` by replaying migration history
    - Avoid direct database introspection for schema detection
    - Ensure consistency between migration files and actual schema state

- **Pool**: Connection pool management
  - Database connection pooling
  - Connection lifecycle management
  - Pool configuration and sizing

- **Hybrid**: Hybrid database support
  - Multi-database routing
  - Read/write splitting
  - Database sharding support

- **Associations**: Relationship management
  - Foreign key relationships
  - Many-to-many relationships
  - One-to-one relationships
  - Lazy loading and eager loading

- **ContentTypes**: Database-backed polymorphic relationship metadata
  - SQLite inserts and inserted-ID lookups share one acquired connection, so
    returned IDs identify the inserted row even with multiple pooled connections

### SQLite INSERT FROM SELECT upserts

`InsertFromSelectBuilder::on_conflict_do_update` wraps the SQLite SELECT source
in a typed derived table with an always-true outer `WHERE`. This avoids SQLite's
[INSERT SELECT parsing ambiguity](https://www.sqlite.org/lang_upsert.html#parsing_ambiguity)
when `ON CONFLICT` follows a source without a `WHERE` clause. The original source's
filters, ordering, limits, and compound SELECTs remain inside the derived table.
The same behavior applies when converting `InsertBuilder` with `from_select`,
including targetless updates with `None` or an empty conflict-column list on
SQLite 3.35.0+. Conflict actions precede `RETURNING`, so targetless upserts can
return the inserted or updated row.

### Implemented ✓ (Additional Features)

- **Advanced Query Optimization**
  - Query result caching with cache hit/miss tracking
  - Query plan analysis and optimization
  - SELECT DISTINCT optimization
  - EXISTS vs IN subquery optimization
  - Cursor-based pagination (more efficient than OFFSET)
  - Bulk operations (bulk create, bulk update)
  - N+1 query prevention with select_related and prefetch_related
  - Lazy query evaluation
  - Only/Defer field optimization for reduced data transfer
  - Aggregate pushdown optimization

- **Enhanced Transaction Management**
  - Nested transactions with savepoint support
  - Isolation level control (ReadUncommitted, ReadCommitted, RepeatableRead, Serializable)
  - Named savepoints (create, release, rollback to savepoint)
  - Transaction state tracking (NotStarted, Active, Committed, RolledBack)
  - Two-phase commit (2PC) for distributed transactions
  - Atomic transaction wrapper (Django-style transaction.atomic)
  - Database-level transaction execution methods

- **Database Replication and Routing**
  - Read/write splitting via DatabaseRouter
  - Model-based database routing rules
  - Configurable default database
  - Per-model read and write database configuration
  - Multi-database support through hybrid module

## Generated query parameters

`QuerySet` statements, `orm::execution` builders, `orm::many_to_many_accessor`,
and all operations of `associations::many_to_many_manager::ManyToManyManager`
pass the renderer's original `Values` to native SQLx codecs in built-in backends.
`ManyToManyManager` retains its `Display` primary-key interface and binds keys as strings.
Dedicated transaction executors support the same generated-value dispatch.
PostgreSQL retains typed arrays (including NULL and empty arrays), JSON versus
JSONB array types, and exact decimals. MySQL retains exact decimals and
the full unsigned integer range. SQLite rejects decimal and array arguments
because it has no corresponding native codec.

Arguments that cannot be encoded without loss fail before SQL execution. Errors
report the backend, value type, and one-based argument position without exposing
the value. PostgreSQL and MySQL reject temporal values with sub-microsecond
precision or leap seconds; SQLite also rejects NaN rather than storing SQL NULL.
MySQL normalizes fixed-offset datetimes to UTC after checking their precision,
matching its UTC and local datetime bindings; typed NULL datetimes remain SQL NULL.
SQLite also normalizes local and fixed-offset datetimes to UTC so generated
predicates match the UTC text used by legacy timestamp bindings and `Manager`
saves, retaining nanosecond precision and typed NULLs.
UUIDs keep the existing native PostgreSQL and text MySQL/SQLite representation.
BigDecimal arguments must fit the native
[PostgreSQL numeric range](https://www.postgresql.org/docs/16/datatype-numeric.html)
or [MySQL decimal precision and scale](https://dev.mysql.com/doc/refman/8.0/en/precision-math-decimal-characteristics.html).
Range checks and native encoding use a normalized BigDecimal representation,
so scaled zeros and redundant trailing zeros preserve their numeric value.

The public `orm::execution::convert_values` function remains a legacy compatibility
adapter with its historical lossy behavior. Explicit raw executors still accept
`Vec<QueryValue>`, and row decoding retains its existing contract.

External backends implementing only the raw executor API use a checked adapter
for generated dispatch. It normalizes local and fixed-offset datetimes to UTC
`QueryValue::Timestamp` values while retaining the instant and nanosecond precision;
typed NULL datetimes become `QueryValue::Null`. Values that cannot be represented
without loss in `QueryValue` are rejected before calling the raw executor.

Model creation and updates through `Manager::create`, `Manager::create_with_conn`,
`Manager::update`, and `Manager::update_with_conn` still serialize fields through
JSON and convert arguments to `Vec<QueryValue>`, retaining their existing lossy
conversion behavior. These model-save methods are outside the native-codec
guarantees above.

Custom backends that implement only the raw executor receive checked,
representable values and reject types requiring a native codec.

## Module Architecture

The `reinhardt-db` crate is organized into three logical layers:

### Core Layers

High-level APIs for everyday database operations:

- **`orm` module**: High-level ORM API
  - Use for model CRUD operations
  - QuerySet API for building queries
  - Relationship management
  - **When to use**: Building application logic, working with models

- **`migrations` module**: Schema migration system
  - Use for database schema changes
  - Automatic migration generation
  - Migration history tracking
  - **When to use**: Managing database schema evolution

### Database Backend Layers

Low-level database connectivity and connection management:

- **`backends` module**: Low-level database drivers
  - PostgreSQL, MySQL, SQLite support
  - Query execution and schema operations
  - reinhardt-query integration for query building
  - `SelectBuilder::build()` returns SQL with the renderer's ordered bind values,
    including non-negative LIMIT values after WHERE arguments. Inline NULLs do
    not consume bind slots. `fetch_all()` and `fetch_one()` execute this pair;
    a zero limit returns no rows and negative limits are omitted.
  - INSERT builders combine conflict actions with `RETURNING` on PostgreSQL
    and SQLite, placing conflict actions before `RETURNING` for both VALUES
    and SELECT sources. MySQL retains `INSERT IGNORE` and
    `ON DUPLICATE KEY UPDATE` without `RETURNING`.
  - MySQL `InsertBuilder` returns `DatabaseError::NotSupported` for named conflict
    targets or `WHERE` conditions before executing a query. Unconditional upserts
    and `INSERT IGNORE` retain MySQL's handling of conflicts on any unique key,
    including when the fluent API specifies conflict columns.
  - `InsertBuilder::from_select` preserves fluent conflict targets, actions, and
    conditions, with the same precedence over legacy conflict settings.
    `InsertFromSelectBuilder::execute` and `fetch_one` reject invalid or unsupported
    inherited clauses before calling the backend. Its existing infallible `build`
    method panics for such clauses instead of silently discarding them.
  - **When to use**: Need direct database access or custom queries

- **`pool` module**: Connection pooling implementation
  - Direct connection pool management
  - Multi-database pool support
  - Event system for monitoring
  - **When to use**: Managing connection pools directly

- **`backends_pool` module**: Pool backend abstractions for DI
  - DI-compatible pool abstractions
  - Injectable pool services
  - **When to use**: Using dependency injection framework

**Key difference**: Use `pool` module for direct pool management. Use `backends_pool` module when integrating with dependency injection systems.

### Extension Layers

Advanced features for specific use cases:

- **`associations` module**: Relationship management
  - ForeignKey, OneToOne, OneToMany, ManyToMany
  - Association proxies
  - Loading strategies (lazy, eager, select-in, joined)
  - **When to use**: Complex relationships between models

- **`hybrid` module**: Hybrid properties
  - Instance-level and SQL-level properties
  - Computed properties in queries
  - **When to use**: Need computed properties usable in database queries

- **`contenttypes` module**: Generic relations
  - Django-style content type framework
  - Generic foreign keys
  - **When to use**: Polymorphic relationships (comments, tags, etc.)

- **`nosql` module**: NoSQL database support
  - MongoDB integration (implemented)
  - Unified NoSQL backend traits
  - Document, Key-Value, Column-Family, Graph paradigms
  - **When to use**: Working with NoSQL databases like MongoDB

### Unsigned composite key lookups

Unsigned values passed to `QuerySet::get_composite` are checked before execution.
The current parameter representation supports signed 64-bit integers, so values
above `i64::MAX` return a type conversion error without including the key value.
They never wrap to a negative key or clamp to the largest signed key.

### Updating composite primary keys

`Manager::update` and `update_with_conn` match every component of a composite
primary key. Key components are excluded from assignments, and physical column
aliases are resolved through model metadata for writes and returned models.
Missing or null key components are rejected before execution. MySQL reloads the
updated row using the same complete key. Composite bindings use the model's
`get_composite_pk_values()` storage values, preserving strings that resemble
numbers or UUIDs.

Use these per-model update methods for composite-key writes. `bulk_update` and
`bulk_update_with_conn` still assume a scalar key, as do the primary-key arguments
of `Manager::get` and the manager's delete methods. For composite-key lookups,
use `get_composite` or filter explicitly on every key component. Generated UUID
and enum composite keys remain subject to
[#6456](https://github.com/kent8192/reinhardt-web/issues/6456).

### PostgreSQL parameter signatures

PostgreSQL backend pool and transaction execute/fetch methods preserve each
argument's native type. SQLx 0.8.6 caches prepared statements by SQL text, so an
existing statement can have an incompatible parameter signature. For example,
`QueryValue::Null` binds as INT4, whereas `QueryValue::Int` binds as INT8.

Before execution, the backend clears existing named statements on the same
acquired connection and disables persistence for that query. Disabling
persistence alone does not bypass an existing cached statement. SQL text,
values, transaction boundaries, and connection guard ownership are preserved.
This also applies to native generated-value dispatch from `QuerySet`, execution
builders, and dedicated transaction executors.
This trades statement reuse for correctness: backend queries are prepared
again, and cache entries created through direct SQLx pool access are cleared.
Direct SQLx calls can still cache statements before and after backend calls.

Regression tests cover all pool and transaction execute/fetch methods, NULL to
large integer transitions, both native integer widths, partially consumed
streams, and INSERT commit/rollback. Remove the bypass only when the selected
SQLx version safely handles changing native signatures without it. The
dependency compatibility limitation remains tracked in
[#6533](https://github.com/kent8192/reinhardt-web/issues/6533).

### Existence checks

`SelectExecution::exists_async` returns `true` when the selected query matches
at least one row and `false` otherwise. It renders the query for the connection's
backend and decodes PostgreSQL boolean results and SQLite/MySQL integer `0`/`1`
results. This conversion is limited to existence checks; other result types and
integers outside `0`/`1` remain deserialization errors.

## Installation

Add this to your `Cargo.toml`:

<!-- reinhardt-version-sync -->
```toml
[dependencies]
reinhardt-db = "0.3.26"
```

### Optional Features

Enable specific features based on your needs:

<!-- reinhardt-version-sync -->
```toml
[dependencies]
reinhardt-db = { version = "0.3.26", features = ["postgres", "orm", "migrations"] }
```

Available features:

- `backends` (default): Backend implementations
- `pool` (default): Connection pooling
- `postgres` (default): PostgreSQL support
- `orm` (default): ORM functionality
- `migrations` (default): Migration system
- `hybrid` (default): Multi-database support
- `associations` (default): Relationship management
- `sqlite`: SQLite support
- `mysql`: MySQL support
- `nosql`: NoSQL database support (MongoDB)
- `di`: DI integration for `DatabaseConnection`
- `contenttypes`: Generic relations support
- `all-databases`: All database backends

## Usage

### Define Models

```rust
use reinhardt_db::prelude::*;
use serde::{Serialize, Deserialize};
use chrono::{DateTime, Utc};

#[derive(Serialize, Deserialize)]
#[model(app_label = "myapp", table_name = "users")]
pub struct User {
    /// Primary key
    #[field(primary_key = true)]
    pub id: i64,

    /// Username (max 50 characters, unique)
    #[field(max_length = 50, unique = true)]
    pub username: String,

    /// Email address (max 254 characters)
    #[field(max_length = 254)]
    pub email: String,

    /// User's age
    pub age: i32,

    /// Account creation timestamp (auto-populated on insert)
    #[field(auto_now_add = true)]
    pub created_at: DateTime<Utc>,

    /// Last update timestamp (auto-updated on save)
    #[field(auto_now = true)]
    pub updated_at: DateTime<Utc>,
}
```

**Field Attributes:**
- `#[field(primary_key = true)]` - Primary key
- `#[field(max_length = N)]` - Maximum length for strings
- `#[field(unique = true)]` - Unique constraint
- `#[field(auto_now_add = true)]` - Auto-populate on creation
- `#[field(auto_now = true)]` - Auto-update on save
- `#[field(null = true)]` - Allow NULL values
- `#[field(default = value)]` - Default value
- `#[field(foreign_key = "ModelType")]` - Foreign key relationship

For a complete list of field attributes, see the `#[field(...)]` macro documentation in `reinhardt-db-macros`.

**Note**: The `#[model(...)]` attribute macro automatically generates:
- `Model` trait implementation
- Type-safe field accessors (`User::field_username()`, `User::field_email()`, etc.)
- Global model registry registration
- Support for composite primary keys

### Query with QuerySet

Runtime `Expression::Case` conditions treat `Q::empty()` (empty AND) as TRUE
and an empty OR as FALSE. NOT negates the entire condition, including these
identities, so a negated empty AND is FALSE. This applies to expression filters,
updates, and annotations, including nested expressions. The standalone
compatibility renderers `Q::to_sql()`, `When::to_sql()`, and
`Expression::to_sql()` retain their existing output.

Each `Q::new` comparison in a runtime CASE condition renders its field as a
backend-quoted column and its value as a bound parameter, so runtime text never
becomes SQL on any backend. Values keep the `Q::to_sql()` classification:
`NULL`, `TRUE`/`FALSE`, i64 integers, and exact decimals become typed values,
and one pair of outer single quotes is removed from text. Text values bind as
text parameters, which PostgreSQL does not implicitly cast to date, time, or
numeric columns. Unsupported fields and operators evaluate to FALSE; only
`Q::from_raw_sql` conditions keep their SQL text.

Case-sensitive `Contains`, `StartsWith`, and `EndsWith` lookups escape literal
`%`, `_`, and backslash characters in their bound patterns. Column identifiers
use the selected backend's quoting. MySQL renders the escape character as
`ESCAPE 0x5C`; PostgreSQL and SQLite use `ESCAPE '\'`.

```rust
use reinhardt_db::orm::Model;

// Get all users
let users = User::objects().all().await?;

// Filter users
let adults = User::objects()
    .filter(User::field_age().gte(18))
    .order_by("-created_at")
    .all()
    .await?;

// Get a single user
let user = User::objects()
    .filter(User::field_username().exact("john"))
    .first()
    .await?;

// Django-style lookup helpers on generated field accessors
let matching = User::objects()
    .filter(User::field_email().icontains("example.com"))
    .filter(User::field_id().is_in([1_i64, 2, 3]))
    .filter(User::field_deleted_at().is_null())
    .all()
    .await?;

let recent = User::objects()
    .filter(User::field_created_at().year().gte(2026))
    .all()
    .await?;

// Atomic conditional partial update
let updated = User::objects()
    .filter(User::field_id().eq(user_id))
    .filter(User::field_age().gte(18))
    .update_fields([User::field_updated_at().assign(Utc::now())])
    .await?;
```

### Arithmetic expressions

Legacy `FilterValue::Expression`, `UpdateValue::Expression`, and arithmetic
annotations lower field references and constants through the query AST. The
selected PostgreSQL, MySQL, or SQLite renderer quotes the columns and binds the
constants in expression order. For example, `F("id") + 0` compares or updates the
column value on MySQL in both strict and non-strict SQL modes. Arithmetic nested
in CASE results uses the same operand lowering and preserves the runtime empty
condition identities described above. Nested operations retain their parentheses,
and COALESCE operands use the same typed lowering.

CASE result text values are bound parameters. Other scalar CASE result values,
aggregate SQL, and subquery SQL retain their existing SQL rendering paths.

### Execute a QuerySet with Session

`Session::list` executes a model-shaped `QuerySet` through the session's
configured pool and backend, binding filter parameters through the driver. It
supports filters, ordering, distinct, limits, and offsets. Projections,
annotations, related loading, joins, grouping, CTEs, and alternate sources are
not model-shaped and return an error. Array filter parameters are not supported
through `sqlx::Any` on the main line.

`Session::list_all` executes an unfiltered model query through the same pool,
projection, and row decoding path. Table names and physical column names,
including embedded double quotes or backticks, are escaped by the backend query
renderer.

Session text reads accept both SQLx Any strings and complete UTF-8 byte values,
including MySQL TEXT columns reported as BLOB. Values are not truncated or
decoded lossily. Invalid UTF-8 returns a serialization error identifying the
table, model field, and physical column; nullable text preserves SQL NULL.

`Session::get`, `Session::list`, and `Session::list_all` preserve the full i64
range of `BigIntegerField` values, including nullable fields. Integer decoding
failures return `SessionError::SerializationError`; only a stored SQL NULL in a
nullable integer field becomes `None`.

`AsyncQuery` preserves bind parameters when executing legacy `Q` filters.
Runtime field names and operators are treated as query structure and accept
only supported forms. `Q::from_sql` rejects unrecognized SQL, while
`Q::from_raw_sql` is an explicit raw-SQL boundary that must only receive
trusted SQL.

Existing callers that used `Q::from_sql` for arbitrary trusted fragments must
migrate to `Q::from_raw_sql`. Unsupported operators and unrecognized SQL now
fail closed; runtime values must be expressed with `Q::new` so they remain
bound parameters.

### Scoped N+1 Query Detection

Use `NPlusOneScope` around development diagnostics or focused tests to detect
repeated query shapes with different bind or inline literal values. The
detector is opt-in and is disabled when no scope is active. QuerySet execution
and relationship accessors are recorded by active scopes.

```rust
use reinhardt_db::orm::{NPlusOneConfig, NPlusOneScope};

let (_, report) = NPlusOneScope::warn("admin.post.list", NPlusOneConfig::default())
    .run_with_report(async {
        // Execute ORM work here.
    })
    .await;

assert!(report.findings.is_empty());
```

For tests that should fail on suspicious repeated query shapes, use
`NPlusOneScope::fail(...).run(...)` around the focused code path. Fix reported
patterns by using `select_related()` for single-object relationships and
`prefetch_related()` or explicit batch queries for collection relationships.
Use `NPlusOneScope::spawn(...)` for spawned tasks that should inherit the active
scope.

### Create Migrations

The facade's `db-postgres` and `db-cockroachdb` features enable the corresponding
model macro support. Model fields using `Vec<u8>` or `Option<Vec<u8>>` generate
the generic `FieldType::Binary` migration type. PostgreSQL and CockroachDB render
this type as `BYTEA`, so byte-vector models do not require an explicit database
field type. The generic SQL spelling and the MySQL/SQLite rendering remain
`BINARY`.

```rust
use reinhardt_db::migrations::{Migration, CreateModel, AddField};

// Create a new migration
let migration = Migration::new("0001_initial")
    .add_operation(CreateModel {
        name: "User",
        fields: vec![
            ("id", "AutoField"),
            ("username", "CharField(max_length=50)"),
            ("email", "EmailField"),
        ],
    });

// Apply migration
migration.apply(db).await?;
```

### Connection Pooling

```rust
use reinhardt_db::pool::{ConnectionPool, PoolConfig};

// Create a connection pool
let config = PoolConfig {
    max_connections: 10,
    ..PoolConfig::default()
};
let pool = ConnectionPool::new_postgres("postgres://user:pass@localhost/db", config).await?;

// Acquire a connection
let conn = pool.acquire().await?;
```

## Custom Object Managers

Reinhardt supports Django-style customizable object managers via the
`CustomManager` and `HasCustomManager` traits (see `orm::custom_manager`).
Use them when you want to inject default filters, audit hooks, or access
control before queries reach the database — without touching the existing
`Model::objects()` API.

The blanket `impl<M: Model> CustomManager for Manager<M>` ensures every
existing manager already satisfies the trait, so adopting custom managers
is fully opt-in and backward compatible.

```rust,ignore
use reinhardt_db::orm::custom_manager::CustomManager;
use reinhardt_core::exception::Result;

#[derive(Default)]
struct ActiveUserManager;

impl CustomManager for ActiveUserManager {
    type Model = User;
    fn new() -> Self { Self }

    // Default filter: only return active users by default.
    fn all(&self) -> reinhardt_db::orm::query::QuerySet<User> {
        use reinhardt_db::orm::query::{Filter, FilterOperator, FilterValue};
        reinhardt_db::orm::manager::Manager::<User>::new()
            .all()
            .filter(Filter::new(
                "is_active".to_string(),
                FilterOperator::Eq,
                FilterValue::Boolean(true),
            ))
    }

    // Veto saves with empty usernames.
    fn before_save(&self, user: &mut User) -> Result<()> {
        if user.username.is_empty() {
            return Err(reinhardt_core::exception::Error::Database(
                "username must not be empty".into(),
            ));
        }
        Ok(())
    }
}

#[reinhardt_macros::model(table_name = "users", manager = ActiveUserManager)]
struct User {
    #[field]
    pub id: Option<i64>,
    #[field]
    pub username: String,
    #[field]
    pub is_active: bool,
}

// Use the configured manager:
let active_users = User::custom_manager().all().fetch().await?;

// The original API is unchanged:
let all_users = User::objects().all().fetch().await?;
```

### Available Hooks

| Hook | Trigger | Purpose |
|------|---------|---------|
| `before_save` | `create` / `update` | Validate / mutate model before persistence |
| `before_delete` | `delete` | Block destructive operations |
| `before_bulk_update` | `bulk_update` | Validate / rewrite a batch |

Each hook returns `Result<()>`; returning `Err(_)` vetoes the operation.

See `crates/reinhardt-db/src/orm/custom_manager.rs` for the full trait
surface and the related issue at
<https://github.com/kent8192/reinhardt-web/issues/3980>.

## Module Organization

`` `reinhardt-db` `` is organized into the following modules:

### Core Modules
- `` `orm` `` - Object-Relational Mapping system
- `` `migrations` `` - Schema migration system
- `` `pool` `` - Connection pooling

### Backend Modules
- `` `backends` `` - Database drivers (PostgreSQL, MySQL, SQLite)
- `` `backends-pool` `` - DI-aware pool abstractions

### Extension Modules
- `` `associations` `` - Relationship management (ForeignKey, ManyToMany, etc.)
- `` `hybrid` `` - Hybrid properties and multi-database support
- `` `contenttypes` `` - Generic relations (polymorphic)
- `` `nosql` `` - NoSQL database support (MongoDB)

### Using Modules

```rust
use reinhardt_db::orm::{Model, QuerySet};
use reinhardt_db::migrations::Migration;
use reinhardt_db::pool::ConnectionPool;
```

## Supported Databases

- PostgreSQL
- MySQL
- SQLite

## Testing

### Prerequisites

Database-related tests require **Docker** for TestContainers integration:

```bash
# Verify Docker is running
docker version
docker ps
```

**CRITICAL**: This project uses Docker for TestContainers integration, NOT Podman.

- **MUST** ensure Docker Desktop is installed and running
- **MUST** ensure `DOCKER_HOST` environment variable points to Docker socket:
  - ✅ Correct: `unix:///var/run/docker.sock` or not set
  - ❌ Incorrect: `unix:///.../podman/...` (will cause container startup failures)

If both Docker and Podman are installed:
- Use `.testcontainers.properties` to force Docker usage (already configured in project root)
- Ensure `DOCKER_HOST` is not set to Podman socket

### Running Database Tests

```bash
# Run all database tests (requires Docker)
cargo test --package reinhardt-db --all-features

# Run with PostgreSQL container (TestContainers automatically starts PostgreSQL)
cargo test --package reinhardt-db --test orm_integration_tests
```

### TestContainers Integration

Database tests automatically use TestContainers to:
- Start PostgreSQL 17 Alpine container before tests
- Provide isolated database instance per test suite
- Clean up containers after tests complete

**Standard Fixtures** from `reinhardt-test` are available:

```rust
use reinhardt_test::fixtures::postgres_container;
use rstest::*;

#[rstest]
#[tokio::test]
async fn test_with_database(
    #[future] postgres_container: (ContainerAsync<GenericImage>, Arc<PgPool>, u16, String),
) {
    let (_container, pool, _port, _database_url) = postgres_container.await;

    // Use pool for database operations
    let result = sqlx::query("SELECT 1").fetch_one(pool.as_ref()).await;
    assert!(result.is_ok());

    // Container is automatically cleaned up when dropped
}
```

For comprehensive testing standards, see:
- [Testing Standards](../../instructions/TESTING_STANDARDS.md)
- [Examples Database Integration](../../examples/examples-database-integration/README.md)

### Troubleshooting

**"Cannot connect to Docker daemon" or "IncompleteMessage" errors:**

```bash
# 1. Check Docker is running
docker ps

# 2. Check DOCKER_HOST environment variable
echo $DOCKER_HOST

# 3. If DOCKER_HOST points to Podman, unset it
unset DOCKER_HOST

# 4. Verify .testcontainers.properties exists in project root
cat .testcontainers.properties
```


## associations

### Features

### Implemented ✓

#### Association Proxy (`AssociationProxy<S, A, T>`)

- **Single object attribute access**: Access attributes of related objects through foreign key and one-to-one relationships
- **Type-safe proxies**: Compile-time type checking for association chains
- **Generic implementation**: Works with any source type, associated type, and target attribute type
- **Key methods**:
  - `new()`: Create a new association proxy with custom getter functions
  - `get()`: Retrieve the target attribute through the association

#### Association Collection (`AssociationCollection<S, C, T>`)

- **Collection attribute access**: Access attributes of items in collections through one-to-many and many-to-many relationships
- **Batch operations**: Retrieve all target attributes from a collection at once
- **Collection utilities**: Count and check emptiness of collections
- **Key methods**:
  - `new()`: Create a new association collection proxy with custom getter functions
  - `get_all()`: Get all target attributes from the collection
  - `count()`: Count the number of items in the collection
  - `is_empty()`: Check if the collection is empty

#### Prelude Module

- Re-exports commonly used types for convenient importing

#### Relationship Types

- **ForeignKey** - Many-to-one relationships with cascade actions
  - Define foreign key relationships between models
  - Support for cascade operations (CASCADE, SET_NULL, SET_DEFAULT, RESTRICT, NO_ACTION)
  - Automatic reverse accessor generation

- **OneToOne** - Unique one-to-one relationships
  - Bidirectional one-to-one relationships
  - Unique constraint enforcement
  - Optional reverse relationship naming

- **OneToMany** - One-to-many relationships (reverse side of ForeignKey)
  - Collection-based access to related objects
  - Lazy loading by default
  - Custom related name support

- **ManyToMany** - Many-to-many relationships through junction tables
  - Automatic junction table management
  - Bidirectional access
  - Custom junction table configuration

- **PolymorphicAssociation** - Polymorphic one-to-many relationships
  - Generic foreign keys to multiple model types
  - Content type tracking
  - Type-safe polymorphic queries

- **PolymorphicManyToMany** - Polymorphic many-to-many relationships
  - Many-to-many with polymorphic targets
  - Generic relationship support

#### Cascade Actions

Define behavior when parent objects are deleted:

- **CASCADE** - Delete related objects when parent is deleted
- **SET_NULL** - Set foreign key to NULL when parent is deleted
- **SET_DEFAULT** - Set foreign key to default value when parent is deleted
- **RESTRICT** - Prevent deletion if related objects exist
- **NO_ACTION** - No automatic action (database constraint only)

#### Loading Strategies

Optimize how related objects are loaded:

- **LazyLoader** - Load related objects only when accessed (default)
  - Minimizes initial query overhead
  - Best for seldom-accessed relationships

- **EagerLoader** - Load related objects immediately with parent
  - Single query with JOIN
  - Best for always-accessed relationships

- **SelectInLoader** - Use SELECT IN strategy for collections
  - Efficient for loading multiple related collections
  - Avoids N+1 query problem

- **JoinedLoader** - Use SQL JOIN for single query loading
  - Fetch everything in one query
  - Best for small result sets

- **SubqueryLoader** - Use subquery for complex filtering
  - Advanced query optimization
  - Best for complex filtering requirements

#### Reverse Relationships

- **Automatic reverse accessor generation** - Related models get automatic reverse accessors
- **Custom naming** - Override default reverse accessor names with `related_name`
- **Singular forms** - Generate singular accessor names for one-to-one relationships


## contenttypes

### Features

### Implemented ✓

#### Core Content Type System

- **ContentType Model** - Represents a model type with app label and model name
  - `ContentType::new()` - Create a new content type
  - `ContentType::with_id()` - Set content type ID
  - `natural_key()` - Get (app_label, model) tuple for natural key
  - `qualified_name()` - Get fully qualified name (e.g., "blog.Post")
  - Implements `Serialize`, `Deserialize`, `PartialEq`, `Eq`, `Hash`, `Clone`

#### Content Type Registry (Runtime)

- **ContentTypeRegistry** - Runtime content type management with thread-safe caching
  - `register()` - Register a new content type with automatic ID assignment
  - `get()` - Get content type by app label and model name
  - `get_by_id()` - Get content type by ID
  - `get_or_create()` - Get existing or create new content type
  - `all()` - List all registered content types
  - `clear()` - Clear registry (mainly for testing)
  - Thread-safe with `RwLock` for concurrent access
  - Automatic ID generation for registered types

#### Global Content Type Registry

- **CONTENT_TYPE_REGISTRY** - Global singleton registry instance
  - Available via `once_cell::Lazy` for initialization
  - Shared across the application for consistent content type management

#### Generic Foreign Keys

- **GenericForeignKey** - Field for referencing any model type
  - `new()` - Create empty generic foreign key
  - `set()` - Set content type and object ID
  - `get_content_type()` - Retrieve associated content type
  - `is_set()` - Check if both content type and object ID are set
  - `clear()` - Clear content type and object ID
  - Implements `Default`, `Serialize`, `Deserialize`, `Clone`

#### Type-Safe API (Compile-Time)

- **ModelType Trait** - Compile-time type-safe content type definitions
  - `APP_LABEL` - Associated constant for app label
  - `MODEL_NAME` - Associated constant for model name
  - Type-safe methods for `ContentTypeRegistry`:
    - `get_typed<M: ModelType>()` - Type-safe get
    - `get_or_create_typed<M: ModelType>()` - Type-safe get or create
    - `register_typed<M: ModelType>()` - Type-safe register
  - Type-safe methods for `GenericForeignKey`:
    - `set_typed<M: ModelType>()` - Type-safe set with model type

#### Generic Relation Queries

- **GenericRelatable Trait** - Trait for models that can be targets of generic relations
  - `get_content_type()` - Get content type for the model
  - `get_object_id()` - Get object ID for the instance

- **GenericRelationQuery** - Helper for building generic relation queries
  - `new()` - Create query for specific content type
  - `add_object()` - Add object ID to query
  - `to_sql()` - Generate SQL query for fetching related objects

#### Database Integration

- **ContentTypePersistence** - Database-backed content type storage
  - `new()` - Create persistence backend with database URL
  - `from_pool()` - Create from existing connection pool
  - `create_table()` - Automatic table creation with indexes
  - `get()`, `get_by_id()` - Retrieve content types from database
  - `get_or_create()` - Get existing or create new content type in database
  - `save()`, `delete()` - Persist and remove content types
  - `load_all()` - Load all content types from database
  - `exists()` - Check content type existence
  - Supports PostgreSQL and SQLite via sqlx; MySQL is currently unsupported

- **Multi-Database Support**
  - `MultiDbContentTypeManager` - Manage content types across multiple databases
  - Per-database content type registries with isolated caching
  - Cross-database content type searches
  - Database routing for content type operations
  - `add_database()` - Register new database connections
  - `search_all_databases()` - Find content types across all databases
  - `list_databases()` - Get all registered database names

- **GenericForeignKey Constraints**
  - Database-level validation for generic foreign keys
  - `validate_content_type()` - Verify content type exists in database
  - `get_validated_content_type()` - Retrieve validated content type from database

#### ORM Integration

`ContentTypeQuery` and `ContentTypeTransaction` currently require a SQLite-backed
pool. They generate SQLite SQL, and `ContentTypeTransaction::create()` uses
SQLite's `last_insert_rowid()`. These interfaces do not support PostgreSQL or
MySQL pools.

- **ContentTypeQuery** - ORM-style query builder for content types
  - `new()` - Create query builder from connection pool
  - `filter_app_label()`, `filter_model()`, `filter_id()` - Filter by fields
  - `order_by_app_label()`, `order_by_model()`, `order_by_id()` - Sorting
  - `order_by_*_desc()` - Descending order variants
  - `limit()`, `offset()` - Pagination support
  - `all()` - Execute query and get all results
  - `first()` - Get first result
  - `count()` - Count matching records
  - `exists()` - Check if any records match
  - Django-inspired QuerySet API with method chaining

- **ContentTypeTransaction** - Pool-backed content type operations (historical name)
  - `new()` - Create a context without beginning or owning a database transaction
  - `query()` - Get an independent query builder using the same pool
  - `create()` - Create a content type using pool autocommit, keeping the insert
    and generated-ID lookup on one acquired connection
  - `delete()` - Delete a content type using pool autocommit
  - Each operation executes independently; errors and dropping the context do not
    roll back preceding writes. A transaction opened separately on a pool
    connection does not enlist these operations. Use a transaction-aware API when
    atomic changes are required.


## hybrid

### Features

### Implemented ✓

#### HybridProperty

- **Instance-level getters**: Define getters that work on struct instances
  - `HybridProperty::new()` - Create a property with instance-level behavior
  - `get()` - Get the value for an instance
- **SQL expression support**: Generate SQL expressions for database queries
  - `with_expression()` - Add SQL expression generation capability
  - `expression()` - Get the SQL expression string
- **Type-safe**: Full type safety with generics `HybridProperty<T, R>`

#### HybridMethod

- **Instance-level methods**: Define methods that accept parameters
  - `HybridMethod::new()` - Create a method with instance-level behavior
  - `call()` - Call the method for an instance with arguments
- **SQL expression methods**: Generate parameterized SQL expressions
  - `with_expression()` - Add SQL expression generation capability
  - `expression()` - Get the SQL expression string with arguments
- **Type-safe**: Full type safety with generics `HybridMethod<T, A, R>`

#### SQL Expression Builders

- **SqlExpression struct**: Serializable SQL expression container
  - `new()` - Create a SQL expression from a string
  - `concat()` - Generate CONCAT expressions
  - `lower()` - Generate LOWER expressions for case-insensitive operations
  - `upper()` - Generate UPPER expressions for case-insensitive operations
  - `coalesce()` - Generate COALESCE expressions for NULL handling
- **Expression trait**: Convert types to SQL strings
  - Implemented for `SqlExpression`, `String`, and `&str`
  - `to_sql()` - Convert to SQL string representation

#### Comparator System

- **Comparator trait**: Customize SQL comparison operations
  - `new()` - Create a comparator with an expression
  - `eq()`, `ne()` - Equality and inequality comparisons
  - `lt()`, `le()`, `gt()`, `ge()` - Ordering comparisons
- **UpperCaseComparator**: Built-in case-insensitive comparator
  - Automatically applies UPPER() to both sides of comparisons

#### Property Override Support

- **HybridPropertyOverride trait**: Define overridable property behavior
  - `get_instance()` - Get instance-level value
  - `get_expression()` - Get SQL expression (optional)
  - `set_instance()` - Set instance-level value (optional)
- **OverridableProperty wrapper**: Composition-based property override
  - `new()` - Create an overridable property with custom implementation
  - `get()`, `set()` - Instance-level getters and setters
  - `expression()` - SQL expression support
  - Enables polymorphic behavior without traditional inheritance

#### Macro Support

- **hybrid_property! macro**: Convenience macro for defining hybrid properties


## migrations

### Features

### Implemented ✓

#### Core Migration System

- **Migration Operations**: Comprehensive set of operations for schema changes
  - Model operations: `CreateModel`, `DeleteModel`, `RenameModel`
  - Field operations: `AddField`, `RemoveField`, `AlterField`, `RenameField`
  - Special operations: `RunSQL`. There is no `RunPython` equivalent: migration
    files are parsed, not compiled, so the deprecated `Operation::RunRust` and
    `RunCode` never run and are removed in 0.4.0
  - PostgreSQL-specific: `CreateExtension`, `DropExtension`, `CreateCollation`

- **State Management**: Track schema state across migrations
  - `ProjectState`: Maintains complete database schema state
  - `ModelState`: Represents individual model definitions
  - `FieldState`: Tracks field configurations
  - Support for indexes and constraints

- **Autodetection**: Automatically detect schema changes
  - `MigrationAutodetector`: Detects differences between states
  - Model creation/deletion detection
  - Field addition/removal/modification detection
  - Smart rename detection for models and fields
  - Same-app physical-table matches take precedence over similarity-based renames.
    Replayed migration state can use inferred model names without swapping
    unchanged tables that have identical schemas.
  - Index and constraint change detection

- **Migration Execution**
  - `MigrationExecutor`: Apply migrations to SQLite databases
  - `DatabaseMigrationExecutor`: Multi-database support (PostgreSQL, MySQL, SQLite)
  - Transaction support and rollback capability
  - Migration recorder for tracking applied migrations

- **Migration Management**
  - `MigrationLoader`: Load migrations from disk
  - `MigrationWriter`: Generate Rust migration files
  - Migration file serialization (JSON format)
  - Dependency tracking and validation

- **CLI Commands**
  - `makemigrations`: Generate migrations from model changes
    - Dry-run mode for previewing changes
    - Custom migration naming
    - App-specific migration generation
    - Same-app `CreateTable` order and cross-app `dependencies` follow foreign-key providers
  - `migrate`: Apply migrations to database
    - Fake migrations support
    - Migration plan preview

- **Migration State Management**
  - `MigrationStateLoader`: Django-style state reconstruction from migration history
    - Build `ProjectState` by replaying applied migrations in topological order
    - Avoid direct database introspection for change detection
    - Ensure schema state consistency with migration files

- **Database Backend Support**
  - SQLite support via sqlx
  - PostgreSQL support via sqlx
  - MySQL support via sqlx
  - SQL dialect abstraction for cross-database compatibility

- **Dependency Injection Integration**
  - `MigrationService`: DI-compatible service for migrations
  - `MigrationConfig`: Configuration management
  - Integration with reinhardt-di

#### Advanced Features

- **Migration Graph**: Complete dependency resolution system (graph.rs skeleton exists)
- **Migration Squashing**: Combine multiple migrations into one for performance
- **Data Migrations**: Built-in support for complex data transformations
- **Zero-downtime Migrations**: Safe schema changes without service interruption
- **Migration Optimization**: Automatic operation reordering and combining
- **Atomic Operations**: Better transaction handling for complex migrations
- **Schema History Visualization**: Graphical representation of migration history

#### Enhanced Autodetection

- **Field Default Detection**: Automatically detect default value changes
- **Constraint Detection**: Better support for CHECK, UNIQUE, and FOREIGN KEY constraints
- **Index Optimization**: Suggest index additions based on model relationships

#### Database-Specific Features

- **PostgreSQL**: Advanced types (JSONB, Arrays, Custom types)
- **MySQL**: Storage engine management, partition support
- **SQLite**: Better handling of ALTER TABLE limitations

#### Developer Experience

- **Interactive Mode**: Guided migration creation
- **Conflict Resolution**: Automatic handling of migration conflicts
- **Migration Testing**: Built-in tools for testing migrations
- **Performance Profiling**: Measure migration execution time and identify bottlenecks


## nosql

### Features

- **Document Databases**: MongoDB (✅), CouchDB (planned)
- **Key-Value Stores**: Redis (planned), DynamoDB (planned)
- **Column-Family Stores**: Cassandra (planned)
- **Graph Databases**: Neo4j (planned)
- **Zero-Cost Abstractions**: Uses generics to minimize runtime overhead
- **Type-Safe API**: Compile-time guarantees for database operations
- **Transaction Support**: Multi-document ACID transactions (MongoDB with replica set)


## pool

### Features

### Implemented ✓

#### Core Connection Pool

- **Multi-database support**: PostgreSQL, MySQL, SQLite connection pools
  - `ConnectionPool::new_postgres()` - Create PostgreSQL connection pool
  - `ConnectionPool::new_mysql()` - Create MySQL connection pool
  - `ConnectionPool::new_sqlite()` - Create SQLite connection pool
- **Connection acquisition**: Acquire connections from pool with event emission
- **Pooled connections**: Wrapper type with automatic return-to-pool on drop
- **Pool recreation**: Recreate pools with same configuration for all database types
- **Inner pool access**: Direct access to underlying sqlx pool when needed

#### Pool Configuration

- **Flexible sizing**: Configurable min/max connection limits
  - `max_connections` - Maximum number of connections
  - `min_connections` - Minimum idle connections to maintain
  - `max_size` - Overall pool size limit
  - `min_idle` - Optional minimum idle connections
- **Timeout management**: Configurable connection and acquisition timeouts
  - `connection_timeout` - Timeout for creating new connections
  - `acquire_timeout` - Timeout for acquiring from pool
  - `idle_timeout` - Optional timeout for idle connections
- **Lifecycle settings**: Connection lifetime and idle timeout configuration
  - `max_lifetime` - Optional maximum connection lifetime
- **Health checks**: Optional test-before-acquire validation
  - `test_before_acquire` - Validate connections before use
- **Builder pattern**: `PoolOptions` for ergonomic configuration with method chaining

#### Event System

- **Connection lifecycle events**: Track connection state changes
  - `ConnectionAcquired` - Connection checked out from pool
  - `ConnectionReturned` - Connection returned to pool
  - `ConnectionCreated` - New connection established
  - `ConnectionClosed` - Connection terminated
  - `ConnectionTestFailed` - Health check failure
  - `ConnectionInvalidated` - Hard invalidation (connection unusable)
  - `ConnectionSoftInvalidated` - Soft invalidation (can complete current operation)
  - `ConnectionReset` - Connection reset
- **Event listeners**: Subscribe to pool events via `PoolEventListener` trait
- **Async event handling**: Non-blocking event emission
- **Built-in logger**: `EventLogger` for simple event logging
- **Timestamped events**: All events include UTC timestamps
- **Serializable events**: Events support serde serialization

#### Connection Management

- **Connection invalidation**:
  - Hard invalidation via `invalidate()` - connection immediately unusable
  - Soft invalidation via `soft_invalidate()` - can complete current operation
- **Connection reset**: Reset connection state via `reset()`
- **Connection ID tracking**: Unique UUID for each pooled connection
- **Automatic cleanup**: Connections automatically returned on drop with event emission

#### Pool Management

- **Multi-pool management**: `PoolManager` for managing multiple named pools
  - `add_pool()` - Register a named pool
  - `get_pool()` - Retrieve pool by name with type safety
  - `remove_pool()` - Unregister a pool
- **Type-safe pool storage**: Generic pool storage with downcasting
- **Shared configuration**: Common config across managed pools

#### Dependency Injection Support

- **Database service wrapper**: `DatabaseService` for DI frameworks
- **Database URL type**: `DatabaseUrl` wrapper for type-safe URLs
- **Pool type placeholders**: `MySqlPool`, `PostgresPool`, `SqlitePool` types
- **Manager types**: Dedicated manager types for each database backend

#### Error Handling

- **Comprehensive error types**: Detailed error variants
  - `PoolClosed` - Pool has been closed
  - `Timeout` - Operation timeout
  - `PoolExhausted` - Max connections reached
  - `InvalidConnection` - Connection validation failed
  - `Database` - sqlx database errors
  - `Config` - Configuration validation errors
  - `Connection` - Connection-specific errors
  - `PoolNotFound` - Named pool not found
- **Type-safe results**: `PoolResult<T>` type alias
- **Error propagation**: Automatic conversion from sqlx errors

## License

Licensed under the BSD 3-Clause License.
