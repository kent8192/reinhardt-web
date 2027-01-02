//! Privilege operations applied and rolled back on PostgreSQL 16.
//!
//! Each test checks the ownership check that keeps rollback exact: an
//! operation fails when the database is not in the state it expects, and a
//! rollback never removes a privilege that existed before the migration.
#![cfg(feature = "postgres")]
use reinhardt_db::{
	backends::DatabaseConnection,
	migrations::{
		DatabaseMigrationExecutor, DefaultPrivilegeTarget, DefaultPrivileges, Migration,
		ObjectPrivileges, Operation, PrivilegeEntry, PrivilegeGrantee, PrivilegeKind,
		PrivilegeOperation, PrivilegeTarget,
	},
};
use rstest::rstest;
use sqlx::PgPool;
use testcontainers::{ContainerAsync, ImageExt, runners::AsyncRunner};
use testcontainers_modules::postgres::Postgres;

struct PostgresFixture {
	_container: ContainerAsync<Postgres>,
	pool: PgPool,
	connection: DatabaseConnection,
}

/// Starts PostgreSQL with an `agents` table and an `app_server` role.
async fn postgres() -> PostgresFixture {
	let container = Postgres::default()
		.with_tag("16-alpine")
		.start()
		.await
		.expect("Docker PostgreSQL");
	let host = container.get_host().await.expect("container host");
	let port = container
		.get_host_port_ipv4(5432)
		.await
		.expect("PostgreSQL port");
	let url = format!("postgres://postgres:postgres@{host}:{port}/postgres");
	let pool = PgPool::connect(&url).await.expect("SQLx connection");
	let connection = DatabaseConnection::connect_postgres_with_pool_size(&url, Some(1))
		.await
		.expect("Reinhardt connection");
	for sql in [
		"CREATE TABLE agents (id integer, label text, secret text)",
		"CREATE ROLE app_server",
	] {
		execute(&pool, sql).await;
	}
	PostgresFixture {
		_container: container,
		pool,
		connection,
	}
}

async fn execute(pool: &PgPool, sql: &str) {
	sqlx::query(sql)
		.execute(pool)
		.await
		.unwrap_or_else(|error| panic!("failed to execute `{sql}`: {error}"));
}

async fn table_privilege(pool: &PgPool, role: &str, privilege: &str) -> bool {
	sqlx::query_scalar("SELECT has_table_privilege($1, 'agents', $2)")
		.bind(role)
		.bind(privilege)
		.fetch_one(pool)
		.await
		.unwrap()
}

async fn column_privilege(pool: &PgPool, role: &str, column: &str, privilege: &str) -> bool {
	sqlx::query_scalar("SELECT has_column_privilege($1, 'agents', $2, $3)")
		.bind(role)
		.bind(column)
		.bind(privilege)
		.fetch_one(pool)
		.await
		.unwrap()
}

fn migration(name: &str, operation: PrivilegeOperation) -> Migration {
	Migration::new(name, "agents").add_operation(Operation::from(Operation::privilege(operation)))
}

fn select_for(grantee: PrivilegeGrantee) -> ObjectPrivileges {
	ObjectPrivileges::new(
		PrivilegeTarget::table("agents"),
		vec![PrivilegeEntry::new(PrivilegeKind::Select)],
		vec![grantee],
	)
}

#[rstest]
#[tokio::test]
async fn grant_and_rollback_change_only_the_migration_privileges() {
	// Arrange
	let fixture = postgres().await;
	let grant = migration(
		"0001_privileges",
		PrivilegeOperation::from(PrivilegeOperation::grant(ObjectPrivileges::new(
			PrivilegeTarget::table("agents"),
			vec![
				PrivilegeEntry::new(PrivilegeKind::Select),
				PrivilegeEntry::new(PrivilegeKind::Update).with_columns(vec!["label"]),
			],
			vec![PrivilegeGrantee::role("app_server")],
		))),
	);
	let mut executor = DatabaseMigrationExecutor::new(fixture.connection.clone())
		.with_migration_history(vec![grant.clone()]);

	// Act
	executor
		.apply_migrations(std::slice::from_ref(&grant))
		.await
		.unwrap();
	let applied = (
		table_privilege(&fixture.pool, "app_server", "SELECT").await,
		column_privilege(&fixture.pool, "app_server", "label", "UPDATE").await,
		column_privilege(&fixture.pool, "app_server", "secret", "UPDATE").await,
	);
	executor.rollback_migrations(&[grant]).await.unwrap();
	let rolled_back = (
		table_privilege(&fixture.pool, "app_server", "SELECT").await,
		column_privilege(&fixture.pool, "app_server", "label", "UPDATE").await,
	);

	// Assert
	assert_eq!(applied, (true, true, false));
	assert_eq!(rolled_back, (false, false));
}

