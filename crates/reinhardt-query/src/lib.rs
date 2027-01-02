#![warn(missing_docs)]

//! # reinhardt-query
//!
//! A type-safe SQL query builder for the Reinhardt framework.
//!
//! Temporal projection expressions model truncation kind, output type, and
//! time-zone conversion structurally so each backend can lower them without
//! unchecked SQL fragments in callers.
//!
//! This crate provides a fluent API for constructing SQL queries that target
//! PostgreSQL, MySQL, and SQLite databases. It generates parameterized queries
//! with proper identifier escaping and value placeholders for each backend.
//! For PostgreSQL, [`QueryStatementBuilder::to_string`] renders byte values as
//! typed `bytea` hex literals. Empty bytes and SQL NULL remain distinct, while
//! [`QueryStatementBuilder::build`] retains byte values as prepared parameters.
//! Byte arrays recursively render their elements and retain a `bytea[]` type,
//! including empty arrays and arrays containing only NULL elements.
//!
//! ## Features
//!
//! ### DML (Data Manipulation Language)
//! - **Type-safe query construction** - Build SELECT, INSERT, UPDATE, DELETE statements
//! - **Plan-only diagnostics** - Wrap typed SELECT statements in backend-aware
//!   [`ExplainStatement`] values without exposing `ANALYZE`
//! - **SQLite connection inspection** - Checked [`SqliteDatabaseListStatement`]
//!   generation preserves `seq`, `name`, and `file`; execution remains caller-owned
//! - **DCL (Data Control Language) support** - Build GRANT and REVOKE statements,
//!   column privileges, and ALTER DEFAULT PRIVILEGES
//! - **Expression system** - Rich expression API with arithmetic, comparison, and logical operators
//! - **Advanced SQL features** - JOINs, GROUP BY, HAVING, DISTINCT, UNION, CTEs, Window functions
//! - **Typed row locking** - Lock strengths, mutually exclusive wait behavior, and table targets
//!
//! ### DDL (Data Definition Language)
//! - **Typed generated columns** - DDL-safe [`types::SchemaExpr`] builders for generated column bodies
//! - **Column nullability** - Explicit `SET NOT NULL` / `DROP NOT NULL` changes;
//!   omitting `ColumnDef::not_null` preserves existing PostgreSQL-family constraints
//! - **CockroachDB alteration batches** -
//!   [`CockroachDBQueryBuilder::build_alter_table_statements`] returns individual
//!   statements with escaped schema literals for prepared execution of column type changes
//! - **Indexes** - CREATE/DROP INDEX, including typed MySQL `TEXT`/`BLOB` column prefixes
//! - **Schema management** - CREATE/ALTER/DROP SCHEMA (PostgreSQL, CockroachDB)
//! - **Sequence operations** - CREATE/ALTER/DROP SEQUENCE (PostgreSQL, CockroachDB)
//! - **Database operations** - CREATE/DROP DATABASE (PostgreSQL, MySQL, CockroachDB); ALTER DATABASE (PostgreSQL, CockroachDB)
//! - **Functions & Procedures** - CREATE/ALTER/DROP FUNCTION/PROCEDURE (PostgreSQL, MySQL, CockroachDB)
//! - **Custom types** - CREATE/ALTER/DROP TYPE (PostgreSQL, CockroachDB)
//! - **Materialized views** - CREATE/ALTER/DROP/REFRESH MATERIALIZED VIEW (PostgreSQL, CockroachDB)
//! - **Events** - CREATE/ALTER/DROP EVENT (MySQL)
//! - **Comments** - COMMENT ON for all database objects (PostgreSQL, CockroachDB)
//! - **Row security** - CREATE/ALTER/DROP POLICY and ENABLE/DISABLE/FORCE/NO FORCE
//!   ROW LEVEL SECURITY with inline using and check expressions (PostgreSQL); checked
//!   builds return `UnsupportedBackendFeature` for CockroachDB, MySQL, and SQLite
//! - **Maintenance** - VACUUM, ANALYZE, OPTIMIZE/REPAIR/CHECK TABLE
//! - **SQLite connection settings** - Checked [`SqliteForeignKeysStatement`]
//!   generation for caller-owned connections, with native/WASM SQL parity
//!
//! ### Multi-Backend Support
//! - **PostgreSQL** - Full DDL and DML support with advanced features
//! - **MySQL** - DML, Functions, Procedures, Events, and table maintenance
//! - **SQLite** - DML and basic DDL operations
//! - **CockroachDB** - Full PostgreSQL compatibility with distributed database features
//! - **Parameterized queries** - Automatic placeholder generation (`$1` for PostgreSQL, `?` for MySQL/SQLite)
//! - **Portable escaped case-insensitive matching** - `ExprTrait::ilike_with_escape`
//!   uses ILIKE on PostgreSQL/CockroachDB and LOWER/LIKE on MySQL/SQLite.
//!
//! ## Architecture
//!
//! The crate is organized into several modules:
//!
//! - [`value`]: Core value types for representing SQL values
//! - [`types`]: Identifier, column reference, table reference, and operator types
//! - [`expr`]: Expression building with the [`ExprTrait`] system
//! - [`query`]: Query builders ([`SelectStatement`], [`ExplainStatement`],
//!   [`InsertStatement`], [`UpdateStatement`],
//!   [`DeleteStatement`])
//! - [`dcl`]: DCL (Data Control Language) builders ([`GrantStatement`],
//!   [`RevokeStatement`], [`AlterDefaultPrivilegesStatement`], [`Privilege`],
//!   [`PrivilegeSpec`], [`ObjectType`], [`Grantee`])
//! - [`backend`]: Database backend implementations
//!   ([`PostgresQueryBuilder`],
//!   [`MySqlQueryBuilder`],
//!   [`SqliteQueryBuilder`],
//!   [`CockroachDBQueryBuilder`])
//!
//! ## Quick Start
//!
//! ```rust
//! use reinhardt_query::prelude::*;
//!
//! // Build a SELECT query
//! let mut stmt = Query::select();
//! stmt.column("name")
//!     .column("email")
//!     .from("users")
//!     .and_where(Expr::col("active").eq(true))
//!     .order_by("name", Order::Asc)
//!     .limit(10);
//!
//! // Generate SQL for PostgreSQL
//! let builder = PostgresQueryBuilder::new();
//! let (sql, values) = builder.build_select(&stmt);
//! assert_eq!(
//!     sql,
//!     r#"SELECT "name", "email" FROM "users" WHERE "active" = $1 ORDER BY "name" ASC LIMIT $2"#
//! );
//! assert_eq!(values.len(), 2);
//! ```
//!
//! ## Backend Differences
//!
//! ### DML Features
//! | Feature | PostgreSQL | MySQL | SQLite | CockroachDB |
//! |---------|-----------|-------|--------|-------------|
//! | Identifier quoting | `"name"` | `` `name` `` | `"name"` | `"name"` |
//! | Placeholders | `$1, $2, ...` | `?, ?, ...` | `?, ?, ...` | `$1, $2, ...` |
//! | NULLS FIRST/LAST | ✅ Native | ❌ | ✅ Native | ✅ Native |
//! | DISTINCT ON | ✅ | ❌ | ❌ | ✅ |
//! | Window functions | ✅ Full | ✅ Full | ✅ Full | ✅ Full |
//! | CTEs (WITH) | ✅ | ✅ | ✅ | ✅ |
//!
//! ### DDL Features
//! | Feature | PostgreSQL | MySQL | SQLite | CockroachDB |
//! |---------|-----------|-------|--------|-------------|
//! | CREATE/ALTER/DROP SCHEMA | ✅ | ❌ | ❌ | ✅ |
//! | CREATE/ALTER/DROP SEQUENCE | ✅ | ❌ | ❌ | ✅ |
//! | CREATE DATABASE | ✅ | ✅ | ❌ | ✅ |
//! | ALTER DATABASE | ✅ | ❌ | ❌ | ✅ |
//! | DROP DATABASE | ✅ | ✅ | ❌ | ✅ |
//! | CREATE/ALTER/DROP FUNCTION | ✅ | ✅ | ❌ | ✅ |
//! | CREATE/ALTER/DROP PROCEDURE | ✅ | ✅ | ❌ | ✅ |
//! | CREATE/ALTER/DROP TYPE | ✅ | ❌ | ❌ | ✅ |
//! | CREATE/ALTER/DROP EVENT | ❌ | ✅ | ❌ | ❌ |
//! | MATERIALIZED VIEW | ✅ | ❌ | ❌ | ✅ |
//! | COMMENT ON | ✅ | ❌ | ❌ | ✅ |
//! | CREATE/ALTER/DROP POLICY, row security | ✅ | ❌ | ❌ | ❌ |
//! | VACUUM | ✅ | ❌ | ❌ | ✅ |
//! | ANALYZE | ✅ | ❌ | ❌ | ✅ |
//! | OPTIMIZE/REPAIR/CHECK | ❌ | ✅ | ❌ | ❌ |
//!
//! ### DCL Features
//! | Feature | PostgreSQL | MySQL | SQLite | CockroachDB |
//! |---------|-----------|-------|--------|-------------|
//! | GRANT/REVOKE | ✅ | ✅ | ❌ | ✅ |
//! | Column privileges | ✅ | ✅ | ❌ | ❌ |
//! | ALTER DEFAULT PRIVILEGES | ✅ | ❌ | ❌ | ✅ (no `FUNCTIONS`) |
//! | CREATE/DROP ROLE | ✅ | ✅ | ❌ | ✅ |
//! | ALTER ROLE | ✅ | ❌ | ❌ | ✅ (no `RENAME TO`) |
//! | CREATE/DROP/ALTER USER | ✅ | ✅ | ❌ | ✅ |
//! | RENAME USER | ❌ | ✅ | ❌ | ❌ |
//! | SET ROLE | ✅ | ✅ | ❌ | ✅ |
//! | RESET ROLE | ✅ | ❌ | ❌ | ✅ |
//! | SET DEFAULT ROLE | ❌ | ✅ | ❌ | ❌ |
//!
//! ## Expression Examples
//!
//! ```rust
//! use reinhardt_query::prelude::*;
//!
//! // Arithmetic expressions
//! let expr = Expr::col("price").mul(Expr::col("quantity"));
//!
//! // Comparison with chaining
//! let cond = Expr::col("age").gte(18i32).and(Expr::col("active").eq(true));
//!
//! // CASE WHEN expressions
//! let case_expr = Expr::case()
//!     .when(Expr::col("score").gte(90i32), "A")
//!     .when(Expr::col("score").gte(80i32), "B")
//!     .else_result("C");
//!
//! // LIKE pattern matching
//! let like_expr = Expr::col("email").like("%@example.com");
//! ```
//!
//! Nested typed arithmetic retains the AST's grouping, including a lower
//! precedence operand and a right operand with equal precedence. Parentheses
//! do not change the order of bound values. For example, adding a fee before
//! multiplying by the quantity works with both MySQL and SQLite:
//!
//! ```rust
//! use reinhardt_query::{Expr, ExprTrait, MySqlQueryBuilder, Query, QueryStatementBuilder, SqliteQueryBuilder};
//!
//! let query = Query::select()
//!     .expr(Expr::col("price").add(Expr::col("fee")).mul(Expr::col("quantity")))
//!     .to_owned();
//!
//! assert_eq!(query.to_string(MySqlQueryBuilder), "SELECT (`price` + `fee`) * `quantity`");
//! assert_eq!(query.to_string(SqliteQueryBuilder), "SELECT (\"price\" + \"fee\") * \"quantity\"");
//! ```
//!
//! Boolean expressions retain their grouping on every backend as well. An
//! alternative combined with a mandatory filter stays inside the filter, whether
//! it is nested in one expression, added as a separate `and_where`, or negated:
//!
//! ```rust
//! use reinhardt_query::{Expr, ExprTrait, MySqlQueryBuilder, Query, QueryStatementBuilder, SqliteQueryBuilder};
//!
//! let query = Query::select()
//!     .column("id")
//!     .from("documents")
//!     .and_where(Expr::col("tenant_id").eq(1))
//!     .and_where(Expr::col("owner_id").eq(2).or(Expr::col("is_public").eq(true)))
//!     .to_owned();
//!
//! assert_eq!(
//!     query.to_string(MySqlQueryBuilder),
//!     "SELECT `id` FROM `documents` WHERE `tenant_id` = 1 AND (`owner_id` = 2 OR `is_public` = TRUE)"
//! );
//! assert_eq!(
//!     query.build(SqliteQueryBuilder).0,
//!     r#"SELECT "id" FROM "documents" WHERE "tenant_id" = ? AND ("owner_id" = ? OR "is_public" = ?)"#
//! );
//! ```
//!
//! When a grouped operand contains a possible `--` line comment, MySQL and
//! SQLite insert a newline before the closing parenthesis so the comment cannot
//! consume it. MySQL also recognizes possible `#` line comments. This also
//! covers nested custom SQL expressions.
//!
//! ## DDL Examples
//!
//! ```rust,ignore
//! use reinhardt_query::prelude::*;
//!
//! // Create a schema (PostgreSQL, CockroachDB)
//! let mut stmt = Query::create_schema();
//! stmt.name("app_schema").if_not_exists();
//!
//! // Create a sequence (PostgreSQL, CockroachDB)
//! let mut stmt = Query::create_sequence();
//! stmt.name("user_id_seq").start_with(1000).increment_by(1);
//!
//! // Create a function (PostgreSQL, MySQL, CockroachDB)
//! use reinhardt_query::types::function::FunctionLanguage;
//! let mut stmt = Query::create_function();
//! stmt.name("add_numbers")
//!     .add_parameter("a", "INTEGER")
//!     .add_parameter("b", "INTEGER")
//!     .returns("INTEGER")
//!     .language(FunctionLanguage::Sql)
//!     .body("SELECT $1 + $2");
//!
//! // Create a procedure (PostgreSQL, MySQL, CockroachDB)
//! let mut stmt = Query::create_procedure();
//! stmt.name("log_event")
//!     .add_parameter("message", "text")
//!     .language(FunctionLanguage::Sql)
//!     .body("INSERT INTO event_log (message) VALUES ($1)");
//!
//! // Create a custom ENUM type (PostgreSQL, CockroachDB)
//! let mut stmt = Query::create_type();
//! stmt.name("status")
//!     .as_enum(vec!["pending".to_string(), "active".to_string(), "completed".to_string()]);
//!
//! // Create a COMPOSITE type (PostgreSQL, CockroachDB)
//! let mut stmt = Query::create_type();
//! stmt.name("address")
//!     .as_composite(vec![
//!         ("street".to_string(), "text".to_string()),
//!         ("city".to_string(), "text".to_string()),
//!     ]);
//!
//! // Create a materialized view (PostgreSQL, CockroachDB)
//! let select = Query::select()
//!     .column(Expr::col("id"))
//!     .column(Expr::col("name"))
//!     .from("users")
//!     .and_where(Expr::col("active").eq(true));
//!
//! let mut stmt = Query::create_materialized_view();
//! stmt.name("active_users").as_select(select);
//!
//! // Add a comment (PostgreSQL, CockroachDB)
//! let mut stmt = Query::comment();
//! stmt.target(CommentTarget::Table("users".into_iden()))
//!     .comment("Stores user account information");
//! ```
//!
//! ## DCL Examples
//!
//! ### Privilege Management
//!
//! ```rust
//! use reinhardt_query::prelude::*;
//!
//! // GRANT privileges
//! let grant_stmt = Query::grant()
//!     .privilege(Privilege::Select)
//!     .privilege(Privilege::Insert)
//!     .on_table("users")
//!     .to("app_user")
//!     .with_grant_option(true);
//!
//! let builder = PostgresQueryBuilder::new();
//! let (sql, values) = builder.build_grant(&grant_stmt);
//! // sql = r#"GRANT SELECT, INSERT ON TABLE "users" TO "app_user" WITH GRANT OPTION"#
//!
//! // REVOKE privileges
//! let revoke_stmt = Query::revoke()
//!     .privilege(Privilege::Insert)
//!     .from_table("users")
//!     .from("app_user")
//!     .cascade(true);
//!
//! let (sql, values) = builder.build_revoke(&revoke_stmt);
//! // sql = r#"REVOKE INSERT ON TABLE "users" FROM "app_user" CASCADE"#
//!
//! // Column privileges: each privilege carries its own column list
//! let column_grant = Query::grant()
//!     .privilege(Privilege::Select)
//!     .privilege_on_columns(Privilege::Update, ["email"])
//!     .on_table("users")
//!     .to("app_user");
//!
//! let (sql, values) = builder.build_grant_checked(&column_grant).unwrap();
//! assert_eq!(sql, r#"GRANT SELECT, UPDATE ("email") ON TABLE "users" TO "app_user""#);
//!
//! // Default privileges for objects that a role creates later
//! let default_privileges = Query::alter_default_privileges()
//!     .for_role("app_owner")
//!     .in_schema("public")
//!     .grant([Privilege::Select])
//!     .on(DefaultPrivilegeObject::Tables)
//!     .to("app_reader");
//!
//! let (sql, values) = builder
//!     .build_alter_default_privileges_checked(&default_privileges)
//!     .unwrap();
//! assert_eq!(
//!     sql,
//!     r#"ALTER DEFAULT PRIVILEGES FOR ROLE "app_owner" IN SCHEMA "public" GRANT SELECT ON TABLES TO "app_reader""#
//! );
//! ```
//!
//! ### Role Management
//!
//! ```rust
//! use reinhardt_query::prelude::*;
//!
//! // PostgreSQL: CREATE ROLE with attributes
//! let create_role = Query::create_role()
//!     .role("app_admin")
//!     .attribute(RoleAttribute::Login)
//!     .attribute(RoleAttribute::CreateDb)
//!     .attribute(RoleAttribute::Password("secure_password".to_string()));
//!
//! let builder = PostgresQueryBuilder::new();
//! let (sql, _) = builder.build_create_role(&create_role);
//! // sql = r#"CREATE ROLE "app_admin" WITH LOGIN CREATEDB PASSWORD $1"#
//!
//! // ALTER ROLE
//! let alter_role = Query::alter_role()
//!     .role("app_admin")
//!     .attribute(RoleAttribute::CreateRole);
//!
//! let (sql, _) = builder.build_alter_role(&alter_role);
//! // sql = r#"ALTER ROLE "app_admin" WITH CREATEROLE"#
//!
//! // DROP ROLE
//! let drop_role = Query::drop_role()
//!     .role("app_admin")
//!     .if_exists(true);
//!
//! let (sql, _) = builder.build_drop_role(&drop_role);
//! // sql = r#"DROP ROLE IF EXISTS "app_admin""#
//! ```
//!
//! ### User Management
//!
//! ```rust
//! use reinhardt_query::prelude::*;
//!
//! // MySQL: CREATE USER with options
//! let create_user = Query::create_user()
//!     .user(("webapp", "localhost"))
//!     .if_not_exists(true)
//!     .option(UserOption::Password("webapp_pass".to_string()))
//!     .option(UserOption::AccountUnlock);
//!
//! let builder = MySqlQueryBuilder::new();
//! let (sql, _) = builder.build_create_user(&create_user);
//! // sql = "CREATE USER IF NOT EXISTS 'webapp'@'localhost' IDENTIFIED BY ? ACCOUNT UNLOCK"
//!
//! // MySQL: RENAME USER
//! let rename = Query::rename_user()
//!     .rename("old_user", "new_user");
//!
//! let (sql, _) = builder.build_rename_user(&rename);
//! // sql = "RENAME USER 'old_user'@'%' TO 'new_user'@'%'"
//! ```
//!
//! ### Session Management
//!
//! ```rust
//! use reinhardt_query::prelude::*;
//!
//! // PostgreSQL: SET ROLE
//! let set_role = Query::set_role()
//!     .role(RoleTarget::Named("admin".to_string()));
//!
//! let builder = PostgresQueryBuilder::new();
//! let (sql, _) = builder.build_set_role(&set_role);
//! // sql = r#"SET ROLE "admin""#
//!
//! // PostgreSQL: RESET ROLE
//! let reset_role = Query::reset_role();
//!
//! let (sql, _) = builder.build_reset_role(&reset_role);
//! // sql = r#"RESET ROLE"#
//!
//! // MySQL: SET DEFAULT ROLE
//! let set_default = Query::set_default_role()
//!     .roles(DefaultRoleSpec::All)
//!     .user("webapp");
//!
//! let builder = MySqlQueryBuilder::new();
//! let (sql, _) = builder.build_set_default_role(&set_default);
//! // sql = "SET DEFAULT ROLE ALL TO 'webapp'@'%'"
//! ```
//!
//! ## Feature Flags
//!
//! All features are disabled by default.
//!
//! - `derive`: Enable `#[derive(Iden)]` procedural macro
//! - `thread-safe`: Use `Arc` instead of `Rc` for `DynIden` (enables thread-safe identifiers)
//! - `with-chrono`: Enable chrono date/time types in `Value`
//! - `with-uuid`: Enable UUID type in `Value`
//! - `with-json`: Enable JSON type in `Value`
//! - `with-rust_decimal`: Enable Decimal type in `Value`
//! - `with-bigdecimal`: Enable BigDecimal type in `Value`
//! - `nosql-redis`: Enable Redis command builder APIs
//! - `pgvector`: Enable PostgreSQL vector types and distance operators with backend validation
//! - `full`: Enable `derive`, all optional value types, `nosql-redis`, and `pgvector`

