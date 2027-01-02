//! Column privilege and ALTER DEFAULT PRIVILEGES tests
//!
//! Rendering and checked-build tests run without a database. The PostgreSQL
//! tests apply the generated statements and read the result back from the
//! privilege functions and `pg_default_acl`.

use std::sync::Arc;

use rstest::rstest;

use reinhardt_query::QueryBuildError;
use reinhardt_query::backend::QueryBuilder;
use reinhardt_query::prelude::*;

mod common;
use common::{
	MySqlContainer, PgContainer, mysql_ddl, postgres_ddl, unique_database_name,
	unique_function_name, unique_schema_name, unique_sequence_name, unique_table_name,
};

fn invalid(reason: &str) -> QueryBuildError {
	QueryBuildError::InvalidPrivilegeStatement {
		reason: reason.to_string(),
	}
}

fn invalid_dcl(reason: &str) -> QueryBuildError {
	QueryBuildError::InvalidDclStatement {
		reason: reason.to_string(),
	}
}

fn unsupported(feature: &'static str, backend: &'static str) -> QueryBuildError {
	QueryBuildError::UnsupportedBackendFeature { feature, backend }
}

fn mixed_column_grant() -> GrantStatement {
	Query::grant()
		.privilege(Privilege::Select)
		.privilege_on_columns(Privilege::Update, ["label", "heartbeat_at"])
		.on_table("agents")
		.to("app_server")
}

// =============================================================================
// Column privilege rendering
// =============================================================================

#[rstest]
fn postgres_renders_table_and_column_privileges_in_one_grant() {
	// Arrange
	let stmt = mixed_column_grant();

	// Act
	let (sql, values) = PostgresQueryBuilder::new()
		.build_grant_checked(&stmt)
		.unwrap();

	// Assert
	assert_eq!(
		sql,
		r#"GRANT SELECT, UPDATE ("label", "heartbeat_at") ON TABLE "agents" TO "app_server""#
	);
	assert!(values.is_empty());
}

#[rstest]
fn mysql_renders_column_privileges_with_backticks() {
	// Arrange
	let stmt = mixed_column_grant();

	// Act
	let (sql, _) = MySqlQueryBuilder::new().build_grant_checked(&stmt).unwrap();

	// Assert
	assert_eq!(
		sql,
		"GRANT SELECT, UPDATE (`label`, `heartbeat_at`) ON TABLE `agents` TO `app_server`"
	);
}

#[rstest]
fn postgres_renders_column_privileges_in_revoke() {
	// Arrange
	let stmt = Query::revoke()
		.privilege_on_columns(Privilege::Update, ["label"])
		.from_table("agents")
		.from("app_server");

	// Act
	let (sql, _) = PostgresQueryBuilder::new()
		.build_revoke_checked(&stmt)
		.unwrap();

	// Assert
	assert_eq!(
		sql,
		r#"REVOKE UPDATE ("label") ON TABLE "agents" FROM "app_server""#
	);
}

#[rstest]
fn privileges_accepts_mixed_table_and_column_entries() {
	// Arrange
	let stmt = Query::grant()
		.privileges([
			PrivilegeSpec::from(Privilege::Select),
			PrivilegeSpec::on_columns(Privilege::Insert, ["label"]),
		])
		.on_table("agents")
		.to("app_server");

	// Act
	let (sql, _) = PostgresQueryBuilder::new()
		.build_grant_checked(&stmt)
		.unwrap();

	// Assert
	assert_eq!(
		sql,
		r#"GRANT SELECT, INSERT ("label") ON TABLE "agents" TO "app_server""#
	);
}

// =============================================================================
// Column privilege validation
// =============================================================================

#[rstest]
#[case::privilege_without_column_form(
	Query::grant()
		.privilege_on_columns(Privilege::Delete, ["label"])
		.on_table("agents")
		.to("app_server"),
	"Privilege Delete cannot be limited to columns; only SELECT, INSERT, UPDATE and REFERENCES can"
)]
#[case::all_privileges(
	Query::grant()
		.privilege_on_columns(Privilege::All, ["label"])
		.on_table("agents")
		.to("app_server"),
	"Privilege All cannot be limited to columns; only SELECT, INSERT, UPDATE and REFERENCES can"
)]
#[case::empty_column_list(
	Query::grant()
		.privilege_on_columns(Privilege::Update, Vec::<String>::new())
		.on_table("agents")
		.to("app_server"),
	"Column privilege Update must list at least one column"
)]
#[case::several_tables(
	Query::grant()
		.privilege_on_columns(Privilege::Select, ["label"])
		.on_table("agents")
		.on_table("jobs")
		.to("app_server"),
	"A statement with column privileges must target exactly one table"
)]
#[case::non_table_object(
	Query::grant()
		.privilege_on_columns(Privilege::Usage, ["label"])
		.on_sequence("agent_ids")
		.to("app_server"),
	"Column privileges are only valid on tables, not Sequence"
)]
fn invalid_column_privileges_are_rejected(#[case] stmt: GrantStatement, #[case] reason: &str) {
	// Act
	let result = PostgresQueryBuilder::new().build_grant_checked(&stmt);

	// Assert
	assert_eq!(result, Err(invalid(reason)));
}

#[rstest]
fn cockroachdb_rejects_column_privileges() {
	// Arrange
	let stmt = mixed_column_grant();

	// Act
	let result = CockroachDBQueryBuilder::new().build_grant_checked(&stmt);

	// Assert
	assert_eq!(result, Err(unsupported("column privileges", "CockroachDB")));
}

// =============================================================================
// Backend checks for GRANT and REVOKE
// =============================================================================

#[rstest]
fn sqlite_rejects_grant_and_revoke() {
	// Arrange
	let grant = Query::grant()
		.privilege(Privilege::Select)
		.on_table("agents")
		.to("app_server");
	let revoke = Query::revoke()
		.privilege(Privilege::Select)
		.from_table("agents")
		.from("app_server");
	let builder = SqliteQueryBuilder::new();

	// Act
	let grant_result = builder.build_grant_checked(&grant);
	let revoke_result = builder.build_revoke_checked(&revoke);

	// Assert
	assert_eq!(grant_result, Err(unsupported("GRANT and REVOKE", "SQLite")));
	assert_eq!(
		revoke_result,
		Err(unsupported("GRANT and REVOKE", "SQLite"))
	);
}

#[rstest]
fn mysql_rejects_granted_by() {
	// Arrange
	let stmt = Query::grant()
		.privilege(Privilege::Select)
		.on_table("agents")
		.to("app_server")
		.granted_by("admin");

	// Act
	let result = MySqlQueryBuilder::new().build_grant_checked(&stmt);

	// Assert
	assert_eq!(result, Err(unsupported("GRANTED BY", "MySQL")));
}

#[rstest]
fn mysql_rejects_revoke_cascade() {
	// Arrange
	let stmt = Query::revoke()
		.privilege(Privilege::Select)
		.from_table("agents")
		.from("app_server")
		.cascade(true);

	// Act
	let result = MySqlQueryBuilder::new().build_revoke_checked(&stmt);

	// Assert
	assert_eq!(result, Err(unsupported("REVOKE CASCADE", "MySQL")));
}

#[rstest]
fn mysql_rejects_revoke_grant_option_for() {
	// Arrange
	let stmt = Query::revoke()
		.privilege(Privilege::Select)
		.from_table("agents")
		.from("app_server")
		.grant_option_for(true);

	// Act
	let result = MySqlQueryBuilder::new().build_revoke_checked(&stmt);

	// Assert
	assert_eq!(result, Err(unsupported("REVOKE GRANT OPTION FOR", "MySQL")));
}

#[rstest]
fn mysql_rejects_unsupported_object_types() {
	// Arrange
	let grant_seq = Query::grant()
		.privilege(Privilege::Usage)
		.on_sequence("agent_ids")
		.to("app_server");
	let revoke_seq = Query::revoke()
		.privilege(Privilege::Usage)
		.from_sequence("agent_ids")
		.from("app_server");
	let grant_schema = Query::grant()
		.privilege(Privilege::Usage)
		.on_schema("app_schema")
		.to("app_server");

	// Act & Assert
	assert_eq!(
		MySqlQueryBuilder::new().build_grant_checked(&grant_seq),
		Err(unsupported("GRANT and REVOKE on this object type", "MySQL"))
	);
	assert_eq!(
		MySqlQueryBuilder::new().build_revoke_checked(&revoke_seq),
		Err(unsupported("GRANT and REVOKE on this object type", "MySQL"))
	);
	assert_eq!(
		MySqlQueryBuilder::new().build_grant_checked(&grant_schema),
		Err(unsupported("GRANT and REVOKE on this object type", "MySQL"))
	);
}

#[rstest]
fn mysql_rejects_postgres_only_privileges_and_accepts_routine_all() {
	// Arrange
	let truncate = Query::grant()
		.privilege(Privilege::Truncate)
		.on_table("agents")
		.to("app_server");
	let maintain = Query::revoke()
		.privilege(Privilege::Maintain)
		.from_table("agents")
		.from("app_server");
	let function_all = Query::grant()
		.privilege(Privilege::All)
		.on_function("calc_score")
		.to("app_server");
	let procedure_all = Query::revoke()
		.privilege(Privilege::All)
		.from_procedure("recompute_scores")
		.from("app_server");

	// Act & Assert
	assert_eq!(
		MySqlQueryBuilder::new().build_grant_checked(&truncate),
		Err(unsupported("PostgreSQL-only privileges", "MySQL"))
	);
	assert_eq!(
		MySqlQueryBuilder::new().build_revoke_checked(&maintain),
		Err(unsupported("PostgreSQL-only privileges", "MySQL"))
	);
	assert_eq!(
		MySqlQueryBuilder::new()
			.build_grant_checked(&function_all)
			.unwrap()
			.0,
		"GRANT ALL PRIVILEGES ON FUNCTION `calc_score` TO `app_server`"
	);
	assert_eq!(
		MySqlQueryBuilder::new()
			.build_revoke_checked(&procedure_all)
			.unwrap()
			.0,
		"REVOKE ALL PRIVILEGES ON PROCEDURE `recompute_scores` FROM `app_server`"
	);
}

#[rstest]
fn checked_builders_reject_public_grant_option_and_blank_names() {
	// Arrange
	let public_grant_opt = Query::grant()
		.privilege(Privilege::Select)
		.on_table("agents")
		.grantee(Grantee::Public)
		.with_grant_option(true);
	let public_default_grant_opt = Query::alter_default_privileges()
		.for_role("app_owner")
		.grant([Privilege::Select])
		.on(DefaultPrivilegeObject::Tables)
		.grantee(Grantee::Public)
		.with_grant_option(true);
	let blank_object = Query::grant()
		.privilege(Privilege::Select)
		.on_table(" ")
		.to("app_server");
	let blank_grantee = Query::revoke()
		.privilege(Privilege::Select)
		.from_table("agents")
		.from(" ");
	let blank_grantor = Query::grant()
		.privilege(Privilege::Select)
		.on_table("agents")
		.to("app_server")
		.granted_by(" ");

	// Act & Assert
	let pg = PostgresQueryBuilder::new();
	assert_eq!(
		pg.build_grant_checked(&public_grant_opt),
		Err(invalid(
			"Grant options can only be granted to roles, not PUBLIC"
		))
	);
	assert_eq!(
		pg.build_alter_default_privileges_checked(&public_default_grant_opt),
		Err(invalid(
			"Grant options can only be granted to roles, not PUBLIC"
		))
	);
	assert_eq!(
		pg.build_grant_checked(&blank_object),
		Err(invalid("Object name cannot be empty or whitespace only"))
	);
	assert_eq!(
		pg.build_revoke_checked(&blank_grantee),
		Err(invalid("Grantee name cannot be empty or whitespace only"))
	);
	assert_eq!(
		pg.build_grant_checked(&blank_grantor),
		Err(invalid("Grantor name cannot be empty or whitespace only"))
	);
}

#[rstest]
fn mysql_rejects_public_grantee() {
	// Arrange
	let stmt = Query::grant()
		.privilege(Privilege::Select)
		.on_table("agents")
		.grantee(Grantee::Public);

	// Act
	let result = MySqlQueryBuilder::new().build_grant_checked(&stmt);

	// Assert
	assert_eq!(
		result,
		Err(unsupported(
			"PUBLIC, CURRENT_ROLE, and SESSION_USER grantees",
			"MySQL"
		))
	);
}

