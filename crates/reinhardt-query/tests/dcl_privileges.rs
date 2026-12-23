//! Column privilege and ALTER DEFAULT PRIVILEGES tests
//!
//! Rendering and checked-build tests run without a database. The PostgreSQL
//! tests apply the generated statements and read the result back from the
//! privilege functions and `pg_default_acl`.

use std::sync::Arc;

use rstest::rstest;

use reinhardt_query::QueryBuildError;
use reinhardt_query::prelude::*;

mod common;
use common::{PgContainer, postgres_ddl, unique_table_name};

fn invalid(reason: &str) -> QueryBuildError {
	QueryBuildError::InvalidPrivilegeStatement {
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
		.granted_by(Grantee::role("admin"));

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
	assert_eq!(
		result,
		Err(unsupported("REVOKE GRANT OPTION FOR", "MySQL"))
	);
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
	let grant_db = Query::grant()
		.privilege(Privilege::Create)
		.on_database("app_db")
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
		MySqlQueryBuilder::new().build_grant_checked(&grant_db),
		Err(unsupported("GRANT and REVOKE on this object type", "MySQL"))
	);
}

#[rstest]
fn mysql_rejects_postgres_only_privileges_and_routine_all() {
	// Arrange
	let truncate = Query::grant()
		.privilege(Privilege::Truncate)
		.on_table("agents")
		.to("app_server");
	let maintain = Query::revoke()
		.privilege(Privilege::Maintain)
		.from_table("agents")
		.from("app_server");
	let routine_all = Query::grant()
		.privilege(Privilege::All)
		.on_function("calc_score")
		.to("app_server");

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
		MySqlQueryBuilder::new().build_grant_checked(&routine_all),
		Err(unsupported("PostgreSQL-only privileges", "MySQL"))
	);
}

#[rstest]
fn checked_builders_reject_public_grant_option_blank_names_and_granted_by_public() {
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
	let granted_by_public = Query::grant()
		.privilege(Privilege::Select)
		.on_table("agents")
		.to("app_server")
		.granted_by(Grantee::Public);

	// Act & Assert
	let pg = PostgresQueryBuilder::new();
	assert!(matches!(
		pg.build_grant_checked(&public_grant_opt),
		Err(QueryBuildError::InvalidPrivilegeStatement { .. })
	));
	assert!(matches!(
		pg.build_alter_default_privileges_checked(&public_default_grant_opt),
		Err(QueryBuildError::InvalidPrivilegeStatement { .. })
	));
	assert!(matches!(
		pg.build_grant_checked(&blank_object),
		Err(QueryBuildError::InvalidPrivilegeStatement { .. })
	));
	assert!(matches!(
		pg.build_revoke_checked(&blank_grantee),
		Err(QueryBuildError::InvalidPrivilegeStatement { .. })
	));
	assert!(matches!(
		pg.build_grant_checked(&granted_by_public),
		Err(QueryBuildError::InvalidPrivilegeStatement { .. })
	));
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