// Core modules
pub mod types;
pub mod value;

// Expression module
pub mod expr;

// Query builders
pub mod query;

// DCL (Data Control Language)
pub mod dcl;

// Backend implementations
pub mod backend;

/// Checked query-building errors.
pub mod error;

pub use error::QueryBuildError;

/// NoSQL command builders (Redis, etc.).
#[cfg(feature = "nosql-redis")]
pub mod nosql;

/// Prelude module for convenient imports.
///
/// Import everything from this module to get started quickly:
///
/// ```rust
/// use reinhardt_query::prelude::*;
/// ```
pub mod prelude {
	pub use crate::types::{IdentityDef, IdentityGeneration, SequenceType};
	// Backend builders
	pub use crate::backend::{
		CockroachDBQueryBuilder, ConfiguredMySqlQueryBuilder, MySqlQueryBuilder,
		PostgresQueryBuilder, QueryBuilder, SqlWriter, SqliteQueryBuilder,
	};
	// DCL statements
	pub use crate::dcl::{
		AlterDefaultPrivilegesStatement, AlterRoleStatement, AlterUserStatement,
		CreateRoleStatement, CreateUserStatement, DefaultPrivilegeAction, DefaultPrivilegeObject,
		DefaultRoleSpec, DropRoleStatement, DropUserStatement, GrantRoleStatement, GrantStatement,
		Grantee, IntoObjectName, IntoObjectNamePart, IntoRoleGrantee, IntoUserTarget, ObjectName,
		ObjectType, Privilege, PrivilegeSpec, RenameUserStatement, ResetRoleStatement,
		RevokeRoleStatement, RevokeStatement, RoleAttribute, RoleGrantee, RoleSpecification,
		RoleTarget, SetDefaultRoleStatement, SetRoleStatement, UserOption, UserTarget,
	};
	// Expression system
	pub use crate::expr::{
		AdvisoryKey, AdvisoryNamespace, CaseExprBuilder, CaseStatement, Cond, Condition,
		ConditionExpression, ConditionHolder, ConditionType, Expr, ExprTrait, Func, IntoCondition,
		JsonContainsValue, JsonPathSegment, JsonReadType, Keyword, SimpleExpr, TemporalTimeZone,
		TemporalTruncKind, TemporalTruncOutput, format_json_path,
	};
	// DML query builders
	pub use crate::query::{
		DeleteStatement, ExplainFormat, ExplainOptions, ExplainStatement, ForeignKey,
		ForeignKeyCreateStatement, InsertStatement, LockBehavior, LockType, OnConflict, Query,
		QueryBuilderTrait, QueryStatementBuilder, QueryStatementWriter, SelectStatement,
		SqliteDatabaseListStatement, SqliteForeignKeysStatement, UpdateStatement,
	};
	// DDL query builders
	pub use crate::query::{
		AlterIndexStatement, AlterTableStatement, CreateIndexStatement, CreateTableStatement,
		CreateViewStatement, DropIndexStatement, DropTableStatement, DropViewStatement,
		TruncateTableStatement,
	};
	// Row security DDL
	pub use crate::query::{
		AlterPolicyStatement, CreatePolicyStatement, DropPolicyStatement, PolicyCommand,
		PolicyKind, PolicyRole,
	};
	// Function/Procedure/Type DDL
	pub use crate::query::{
		AlterFunctionStatement, AlterProcedureStatement, AlterTypeStatement,
		CreateFunctionStatement, CreateProcedureStatement, CreateTypeStatement,
		DropFunctionStatement, DropProcedureStatement, DropTypeStatement,
	};
	// Type system
	pub use crate::types::{
		Alias, ColumnRef, DynIden, Iden, IdenStatic, IntoColumnRef, IntoIden, IntoTableRef,
		NullOrdering, Order, TableRef,
	};
	// DDL types
	pub use crate::types::{BinOper, JoinType};
	pub use crate::types::{
		ColumnDef, ColumnType, ForeignKeyAction, GeneratedColumn, GeneratedStorage, IndexDef,
		SchemaBinOper, SchemaExpr, SchemaFunc, TableConstraint,
	};
	// Value system
	pub use crate::value::{ArrayType, IntoValue, Value, ValueTuple, Values};
	// Iden derive macro (feature-gated)
	#[cfg(feature = "derive")]
	pub use reinhardt_query_macros::Iden;
}

// Re-export commonly used types at crate root
pub use prelude::*;
