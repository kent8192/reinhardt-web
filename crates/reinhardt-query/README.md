# reinhardt-query

A type-safe SQL query builder for the Reinhardt framework.

## Overview

`reinhardt-query` provides a fluent API for constructing SQL queries targeting PostgreSQL, MySQL, SQLite, and CockroachDB. It generates parameterized queries with proper identifier escaping and value placeholders for each backend.

`QueryStatementBuilder::to_string(PostgresQueryBuilder)` renders byte values as
typed PostgreSQL `bytea` hex literals, including inside custom expressions and
subqueries. Empty bytes and SQL NULL remain distinct. Parameterized `build()`
retains the original bytes, and MySQL/SQLite keep their `X'...'` literal syntax.
Byte array elements use the same PostgreSQL literals, and byte arrays carry an
explicit `bytea[]` type, including empty arrays and arrays of NULL elements.

The standalone `inline_params` helper uses PostgreSQL literals for numbered
placeholders (`$1`, `$2`, ...) and generic literals for positional placeholders
(`?`), preserving `X'...'` byte literals for positional SQL.

`Query::sqlite_foreign_keys(enabled).build_sqlite_checked()` builds a typed
connection-local foreign-key setting. The checked PostgreSQL, MySQL, and
CockroachDB methods reject it before execution. Execute the SQLite statement on
the caller's connection outside a transaction or savepoint, and restore the
prior setting after a temporary change. SQL generation has native/WASM parity.
See [the setting-site inventory](../../docs/migration/sqlite-foreign-key-settings.md)
for the schema editor's connection and cleanup guarantees.

## Features

### DML (Data Manipulation Language)
- **Type-safe query construction** - SELECT, INSERT, UPDATE, DELETE, and plan-only EXPLAIN
- **DCL (Data Control Language) support** - GRANT and REVOKE statements, column privileges, and ALTER DEFAULT PRIVILEGES
- **Expression system** - Arithmetic, comparison, logical, and pattern matching operators
- **Advanced SQL** - JOINs, GROUP BY, HAVING, DISTINCT, UNION, CTEs, Window functions
- **Typed row locking** - Lock strengths, wait behavior, and table targets without raw SQL
- **Parameterized queries** - `$1` for PostgreSQL/CockroachDB, `?` for MySQL/SQLite
- **CASE WHEN expressions** - Conditional expressions in queries
- **Subqueries** - EXISTS, IN, ALL, ANY, SOME operators
- **Temporal projections** - Typed date/datetime truncation with backend-specific
  time-zone lowering

### DDL (Data Definition Language)
- **Table operations** - CREATE TABLE, ALTER TABLE, DROP TABLE
- **Typed generated columns** - DDL-safe `SchemaExpr` builders with backend-specific rendering
- **Index operations** - CREATE INDEX, ALTER INDEX, DROP INDEX, REINDEX
- **View operations** - CREATE VIEW, DROP VIEW
- **Schema management** - CREATE/ALTER/DROP SCHEMA (PostgreSQL, CockroachDB)
- **Sequence operations** - CREATE/ALTER/DROP SEQUENCE (PostgreSQL, CockroachDB)
- **Database operations** - CREATE/DROP DATABASE (PostgreSQL, MySQL, CockroachDB); ALTER DATABASE (PostgreSQL, CockroachDB)
- **Functions & Procedures** - CREATE/ALTER/DROP FUNCTION/PROCEDURE (PostgreSQL, MySQL, CockroachDB)
- **Custom types** - CREATE/ALTER/DROP TYPE (PostgreSQL, CockroachDB)
- **Materialized views** - CREATE/ALTER/DROP/REFRESH MATERIALIZED VIEW (PostgreSQL, CockroachDB)
- **Events** - CREATE/ALTER/DROP EVENT (MySQL)
- **Comments** - COMMENT ON for all database objects (PostgreSQL, CockroachDB)
- **Row security** - CREATE/ALTER/DROP POLICY and ENABLE/DISABLE/FORCE/NO FORCE ROW LEVEL SECURITY (PostgreSQL)
- **Maintenance** - VACUUM, ANALYZE, OPTIMIZE/REPAIR/CHECK TABLE
  - Checked ANALYZE: PostgreSQL table/column lists and VERBOSE; MySQL table
    lists; SQLite optional single table/index/schema target; CockroachDB single
    table. Unsupported configurations return QueryBuildError. Identifier
    escaping and generated empty Values are identical on native and WASM.