#[rstest]
#[tokio::test]
async fn grant_fails_when_the_grantee_already_holds_the_privilege_directly() {
	// Arrange
	let fixture = postgres().await;
	execute(&fixture.pool, "GRANT SELECT ON agents TO app_server").await;
	let grant = migration(
		"0001_privileges",
		PrivilegeOperation::from(PrivilegeOperation::grant(select_for(
			PrivilegeGrantee::role("app_server"),
		))),
	);
	let mut executor = DatabaseMigrationExecutor::new(fixture.connection.clone());

	// Act
	let error = executor
		.apply_migrations(&[grant])
		.await
		.expect_err("a pre-existing direct grant must stop the migration")
		.to_string();

	// Assert
	assert!(
		error.contains(r#"role "app_server" already holds SELECT on table "agents""#),
		"{error}"
	);
	assert!(table_privilege(&fixture.pool, "app_server", "SELECT").await);
}

#[rstest]
#[tokio::test]
async fn rollback_keeps_a_privilege_held_through_public() {
	// Arrange
	let fixture = postgres().await;
	execute(&fixture.pool, "GRANT SELECT ON agents TO PUBLIC").await;
	let grant = migration(
		"0001_privileges",
		PrivilegeOperation::from(PrivilegeOperation::grant(select_for(
			PrivilegeGrantee::role("app_server"),
		))),
	);
	let mut executor = DatabaseMigrationExecutor::new(fixture.connection.clone())
		.with_migration_history(vec![grant.clone()]);

	// Act
	executor
		.apply_migrations(std::slice::from_ref(&grant))
		.await
		.unwrap();
	executor.rollback_migrations(&[grant]).await.unwrap();
	let public_entries: i64 = sqlx::query_scalar(
		"SELECT count(*) FROM pg_class c, aclexplode(c.relacl) a \
		 WHERE c.oid = 'agents'::regclass AND a.grantee = 0 AND a.privilege_type = 'SELECT'",
	)
	.fetch_one(&fixture.pool)
	.await
	.unwrap();

	// Assert
	assert_eq!(public_entries, 1);
	assert!(table_privilege(&fixture.pool, "app_server", "SELECT").await);
}

#[rstest]
#[tokio::test]
async fn revoke_fails_when_the_grant_option_differs_from_the_recorded_one() {
	// Arrange
	let fixture = postgres().await;
	execute(
		&fixture.pool,
		"GRANT SELECT ON agents TO app_server WITH GRANT OPTION",
	)
	.await;
	let revoke = migration(
		"0001_privileges",
		PrivilegeOperation::from(PrivilegeOperation::revoke(select_for(
			PrivilegeGrantee::role("app_server"),
		))),
	);
	let mut executor = DatabaseMigrationExecutor::new(fixture.connection.clone());

	// Act
	let error = executor
		.apply_migrations(&[revoke])
		.await
		.expect_err("a revoke must not drop an unrecorded grant option")
		.to_string();

	// Assert
	assert!(
		error.contains(
			r#"role "app_server" does not hold SELECT on table "agents" without grant option"#
		),
		"{error}"
	);
	assert!(table_privilege(&fixture.pool, "app_server", "SELECT WITH GRANT OPTION").await);
}

#[rstest]
#[tokio::test]
async fn grant_option_revoke_and_rollback_restore_the_option() {
	// Arrange
	let fixture = postgres().await;
	execute(
		&fixture.pool,
		"GRANT SELECT ON agents TO app_server WITH GRANT OPTION",
	)
	.await;
	let revoke = migration(
		"0001_privileges",
		PrivilegeOperation::from(PrivilegeOperation::revoke(
			select_for(PrivilegeGrantee::role("app_server"))
				.with_grant_option(true)
				.with_option_only(true),
		)),
	);
	let mut executor = DatabaseMigrationExecutor::new(fixture.connection.clone())
		.with_migration_history(vec![revoke.clone()]);

	// Act
	executor
		.apply_migrations(std::slice::from_ref(&revoke))
		.await
		.unwrap();
	let applied = (
		table_privilege(&fixture.pool, "app_server", "SELECT").await,
		table_privilege(&fixture.pool, "app_server", "SELECT WITH GRANT OPTION").await,
	);
	executor.rollback_migrations(&[revoke]).await.unwrap();
	let rolled_back =
		table_privilege(&fixture.pool, "app_server", "SELECT WITH GRANT OPTION").await;

	// Assert
	assert_eq!(applied, (true, false));
	assert!(rolled_back);
}

#[rstest]
#[tokio::test]
async fn table_revoke_fails_when_it_would_also_remove_column_privileges() {
	// Arrange
	let fixture = postgres().await;
	execute(&fixture.pool, "GRANT SELECT ON agents TO app_server").await;
	execute(
		&fixture.pool,
		"GRANT SELECT (label) ON agents TO app_server",
	)
	.await;
	let revoke = migration(
		"0001_privileges",
		PrivilegeOperation::from(PrivilegeOperation::revoke(select_for(
			PrivilegeGrantee::role("app_server"),
		))),
	);
	let mut executor = DatabaseMigrationExecutor::new(fixture.connection.clone());

	// Act
	let error = executor
		.apply_migrations(&[revoke])
		.await
		.expect_err("the column privilege could not be restored by rollback")
		.to_string();

	// Assert
	assert!(
		error.contains(
			r#"role "app_server" holds column SELECT privileges on table "agents", which revoking the table privilege would also remove"#
		),
		"{error}"
	);
	assert!(column_privilege(&fixture.pool, "app_server", "label", "SELECT").await);
}

#[rstest]
#[tokio::test]
async fn default_privileges_apply_roll_back_and_refuse_existing_defaults() {
	// Arrange
	let fixture = postgres().await;
	execute(&fixture.pool, "CREATE ROLE app_owner").await;
	execute(&fixture.pool, "CREATE ROLE app_reader").await;
	let defaults = DefaultPrivileges::new(
		vec!["app_owner"],
		DefaultPrivilegeTarget::Tables,
		vec![PrivilegeKind::Select],
		vec![PrivilegeGrantee::role("app_reader")],
	)
	.with_schemas(vec!["public"]);
	let grant = migration(
		"0001_privileges",
		PrivilegeOperation::from(PrivilegeOperation::grant_default(defaults.clone())),
	);
	let repeated = migration(
		"0002_privileges",
		PrivilegeOperation::from(PrivilegeOperation::grant_default(defaults)),
	);
	let mut executor = DatabaseMigrationExecutor::new(fixture.connection.clone())
		.with_migration_history(vec![grant.clone()]);
	let default_acl = "SELECT array_to_string(d.defaclacl, ',') FROM pg_default_acl d \
		JOIN pg_roles r ON r.oid = d.defaclrole \
		WHERE r.rolname = 'app_owner' AND d.defaclobjtype = 'r'";

	// Act
	executor
		.apply_migrations(std::slice::from_ref(&grant))
		.await
		.unwrap();
	let applied: Option<String> = sqlx::query_scalar(default_acl)
		.fetch_optional(&fixture.pool)
		.await
		.unwrap();
	executor.rollback_migrations(&[grant]).await.unwrap();
	let rolled_back: Option<String> = sqlx::query_scalar(default_acl)
		.fetch_optional(&fixture.pool)
		.await
		.unwrap();
	execute(
		&fixture.pool,
		"ALTER DEFAULT PRIVILEGES FOR ROLE app_owner IN SCHEMA public GRANT SELECT ON TABLES TO app_reader",
	)
	.await;
	let error = executor
		.apply_migrations(&[repeated])
		.await
		.expect_err("existing default privileges must stop the migration")
		.to_string();

	// Assert
	assert_eq!(applied.as_deref(), Some("app_reader=r/app_owner"));
	assert_eq!(rolled_back, None);
	assert!(
		error.contains(
			r#"role "app_reader" already holds SELECT on default privileges of role "app_owner" on tables in schema "public""#
		),
		"{error}"
	);
}

#[rstest]
#[tokio::test]
async fn table_grant_fails_when_owner_column_privilege_already_exists() {
	// Arrange
	let fixture = postgres().await;
	execute(
		&fixture.pool,
		"GRANT SELECT (label) ON agents TO app_server",
	)
	.await;
	let grant = migration(
		"0001_privileges",
		PrivilegeOperation::from(PrivilegeOperation::grant(select_for(
			PrivilegeGrantee::role("app_server"),
		))),
	);
	let mut executor = DatabaseMigrationExecutor::new(fixture.connection.clone());

	// Act
	let error = executor
		.apply_migrations(&[grant])
		.await
		.expect_err("rolling back the table grant would also remove the column privilege")
		.to_string();

	// Assert
	assert!(
		error.contains(
			r#"role "app_server" holds column SELECT privileges on table "agents", which rolling back the table grant would also remove"#
		),
		"{error}"
	);
	assert!(!table_privilege(&fixture.pool, "app_server", "SELECT").await);
	assert!(column_privilege(&fixture.pool, "app_server", "label", "SELECT").await);
}

#[rstest]
#[tokio::test]
async fn member_of_owner_with_direct_grant_option_uses_owner_as_grantor() {
	// Arrange: non-superuser `migrator` inherits `app_owner` and also holds
	// SELECT WITH GRANT OPTION directly on `agents`.
	let fixture = postgres().await;
	let host = fixture._container.get_host().await.expect("container host");
	let port = fixture
		._container
		.get_host_port_ipv4(5432)
		.await
		.expect("PostgreSQL port");
	for sql in [
		"CREATE ROLE app_owner",
		"CREATE ROLE migrator LOGIN PASSWORD 'migrator'",
		"GRANT app_owner TO migrator",
		"ALTER TABLE agents OWNER TO app_owner",
		"GRANT SELECT ON agents TO migrator WITH GRANT OPTION",
		"GRANT USAGE, CREATE ON SCHEMA public TO migrator",
	] {
		execute(&fixture.pool, sql).await;
	}
	let migrator_url = format!("postgres://migrator:migrator@{host}:{port}/postgres");
	let migrator_conn = DatabaseConnection::connect_postgres_with_pool_size(&migrator_url, Some(1))
		.await
		.expect("connect as migrator");
	let grant = migration(
		"0001_privileges",
		PrivilegeOperation::from(PrivilegeOperation::grant(select_for(
			PrivilegeGrantee::role("app_server"),
		))),
	);
	let mut executor = DatabaseMigrationExecutor::new(migrator_conn);

	// Act: apply and immediately roll back as `migrator`.
	executor
		.apply_migrations(std::slice::from_ref(&grant))
		.await
		.unwrap();
	let granted_by_owner: bool = sqlx::query_scalar(
		"SELECT EXISTS (SELECT 1 FROM pg_class c, aclexplode(c.relacl) a \
		 JOIN pg_roles g ON g.oid = a.grantor JOIN pg_roles r ON r.oid = a.grantee \
		 WHERE c.relname = 'agents' AND g.rolname = 'app_owner' AND r.rolname = 'app_server' AND a.privilege_type = 'SELECT')",
	)
	.fetch_one(&fixture.pool)
	.await
	.unwrap();
	executor.rollback_migrations(&[grant]).await.unwrap();
	let still_held = table_privilege(&fixture.pool, "app_server", "SELECT").await;

	// Assert
	assert!(granted_by_owner);
	assert!(!still_held);
}