#[rstest]
fn postgres_rejects_user_at_host_grantee() {
	// Arrange
	let stmt = Query::grant()
		.privilege(Privilege::Select)
		.on_table("agents")
		.grantee(Grantee::user("app_server", "localhost"));

	// Act
	let result = PostgresQueryBuilder::new().build_grant_checked(&stmt);

	// Assert
	assert_eq!(result, Err(unsupported("user@host grantees", "PostgreSQL")));
}

// =============================================================================
// ALTER DEFAULT PRIVILEGES rendering
// =============================================================================

#[rstest]
fn postgres_renders_default_privilege_grant() {
	// Arrange
	let stmt = Query::alter_default_privileges()
		.for_role("app_owner")
		.in_schema("public")
		.grant([Privilege::Select, Privilege::Insert])
		.on(DefaultPrivilegeObject::Tables)
		.to("app_server")
		.with_grant_option(true);

	// Act
	let (sql, values) = PostgresQueryBuilder::new()
		.build_alter_default_privileges_checked(&stmt)
		.unwrap();

	// Assert
	assert_eq!(
		sql,
		r#"ALTER DEFAULT PRIVILEGES FOR ROLE "app_owner" IN SCHEMA "public" GRANT SELECT, INSERT ON TABLES TO "app_server" WITH GRANT OPTION"#
	);
	assert!(values.is_empty());
}

#[rstest]
fn postgres_renders_default_privilege_revoke() {
	// Arrange
	let stmt = Query::alter_default_privileges()
		.for_role("app_owner")
		.for_role("migrator")
		.revoke([Privilege::Usage])
		.on(DefaultPrivilegeObject::Sequences)
		.grantee(Grantee::Public)
		.grant_option_for(true)
		.cascade(true);

	// Act
	let (sql, _) = PostgresQueryBuilder::new()
		.build_alter_default_privileges_checked(&stmt)
		.unwrap();

	// Assert
	assert_eq!(
		sql,
		r#"ALTER DEFAULT PRIVILEGES FOR ROLE "app_owner", "migrator" REVOKE GRANT OPTION FOR USAGE ON SEQUENCES FROM PUBLIC CASCADE"#
	);
}

#[rstest]
#[case::tables(DefaultPrivilegeObject::Tables, Privilege::Select, "SELECT ON TABLES")]
#[case::sequences(
	DefaultPrivilegeObject::Sequences,
	Privilege::Usage,
	"USAGE ON SEQUENCES"
)]
#[case::functions(
	DefaultPrivilegeObject::Functions,
	Privilege::Execute,
	"EXECUTE ON FUNCTIONS"
)]
#[case::types(DefaultPrivilegeObject::Types, Privilege::Usage, "USAGE ON TYPES")]
#[case::schemas(
	DefaultPrivilegeObject::Schemas,
	Privilege::Create,
	"CREATE ON SCHEMAS"
)]
fn postgres_renders_every_default_privilege_object(
	#[case] object: DefaultPrivilegeObject,
	#[case] privilege: Privilege,
	#[case] clause: &str,
) {
	// Arrange
	let stmt = Query::alter_default_privileges()
		.grant([privilege])
		.on(object)
		.to("app_server");

	// Act
	let (sql, _) = PostgresQueryBuilder::new()
		.build_alter_default_privileges_checked(&stmt)
		.unwrap();

	// Assert
	assert_eq!(
		sql,
		format!(r#"ALTER DEFAULT PRIVILEGES GRANT {clause} TO "app_server""#)
	);
}

#[rstest]
fn cockroachdb_renders_default_privileges_like_postgres() {
	// Arrange
	let stmt = Query::alter_default_privileges()
		.for_role("app_owner")
		.grant([Privilege::Select])
		.on(DefaultPrivilegeObject::Tables)
		.to("app_server");

	// Act
	let (sql, _) = CockroachDBQueryBuilder::new()
		.build_alter_default_privileges_checked(&stmt)
		.unwrap();

	// Assert
	assert_eq!(
		sql,
		r#"ALTER DEFAULT PRIVILEGES FOR ROLE "app_owner" GRANT SELECT ON TABLES TO "app_server""#
	);
}

// =============================================================================
// ALTER DEFAULT PRIVILEGES validation
// =============================================================================

#[rstest]
#[case::no_privileges(
	Query::alter_default_privileges()
		.grant(Vec::<Privilege>::new())
		.on(DefaultPrivilegeObject::Tables)
		.to("app_server"),
	"At least one privilege must be specified"
)]
#[case::no_object(
	Query::alter_default_privileges()
		.grant([Privilege::Select])
		.to("app_server"),
	"The object kind must be specified with `on`"
)]
#[case::no_grantee(
	Query::alter_default_privileges()
		.grant([Privilege::Select])
		.on(DefaultPrivilegeObject::Tables),
	"At least one grantee must be specified"
)]
#[case::privilege_invalid_for_object(
	Query::alter_default_privileges()
		.grant([Privilege::Execute])
		.on(DefaultPrivilegeObject::Tables)
		.to("app_server"),
	"Privilege Execute is not valid for default privileges on TABLES"
)]
#[case::schema_scope_on_schemas(
	Query::alter_default_privileges()
		.in_schema("public")
		.grant([Privilege::Usage])
		.on(DefaultPrivilegeObject::Schemas)
		.to("app_server"),
	"IN SCHEMA cannot be combined with ON SCHEMAS"
)]
#[case::grant_option_kept_on_revoke(
	Query::alter_default_privileges()
		.with_grant_option(true)
		.revoke([Privilege::Select])
		.on(DefaultPrivilegeObject::Tables)
		.from("app_server"),
	"WITH GRANT OPTION is only valid on GRANT"
)]
#[case::cascade_on_grant(
	Query::alter_default_privileges()
		.grant([Privilege::Select])
		.on(DefaultPrivilegeObject::Tables)
		.to("app_server")
		.cascade(true),
	"CASCADE is only valid on REVOKE"
)]
#[case::user_at_host_grantee(
	Query::alter_default_privileges()
		.grant([Privilege::Select])
		.on(DefaultPrivilegeObject::Tables)
		.grantee(Grantee::user("app_server", "localhost")),
	"Default privileges cannot be granted to a MySQL user@host grantee"
)]
#[case::empty_target_role(
	Query::alter_default_privileges()
		.for_role("")
		.grant([Privilege::Select])
		.on(DefaultPrivilegeObject::Tables)
		.to("app_server"),
	"Target role name cannot be empty or whitespace only"
)]
fn invalid_default_privileges_are_rejected(
	#[case] stmt: AlterDefaultPrivilegesStatement,
	#[case] reason: &str,
) {
	// Act
	let result = PostgresQueryBuilder::new().build_alter_default_privileges_checked(&stmt);

	// Assert
	assert_eq!(result, Err(invalid(reason)));
}

#[rstest]
#[case::mysql("MySQL")]
#[case::sqlite("SQLite")]
fn backends_without_default_privileges_reject_them(#[case] backend: &'static str) {
	// Arrange
	let stmt = Query::alter_default_privileges()
		.grant([Privilege::Select])
		.on(DefaultPrivilegeObject::Tables)
		.to("app_server");

	// Act
	let result = match backend {
		"MySQL" => MySqlQueryBuilder::new().build_alter_default_privileges_checked(&stmt),
		_ => SqliteQueryBuilder::new().build_alter_default_privileges_checked(&stmt),
	};

	// Assert
	assert_eq!(
		result,
		Err(unsupported("ALTER DEFAULT PRIVILEGES", backend))
	);
}

#[rstest]
fn cockroachdb_rejects_default_privileges_on_functions() {
	// Arrange
	let stmt = Query::alter_default_privileges()
		.grant([Privilege::Execute])
		.on(DefaultPrivilegeObject::Functions)
		.to("app_server");

	// Act
	let result = CockroachDBQueryBuilder::new().build_alter_default_privileges_checked(&stmt);

	// Assert
	assert_eq!(
		result,
		Err(unsupported(
			"default privileges ON FUNCTIONS",
			"CockroachDB"
		))
	);
}

// =============================================================================
// PostgreSQL execution
// =============================================================================

async fn execute(pool: &sqlx::PgPool, sql: &str) {
	sqlx::query(sql)
		.execute(pool)
		.await
		.unwrap_or_else(|error| panic!("failed to execute `{sql}`: {error}"));
}

async fn column_privilege(
	pool: &sqlx::PgPool,
	role: &str,
	table: &str,
	column: &str,
	privilege: &str,
) -> bool {
	sqlx::query_scalar("SELECT has_column_privilege($1, $2, $3, $4)")
		.bind(role)
		.bind(table)
		.bind(column)
		.bind(privilege)
		.fetch_one(pool)
		.await
		.unwrap()
}

async fn table_privilege(pool: &sqlx::PgPool, role: &str, table: &str, privilege: &str) -> bool {
	sqlx::query_scalar("SELECT has_table_privilege($1, $2, $3)")
		.bind(role)
		.bind(table)
		.bind(privilege)
		.fetch_one(pool)
		.await
		.unwrap()
}