`Func::mysql_last_insert_id` reads or assigns connection-scoped MySQL state
through a typed expression with a signed integer result. Reset, insert, and read
must share one executor. Checked non-MySQL builders and plan-only MySQL EXPLAIN
reject this stateful expression. Both native and WASM can build it.

`AdvisoryKey` identifies a PostgreSQL advisory lock. A named key, built from a
`const AdvisoryNamespace` and a discriminator, renders
`hashtextextended('<namespace>:<discriminator>', 0)`, the same key hand-written
SQL uses, and requires PostgreSQL 11 or newer. `from_i64` and `pair` keep locks
established under fixed numbers. `Func::pg_advisory_xact_lock`,
`pg_advisory_xact_lock_shared`, `pg_try_advisory_xact_lock`, and
`pg_try_advisory_xact_lock_shared` render the transaction-level lock functions;
checked builders for MySQL, SQLite, and CockroachDB reject them. Session-level
lock functions are intentionally not exposed as expressions, because a session
lock taken through a connection pool stays on whichever pooled session ran it.
Both native and WASM can build these expressions.

`ExprTrait::cast_as_text` and `cast_as_signed_integer` use each backend's
built-in type grammar while retaining bound values and escaped source identifiers.

### Multi-Backend Support
- **PostgreSQL** - Full DDL and DML support with advanced features
- **MySQL** - DML, Functions, Procedures, Events, and table maintenance
- **SQLite** - DML and basic DDL operations
- **CockroachDB** - Full PostgreSQL compatibility with distributed database features

### SQLite Connection Inspection

`Query::sqlite_database_list().build_sqlite_checked()` generates
`PRAGMA database_list` with no parameters. The result retains SQLite's `seq`,
`name`, and `file` columns, including empty filenames. Execution and decoding
remain caller-owned, and the list describes the executing connection rather
than the entire pool. An empty filename does not prove that a pool shares its
main database.

`SqliteDatabaseListStatement` exposes only checked rendering; its PostgreSQL,
MySQL, and CockroachDB methods return `QueryBuildError::UnsupportedBackendFeature`.
SQL generation has P2 native/WASM parity and needs no optional feature.

## Installation

Add to your `Cargo.toml`:

<!-- reinhardt-version-sync -->
```toml
[dependencies]
reinhardt-query = { version = "0.4.0-alpha.25" }
```

## Quick Start

```rust
use reinhardt_query::prelude::*;

// Build a SELECT query
let mut stmt = Query::select();
stmt.column("name")
    .column("email")
    .from("users")
    .and_where(Expr::col("active").eq(true))
    .order_by("name", Order::Asc)
    .limit(10);

// Generate SQL for PostgreSQL
let builder = PostgresQueryBuilder::new();
let (sql, values) = builder.build_select(&stmt);
// sql = r#"SELECT "name", "email" FROM "users" WHERE "active" = $1 ORDER BY "name" ASC LIMIT $2"#
```

Temporal projections remain structural expressions instead of raw SQL:

```rust
use reinhardt_query::prelude::*;

let projection = Func::temporal_trunc(
    Expr::col("occurred_at").into_simple_expr(),
    TemporalTruncKind::Hour,
    Some(TemporalTimeZone::Utc),
    TemporalTruncOutput::DateTime,
)
.expect("hour truncation produces a datetime");
let mut stmt = Query::select();
stmt.expr_as(projection, "value").from("events").distinct();
```

## Usage Examples

### INSERT

```rust
use reinhardt_query::prelude::*;

let mut stmt = Query::insert();
stmt.into_table("users")
    .columns(["name", "email", "active"])
    .values(["Alice", "alice@example.com", "true"]);

let builder = PostgresQueryBuilder::new();
let (sql, values) = builder.build_insert(&stmt);
```

### UPDATE

```rust
use reinhardt_query::prelude::*;

let mut stmt = Query::update();
stmt.table("users")
    .set("name", "Bob")
    .set("active", false)
    .and_where(Expr::col("id").eq(1i32));

let builder = PostgresQueryBuilder::new();
let (sql, values) = builder.build_update(&stmt);
```

### DELETE

```rust
use reinhardt_query::prelude::*;

let mut stmt = Query::delete();
stmt.from_table("users")
    .and_where(Expr::col("active").eq(false));

let builder = PostgresQueryBuilder::new();
let (sql, values) = builder.build_delete(&stmt);
```

`SelectStatement::limit_literal(2)` expresses a fixed cardinality limit without
adding an argument to a prepared query. It accepts an unsigned integer, and the
backend places the clause before row locking. Calling `limit(...)` again restores
the usual bound limit. Both forms are available on native and WASM targets.

`InsertStatement::mysql_ignore()` and `sqlite_or_ignore()` select the backend's
INSERT conflict modifier while retaining generated Values. MySQL emits
`INSERT IGNORE`; SQLite emits `INSERT OR IGNORE`. Checked builders reject other
backends; legacy builders panic instead of silently dropping the modifier.
The last modifier replaces earlier modifiers, including `sqlite_or_replace()`,
and `take()` resets the original statement. Construction and rendering are
available with the same behavior on native and WASM targets.

`OnConflict::constraint("users_pkey")` selects a quoted named unique constraint
on PostgreSQL and CockroachDB. `action_and_where(Expr::col("version").lt(10))`
adds a typed update predicate on those backends and SQLite; repeated predicates
combine with AND. Condition values follow INSERT/source values in the generated
argument list. Checked builders reject unsupported targets, MySQL update
conditions and invalid actions; `do_nothing()` clears earlier update conditions.
These APIs have identical native and WASM behavior.

SQLite INSERT SELECT with an UPSERT adds a typed always-true WHERE when a
source FROM without WHERE would make ON CONFLICT ambiguous. Compound sources
use a derived table for that guard. Guard values remain part of the exact
generated arguments; ordinary SELECT rendering is unchanged.

### Row locking

Use the owned query AST to configure locking reads. A single
[`LockBehavior`](https://docs.rs/reinhardt-query/latest/reinhardt_query/query/enum.LockBehavior.html)
keeps `NOWAIT` and `SKIP LOCKED` mutually exclusive, and `lock_tables` accepts
typed `TableRef` values rather than unchecked SQL.

```rust
use reinhardt_query::prelude::*;

let mut stmt = Query::select();
stmt.column(("u", "id"))
    .from(TableRef::table_alias("users", "u"))
    .lock(LockType::NoKeyUpdate)
    .lock_tables([TableRef::table_alias("users", "u")])
    .lock_behavior(LockBehavior::Nowait);

let (sql, values) = PostgresQueryBuilder::new().build_select_checked(&stmt)?;
assert_eq!(
    sql,
    r#"SELECT "u"."id" FROM "users" AS "u" FOR NO KEY UPDATE OF "u" NOWAIT"#
);
# Ok::<(), QueryBuildError>(())
```

PostgreSQL supports all four lock strengths, table targets, and both wait
behaviors. MySQL supports `FOR UPDATE`, `FOR SHARE`, table targets, and both
wait behaviors; its checked builder rejects the PostgreSQL-specific strengths.
CockroachDB supports `FOR UPDATE`, `FOR SHARE`, `FOR KEY SHARE`, and `NOWAIT`.
Its checked builder rejects `NO KEY UPDATE`, `SKIP LOCKED`, and table targets.
SQLite does not support locking reads, so its checked builder returns
`QueryBuildError::UnsupportedBackendFeature` instead of silently omitting the
lock.

### CREATE TABLE

```rust
use reinhardt_query::prelude::*;
use reinhardt_query::types::{ColumnDef, ColumnType};

let mut stmt = Query::create_table();
stmt.table("users")
    .if_not_exists()
    .column(ColumnDef {
        name: "id".into_iden(),
        column_type: ColumnType::Integer,
        not_null: true,
        primary_key: true,
        auto_increment: true,
        ..Default::default()
    })
    .column(ColumnDef {
        name: "email".into_iden(),
        column_type: ColumnType::String(Some(255)),
        not_null: true,
        unique: true,
        ..Default::default()
    });

let builder = PostgresQueryBuilder::new();
let (sql, values) = builder.build_create_table(&stmt);
// sql = r#"CREATE TABLE IF NOT EXISTS "users" ("id" INTEGER NOT NULL PRIMARY KEY, "email" VARCHAR(255) NOT NULL UNIQUE)"#
```

### GENERATED Columns

Use `SchemaExpr` for portable generated-column expressions. The query builder renders
string concatenation as `||` on PostgreSQL/SQLite and `CONCAT(...)` on MySQL.
Use `generated_sql` only when a backend-specific raw SQL body is required.

```rust
use reinhardt_query::prelude::*;
use reinhardt_query::types::{ColumnDef, ColumnType};

let mut stmt = Query::create_table();
stmt.table("users")
    .column(ColumnDef::new("first_name").column_type(ColumnType::String(Some(100))))
    .column(ColumnDef::new("last_name").column_type(ColumnType::String(Some(100))))
    .column(
        ColumnDef::new("full_name")
            .column_type(ColumnType::String(Some(201)))
            .generated_stored(SchemaExpr::concat([
                SchemaExpr::col("first_name"),
                SchemaExpr::val(" "),
                SchemaExpr::col("last_name"),
            ])),
    );
```

### ALTER TABLE

```rust
use reinhardt_query::prelude::*;
use reinhardt_query::query::AlterTableOperation;
use reinhardt_query::types::{ColumnDef, ColumnType};

let mut stmt = Query::alter_table();
stmt.table("users")
    .add_column(ColumnDef {
        name: "created_at".into_iden(),
        column_type: ColumnType::Timestamp,
        not_null: true,
        ..Default::default()
    })
    .rename_column("email", "email_address");

let builder = PostgresQueryBuilder::new();
let (sql, values) = builder.build_alter_table(&stmt);
// sql = r#"ALTER TABLE "users" ADD COLUMN "created_at" TIMESTAMP NOT NULL, RENAME COLUMN "email" TO "email_address""#
```

### DROP TABLE

```rust
use reinhardt_query::prelude::*;

let mut stmt = Query::drop_table();
stmt.table("users")
    .if_exists()
    .cascade();  // PostgreSQL only

let builder = PostgresQueryBuilder::new();
let (sql, values) = builder.build_drop_table(&stmt);
// sql = "DROP TABLE IF EXISTS \"users\" CASCADE"
```

### CREATE INDEX

```rust
use reinhardt_query::prelude::*;

let mut stmt = Query::create_index();
stmt.name("idx_email")
    .table("users")
    .col("email")
    .unique()
    .if_not_exists();

let builder = PostgresQueryBuilder::new();
let (sql, values) = builder.build_create_index(&stmt);
// sql = r#"CREATE UNIQUE INDEX IF NOT EXISTS "idx_email" ON "users" ("email")"#
```

### DROP INDEX

```rust
use reinhardt_query::prelude::*;

let mut stmt = Query::drop_index();
stmt.name("idx_email")
    .if_exists();

let builder = PostgresQueryBuilder::new();
let (sql, values) = builder.build_drop_index(&stmt);
// sql = "DROP INDEX IF EXISTS \"idx_email\""
```

### JOINs

```rust
use reinhardt_query::prelude::*;
use reinhardt_query::types::{JoinType, JoinExpr, JoinOn};

let mut stmt = Query::select();
stmt.column("users.name")
    .column("orders.total")
    .from("users")
    .join(JoinExpr {
        join_type: JoinType::InnerJoin,
        table: "orders".into_table_ref(),
        on: Some(JoinOn::Condition(
            Expr::col("users.id").eq(Expr::col("orders.user_id")).into_condition()
        )),
    });
```

### Window Functions

```rust
use reinhardt_query::prelude::*;
use reinhardt_query::types::WindowStatement;

let mut stmt = Query::select();
stmt.column("name")
    .expr(Expr::col("salary").over(WindowStatement {
        partition_by: vec![Expr::col("department").into_simple_expr()],
        order_by: vec![],
        frame: None,
    }))
    .from("employees");
```

### Common Table Expressions (CTEs)

```rust
use reinhardt_query::prelude::*;
use reinhardt_query::query::CommonTableExpr;

let mut cte_query = Query::select();
cte_query.column("id").column("name").from("categories")
    .and_where(Expr::col("parent_id").is_null());

let mut stmt = Query::select();
stmt.column("name")
    .from("top_categories")
    .with_cte(CommonTableExpr {
        name: "top_categories".into_iden(),
        columns: vec![],
        query: cte_query,
    });
```

### CREATE SCHEMA (PostgreSQL, CockroachDB)

```rust
use reinhardt_query::prelude::*;

let mut stmt = Query::create_schema();
stmt.name("app_schema")
    .if_not_exists()
    .authorization("owner_user");

let builder = PostgresQueryBuilder::new();
let (sql, _) = builder.build_create_schema(&stmt);
// sql = r#"CREATE SCHEMA IF NOT EXISTS "app_schema" AUTHORIZATION "owner_user""#
```

### CREATE SEQUENCE (PostgreSQL, CockroachDB)

```rust
use reinhardt_query::prelude::*;

let mut stmt = Query::create_sequence();
stmt.name("user_id_seq")
    .if_not_exists()
    .start_with(1000)
    .increment_by(1)
    .min_value(1)
    .max_value(999999);

let builder = PostgresQueryBuilder::new();
let (sql, _) = builder.build_create_sequence(&stmt);
```

### CREATE FUNCTION (PostgreSQL, MySQL, CockroachDB)

```rust
use reinhardt_query::prelude::*;

let mut stmt = Query::create_function();
stmt.name("add_numbers")
    .parameter("a", "INTEGER")
    .parameter("b", "INTEGER")
    .returns("INTEGER")
    .language_sql()
    .immutable()
    .body("SELECT $1 + $2");

let builder = PostgresQueryBuilder::new();
let (sql, _) = builder.build_create_function(&stmt);
```

### CREATE MATERIALIZED VIEW (PostgreSQL, CockroachDB)

```rust
use reinhardt_query::prelude::*;

let select = Query::select()
    .column(Expr::col("id"))
    .column(Expr::col("name"))
    .column(Expr::col("email"))
    .from("users")
    .and_where(Expr::col("active").eq(true));

let mut stmt = Query::create_materialized_view();
stmt.name("active_users")
    .as_select(select)
    .if_not_exists();

let builder = PostgresQueryBuilder::new();
let (sql, _) = builder.build_create_materialized_view(&stmt);
```

### COMMENT ON (PostgreSQL, CockroachDB)

```rust
use reinhardt_query::prelude::*;
use reinhardt_query::types::CommentTarget;

let mut stmt = Query::comment();
stmt.target(CommentTarget::Table("users".into_iden()))
    .comment("Stores user account information");

let builder = PostgresQueryBuilder::new();
let (sql, _) = builder.build_comment(&stmt);
// sql = r#"COMMENT ON TABLE "users" IS 'Stores user account information'"#
```

### Row security policies (PostgreSQL)

A row security policy belongs to one table and is identified by the table and
its name. Using and check expressions are rendered inline, because PostgreSQL
does not accept bind parameters in DDL; pass custom SQL through `Expr::cust`.

```rust
use reinhardt_query::prelude::*;

let mut policy = Query::create_policy();
policy
    .name("tenant_isolation")
    .on_table("documents")
    .kind(PolicyKind::Permissive)
    .command(PolicyCommand::All)
    .role(PolicyRole::role("app_server"))
    .using(Expr::cust("tenant_id = current_setting('app.tenant_id')::int"))
    .with_check(Expr::cust("tenant_id = current_setting('app.tenant_id')::int"));

let mut table = Query::alter_table();
table
    .table("documents")
    .enable_row_level_security()
    .force_row_level_security();

let builder = PostgresQueryBuilder::new();
let (create_sql, values) = builder.build_create_policy_checked(&policy).unwrap();
let (table_sql, _) = builder.build_alter_table_checked(&table).unwrap();
assert!(values.is_empty());
// table_sql = r#"ALTER TABLE "documents" ENABLE ROW LEVEL SECURITY, FORCE ROW LEVEL SECURITY"#
```

`ALTER POLICY` replaces only the roles and expressions it names; PostgreSQL
keeps an omitted expression and cannot change a policy's command or kind.
The checked builders reject an `INSERT` policy with a using expression, a
`SELECT` or `DELETE` policy with a check expression, and `PUBLIC` listed with
named roles. CockroachDB, MySQL, and SQLite checked builds return
`QueryBuildError::UnsupportedBackendFeature`.

### GRANT (DCL)

All 15 DCL statement builders support checked rendering (`build_*_checked`), returning
`QueryBuildError::InvalidPrivilegeStatement`, `QueryBuildError::InvalidDclStatement`, or
`QueryBuildError::UnsupportedBackendFeature` instead of panicking or silently dropping clauses.

Target objects use [`ObjectName`](https://docs.rs/reinhardt-query/latest/reinhardt_query/dcl/enum.ObjectName.html).
A single string always renders as one unqualified identifier (never split on `.`); pass a
`(schema, name)` tuple for schema- or database-qualified objects.

```rust
use reinhardt_query::prelude::*;

let stmt = Query::grant()
    .privilege(Privilege::Select)
    .privilege(Privilege::Insert)
    .on_table(("app_schema", "users"))
    .to("app_user")
    .with_grant_option(true);

let builder = PostgresQueryBuilder::new();
let (sql, values) = builder.build_grant_checked(&stmt)?;
// sql = r#"GRANT SELECT, INSERT ON TABLE "app_schema"."users" TO "app_user" WITH GRANT OPTION"#
# Ok::<(), QueryBuildError>(())
```

On MySQL, database-level privileges render ``ON `mydb`.*`` and accept database-scoped
table/routine privileges (`SELECT`, `INSERT`, `UPDATE`, `DELETE`, `REFERENCES`, `CREATE`,
`TRIGGER`, `EXECUTE`, `ALL PRIVILEGES`).

### REVOKE (DCL)

```rust
use reinhardt_query::prelude::*;

let stmt = Query::revoke()
    .privilege(Privilege::Insert)
    .from_table(("app_schema", "users"))
    .from("app_user")
    .cascade(true);

let builder = PostgresQueryBuilder::new();
let (sql, values) = builder.build_revoke_checked(&stmt)?;
// sql = r#"REVOKE INSERT ON TABLE "app_schema"."users" FROM "app_user" CASCADE"#
# Ok::<(), QueryBuildError>(())
```

### Column Privileges (DCL)

Each privilege carries its own optional column list, so table privileges and
column privileges can be granted in one statement. Column privileges accept only
`SELECT`, `INSERT`, `UPDATE`, and `REFERENCES`, and the statement must target
exactly one table. The checked builders reject backends without column grants.

```rust
use reinhardt_query::prelude::*;

let stmt = Query::grant()
    .privilege(Privilege::Select)
    .privilege_on_columns(Privilege::Update, ["email"])
    .on_table("users")
    .to("app_user");

let builder = PostgresQueryBuilder::new();
let (sql, values) = builder.build_grant_checked(&stmt).unwrap();
// sql = r#"GRANT SELECT, UPDATE ("email") ON TABLE "users" TO "app_user""#
```

### ALTER DEFAULT PRIVILEGES (DCL)

```rust
use reinhardt_query::prelude::*;

let stmt = Query::alter_default_privileges()
    .for_role("app_owner")
    .in_schema("public")
    .grant([Privilege::Select, Privilege::Insert])
    .on(DefaultPrivilegeObject::Tables)
    .to("app_server");

let builder = PostgresQueryBuilder::new();
let (sql, values) = builder.build_alter_default_privileges_checked(&stmt).unwrap();
// sql = r#"ALTER DEFAULT PRIVILEGES FOR ROLE "app_owner" IN SCHEMA "public" GRANT SELECT, INSERT ON TABLES TO "app_server""#
```

### GRANT Role Membership (DCL)

Role grantees use [`RoleGrantee`](https://docs.rs/reinhardt-query/latest/reinhardt_query/dcl/enum.RoleGrantee.html).
Named roles are always quoted identifiers; pass a `(user, host)` tuple to target a
host-scoped MySQL account (`'user'@'host'`).

```rust
use reinhardt_query::dcl::{GrantRoleStatement, RoleGrantee};
use reinhardt_query::prelude::*;

let stmt = GrantRoleStatement::new()
    .role("developer")
    .to(RoleGrantee::role("alice"))
    .with_admin_option();

let builder = PostgresQueryBuilder::new();
let (sql, values) = builder.build_grant_role_checked(&stmt)?;
// sql = r#"GRANT "developer" TO "alice" WITH ADMIN OPTION"#
# Ok::<(), QueryBuildError>(())
```

### REVOKE Role Membership (DCL)

```rust
use reinhardt_query::dcl::{RevokeRoleStatement, RoleGrantee};
use reinhardt_query::prelude::*;

let stmt = RevokeRoleStatement::new()
    .role("developer")
    .from(RoleGrantee::role("alice"))
    .cascade();

let builder = PostgresQueryBuilder::new();
let (sql, values) = builder.build_revoke_role_checked(&stmt)?;
// sql = r#"REVOKE "developer" FROM "alice" CASCADE"#
# Ok::<(), QueryBuildError>(())
```

### User Accounts (DCL)

User-management statements (`CREATE USER`, `ALTER USER`, `DROP USER`, `RENAME USER`, and
`SET DEFAULT ROLE`) accept [`UserTarget`](https://docs.rs/reinhardt-query/latest/reinhardt_query/dcl/enum.UserTarget.html).
A single string stays a hostless username (never split on `@`, defaulting to `'name'@'%'` on
MySQL); pass a `(user, host)` tuple for a host-scoped MySQL account (`'user'@'host'`).

```rust
use reinhardt_query::prelude::*;

let stmt = Query::create_user()
    .user(("webapp", "localhost"))
    .if_not_exists(true);

let (sql, _) = MySqlQueryBuilder::new().build_create_user_checked(&stmt)?;
// sql = "CREATE USER IF NOT EXISTS 'webapp'@'localhost'"
# Ok::<(), QueryBuildError>(())
```

### Extended Object Types (PostgreSQL)

PostgreSQL supports additional object types beyond tables and databases:

```rust
use reinhardt_query::prelude::*;

// Grant EXECUTE on function
let stmt = Query::grant()
    .privilege(Privilege::Execute)
    .on_function("calculate_total")
    .to("app_user");

let builder = PostgresQueryBuilder::new();
let (sql, values) = builder.build_grant(&stmt);
// sql = r#"GRANT EXECUTE ON FUNCTION "calculate_total" TO "app_user""#

// Grant USAGE on type
let stmt = Query::grant()
    .privilege(Privilege::Usage)
    .on_type("custom_type")
    .to("app_user");

let (sql, values) = builder.build_grant(&stmt);
// sql = r#"GRANT USAGE ON TYPE "custom_type" TO "app_user""#

// Grant SET on parameter
let stmt = Query::grant()
    .privilege(Privilege::Set)
    .on_parameter("work_mem")
    .to("app_user");

let (sql, values) = builder.build_grant(&stmt);
// sql = r#"GRANT SET ON PARAMETER "work_mem" TO "app_user""#
```

Supported object types: Function, Procedure, Routine, Type, Domain, ForeignDataWrapper, ForeignServer, Language, LargeObject, Tablespace, Parameter

## Backend Differences

### DML Features
| Feature | PostgreSQL | MySQL | SQLite | CockroachDB |
|---------|-----------|-------|--------|-------------|
| Identifier quoting | `"name"` | `` `name` `` | `"name"` | `"name"` |
| Placeholders | `$1, $2, ...` | `?, ?, ...` | `?, ?, ...` | `$1, $2, ...` |
| NULLS FIRST/LAST | ✅ Native | ❌ | ✅ Native | ✅ Native |
| DISTINCT ON | ✅ | ❌ | ❌ | ✅ |
| Window functions | ✅ Full | ✅ Full | ✅ Full | ✅ Full |
| CTEs (WITH) | ✅ | ✅ | ✅ | ✅ |

### DDL Features
| Feature | PostgreSQL | MySQL | SQLite | CockroachDB |
|---------|-----------|-------|--------|-------------|
| CREATE/ALTER/DROP SCHEMA | ✅ | ❌ | ❌ | ✅ |
| CREATE/ALTER/DROP SEQUENCE | ✅ | ❌ | ❌ | ✅ |
| CREATE DATABASE | ✅ | ✅ | ❌ | ✅ |
| ALTER DATABASE | ✅ | ❌ | ❌ | ✅ |
| DROP DATABASE | ✅ | ✅ | ❌ | ✅ |
| CREATE/ALTER/DROP FUNCTION | ✅ | ✅ | ❌ | ✅ |
| CREATE/ALTER/DROP PROCEDURE | ✅ | ✅ | ❌ | ✅ |
| CREATE/ALTER/DROP TYPE | ✅ | ❌ | ❌ | ✅ |
| CREATE/ALTER/DROP EVENT | ❌ | ✅ | ❌ | ❌ |
| MATERIALIZED VIEW | ✅ | ❌ | ❌ | ✅ |
| COMMENT ON | ✅ | ❌ | ❌ | ✅ |
| CREATE/ALTER/DROP POLICY, row security | ✅ | ❌ | ❌ | ❌ |
| VACUUM | ✅ | ❌ | ❌ | ✅ |
| ANALYZE | ✅ | ❌ | ❌ | ✅ |
| OPTIMIZE/REPAIR/CHECK | ❌ | ✅ | ❌ | ❌ |

### DCL Features
| Feature | PostgreSQL | MySQL | SQLite | CockroachDB |
|---------|-----------|-------|--------|-------------|
| GRANT/REVOKE | ✅ | ✅ (`TABLE`, `DATABASE` via `db.*`, `FUNCTION`, `PROCEDURE`) | ❌ | ✅ (`TABLE`, `DATABASE`, `SCHEMA`, `SEQUENCE`, `FUNCTION`, `TYPE`) |
| Column privileges | ✅ | ✅ | ❌ | ❌ |
| ALTER DEFAULT PRIVILEGES | ✅ | ❌ | ❌ | ✅ (no `FUNCTIONS`) |
| GRANT/REVOKE role | ✅ | ✅ | ❌ | ✅ |
| CREATE/DROP ROLE | ✅ | ✅ | ❌ | ✅ |
| ALTER ROLE | ✅ | ❌ | ❌ | ✅ (no `RENAME TO`) |
| CREATE/ALTER/DROP USER | ✅ | ✅ | ❌ | ✅ |
| RENAME USER / SET DEFAULT ROLE | ❌ | ✅ | ❌ | ❌ |
| SET ROLE | ✅ (`named`, `NONE`) | ✅ (`named`, `NONE`, `ALL`, `ALL EXCEPT`, `DEFAULT`) | ❌ | ✅ (`named`, `NONE`) |
| RESET ROLE | ✅ | ❌ | ❌ | ✅ |

## SQL Generation Notes

### Identifier Quoting

Each database backend uses different quoting styles for SQL identifiers (table names, column names, index names, etc.):

| Backend | Quote Style | Example |
|---------|-------------|---------|
| PostgreSQL | Double quotes | `"table_name"` |
| MySQL | Backticks | `` `table_name` `` |
| SQLite | Double quotes | `"table_name"` |
| CockroachDB | Double quotes | `"table_name"` |

#### Quoting Behavior

All backends automatically escape special characters within identifiers:

- **PostgreSQL/SQLite/CockroachDB**: Double quotes within identifiers are escaped by doubling (`"` becomes `""`)
- **MySQL**: Backticks within identifiers are escaped by doubling (`` ` `` becomes `` `` ``)

#### Testing Generated SQL

When writing tests for generated SQL, ensure you account for identifier quoting:

```rust
use reinhardt_query::backend::{PostgresQueryBuilder, QueryBuilder};
use reinhardt_query::prelude::*;

let builder = PostgresQueryBuilder::new();
let stmt = Query::select().column("name").from("users");
let (sql, _) = builder.build_select(&stmt);

// PostgreSQL uses double quotes
assert_eq!(sql, r#"SELECT "name" FROM "users""#);

// MySQL would generate: SELECT `name` FROM `users`
// SQLite would generate: SELECT "name" FROM "users"
```

#### Escape Methods

Each query builder provides an `escape_identifier` method for manual escaping:

```rust
use reinhardt_query::backend::{PostgresQueryBuilder, QueryBuilder};

let builder = PostgresQueryBuilder::new();
let escaped = builder.escape_identifier("user");
assert_eq!(escaped, "\"user\"");
```

### Parameter Placeholders

Each backend uses different placeholder styles for parameterized queries:

| Backend | Placeholder Style | Example |
|---------|------------------|---------|
| PostgreSQL | Numbered (`$1`, `$2`, ...) | `WHERE id = $1` |
| MySQL | Question mark (`?`) | `WHERE id = ?` |
| SQLite | Question mark (`?`) | `WHERE id = ?` |
| CockroachDB | Numbered (`$1`, `$2`, ...) | `WHERE id = $1` |

### Case Sensitivity

When identifiers are quoted:
- **Case is preserved** exactly as specified
- PostgreSQL/MySQL/SQLite are case-sensitive for quoted identifiers
- Unquoted identifiers may be case-folded (uppercased or lowercased) depending on the backend

### Reserved Keywords

All backends automatically quote identifiers, which allows using reserved keywords as identifiers:

```rust
use reinhardt_query::prelude::*;

// "user" is a reserved keyword in PostgreSQL, but quoting allows its use
let stmt = Query::select().column("name").from("user");
// Generates: SELECT "name" FROM "user"
```

## Feature Flags

| Flag | Description |
|------|-------------|
| `thread-safe` | Use `Arc` instead of `Rc` for `DynIden` |
| `derive` | Enable procedural derive macros from `reinhardt-query-macros` |
| `with-chrono` | Enable chrono date/time types in `Value` |
| `with-uuid` | Enable UUID type in `Value` |
| `with-json` | Enable JSON type in `Value` |
| `with-rust_decimal` | Enable Decimal type in `Value` |
| `with-bigdecimal` | Enable BigDecimal type in `Value` |
| `nosql-redis` | Enable Redis command builder APIs |
| `pgvector` | Enable PostgreSQL vector types and distance operators with backend validation |
| `full` | Enable `derive`, all optional value types, `nosql-redis`, and `pgvector` |

## Security Considerations

### SQL Injection Prevention

This library uses parameterized queries by default, which protects against SQL
injection attacks. However, some APIs allow raw SQL strings that can be
vulnerable if misused.

### Unsafe APIs

The following APIs accept raw SQL strings and should be used with caution:

| API | Severity | Alternative |
|-----|----------|-------------|
| `Expr::cust()` / `SimpleExpr::Custom` | Medium | Use `Expr::cust_with_values()` |
| `CreateFunctionStatement::body()` | High | Only use with trusted input |
| `CreateProcedureStatement::body()` | High | Only use with trusted input |
| `ColumnType::Custom` | Low | Only use with trusted input |
| `FunctionLanguage::Custom` | Low | Only use with trusted input |

### Best Practices

1. **Never** pass user input directly to custom SQL APIs
2. **Always** use parameterized queries (`cust_with_values()`) for dynamic values
3. **Validate and sanitize** any input before using it in custom SQL
4. **Use** the type-safe query builder API when possible

## License

See the repository root for license information.