#[rstest]
#[tokio::test]
async fn postgres_column_grant_and_revoke_change_only_listed_columns(
	#[future] postgres_ddl: (PgContainer, Arc<sqlx::PgPool>, u16, String),
) {
	// Arrange
	let (_container, pool, _port, _url) = postgres_ddl.await;
	let table = unique_table_name("agents");
	let role = unique_table_name("app_server");
	execute(
		&pool,
		&format!(r#"CREATE TABLE "{table}" (id integer, label text, secret text)"#),
	)
	.await;
	execute(&pool, &format!(r#"CREATE ROLE "{role}""#)).await;
	let builder = PostgresQueryBuilder::new();
	let grant = Query::grant()
		.privilege(Privilege::Select)
		.privilege_on_columns(Privilege::Update, ["label"])
		.on_table(table.clone())
		.to(role.as_str());
	let revoke = Query::revoke()
		.privilege_on_columns(Privilege::Update, ["label"])
		.from_table(table.clone())
		.from(role.as_str());

	// Act
	let (grant_sql, _) = builder.build_grant_checked(&grant).unwrap();
	execute(&pool, &grant_sql).await;
	let label_after_grant = column_privilege(&pool, &role, &table, "label", "UPDATE").await;
	let secret_after_grant = column_privilege(&pool, &role, &table, "secret", "UPDATE").await;
	let select_after_grant = table_privilege(&pool, &role, &table, "SELECT").await;
	let (revoke_sql, _) = builder.build_revoke_checked(&revoke).unwrap();
	execute(&pool, &revoke_sql).await;
	let label_after_revoke = column_privilege(&pool, &role, &table, "label", "UPDATE").await;
	let select_after_revoke = table_privilege(&pool, &role, &table, "SELECT").await;

	// Assert
	assert!(label_after_grant);
	assert!(!secret_after_grant);
	assert!(select_after_grant);
	assert!(!label_after_revoke);
	assert!(select_after_revoke);
}

#[rstest]
#[tokio::test]
async fn postgres_default_privileges_apply_to_tables_the_target_role_creates(
	#[future] postgres_ddl: (PgContainer, Arc<sqlx::PgPool>, u16, String),
) {
	// Arrange
	let (_container, pool, _port, _url) = postgres_ddl.await;
	let owner = unique_table_name("app_owner");
	let reader = unique_table_name("app_reader");
	let created_table = unique_table_name("events");
	execute(&pool, &format!(r#"CREATE ROLE "{owner}""#)).await;
	execute(&pool, &format!(r#"CREATE ROLE "{reader}""#)).await;
	execute(
		&pool,
		&format!(r#"GRANT CREATE ON SCHEMA public TO "{owner}""#),
	)
	.await;
	let builder = PostgresQueryBuilder::new();
	let grant = Query::alter_default_privileges()
		.for_role(owner.as_str())
		.in_schema("public")
		.grant([Privilege::Select])
		.on(DefaultPrivilegeObject::Tables)
		.to(reader.as_str());
	let revoke = Query::alter_default_privileges()
		.for_role(owner.as_str())
		.in_schema("public")
		.revoke([Privilege::Select])
		.on(DefaultPrivilegeObject::Tables)
		.from(reader.as_str());

	// Act
	let (grant_sql, _) = builder
		.build_alter_default_privileges_checked(&grant)
		.unwrap();
	execute(&pool, &grant_sql).await;
	let default_acl: Option<String> = sqlx::query_scalar(
		"SELECT array_to_string(d.defaclacl, ',') FROM pg_default_acl d \
		 JOIN pg_roles r ON r.oid = d.defaclrole \
		 JOIN pg_namespace n ON n.oid = d.defaclnamespace \
		 WHERE r.rolname = $1 AND n.nspname = 'public' AND d.defaclobjtype = 'r'",
	)
	.bind(&owner)
	.fetch_optional(pool.as_ref())
	.await
	.unwrap();
	{
		// SET ROLE is per connection, so create the table on one connection.
		let mut connection = pool.acquire().await.unwrap();
		sqlx::query(&format!(r#"SET ROLE "{owner}""#))
			.execute(&mut *connection)
			.await
			.unwrap();
		sqlx::query(&format!(r#"CREATE TABLE "{created_table}" (id integer)"#))
			.execute(&mut *connection)
			.await
			.unwrap();
		sqlx::query("RESET ROLE")
			.execute(&mut *connection)
			.await
			.unwrap();
	}
	let reader_can_select = table_privilege(&pool, &reader, &created_table, "SELECT").await;
	let (revoke_sql, _) = builder
		.build_alter_default_privileges_checked(&revoke)
		.unwrap();
	execute(&pool, &revoke_sql).await;
	let remaining_entries: i64 = sqlx::query_scalar(
		"SELECT count(*) FROM pg_default_acl d JOIN pg_roles r ON r.oid = d.defaclrole \
		 WHERE r.rolname = $1",
	)
	.bind(&owner)
	.fetch_one(pool.as_ref())
	.await
	.unwrap();

	// Assert
	assert_eq!(default_acl, Some(format!("{reader}=r/{owner}")));
	assert!(reader_can_select);
	assert_eq!(remaining_entries, 0);
}

// =============================================================================
// Structured ObjectName & schema qualification (#6976)
// =============================================================================

#[rstest]
fn object_name_qualified_and_unqualified_rendering_preserves_dots_in_single_strings() {
	// Arrange
	let pg = PostgresQueryBuilder::new();
	let mysql = MySqlQueryBuilder::new();
	let crdb = CockroachDBQueryBuilder::new();
	let qualified_grant = Query::grant()
		.privilege(Privilege::Select)
		.privilege_on_columns(Privilege::Update, ["email"])
		.on_table(("app_schema", "users"))
		.to("app_user");
	let qualified_revoke = Query::revoke()
		.privilege(Privilege::Select)
		.from_table(("app_schema", "users"))
		.from("app_user");
	let dotted_single = Query::grant()
		.privilege(Privilege::Select)
		.on_table("public.users")
		.to("app_user");

	// Act
	let (pg_grant, _) = pg.build_grant_checked(&qualified_grant).unwrap();
	let (mysql_grant, _) = mysql.build_grant_checked(&qualified_grant).unwrap();
	let (pg_revoke, _) = pg.build_revoke_checked(&qualified_revoke).unwrap();
	let (mysql_revoke, _) = mysql.build_revoke_checked(&qualified_revoke).unwrap();
	let (crdb_revoke, _) = crdb.build_revoke_checked(&qualified_revoke).unwrap();
	let (pg_dotted, _) = pg.build_grant_checked(&dotted_single).unwrap();
	let (mysql_dotted, _) = mysql.build_grant_checked(&dotted_single).unwrap();
	let (crdb_dotted, _) = crdb.build_grant_checked(&dotted_single).unwrap();

	// Assert
	assert_eq!(
		pg_grant,
		r#"GRANT SELECT, UPDATE ("email") ON TABLE "app_schema"."users" TO "app_user""#
	);
	assert_eq!(
		mysql_grant,
		"GRANT SELECT, UPDATE (`email`) ON TABLE `app_schema`.`users` TO `app_user`"
	);
	assert_eq!(
		pg_revoke,
		r#"REVOKE SELECT ON TABLE "app_schema"."users" FROM "app_user""#
	);
	assert_eq!(
		mysql_revoke,
		"REVOKE SELECT ON TABLE `app_schema`.`users` FROM `app_user`"
	);
	assert_eq!(
		crdb_revoke,
		r#"REVOKE SELECT ON TABLE "app_schema"."users" FROM "app_user""#
	);
	assert_eq!(
		pg_dotted,
		r#"GRANT SELECT ON TABLE "public.users" TO "app_user""#
	);
	assert_eq!(
		mysql_dotted,
		"GRANT SELECT ON TABLE `public.users` TO `app_user`"
	);
	assert_eq!(
		crdb_dotted,
		r#"GRANT SELECT ON TABLE "public.users" TO "app_user""#
	);
}

#[rstest]
#[case::table(ObjectType::Table, Privilege::Select, "TABLE")]
#[case::sequence(ObjectType::Sequence, Privilege::Usage, "SEQUENCE")]
#[case::function(ObjectType::Function, Privilege::Execute, "FUNCTION")]
#[case::procedure(ObjectType::Procedure, Privilege::Execute, "PROCEDURE")]
#[case::routine(ObjectType::Routine, Privilege::Execute, "ROUTINE")]
#[case::type_obj(ObjectType::Type, Privilege::Usage, "TYPE")]
#[case::domain(ObjectType::Domain, Privilege::Usage, "DOMAIN")]
fn schema_scoped_object_types_allow_qualification(
	#[case] object_type: ObjectType,
	#[case] privilege: Privilege,
	#[case] keyword: &str,
) {
	// Arrange
	let stmt = Query::grant()
		.privilege(privilege)
		.object_type(object_type)
		.object(("app_schema", "obj_name"))
		.to("app_user");

	// Act
	let (sql, values) = PostgresQueryBuilder::new()
		.build_grant_checked(&stmt)
		.unwrap();

	// Assert
	assert_eq!(
		sql,
		format!(
			r#"GRANT {} ON {keyword} "app_schema"."obj_name" TO "app_user""#,
			privilege.as_sql()
		)
	);
	assert!(values.is_empty());
}

#[rstest]
#[case::database(ObjectType::Database, Privilege::Create)]
#[case::schema(ObjectType::Schema, Privilege::Usage)]
#[case::foreign_data_wrapper(ObjectType::ForeignDataWrapper, Privilege::Usage)]
#[case::foreign_server(ObjectType::ForeignServer, Privilege::Usage)]
#[case::language(ObjectType::Language, Privilege::Usage)]
#[case::large_object(ObjectType::LargeObject, Privilege::Select)]
#[case::tablespace(ObjectType::Tablespace, Privilege::Create)]
#[case::parameter(ObjectType::Parameter, Privilege::Set)]
fn non_schema_scoped_object_types_reject_qualification(
	#[case] object_type: ObjectType,
	#[case] privilege: Privilege,
) {
	// Arrange
	let grant = Query::grant()
		.privilege(privilege)
		.object_type(object_type)
		.object(("ns", "obj"))
		.to("app_user");
	let revoke = Query::revoke()
		.privilege(privilege)
		.object_type(object_type)
		.object(("ns", "obj"))
		.from("app_user");
	let expected = Err(invalid(&format!(
		"Object type {:?} cannot be schema-qualified",
		object_type
	)));

	// Act
	let pg = PostgresQueryBuilder::new();
	let grant_result = pg.build_grant_checked(&grant);
	let revoke_result = pg.build_revoke_checked(&revoke);

	// Assert
	assert_eq!(grant_result, expected);
	assert_eq!(revoke_result, expected);
}

#[rstest]
#[case::blank_namespace(
	(" ", "users"),
	"Object schema name cannot be empty or whitespace only"
)]
#[case::blank_name(("public", " "), "Object name cannot be empty or whitespace only")]
fn qualified_object_name_rejects_blank_parts(
	#[case] target: (&str, &str),
	#[case] expected_reason: &str,
) {
	// Arrange
	let stmt = Query::grant()
		.privilege(Privilege::Select)
		.on_table(target)
		.to("app_user");

	// Act
	let result = PostgresQueryBuilder::new().build_grant_checked(&stmt);

	// Assert
	assert_eq!(result, Err(invalid(expected_reason)));
}

// =============================================================================
// ObjectType::Database privileges per backend (#6976)
// =============================================================================

#[rstest]
#[case::select(Privilege::Select, "SELECT")]
#[case::insert(Privilege::Insert, "INSERT")]
#[case::update(Privilege::Update, "UPDATE")]
#[case::delete(Privilege::Delete, "DELETE")]
#[case::references(Privilege::References, "REFERENCES")]
#[case::create(Privilege::Create, "CREATE")]
#[case::trigger(Privilege::Trigger, "TRIGGER")]
#[case::execute(Privilege::Execute, "EXECUTE")]
#[case::all(Privilege::All, "ALL PRIVILEGES")]
fn mysql_database_grant_and_revoke_render_db_wildcard(
	#[case] privilege: Privilege,
	#[case] keyword: &str,
) {
	// Arrange
	let mysql = MySqlQueryBuilder::new();
	let grant = Query::grant()
		.privilege(privilege)
		.on_database("mydb")
		.to("app_user");
	let revoke = Query::revoke()
		.privilege(privilege)
		.from_database("mydb")
		.from("app_user");

	// Act
	let (grant_sql, _) = mysql.build_grant_checked(&grant).unwrap();
	let (revoke_sql, _) = mysql.build_revoke_checked(&revoke).unwrap();

	// Assert
	assert_eq!(
		grant_sql,
		format!("GRANT {keyword} ON `mydb`.* TO `app_user`")
	);
	assert_eq!(
		revoke_sql,
		format!("REVOKE {keyword} ON `mydb`.* FROM `app_user`")
	);
}

#[rstest]
#[case::connect(Privilege::Connect)]
#[case::temporary(Privilege::Temporary)]
fn mysql_database_rejects_postgres_only_database_privileges(#[case] privilege: Privilege) {
	// Arrange
	let stmt = Query::grant()
		.privilege(privilege)
		.on_database("mydb")
		.to("app_user");

	// Act
	let result = MySqlQueryBuilder::new().build_grant_checked(&stmt);

	// Assert
	assert_eq!(
		result,
		Err(unsupported("PostgreSQL-only privileges", "MySQL"))
	);
}

#[rstest]
#[case::create(Privilege::Create, "CREATE")]
#[case::connect(Privilege::Connect, "CONNECT")]
#[case::temporary(Privilege::Temporary, "TEMPORARY")]
#[case::all(Privilege::All, "ALL PRIVILEGES")]
fn postgres_and_cockroachdb_accept_database_privileges(
	#[case] privilege: Privilege,
	#[case] keyword: &str,
) {
	// Arrange
	let stmt = Query::grant()
		.privilege(privilege)
		.on_database("mydb")
		.to("app_user");

	// Act
	let (pg_sql, _) = PostgresQueryBuilder::new()
		.build_grant_checked(&stmt)
		.unwrap();
	let (crdb_sql, _) = CockroachDBQueryBuilder::new()
		.build_grant_checked(&stmt)
		.unwrap();

	// Assert
	let expected = format!(r#"GRANT {keyword} ON DATABASE "mydb" TO "app_user""#);
	assert_eq!(pg_sql, expected);
	assert_eq!(crdb_sql, expected);
}

#[rstest]
#[case::select(Privilege::Select)]
#[case::insert(Privilege::Insert)]
#[case::update(Privilege::Update)]
#[case::delete(Privilege::Delete)]
#[case::references(Privilege::References)]
#[case::trigger(Privilege::Trigger)]
#[case::execute(Privilege::Execute)]
fn postgres_and_cockroachdb_reject_table_or_routine_privileges_on_database(
	#[case] privilege: Privilege,
) {
	// Arrange
	let stmt = Query::grant()
		.privilege(privilege)
		.on_database("mydb")
		.to("app_user");

	// Act
	let pg_res = PostgresQueryBuilder::new().build_grant_checked(&stmt);
	let crdb_res = CockroachDBQueryBuilder::new().build_grant_checked(&stmt);

	// Assert
	assert_eq!(
		pg_res,
		Err(unsupported(
			"table or routine privileges on DATABASE",
			"PostgreSQL"
		))
	);
	assert_eq!(
		crdb_res,
		Err(unsupported(
			"table or routine privileges on DATABASE",
			"CockroachDB"
		))
	);
}

// =============================================================================
// RoleSpecification, RoleGrantee, UserTarget & quoting contracts (#6976)
// =============================================================================

#[rstest]
fn grant_granted_by_quotes_role_spec_and_rejects_on_mysql_and_cockroachdb() {
	// Arrange
	let named_stmt = Query::grant()
		.privilege(Privilege::Select)
		.on_table("agents")
		.to("app_server")
		.granted_by(r#"ad"min"#);
	let current_user_stmt = Query::grant()
		.privilege(Privilege::Select)
		.on_table("agents")
		.to("app_server")
		.granted_by(RoleSpecification::current_user());

	// Act
	let (pg_named, _) = PostgresQueryBuilder::new()
		.build_grant_checked(&named_stmt)
		.unwrap();
	let (pg_cur, _) = PostgresQueryBuilder::new()
		.build_grant_checked(&current_user_stmt)
		.unwrap();
	let mysql_res = MySqlQueryBuilder::new().build_grant_checked(&named_stmt);
	let crdb_res = CockroachDBQueryBuilder::new().build_grant_checked(&named_stmt);

	// Assert
	assert_eq!(
		pg_named,
		r#"GRANT SELECT ON TABLE "agents" TO "app_server" GRANTED BY "ad""min""#
	);
	assert_eq!(
		pg_cur,
		r#"GRANT SELECT ON TABLE "agents" TO "app_server" GRANTED BY CURRENT_USER"#
	);
	assert_eq!(mysql_res, Err(unsupported("GRANTED BY", "MySQL")));
	assert_eq!(crdb_res, Err(unsupported("GRANTED BY", "CockroachDB")));
}

#[rstest]
fn role_grantee_and_user_target_preserve_at_sign_vs_explicit_tuples() {
	// Arrange
	let pg = PostgresQueryBuilder::new();
	let mysql = MySqlQueryBuilder::new();
	let crdb = CockroachDBQueryBuilder::new();

	let grant_role_single = GrantRoleStatement::new().role("dev").to("alice@localhost");
	let grant_role_tuple = GrantRoleStatement::new()
		.role("dev")
		.to(("al'ice", "lo'cal"));
	let create_user_single = Query::create_user().user("alice@localhost");
	let create_user_tuple = Query::create_user().user(("al'ice", "lo'cal"));
	let grant_table_user = Query::grant()
		.privilege(Privilege::Select)
		.on_table("users")
		.grantee(Grantee::user("al'ice", "lo'cal"));

	// Act
	let (pg_role_single, _) = pg.build_grant_role_checked(&grant_role_single).unwrap();
	let (mysql_role_single, _) = mysql.build_grant_role_checked(&grant_role_single).unwrap();
	let (mysql_role_tuple, _) = mysql.build_grant_role_checked(&grant_role_tuple).unwrap();
	let pg_role_tuple = pg.build_grant_role_checked(&grant_role_tuple);
	let crdb_role_tuple = crdb.build_grant_role_checked(&grant_role_tuple);

	let (pg_user_single, _) = pg.build_create_user_checked(&create_user_single).unwrap();
	let (mysql_user_single, _) = mysql
		.build_create_user_checked(&create_user_single)
		.unwrap();
	let (mysql_user_tuple, _) = mysql.build_create_user_checked(&create_user_tuple).unwrap();
	let pg_user_tuple = pg.build_create_user_checked(&create_user_tuple);
	let crdb_user_tuple = crdb.build_create_user_checked(&create_user_tuple);
	let (mysql_grant_user, _) = mysql.build_grant_checked(&grant_table_user).unwrap();

	// Assert
	assert_eq!(pg_role_single, r#"GRANT "dev" TO "alice@localhost""#);
	assert_eq!(mysql_role_single, "GRANT `dev` TO `alice@localhost`");
	assert_eq!(mysql_role_tuple, "GRANT `dev` TO 'al''ice'@'lo''cal'");
	assert_eq!(
		pg_role_tuple,
		Err(unsupported("user@host grantees", "PostgreSQL"))
	);
	assert_eq!(
		crdb_role_tuple,
		Err(unsupported("user@host grantees", "CockroachDB"))
	);
	assert_eq!(
		pg_user_single,
		r#"CREATE ROLE "alice@localhost" WITH LOGIN"#
	);
	assert_eq!(mysql_user_single, "CREATE USER 'alice@localhost'@'%'");
	assert_eq!(mysql_user_tuple, "CREATE USER 'al''ice'@'lo''cal'");
	assert_eq!(
		pg_user_tuple,
		Err(unsupported("user@host accounts", "PostgreSQL"))
	);
	assert_eq!(
		crdb_user_tuple,
		Err(unsupported("user@host accounts", "CockroachDB"))
	);
	assert_eq!(
		mysql_grant_user,
		"GRANT SELECT ON TABLE `users` TO 'al''ice'@'lo''cal'"
	);
}

#[rstest]
fn mysql_and_cockroachdb_reject_unsupported_grant_and_revoke_role_clauses() {
	// Arrange
	let mysql = MySqlQueryBuilder::new();
	let crdb = CockroachDBQueryBuilder::new();

	let grant_cur_role = GrantRoleStatement::new()
		.role("dev")
		.to(RoleGrantee::current_role());
	let grant_sess_user = GrantRoleStatement::new()
		.role("dev")
		.to(RoleGrantee::session_user());
	let grant_by = GrantRoleStatement::new()
		.role("dev")
		.to("alice")
		.granted_by("admin");
	let revoke_cascade = RevokeRoleStatement::new()
		.role("dev")
		.from("alice")
		.cascade();
	let revoke_by = RevokeRoleStatement::new()
		.role("dev")
		.from("alice")
		.granted_by("admin");

	// Act & Assert
	assert_eq!(
		mysql.build_grant_role_checked(&grant_cur_role),
		Err(unsupported(
			"CURRENT_ROLE and SESSION_USER role specifications",
			"MySQL"
		))
	);
	assert_eq!(
		mysql.build_grant_role_checked(&grant_sess_user),
		Err(unsupported(
			"CURRENT_ROLE and SESSION_USER role specifications",
			"MySQL"
		))
	);
	assert_eq!(
		mysql.build_grant_role_checked(&grant_by),
		Err(unsupported("GRANTED BY", "MySQL"))
	);
	assert_eq!(
		mysql.build_revoke_role_checked(&revoke_cascade),
		Err(unsupported("REVOKE role CASCADE/RESTRICT", "MySQL"))
	);
	assert_eq!(
		mysql.build_revoke_role_checked(&revoke_by),
		Err(unsupported("GRANTED BY", "MySQL"))
	);
	assert_eq!(
		crdb.build_grant_role_checked(&grant_by),
		Err(unsupported("GRANTED BY", "CockroachDB"))
	);
	assert_eq!(
		crdb.build_revoke_role_checked(&revoke_cascade),
		Err(unsupported("REVOKE role CASCADE/RESTRICT", "CockroachDB"))
	);
	assert_eq!(
		crdb.build_revoke_role_checked(&revoke_by),
		Err(unsupported("GRANTED BY", "CockroachDB"))
	);
}

// =============================================================================
// Validation edge cases: AlterRole, UserOption, nested role lists, CockroachDB
// =============================================================================

#[rstest]
fn alter_role_rejects_rename_combined_with_attributes_and_cockroach_rename() {
	// Arrange
	let combined = Query::alter_role()
		.role("dev")
		.rename_to("dev2")
		.attribute(RoleAttribute::Login);
	let rename_only = Query::alter_role().role("dev").rename_to("dev2");

	// Act
	let pg_combined = PostgresQueryBuilder::new().build_alter_role_checked(&combined);
	let crdb_rename = CockroachDBQueryBuilder::new().build_alter_role_checked(&rename_only);
	let mysql_rename = MySqlQueryBuilder::new().build_alter_role_checked(&rename_only);

	// Assert
	assert_eq!(
		pg_combined,
		Err(invalid_dcl(
			"ALTER ROLE cannot combine RENAME TO with role attributes in one statement"
		))
	);
	assert_eq!(
		crdb_rename,
		Err(unsupported("ALTER ROLE RENAME TO", "CockroachDB"))
	);
	assert_eq!(mysql_rename, Err(unsupported("ALTER ROLE", "MySQL")));
}

#[rstest]
fn mysql_user_options_validate_auth_plugin_and_escape_literals() {
	// Arrange
	let mysql = MySqlQueryBuilder::new();
	let both_by_and_as =
		Query::create_user()
			.user(("app", "localhost"))
			.option(UserOption::AuthPlugin {
				plugin: "caching_sha2_password".to_string(),
				by: Some("pw".to_string()),
				as_: Some("hash".to_string()),
			});
	let blank_plugin =
		Query::create_user()
			.user(("app", "localhost"))
			.option(UserOption::AuthPlugin {
				plugin: " ".to_string(),
				by: Some("pw".to_string()),
				as_: None,
			});
	let escaped_options = Query::create_user()
		.user(("app", "localhost"))
		.option(UserOption::AuthPlugin {
			plugin: "my'plugin".to_string(),
			by: Some("secret".to_string()),
			as_: None,
		})
		.option(UserOption::Comment("it's a comment".to_string()))
		.option(UserOption::Attribute(r#"{"note":"o'hara"}"#.to_string()));

	// Act
	let both_res = mysql.build_create_user_checked(&both_by_and_as);
	let blank_res = mysql.build_create_user_checked(&blank_plugin);
	let (escaped_sql, escaped_vals) = mysql.build_create_user_checked(&escaped_options).unwrap();

	// Assert
	assert_eq!(
		both_res,
		Err(invalid_dcl(
			"IDENTIFIED WITH cannot specify both BY and AS clauses"
		))
	);
	assert_eq!(
		blank_res,
		Err(invalid_dcl(
			"Authentication plugin name cannot be empty or whitespace only"
		))
	);
	assert_eq!(
		escaped_sql,
		r#"CREATE USER 'app'@'localhost' IDENTIFIED WITH 'my''plugin' BY ? COMMENT 'it''s a comment' ATTRIBUTE '{"note":"o''hara"}'"#
	);
	assert_eq!(escaped_vals.len(), 1);
}

#[rstest]
fn nested_empty_and_blank_role_lists_are_rejected() {
	// Arrange
	let pg = PostgresQueryBuilder::new();
	let mysql = MySqlQueryBuilder::new();

	let empty_in_role = Query::create_role()
		.role("dev")
		.attribute(RoleAttribute::InRole(vec![]));
	let blank_admin_member = Query::create_role()
		.role("dev")
		.attribute(RoleAttribute::Admin(vec![" ".to_string()]));
	let blank_role_member = Query::alter_role()
		.role("dev")
		.attribute(RoleAttribute::Role(vec![
			"valid".to_string(),
			"".to_string(),
		]));
	let blank_default_role = Query::create_user()
		.user(("app", "localhost"))
		.default_role(vec![" ".to_string()]);
	let blank_alter_default_role = Query::alter_user()
		.user(("app", "localhost"))
		.default_role(vec!["".to_string()]);
	let empty_all_except = Query::set_role().role(RoleTarget::AllExcept(vec![]));
	let blank_all_except = Query::set_role().role(RoleTarget::AllExcept(vec![" ".to_string()]));
	let blank_set_default_role = Query::set_default_role()
		.roles(DefaultRoleSpec::RoleList(vec![" ".to_string()]))
		.user(("app", "localhost"));

	// Act & Assert
	assert_eq!(
		pg.build_create_role_checked(&empty_in_role),
		Err(invalid_dcl("Role attribute member list cannot be empty"))
	);
	assert_eq!(
		pg.build_create_role_checked(&blank_admin_member),
		Err(invalid_dcl(
			"Role attribute member name cannot be empty or whitespace only"
		))
	);
	assert_eq!(
		pg.build_alter_role_checked(&blank_role_member),
		Err(invalid_dcl(
			"Role attribute member name cannot be empty or whitespace only"
		))
	);
	assert_eq!(
		mysql.build_create_user_checked(&blank_default_role),
		Err(invalid_dcl(
			"Default role name cannot be empty or whitespace only"
		))
	);
	assert_eq!(
		mysql.build_alter_user_checked(&blank_alter_default_role),
		Err(invalid_dcl(
			"Default role name cannot be empty or whitespace only"
		))
	);
	assert_eq!(
		mysql.build_set_role_checked(&empty_all_except),
		Err(invalid_dcl("ALL EXCEPT requires at least one role"))
	);
	assert_eq!(
		mysql.build_set_role_checked(&blank_all_except),
		Err(invalid_dcl("Role name cannot be empty or whitespace only"))
	);
	assert_eq!(
		mysql.build_set_default_role_checked(&blank_set_default_role),
		Err(invalid_dcl("Role name cannot be empty or whitespace only"))
	);
}

#[rstest]
#[case::superuser(RoleAttribute::SuperUser, "SUPERUSER/NOSUPERUSER role attributes")]
#[case::nosuperuser(RoleAttribute::NoSuperUser, "SUPERUSER/NOSUPERUSER role attributes")]
#[case::replication(
	RoleAttribute::Replication,
	"REPLICATION/NOREPLICATION role attributes"
)]
#[case::noreplication(
	RoleAttribute::NoReplication,
	"REPLICATION/NOREPLICATION role attributes"
)]
#[case::bypassrls(RoleAttribute::BypassRls, "BYPASSRLS/NOBYPASSRLS role attributes")]
#[case::nobypassrls(RoleAttribute::NoBypassRls, "BYPASSRLS/NOBYPASSRLS role attributes")]
#[case::unencrypted_password(
	RoleAttribute::UnencryptedPassword("pw".to_string()),
	"UNENCRYPTED PASSWORD role attribute"
)]
#[case::in_role(
	RoleAttribute::InRole(vec!["parent".to_string()]),
	"IN ROLE/ROLE/ADMIN role membership attributes"
)]
#[case::role(
	RoleAttribute::Role(vec!["member".to_string()]),
	"IN ROLE/ROLE/ADMIN role membership attributes"
)]
#[case::admin(
	RoleAttribute::Admin(vec!["admin".to_string()]),
	"IN ROLE/ROLE/ADMIN role membership attributes"
)]
fn cockroachdb_rejects_unsupported_role_attributes(
	#[case] attribute: RoleAttribute,
	#[case] feature: &'static str,
) {
	// Arrange
	let crdb = CockroachDBQueryBuilder::new();
	let create_role = Query::create_role()
		.role("dev")
		.attribute(attribute.clone());
	let alter_role = Query::alter_role().role("dev").attribute(attribute.clone());
	let create_user = Query::create_user()
		.user("dev")
		.attribute(attribute.clone());
	let alter_user = Query::alter_user().user("dev").attribute(attribute);
	let expected = Err(unsupported(feature, "CockroachDB"));

	// Act & Assert
	assert_eq!(crdb.build_create_role_checked(&create_role), expected);
	assert_eq!(crdb.build_alter_role_checked(&alter_role), expected);
	assert_eq!(crdb.build_create_user_checked(&create_user), expected);
	assert_eq!(crdb.build_alter_user_checked(&alter_user), expected);
}

#[rstest]
#[case::procedure(ObjectType::Procedure, Privilege::Execute)]
#[case::routine(ObjectType::Routine, Privilege::Execute)]
#[case::domain(ObjectType::Domain, Privilege::Usage)]
#[case::foreign_data_wrapper(ObjectType::ForeignDataWrapper, Privilege::Usage)]
#[case::foreign_server(ObjectType::ForeignServer, Privilege::Usage)]
#[case::language(ObjectType::Language, Privilege::Usage)]
#[case::large_object(ObjectType::LargeObject, Privilege::Select)]
#[case::tablespace(ObjectType::Tablespace, Privilege::Create)]
#[case::parameter(ObjectType::Parameter, Privilege::Set)]
fn cockroachdb_rejects_unsupported_object_types(
	#[case] object_type: ObjectType,
	#[case] privilege: Privilege,
) {
	// Arrange
	let crdb = CockroachDBQueryBuilder::new();
	let grant = Query::grant()
		.privilege(privilege)
		.object_type(object_type)
		.object("obj")
		.to("app_user");
	let revoke = Query::revoke()
		.privilege(privilege)
		.object_type(object_type)
		.object("obj")
		.from("app_user");
	let expected = Err(unsupported(
		"GRANT and REVOKE on this object type",
		"CockroachDB",
	));

	// Act & Assert
	assert_eq!(crdb.build_grant_checked(&grant), expected);
	assert_eq!(crdb.build_revoke_checked(&revoke), expected);
}

// =============================================================================
// Full 15-statement checked & polymorphic &dyn QueryBuilder dispatch matrix
// =============================================================================

#[rstest]
fn sqlite_checked_builders_reject_all_15_dcl_statements_via_dyn_dispatch() {
	// Arrange
	let sqlite = SqliteQueryBuilder::new();
	let builder: &dyn QueryBuilder = &sqlite;

	let grant = Query::grant()
		.privilege(Privilege::Select)
		.on_table("t")
		.to("u");
	let revoke = Query::revoke()
		.privilege(Privilege::Select)
		.from_table("t")
		.from("u");
	let default_privs = Query::alter_default_privileges()
		.grant([Privilege::Select])
		.on(DefaultPrivilegeObject::Tables)
		.to("u");
	let grant_role = GrantRoleStatement::new().role("r").to("u");
	let revoke_role = RevokeRoleStatement::new().role("r").from("u");
	let create_role = Query::create_role().role("r");
	let drop_role = Query::drop_role().role("r");
	let alter_role = Query::alter_role()
		.role("r")
		.attribute(RoleAttribute::Login);
	let create_user = Query::create_user().user("u");
	let drop_user = Query::drop_user().user("u");
	let alter_user = Query::alter_user()
		.user("u")
		.attribute(RoleAttribute::Login);
	let rename_user = Query::rename_user().rename("u1", "u2");
	let set_role = Query::set_role().role(RoleTarget::Named("r".to_string()));
	let reset_role = Query::reset_role();
	let set_default_role = Query::set_default_role()
		.roles(DefaultRoleSpec::All)
		.user("u");

	// Act & Assert
	assert_eq!(
		builder.build_grant_checked(&grant),
		Err(unsupported("GRANT and REVOKE", "SQLite"))
	);
	assert_eq!(
		builder.build_revoke_checked(&revoke),
		Err(unsupported("GRANT and REVOKE", "SQLite"))
	);
	assert_eq!(
		builder.build_alter_default_privileges_checked(&default_privs),
		Err(unsupported("ALTER DEFAULT PRIVILEGES", "SQLite"))
	);
	assert_eq!(
		builder.build_grant_role_checked(&grant_role),
		Err(unsupported("GRANT role", "SQLite"))
	);
	assert_eq!(
		builder.build_revoke_role_checked(&revoke_role),
		Err(unsupported("REVOKE role", "SQLite"))
	);
	assert_eq!(
		builder.build_create_role_checked(&create_role),
		Err(unsupported("CREATE ROLE", "SQLite"))
	);
	assert_eq!(
		builder.build_drop_role_checked(&drop_role),
		Err(unsupported("DROP ROLE", "SQLite"))
	);
	assert_eq!(
		builder.build_alter_role_checked(&alter_role),
		Err(unsupported("ALTER ROLE", "SQLite"))
	);
	assert_eq!(
		builder.build_create_user_checked(&create_user),
		Err(unsupported("CREATE USER", "SQLite"))
	);
	assert_eq!(
		builder.build_drop_user_checked(&drop_user),
		Err(unsupported("DROP USER", "SQLite"))
	);
	assert_eq!(
		builder.build_alter_user_checked(&alter_user),
		Err(unsupported("ALTER USER", "SQLite"))
	);
	assert_eq!(
		builder.build_rename_user_checked(&rename_user),
		Err(unsupported("RENAME USER", "SQLite"))
	);
	assert_eq!(
		builder.build_set_role_checked(&set_role),
		Err(unsupported("SET ROLE", "SQLite"))
	);
	assert_eq!(
		builder.build_reset_role_checked(&reset_role),
		Err(unsupported("RESET ROLE", "SQLite"))
	);
	assert_eq!(
		builder.build_set_default_role_checked(&set_default_role),
		Err(unsupported("SET DEFAULT ROLE", "SQLite"))
	);
}

#[rstest]
fn dyn_query_builder_dispatches_checked_and_unchecked_dcl_identically() {
	// Arrange
	let pg = PostgresQueryBuilder::new();
	let mysql = MySqlQueryBuilder::new();
	let crdb = CockroachDBQueryBuilder::new();
	let pg_dyn: &dyn QueryBuilder = &pg;
	let mysql_dyn: &dyn QueryBuilder = &mysql;
	let crdb_dyn: &dyn QueryBuilder = &crdb;

	let grant = Query::grant()
		.privilege(Privilege::Select)
		.on_table(("s", "t"))
		.to("u");
	let revoke = Query::revoke()
		.privilege(Privilege::Select)
		.from_table(("s", "t"))
		.from("u");
	let default_privs = Query::alter_default_privileges()
		.grant([Privilege::Select])
		.on(DefaultPrivilegeObject::Tables)
		.to("u");
	let grant_role = GrantRoleStatement::new().role("r").to("u");
	let revoke_role = RevokeRoleStatement::new().role("r").from("u");
	let create_role = Query::create_role().role("r");
	let drop_role = Query::drop_role().role("r");
	let alter_role = Query::alter_role()
		.role("r")
		.attribute(RoleAttribute::Login);
	let create_user = Query::create_user().user("u");
	let drop_user = Query::drop_user().user("u");
	let alter_user_pg = Query::alter_user()
		.user("u")
		.attribute(RoleAttribute::Login);
	let alter_user_mysql = Query::alter_user()
		.user(("u", "localhost"))
		.option(UserOption::AccountUnlock);
	let rename_user = Query::rename_user().rename(("u1", "localhost"), ("u2", "localhost"));
	let set_role = Query::set_role().role(RoleTarget::Named("r".to_string()));
	let reset_role = Query::reset_role();
	let set_default_role = Query::set_default_role()
		.roles(DefaultRoleSpec::All)
		.user(("u", "localhost"));

	// Act & Assert: PostgreSQL (13 supported)
	assert_eq!(
		pg_dyn.build_grant_checked(&grant).unwrap(),
		pg_dyn.build_grant(&grant)
	);
	assert_eq!(
		pg_dyn.build_revoke_checked(&revoke).unwrap(),
		pg_dyn.build_revoke(&revoke)
	);
	assert_eq!(
		pg_dyn
			.build_alter_default_privileges_checked(&default_privs)
			.unwrap(),
		pg_dyn.build_alter_default_privileges(&default_privs)
	);
	assert_eq!(
		pg_dyn.build_grant_role_checked(&grant_role).unwrap(),
		pg_dyn.build_grant_role(&grant_role)
	);
	assert_eq!(
		pg_dyn.build_revoke_role_checked(&revoke_role).unwrap(),
		pg_dyn.build_revoke_role(&revoke_role)
	);
	assert_eq!(
		pg_dyn.build_create_role_checked(&create_role).unwrap(),
		pg_dyn.build_create_role(&create_role)
	);
	assert_eq!(
		pg_dyn.build_drop_role_checked(&drop_role).unwrap(),
		pg_dyn.build_drop_role(&drop_role)
	);
	assert_eq!(
		pg_dyn.build_alter_role_checked(&alter_role).unwrap(),
		pg_dyn.build_alter_role(&alter_role)
	);
	assert_eq!(
		pg_dyn.build_create_user_checked(&create_user).unwrap(),
		pg_dyn.build_create_user(&create_user)
	);
	assert_eq!(
		pg_dyn.build_drop_user_checked(&drop_user).unwrap(),
		pg_dyn.build_drop_user(&drop_user)
	);
	assert_eq!(
		pg_dyn.build_alter_user_checked(&alter_user_pg).unwrap(),
		pg_dyn.build_alter_user(&alter_user_pg)
	);
	assert_eq!(
		pg_dyn.build_set_role_checked(&set_role).unwrap(),
		pg_dyn.build_set_role(&set_role)
	);
	assert_eq!(
		pg_dyn.build_reset_role_checked(&reset_role).unwrap(),
		pg_dyn.build_reset_role(&reset_role)
	);

	// Act & Assert: CockroachDB (13 supported)
	assert_eq!(
		crdb_dyn.build_grant_checked(&grant).unwrap(),
		crdb_dyn.build_grant(&grant)
	);
	assert_eq!(
		crdb_dyn.build_revoke_checked(&revoke).unwrap(),
		crdb_dyn.build_revoke(&revoke)
	);
	assert_eq!(
		crdb_dyn
			.build_alter_default_privileges_checked(&default_privs)
			.unwrap(),
		crdb_dyn.build_alter_default_privileges(&default_privs)
	);
	assert_eq!(
		crdb_dyn.build_grant_role_checked(&grant_role).unwrap(),
		crdb_dyn.build_grant_role(&grant_role)
	);
	assert_eq!(
		crdb_dyn.build_revoke_role_checked(&revoke_role).unwrap(),
		crdb_dyn.build_revoke_role(&revoke_role)
	);
	assert_eq!(
		crdb_dyn.build_create_role_checked(&create_role).unwrap(),
		crdb_dyn.build_create_role(&create_role)
	);
	assert_eq!(
		crdb_dyn.build_drop_role_checked(&drop_role).unwrap(),
		crdb_dyn.build_drop_role(&drop_role)
	);
	assert_eq!(
		crdb_dyn.build_alter_role_checked(&alter_role).unwrap(),
		crdb_dyn.build_alter_role(&alter_role)
	);
	assert_eq!(
		crdb_dyn.build_create_user_checked(&create_user).unwrap(),
		crdb_dyn.build_create_user(&create_user)
	);
	assert_eq!(
		crdb_dyn.build_drop_user_checked(&drop_user).unwrap(),
		crdb_dyn.build_drop_user(&drop_user)
	);
	assert_eq!(
		crdb_dyn.build_alter_user_checked(&alter_user_pg).unwrap(),
		crdb_dyn.build_alter_user(&alter_user_pg)
	);
	assert_eq!(
		crdb_dyn.build_set_role_checked(&set_role).unwrap(),
		crdb_dyn.build_set_role(&set_role)
	);
	assert_eq!(
		crdb_dyn.build_reset_role_checked(&reset_role).unwrap(),
		crdb_dyn.build_reset_role(&reset_role)
	);

	// Act & Assert: MySQL (12 supported)
	assert_eq!(
		mysql_dyn.build_grant_checked(&grant).unwrap(),
		mysql_dyn.build_grant(&grant)
	);
	assert_eq!(
		mysql_dyn.build_revoke_checked(&revoke).unwrap(),
		mysql_dyn.build_revoke(&revoke)
	);
	assert_eq!(
		mysql_dyn.build_grant_role_checked(&grant_role).unwrap(),
		mysql_dyn.build_grant_role(&grant_role)
	);
	assert_eq!(
		mysql_dyn.build_revoke_role_checked(&revoke_role).unwrap(),
		mysql_dyn.build_revoke_role(&revoke_role)
	);
	assert_eq!(
		mysql_dyn.build_create_role_checked(&create_role).unwrap(),
		mysql_dyn.build_create_role(&create_role)
	);
	assert_eq!(
		mysql_dyn.build_drop_role_checked(&drop_role).unwrap(),
		mysql_dyn.build_drop_role(&drop_role)
	);
	assert_eq!(
		mysql_dyn.build_create_user_checked(&create_user).unwrap(),
		mysql_dyn.build_create_user(&create_user)
	);
	assert_eq!(
		mysql_dyn.build_drop_user_checked(&drop_user).unwrap(),
		mysql_dyn.build_drop_user(&drop_user)
	);
	assert_eq!(
		mysql_dyn
			.build_alter_user_checked(&alter_user_mysql)
			.unwrap(),
		mysql_dyn.build_alter_user(&alter_user_mysql)
	);
	assert_eq!(
		mysql_dyn.build_rename_user_checked(&rename_user).unwrap(),
		mysql_dyn.build_rename_user(&rename_user)
	);
	assert_eq!(
		mysql_dyn.build_set_role_checked(&set_role).unwrap(),
		mysql_dyn.build_set_role(&set_role)
	);
	assert_eq!(
		mysql_dyn
			.build_set_default_role_checked(&set_default_role)
			.unwrap(),
		mysql_dyn.build_set_default_role(&set_default_role)
	);
}

#[rstest]
fn postgres_and_cockroachdb_reject_mysql_only_user_and_role_clauses() {
	// Arrange
	let pg = PostgresQueryBuilder::new();
	let crdb = CockroachDBQueryBuilder::new();
	let create_role_ine = Query::create_role().role("r").if_not_exists(true);
	let create_user_ine = Query::create_user().user("u").if_not_exists(true);
	let create_user_opt = Query::create_user()
		.user("u")
		.option(UserOption::AccountLock);
	let create_user_def = Query::create_user()
		.user("u")
		.default_role(vec!["r".to_string()]);
	let drop_user_acct = Query::drop_user().user(("u", "localhost"));
	let alter_user_ie = Query::alter_user()
		.user("u")
		.if_exists(true)
		.attribute(RoleAttribute::Login);
	let alter_user_opt = Query::alter_user()
		.user("u")
		.option(UserOption::AccountUnlock);
	let alter_user_def = Query::alter_user()
		.user("u")
		.default_role(vec!["r".to_string()]);
	let rename_user = Query::rename_user().rename("u1", "u2");
	let set_default_role = Query::set_default_role()
		.roles(DefaultRoleSpec::All)
		.user("u");
	let set_role_default = Query::set_role().role(RoleTarget::Default);

	// Act & Assert
	assert_eq!(
		pg.build_create_role_checked(&create_role_ine),
		Err(unsupported("CREATE ROLE IF NOT EXISTS", "PostgreSQL"))
	);
	assert_eq!(
		pg.build_create_user_checked(&create_user_ine),
		Err(unsupported("CREATE USER IF NOT EXISTS", "PostgreSQL"))
	);
	assert_eq!(
		crdb.build_create_role_checked(&create_role_ine)
			.map(|(sql, vals)| (sql, vals.is_empty())),
		Ok((r#"CREATE ROLE IF NOT EXISTS "r""#.to_string(), true))
	);
	assert_eq!(
		crdb.build_create_user_checked(&create_user_ine)
			.map(|(sql, vals)| (sql, vals.is_empty())),
		Ok((
			r#"CREATE ROLE IF NOT EXISTS "u" WITH LOGIN"#.to_string(),
			true
		))
	);
	for (builder, backend) in [
		(&pg as &dyn QueryBuilder, "PostgreSQL"),
		(&crdb as &dyn QueryBuilder, "CockroachDB"),
	] {
		assert_eq!(
			builder.build_create_user_checked(&create_user_opt),
			Err(unsupported("MySQL user options", backend))
		);
		assert_eq!(
			builder.build_create_user_checked(&create_user_def),
			Err(unsupported("DEFAULT ROLE", backend))
		);
		assert_eq!(
			builder.build_drop_user_checked(&drop_user_acct),
			Err(unsupported("user@host accounts", backend))
		);
		assert_eq!(
			builder.build_alter_user_checked(&alter_user_ie),
			Err(unsupported("ALTER USER IF EXISTS", backend))
		);
		assert_eq!(
			builder.build_alter_user_checked(&alter_user_opt),
			Err(unsupported("MySQL user options", backend))
		);
		assert_eq!(
			builder.build_alter_user_checked(&alter_user_def),
			Err(unsupported("DEFAULT ROLE", backend))
		);
		assert_eq!(
			builder.build_rename_user_checked(&rename_user),
			Err(unsupported("RENAME USER", backend))
		);
		assert_eq!(
			builder.build_set_default_role_checked(&set_default_role),
			Err(unsupported("SET DEFAULT ROLE", backend))
		);
		assert_eq!(
			builder.build_set_role_checked(&set_role_default),
			Err(unsupported("SET ROLE ALL/DEFAULT", backend))
		);
	}
}

#[rstest]
#[should_panic(expected = "user@host grantees is not supported by the PostgreSQL backend")]
fn unchecked_build_grant_role_panics_on_unsupported_user_at_host() {
	// Arrange
	let pg = PostgresQueryBuilder::new();
	let stmt = GrantRoleStatement::new()
		.role("dev")
		.to(("alice", "localhost"));

	// Act
	let _ = pg.build_grant_role(&stmt);
}

#[rstest]
#[should_panic(expected = "ALTER ROLE is not supported by the MySQL backend")]
fn unchecked_build_alter_role_panics_on_mysql() {
	// Arrange
	let mysql = MySqlQueryBuilder::new();
	let stmt = Query::alter_role()
		.role("dev")
		.attribute(RoleAttribute::Login);

	// Act
	let _ = mysql.build_alter_role(&stmt);
}

#[rstest]
#[should_panic(
	expected = "invalid privilege statement: Object type Database cannot be schema-qualified"
)]
fn unchecked_build_grant_panics_on_invalid_qualification() {
	// Arrange
	let pg = PostgresQueryBuilder::new();
	let stmt = Query::grant()
		.privilege(Privilege::Create)
		.on_database(("ns", "mydb"))
		.to("app_user");

	// Act
	let _ = pg.build_grant(&stmt);
}

// =============================================================================
// Real PostgreSQL 16 TestContainers DCL execution (#6976)
// =============================================================================

#[rstest]
#[tokio::test]
async fn postgres_schema_qualified_dcl_and_role_membership_execute_end_to_end(
	#[future] postgres_ddl: (PgContainer, Arc<sqlx::PgPool>, u16, String),
) {
	// Arrange
	let (_container, pool, _port, _url) = postgres_ddl.await;
	let schema = unique_schema_name("dcl_s");
	let table = unique_table_name("items");
	let seq = unique_sequence_name("item_seq");
	let func = unique_function_name("item_fn");
	let parent_role = unique_table_name("parent_r");
	let member_role = unique_table_name("member_r");
	let builder = PostgresQueryBuilder::new();

	execute(&pool, &format!(r#"CREATE SCHEMA "{schema}""#)).await;
	execute(
		&pool,
		&format!(r#"CREATE TABLE "{schema}"."{table}" (id integer, label text, secret text)"#),
	)
	.await;
	execute(&pool, &format!(r#"CREATE SEQUENCE "{schema}"."{seq}""#)).await;
	execute(
		&pool,
		&format!(
			r#"CREATE FUNCTION "{schema}"."{func}"() RETURNS integer LANGUAGE sql AS 'SELECT 1'"#
		),
	)
	.await;

	let create_parent = Query::create_role().role(&parent_role);
	let create_member = Query::create_user().user(&member_role);
	let grant_schema = Query::grant()
		.privilege(Privilege::Usage)
		.on_schema(&schema)
		.to(&parent_role);
	let grant_table = Query::grant()
		.privilege(Privilege::Select)
		.privilege_on_columns(Privilege::Update, ["label"])
		.on_table((schema.as_str(), table.as_str()))
		.to(&parent_role);
	let grant_seq = Query::grant()
		.privilege(Privilege::Usage)
		.on_sequence((schema.as_str(), seq.as_str()))
		.to(&parent_role);
	let grant_fn = Query::grant()
		.privilege(Privilege::Execute)
		.on_function((schema.as_str(), func.as_str()))
		.to(&parent_role);
	let grant_membership = GrantRoleStatement::new()
		.role(&parent_role)
		.to(&member_role);

	// Act
	for sql in [
		builder.build_create_role_checked(&create_parent).unwrap().0,
		builder.build_create_user_checked(&create_member).unwrap().0,
		builder.build_grant_checked(&grant_schema).unwrap().0,
		builder.build_grant_checked(&grant_table).unwrap().0,
		builder.build_grant_checked(&grant_seq).unwrap().0,
		builder.build_grant_checked(&grant_fn).unwrap().0,
		builder
			.build_grant_role_checked(&grant_membership)
			.unwrap()
			.0,
	] {
		execute(&pool, &sql).await;
	}

	let qualified_table = format!(r#""{schema}"."{table}""#);
	let qualified_seq = format!(r#""{schema}"."{seq}""#);
	let qualified_fn = format!(r#""{schema}"."{func}"()"#);

	let member_has_select = table_privilege(&pool, &member_role, &qualified_table, "SELECT").await;
	let member_has_label_update =
		column_privilege(&pool, &member_role, &qualified_table, "label", "UPDATE").await;
	let member_has_secret_update =
		column_privilege(&pool, &member_role, &qualified_table, "secret", "UPDATE").await;
	let member_has_seq: bool = sqlx::query_scalar("SELECT has_sequence_privilege($1, $2, 'USAGE')")
		.bind(&member_role)
		.bind(&qualified_seq)
		.fetch_one(pool.as_ref())
		.await
		.unwrap();
	let member_has_fn: bool =
		sqlx::query_scalar("SELECT has_function_privilege($1, $2, 'EXECUTE')")
			.bind(&member_role)
			.bind(&qualified_fn)
			.fetch_one(pool.as_ref())
			.await
			.unwrap();
	let member_is_in_parent: bool = sqlx::query_scalar("SELECT pg_has_role($1, $2, 'MEMBER')")
		.bind(&member_role)
		.bind(&parent_role)
		.fetch_one(pool.as_ref())
		.await
		.unwrap();

	let revoke_table = Query::revoke()
		.privilege_on_columns(Privilege::Update, ["label"])
		.from_table((schema.as_str(), table.as_str()))
		.from(&parent_role);
	let revoke_membership = RevokeRoleStatement::new()
		.role(&parent_role)
		.from(&member_role);
	execute(
		&pool,
		&builder.build_revoke_checked(&revoke_table).unwrap().0,
	)
	.await;
	execute(
		&pool,
		&builder
			.build_revoke_role_checked(&revoke_membership)
			.unwrap()
			.0,
	)
	.await;

	let member_after_revoke_role: bool = sqlx::query_scalar("SELECT pg_has_role($1, $2, 'MEMBER')")
		.bind(&member_role)
		.bind(&parent_role)
		.fetch_one(pool.as_ref())
		.await
		.unwrap();
	let parent_label_after_revoke =
		column_privilege(&pool, &parent_role, &qualified_table, "label", "UPDATE").await;

	// Clean up before assertions so teardown always leaves the container clean
	execute(&pool, &format!(r#"DROP SCHEMA "{schema}" CASCADE"#)).await;
	let drop_roles = Query::drop_role()
		.role(&member_role)
		.role(&parent_role)
		.if_exists(true);
	execute(
		&pool,
		&builder.build_drop_role_checked(&drop_roles).unwrap().0,
	)
	.await;

	// Assert
	assert!(member_has_select);
	assert!(member_has_label_update);
	assert!(!member_has_secret_update);
	assert!(member_has_seq);
	assert!(member_has_fn);
	assert!(member_is_in_parent);
	assert!(!member_after_revoke_role);
	assert!(!parent_label_after_revoke);
}

// =============================================================================
// Real MySQL 8.0 TestContainers DCL execution (#6976)
// =============================================================================

async fn execute_mysql_raw(pool: &sqlx::MySqlPool, sql: &str) {
	sqlx::raw_sql(sql)
		.execute(pool)
		.await
		.unwrap_or_else(|error| panic!("failed to execute MySQL `{sql}`: {error}"));
}

#[rstest]
#[tokio::test]
async fn mysql_checked_dcl_lifecycle_executes_end_to_end(
	#[future] mysql_ddl: (MySqlContainer, Arc<sqlx::MySqlPool>, u16, String),
) {
	// Arrange
	let (_container, pool, _port, _url) = mysql_ddl.await;
	let suffix = uuid::Uuid::now_v7().as_simple().to_string();
	let short = &suffix[..12];
	let db_name = unique_database_name("dcldb");
	let tbl_name = format!("items_{short}");
	let role_name = format!("app_r_{short}");
	let user_main = format!("u_m_{short}");
	let user_old = format!("u_o_{short}");
	let user_new = format!("u_n_{short}");
	let builder = MySqlQueryBuilder::new();

	execute_mysql_raw(&pool, &format!("CREATE DATABASE `{db_name}`")).await;
	execute_mysql_raw(
		&pool,
		&format!("CREATE TABLE `{db_name}`.`{tbl_name}` (id INT PRIMARY KEY, label VARCHAR(64), secret VARCHAR(64))"),
	)
	.await;

	let create_role = Query::create_role().role(&role_name).if_not_exists(true);
	let create_user_main = Query::create_user()
		.user(&user_main)
		.if_not_exists(true)
		.option(UserOption::Comment("it's main user".to_string()));
	let create_user_old = Query::create_user()
		.user((user_old.as_str(), "localhost"))
		.if_not_exists(true);
	let grant_db = Query::grant()
		.privilege(Privilege::Select)
		.privilege(Privilege::Insert)
		.on_database(&db_name)
		.to(&role_name);
	let grant_tbl = Query::grant()
		.privilege(Privilege::Select)
		.privilege_on_columns(Privilege::Update, ["label"])
		.on_table((db_name.as_str(), tbl_name.as_str()))
		.grantee(Grantee::user(&user_main, "%"));
	let grant_role = GrantRoleStatement::new()
		.role(&role_name)
		.to((user_main.as_str(), "%"));
	let set_default_role = Query::set_default_role()
		.roles(DefaultRoleSpec::RoleList(vec![role_name.clone()]))
		.user((user_main.as_str(), "%"));
	let rename_user = Query::rename_user().rename(
		(user_old.as_str(), "localhost"),
		(user_new.as_str(), "localhost"),
	);

	// Act
	for sql in [
		builder.build_create_role_checked(&create_role).unwrap().0,
		builder
			.build_create_user_checked(&create_user_main)
			.unwrap()
			.0,
		builder
			.build_create_user_checked(&create_user_old)
			.unwrap()
			.0,
		builder.build_grant_checked(&grant_db).unwrap().0,
		builder.build_grant_checked(&grant_tbl).unwrap().0,
		builder.build_grant_role_checked(&grant_role).unwrap().0,
		builder
			.build_set_default_role_checked(&set_default_role)
			.unwrap()
			.0,
		builder.build_rename_user_checked(&rename_user).unwrap().0,
	] {
		execute_mysql_raw(&pool, &sql).await;
	}

	let role_grants: Vec<String> = sqlx::query_scalar(&format!("SHOW GRANTS FOR `{role_name}`"))
		.fetch_all(pool.as_ref())
		.await
		.unwrap();
	let user_grants: Vec<String> =
		sqlx::query_scalar(&format!("SHOW GRANTS FOR '{user_main}'@'%'"))
			.fetch_all(pool.as_ref())
			.await
			.unwrap();
	let default_role_count: i64 = sqlx::query_scalar(
		"SELECT COUNT(*) FROM mysql.default_roles \
		 WHERE USER = ? AND HOST = '%' AND DEFAULT_ROLE_USER = ?",
	)
	.bind(&user_main)
	.bind(&role_name)
	.fetch_one(pool.as_ref())
	.await
	.unwrap();
	let renamed_user_exists: i64 =
		sqlx::query_scalar("SELECT COUNT(*) FROM mysql.user WHERE User = ? AND Host = 'localhost'")
			.bind(&user_new)
			.fetch_one(pool.as_ref())
			.await
			.unwrap();
	let old_user_exists: i64 =
		sqlx::query_scalar("SELECT COUNT(*) FROM mysql.user WHERE User = ? AND Host = 'localhost'")
			.bind(&user_old)
			.fetch_one(pool.as_ref())
			.await
			.unwrap();

	let revoke_tbl = Query::revoke()
		.privilege_on_columns(Privilege::Update, ["label"])
		.from_table((db_name.as_str(), tbl_name.as_str()))
		.grantee(Grantee::user(&user_main, "%"));
	let revoke_db = Query::revoke()
		.privilege(Privilege::Insert)
		.from_database(&db_name)
		.from(&role_name);
	let revoke_role = RevokeRoleStatement::new()
		.role(&role_name)
		.from((user_main.as_str(), "%"));
	let drop_users = Query::drop_user()
		.user((user_main.as_str(), "%"))
		.user((user_new.as_str(), "localhost"))
		.if_exists(true);
	let drop_roles = Query::drop_role().role(&role_name).if_exists(true);

	for sql in [
		builder.build_revoke_checked(&revoke_tbl).unwrap().0,
		builder.build_revoke_checked(&revoke_db).unwrap().0,
		builder.build_revoke_role_checked(&revoke_role).unwrap().0,
	] {
		execute_mysql_raw(&pool, &sql).await;
	}
	let role_grants_after_revoke: Vec<String> =
		sqlx::query_scalar(&format!("SHOW GRANTS FOR `{role_name}`"))
			.fetch_all(pool.as_ref())
			.await
			.unwrap();

	// Clean up created users, roles, and database
	execute_mysql_raw(
		&pool,
		&builder.build_drop_user_checked(&drop_users).unwrap().0,
	)
	.await;
	execute_mysql_raw(
		&pool,
		&builder.build_drop_role_checked(&drop_roles).unwrap().0,
	)
	.await;

	// Verify backslash+quote account escaping, routine ALL PRIVILEGES, and anonymous account
	let bs_user = format!(r"u_bs\'_{short}");
	let fn_name = format!("fn_{short}");
	let anon_host = format!(
		"198.51.100.{}",
		u8::from_str_radix(&short[..2], 16).unwrap_or(1)
	);
	execute_mysql_raw(
		&pool,
		&format!("CREATE FUNCTION `{db_name}`.`{fn_name}`() RETURNS INT DETERMINISTIC RETURN 1"),
	)
	.await;

	let create_bs_user = Query::create_user()
		.user((bs_user.as_str(), "localhost"))
		.option(UserOption::Comment(r"bs\'comment".to_string()));
	let grant_fn_all = Query::grant()
		.privilege(Privilege::All)
		.on_function((db_name.as_str(), fn_name.as_str()))
		.grantee(Grantee::user(bs_user.as_str(), "localhost"));
	let revoke_fn_all = Query::revoke()
		.privilege(Privilege::All)
		.from_function((db_name.as_str(), fn_name.as_str()))
		.grantee(Grantee::user(bs_user.as_str(), "localhost"));
	let create_anon = Query::create_user().user(("", anon_host.as_str()));
	let drop_extra = Query::drop_user()
		.user((bs_user.as_str(), "localhost"))
		.user(("", anon_host.as_str()));

	execute_mysql_raw(
		&pool,
		&builder
			.build_create_user_checked(&create_bs_user)
			.unwrap()
			.0,
	)
	.await;
	execute_mysql_raw(
		&pool,
		&builder.build_grant_checked(&grant_fn_all).unwrap().0,
	)
	.await;
	let bs_user_count: i64 =
		sqlx::query_scalar("SELECT COUNT(*) FROM mysql.user WHERE User = ? AND Host = 'localhost'")
			.bind(&bs_user)
			.fetch_one(pool.as_ref())
			.await
			.unwrap();
	execute_mysql_raw(
		&pool,
		&builder.build_revoke_checked(&revoke_fn_all).unwrap().0,
	)
	.await;
	execute_mysql_raw(
		&pool,
		&builder.build_create_user_checked(&create_anon).unwrap().0,
	)
	.await;
	let anon_user_count: i64 =
		sqlx::query_scalar("SELECT COUNT(*) FROM mysql.user WHERE User = '' AND Host = ?")
			.bind(&anon_host)
			.fetch_one(pool.as_ref())
			.await
			.unwrap();
	execute_mysql_raw(
		&pool,
		&builder.build_drop_user_checked(&drop_extra).unwrap().0,
	)
	.await;
	assert_eq!(bs_user_count, 1);
	assert_eq!(anon_user_count, 1);

	execute_mysql_raw(&pool, &format!("DROP DATABASE `{db_name}`")).await;

	// Assert
	let escaped_db_name = db_name.replace('_', r"\_");
	assert_eq!(
		role_grants,
		vec![
			format!("GRANT USAGE ON *.* TO `{role_name}`@`%`"),
			format!("GRANT SELECT, INSERT ON `{escaped_db_name}`.* TO `{role_name}`@`%`"),
		]
	);
	assert_eq!(
		user_grants,
		vec![
			format!("GRANT USAGE ON *.* TO `{user_main}`@`%`"),
			format!(
				"GRANT SELECT, UPDATE (`label`) ON `{db_name}`.`{tbl_name}` TO `{user_main}`@`%`"
			),
			format!("GRANT `{role_name}`@`%` TO `{user_main}`@`%`"),
		]
	);
	assert_eq!(default_role_count, 1);
	assert_eq!(renamed_user_exists, 1);
	assert_eq!(old_user_exists, 0);
	assert_eq!(
		role_grants_after_revoke,
		vec![
			format!("GRANT USAGE ON *.* TO `{role_name}`@`%`"),
			format!("GRANT SELECT ON `{escaped_db_name}`.* TO `{role_name}`@`%`"),
		]
	);
}

#[rstest]
fn database_wildcard_patterns_validate_object_type_and_backend_support() {
	// Arrange
	let grant_pat = Query::grant()
		.privilege(Privilege::All)
		.on_database_pattern("tenant_%")
		.to("app_role");
	let revoke_pat = Query::revoke()
		.privilege(Privilege::All)
		.from_database_pattern("tenant_%")
		.from("app_role");
	let invalid_table_pat = Query::grant()
		.privilege(Privilege::Select)
		.object_type(ObjectType::Table)
		.object(ObjectName::database_pattern("users_%"))
		.to("app_role");
	let blank_pat = Query::grant()
		.privilege(Privilege::Select)
		.on_database_pattern("   ")
		.to("app_role");

	// Act & Assert
	assert_eq!(
		PostgresQueryBuilder::new().build_grant_checked(&grant_pat),
		Err(unsupported("database wildcard patterns", "PostgreSQL"))
	);
	assert_eq!(
		PostgresQueryBuilder::new().build_revoke_checked(&revoke_pat),
		Err(unsupported("database wildcard patterns", "PostgreSQL"))
	);
	assert_eq!(
		CockroachDBQueryBuilder::new().build_grant_checked(&grant_pat),
		Err(unsupported("database wildcard patterns", "CockroachDB"))
	);
	assert_eq!(
		SqliteQueryBuilder::new().build_grant_checked(&grant_pat),
		Err(unsupported("GRANT and REVOKE", "SQLite"))
	);
	assert_eq!(
		MySqlQueryBuilder::new()
			.with_partial_revokes(true)
			.build_grant_checked(&grant_pat),
		Err(unsupported(
			"database wildcard patterns with partial_revokes enabled",
			"MySQL"
		))
	);
	assert_eq!(
		MySqlQueryBuilder::new().build_grant_checked(&invalid_table_pat),
		Err(invalid(
			"Object type Table does not support database wildcard patterns"
		))
	);
	assert_eq!(
		MySqlQueryBuilder::new().build_grant_checked(&blank_pat),
		Err(invalid(
			"Database pattern cannot be empty or whitespace only"
		))
	);
}

#[rstest]
#[tokio::test]
async fn mysql_literal_database_grant_does_not_leak_across_underscore_tenants(
	#[future] mysql_ddl: (MySqlContainer, Arc<sqlx::MySqlPool>, u16, String),
) {
	// Arrange
	let (_container, pool, port, _url) = mysql_ddl.await;
	let suffix = uuid::Uuid::now_v7().as_simple().to_string();
	let short = &suffix[..10];
	let db_tenant_1 = format!("tenant_1_{short}");
	let db_other = format!("tenantA1_{short}");
	let literal_user = format!("u_lit_{short}");
	let pattern_user = format!("u_pat_{short}");
	let comment_default_user = format!("u_cd_{short}");
	let comment_nobs_user = format!("u_cn_{short}");
	let attr_default_user = format!("u_ad_{short}");
	let attr_nobs_user = format!("u_an_{short}");
	let builder = MySqlQueryBuilder::new();
	let no_bs_builder = MySqlQueryBuilder::new().with_no_backslash_escapes(true);

	execute_mysql_raw(&pool, &format!("CREATE DATABASE `{db_tenant_1}`")).await;
	execute_mysql_raw(&pool, &format!("CREATE DATABASE `{db_other}`")).await;
	execute_mysql_raw(
		&pool,
		&format!("CREATE TABLE `{db_tenant_1}`.`items` (id INT PRIMARY KEY)"),
	)
	.await;
	execute_mysql_raw(
		&pool,
		&format!("INSERT INTO `{db_tenant_1}`.`items` VALUES (42)"),
	)
	.await;
	execute_mysql_raw(
		&pool,
		&format!("CREATE TABLE `{db_other}`.`secret` (id INT PRIMARY KEY)"),
	)
	.await;
	execute_mysql_raw(
		&pool,
		&format!("INSERT INTO `{db_other}`.`secret` VALUES (999)"),
	)
	.await;

	for u in [&literal_user, &pattern_user] {
		let create_u = Query::create_user().user((u.as_str(), "%"));
		execute_mysql_raw(
			&pool,
			&builder.build_create_user_checked(&create_u).unwrap().0,
		)
		.await;
	}

	// Literal `.on_database` grant vs explicit `.on_database_pattern` wildcard grant
	let grant_literal = Query::grant()
		.privilege(Privilege::Select)
		.on_database(&db_tenant_1)
		.grantee(Grantee::user(literal_user.as_str(), "%"));
	let wildcard_pattern = format!("tenant_%_{short}");
	let grant_pattern = Query::grant()
		.privilege(Privilege::Select)
		.on_database_pattern(&wildcard_pattern)
		.grantee(Grantee::user(pattern_user.as_str(), "%"));
	execute_mysql_raw(
		&pool,
		&builder.build_grant_checked(&grant_literal).unwrap().0,
	)
	.await;
	execute_mysql_raw(
		&pool,
		&builder.build_grant_checked(&grant_pattern).unwrap().0,
	)
	.await;

	// Act 1: verify literal user is isolated to `tenant_1_<short>`, while pattern user matches both
	let literal_pool = sqlx::mysql::MySqlPoolOptions::new()
		.max_connections(1)
		.connect(&format!(
			"mysql://{literal_user}@localhost:{port}/{db_tenant_1}"
		))
		.await
		.expect("literal tenant user should connect to its own database");
	let own_val: i32 = sqlx::query_scalar(&format!("SELECT id FROM `{db_tenant_1}`.`items`"))
		.fetch_one(&literal_pool)
		.await
		.expect("literal tenant user should read its own database");
	let cross_tenant_read: Result<i32, sqlx::Error> =
		sqlx::query_scalar(&format!("SELECT id FROM `{db_other}`.`secret`"))
			.fetch_one(&literal_pool)
			.await;
	literal_pool.close().await;

	let pattern_pool = sqlx::mysql::MySqlPoolOptions::new()
		.max_connections(1)
		.connect(&format!(
			"mysql://{pattern_user}@localhost:{port}/{db_tenant_1}"
		))
		.await
		.expect("pattern user should connect");
	let pattern_other_val: i32 =
		sqlx::query_scalar(&format!("SELECT id FROM `{db_other}`.`secret`"))
			.fetch_one(&pattern_pool)
			.await
			.expect("wildcard database pattern user should read matching sibling database");
	pattern_pool.close().await;

	let revoke_pattern = Query::revoke()
		.privilege(Privilege::Select)
		.from_database_pattern(&wildcard_pattern)
		.grantee(Grantee::user(pattern_user.as_str(), "%"));
	execute_mysql_raw(
		&pool,
		&builder.build_revoke_checked(&revoke_pattern).unwrap().0,
	)
	.await;

	// Act 2: verify `UserOption::Comment` and `UserOption::Attribute` store identical values
	// under default `sql_mode = ''` and `sql_mode = 'NO_BACKSLASH_ESCAPES'`
	let raw_comment = r"c:\dir\'q";
	let raw_attr = r#"{"note":"line1\nline2","path":"a\\b","quote":"'"}"#;
	let create_comment_default = Query::create_user()
		.user((comment_default_user.as_str(), "localhost"))
		.option(UserOption::Comment(raw_comment.to_string()));
	let create_comment_nobs = Query::create_user()
		.user((comment_nobs_user.as_str(), "localhost"))
		.option(UserOption::Comment(raw_comment.to_string()));
	let create_attr_default = Query::create_user()
		.user((attr_default_user.as_str(), "localhost"))
		.option(UserOption::Attribute(raw_attr.to_string()));
	let create_attr_nobs = Query::create_user()
		.user((attr_nobs_user.as_str(), "localhost"))
		.option(UserOption::Attribute(raw_attr.to_string()));

	let mut conn = pool.acquire().await.unwrap();
	sqlx::raw_sql("SET SESSION sql_mode = ''")
		.execute(&mut *conn)
		.await
		.unwrap();
	sqlx::raw_sql(
		&builder
			.build_create_user_checked(&create_comment_default)
			.unwrap()
			.0,
	)
	.execute(&mut *conn)
	.await
	.unwrap();
	sqlx::raw_sql(
		&builder
			.build_create_user_checked(&create_attr_default)
			.unwrap()
			.0,
	)
	.execute(&mut *conn)
	.await
	.unwrap();

	sqlx::raw_sql("SET SESSION sql_mode = 'NO_BACKSLASH_ESCAPES'")
		.execute(&mut *conn)
		.await
		.unwrap();
	sqlx::raw_sql(
		&no_bs_builder
			.build_create_user_checked(&create_comment_nobs)
			.unwrap()
			.0,
	)
	.execute(&mut *conn)
	.await
	.unwrap();
	sqlx::raw_sql(
		&no_bs_builder
			.build_create_user_checked(&create_attr_nobs)
			.unwrap()
			.0,
	)
	.execute(&mut *conn)
	.await
	.unwrap();
	sqlx::raw_sql("SET SESSION sql_mode = DEFAULT")
		.execute(&mut *conn)
		.await
		.unwrap();
	drop(conn);

	let stored_comment_default: Vec<u8> = sqlx::query_scalar(
		"SELECT JSON_UNQUOTE(JSON_EXTRACT(ATTRIBUTE, '$.comment')) \
		 FROM information_schema.USER_ATTRIBUTES WHERE USER = ? AND HOST = 'localhost'",
	)
	.bind(&comment_default_user)
	.fetch_one(pool.as_ref())
	.await
	.unwrap();
	let stored_comment_nobs: Vec<u8> = sqlx::query_scalar(
		"SELECT JSON_UNQUOTE(JSON_EXTRACT(ATTRIBUTE, '$.comment')) \
		 FROM information_schema.USER_ATTRIBUTES WHERE USER = ? AND HOST = 'localhost'",
	)
	.bind(&comment_nobs_user)
	.fetch_one(pool.as_ref())
	.await
	.unwrap();
	let stored_attr_default: (Vec<u8>, Vec<u8>, Vec<u8>) = sqlx::query_as(
		"SELECT \
		   JSON_UNQUOTE(JSON_EXTRACT(ATTRIBUTE, '$.note')), \
		   JSON_UNQUOTE(JSON_EXTRACT(ATTRIBUTE, '$.path')), \
		   JSON_UNQUOTE(JSON_EXTRACT(ATTRIBUTE, '$.quote')) \
		 FROM information_schema.USER_ATTRIBUTES WHERE USER = ? AND HOST = 'localhost'",
	)
	.bind(&attr_default_user)
	.fetch_one(pool.as_ref())
	.await
	.unwrap();
	let stored_attr_nobs: (Vec<u8>, Vec<u8>, Vec<u8>) = sqlx::query_as(
		"SELECT \
		   JSON_UNQUOTE(JSON_EXTRACT(ATTRIBUTE, '$.note')), \
		   JSON_UNQUOTE(JSON_EXTRACT(ATTRIBUTE, '$.path')), \
		   JSON_UNQUOTE(JSON_EXTRACT(ATTRIBUTE, '$.quote')) \
		 FROM information_schema.USER_ATTRIBUTES WHERE USER = ? AND HOST = 'localhost'",
	)
	.bind(&attr_nobs_user)
	.fetch_one(pool.as_ref())
	.await
	.unwrap();
	let stored_comment_default = String::from_utf8(stored_comment_default).unwrap();
	let stored_comment_nobs = String::from_utf8(stored_comment_nobs).unwrap();
	let decode_triple = |(a, b, c): (Vec<u8>, Vec<u8>, Vec<u8>)| {
		(
			String::from_utf8(a).unwrap(),
			String::from_utf8(b).unwrap(),
			String::from_utf8(c).unwrap(),
		)
	};
	let stored_attr_default = decode_triple(stored_attr_default);
	let stored_attr_nobs = decode_triple(stored_attr_nobs);

	// Cleanup before assertions
	let drop_all = Query::drop_user()
		.user((literal_user.as_str(), "%"))
		.user((pattern_user.as_str(), "%"))
		.user((comment_default_user.as_str(), "localhost"))
		.user((comment_nobs_user.as_str(), "localhost"))
		.user((attr_default_user.as_str(), "localhost"))
		.user((attr_nobs_user.as_str(), "localhost"))
		.if_exists(true);
	execute_mysql_raw(
		&pool,
		&builder.build_drop_user_checked(&drop_all).unwrap().0,
	)
	.await;
	execute_mysql_raw(&pool, &format!("DROP DATABASE `{db_tenant_1}`")).await;
	execute_mysql_raw(&pool, &format!("DROP DATABASE `{db_other}`")).await;

	// Assert
	assert_eq!(own_val, 42);
	assert!(
		cross_tenant_read.is_err(),
		"granting `.on_database({db_tenant_1:?})` must NOT grant SELECT on sibling database `{db_other}`, got {cross_tenant_read:?}"
	);
	assert_eq!(pattern_other_val, 999);
	assert_eq!(stored_comment_default, raw_comment);
	assert_eq!(stored_comment_nobs, raw_comment);
	let expected_attr = (
		"line1\nline2".to_string(),
		r"a\b".to_string(),
		"'".to_string(),
	);
	assert_eq!(stored_attr_default, expected_attr);
	assert_eq!(stored_attr_nobs, expected_attr);
}
