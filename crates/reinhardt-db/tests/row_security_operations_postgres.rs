//! Row security migration operations applied to and rolled back from PostgreSQL.
//!
//! The migration executor runs every operation against a real server; the test
//! then reads `pg_policies` and `pg_class` back and checks that rolling the
//! migrations back restores the catalog.
#![cfg(feature = "postgres")]
use reinhardt_db::{
	backends::DatabaseConnection,
	migrations::{
		ColumnDefinition, DatabaseMigrationExecutor, FieldType, Migration, Operation,
		PolicyCommand, PolicyKind, PolicyRole, RowSecurityOperation, RowSecurityPolicy,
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
	PostgresFixture {
		_container: container,
		pool,
		connection,
	}
}

/// `pg_policies` columns: policyname, permissive, roles, cmd, qual, with_check.
type PolicyRow = (
	String,
	String,
	Vec<String>,
	String,
	Option<String>,
	Option<String>,
);

async fn policies(pool: &PgPool) -> Vec<PolicyRow> {
	sqlx::query_as(
		"SELECT policyname::text, permissive, roles::text[], cmd, qual, with_check \
		 FROM pg_policies WHERE tablename = 'documents' ORDER BY policyname",
	)
	.fetch_all(pool)
	.await
	.unwrap()
}

async fn row_security_flags(pool: &PgPool) -> (bool, bool) {
	sqlx::query_as(
		"SELECT relrowsecurity, relforcerowsecurity FROM pg_class WHERE relname = 'documents'",
	)
	.fetch_one(pool)
	.await
	.unwrap()
}

async fn visible_rows(pool: &PgPool, role: &str) -> i64 {
	let mut connection = pool.acquire().await.unwrap();
	sqlx::query(&format!(r#"SET ROLE "{role}""#))
		.execute(&mut *connection)
		.await
		.unwrap();
	let rows = sqlx::query_scalar("SELECT count(*) FROM documents")
		.fetch_one(&mut *connection)
		.await
		.unwrap();
	sqlx::query("RESET ROLE")
		.execute(&mut *connection)
		.await
		.unwrap();
	rows
}

fn tenant_reads() -> RowSecurityPolicy {
	RowSecurityPolicy::new(
		"documents",
		"tenant_reads",
		PolicyKind::Permissive,
		PolicyCommand::Select,
		vec![PolicyRole::Public],
	)
	.with_using("tenant_id = 1")
}

fn tenant_writes(using: &str) -> RowSecurityPolicy {
	RowSecurityPolicy::new(
		"documents",
		"tenant_writes",
		PolicyKind::Restrictive,
		PolicyCommand::Update,
		vec![PolicyRole::role("app_writer")],
	)
	.with_using(using)
	.with_check("tenant_id > 0")
}

fn row(
	name: &str,
	permissive: &str,
	roles: &[&str],
	cmd: &str,
	qual: &str,
	with_check: Option<&str>,
) -> PolicyRow {
	(
		name.to_string(),
		permissive.to_string(),
		roles.iter().map(|role| role.to_string()).collect(),
		cmd.to_string(),
		Some(qual.to_string()),
		with_check.map(str::to_string),
	)
}

#[rstest]
#[tokio::test]
async fn migrations_apply_alter_and_roll_back_row_security() {
	// Arrange
	let fixture = postgres().await;
	for statement in [r#"CREATE ROLE "app_writer""#, r#"CREATE ROLE "app_reader""#] {
		sqlx::query(statement).execute(&fixture.pool).await.unwrap();
	}
	let table = Migration::new("0001_documents", "docs").add_operation(Operation::CreateTable {
		name: "documents".into(),
		columns: vec![
			ColumnDefinition::new("id", FieldType::Integer).with_not_null(true),
			ColumnDefinition::new("tenant_id", FieldType::Integer).with_not_null(true),
		],
		constraints: Vec::new(),
		without_rowid: None,
		interleave_in_parent: None,
		partition: None,
	});
	let secure = Migration::new("0002_row_security", "docs")
		.add_dependency("docs", "0001_documents")
		.add_operation(Operation::RowSecurity {
			operation: RowSecurityOperation::CreatePolicy {
				definition: tenant_reads(),
			},
		})
		.add_operation(Operation::RowSecurity {
			operation: RowSecurityOperation::CreatePolicy {
				definition: tenant_writes("tenant_id = 1"),
			},
		})
		.add_operation(Operation::RowSecurity {
			operation: RowSecurityOperation::SetTableRowSecurity {
				table: "documents".into(),
				enabled: Some(true),
				forced: Some(true),
			},
		});
	let widen = Migration::new("0003_widen_writes", "docs")
		.add_dependency("docs", "0002_row_security")
		.add_operation(Operation::RowSecurity {
			operation: RowSecurityOperation::AlterPolicy {
				old: tenant_writes("tenant_id = 1"),
				new: tenant_writes("tenant_id IN (1, 2)"),
			},
		});
	let mut executor = DatabaseMigrationExecutor::new(fixture.connection.clone())
		.with_migration_history(vec![table.clone(), secure.clone(), widen.clone()]);
	let reads = row(
		"tenant_reads",
		"PERMISSIVE",
		&["public"],
		"SELECT",
		"(tenant_id = 1)",
		None,
	);

	// Act
	executor
		.apply_migrations(&[table, secure.clone()])
		.await
		.unwrap();
	sqlx::query("INSERT INTO documents VALUES (1, 1), (2, 1), (3, 2)")
		.execute(&fixture.pool)
		.await
		.unwrap();
	sqlx::query("GRANT SELECT ON documents TO app_reader")
		.execute(&fixture.pool)
		.await
		.unwrap();
	let secured = (
		policies(&fixture.pool).await,
		row_security_flags(&fixture.pool).await,
	);
	let reader_rows = visible_rows(&fixture.pool, "app_reader").await;
	executor
		.apply_migrations(std::slice::from_ref(&widen))
		.await
		.unwrap();
	let widened = policies(&fixture.pool).await;
	executor.rollback_migrations(&[widen]).await.unwrap();
	let narrowed = policies(&fixture.pool).await;
	executor.rollback_migrations(&[secure]).await.unwrap();
	let removed = (
		policies(&fixture.pool).await,
		row_security_flags(&fixture.pool).await,
	);
	let reader_rows_after_rollback = visible_rows(&fixture.pool, "app_reader").await;

	// Assert
	let narrow_writes = row(
		"tenant_writes",
		"RESTRICTIVE",
		&["app_writer"],
		"UPDATE",
		"(tenant_id = 1)",
		Some("(tenant_id > 0)"),
	);
	assert_eq!(
		secured,
		(vec![reads.clone(), narrow_writes.clone()], (true, true))
	);
	assert_eq!(reader_rows, 2);
	assert_eq!(
		widened,
		vec![
			reads.clone(),
			row(
				"tenant_writes",
				"RESTRICTIVE",
				&["app_writer"],
				"UPDATE",
				"(tenant_id = ANY (ARRAY[1, 2]))",
				Some("(tenant_id > 0)"),
			),
		]
	);
	assert_eq!(narrowed, vec![reads, narrow_writes]);
	assert_eq!(removed, (Vec::new(), (false, false)));
	assert_eq!(reader_rows_after_rollback, 3);
}

#[rstest]
#[tokio::test]
async fn database_only_row_security_migration_is_rejected_without_mutating_catalog() {
	// Arrange
	let fixture = postgres().await;
	let table = Migration::new("0001_documents", "docs").add_operation(Operation::CreateTable {
		name: "documents".into(),
		columns: vec![
			ColumnDefinition::new("id", FieldType::Integer).with_not_null(true),
			ColumnDefinition::new("tenant_id", FieldType::Integer).with_not_null(true),
		],
		constraints: Vec::new(),
		without_rowid: None,
		interleave_in_parent: None,
		partition: None,
	});
	let mut db_only = Migration::new("0002_db_only_rls", "docs")
		.add_dependency("docs", "0001_documents")
		.add_operation(Operation::RowSecurity {
			operation: RowSecurityOperation::SetTableRowSecurity {
				table: "documents".into(),
				enabled: Some(true),
				forced: None,
			},
		});
	db_only.database_only = true;
	let mut executor = DatabaseMigrationExecutor::new(fixture.connection.clone())
		.with_migration_history(vec![table.clone(), db_only.clone()]);
	executor
		.apply_migrations(std::slice::from_ref(&table))
		.await
		.unwrap();

	// Act
	let error = executor
		.apply_migrations(std::slice::from_ref(&db_only))
		.await
		.expect_err("database_only row security must be rejected before DDL")
		.to_string();

	// Assert: catalog flags and migration history are untouched.
	assert!(error.contains("database_only"), "{error}");
	assert_eq!(row_security_flags(&fixture.pool).await, (false, false));
	let recorded: i64 = sqlx::query_scalar(
		"SELECT count(*) FROM reinhardt_migrations WHERE app = 'docs' AND name = '0002_db_only_rls'",
	)
	.fetch_one(&fixture.pool)
	.await
	.unwrap();
	assert_eq!(recorded, 0);
}

#[rstest]
#[tokio::test]
async fn privilege_and_row_security_round_trip_apply_and_roll_back_together() {
	use reinhardt_db::migrations::{
		FilesystemRepository, FilesystemSource, MigrationRenderOptions, MigrationSource,
		ObjectPrivileges, PrivilegeEntry, PrivilegeGrantee, PrivilegeKind, PrivilegeOperation,
		PrivilegeTarget,
	};
	use tempfile::TempDir;

	// Arrange
	let fixture = postgres().await;
	sqlx::query(r#"CREATE ROLE "app_reader""#)
		.execute(&fixture.pool)
		.await
		.unwrap();
	let table = Migration::new("0001_documents", "docs").add_operation(Operation::CreateTable {
		name: "documents".into(),
		columns: vec![
			ColumnDefinition::new("id", FieldType::Integer).with_not_null(true),
			ColumnDefinition::new("tenant_id", FieldType::Integer).with_not_null(true),
		],
		constraints: Vec::new(),
		without_rowid: None,
		interleave_in_parent: None,
		partition: None,
	});
	let combined = Migration::new("0002_grants_and_rls", "docs")
		.add_dependency("docs", "0001_documents")
		.add_operation(Operation::Privilege {
			operation: PrivilegeOperation::Grant {
				definition: ObjectPrivileges::new(
					PrivilegeTarget::table("documents"),
					vec![PrivilegeEntry::new(PrivilegeKind::Select)],
					vec![PrivilegeGrantee::role("app_reader")],
				),
			},
		})
		.add_operation(Operation::RowSecurity {
			operation: RowSecurityOperation::CreatePolicy {
				definition: tenant_reads(),
			},
		})
		.add_operation(Operation::RowSecurity {
			operation: RowSecurityOperation::SetTableRowSecurity {
				table: "documents".into(),
				enabled: Some(true),
				forced: None,
			},
		});

	// Round-trip the combined migration through generated Rust source and strict parser.
	let temp_dir = TempDir::new().unwrap();
	let repo = FilesystemRepository::new(temp_dir.path());
	let source = repo
		.render(
			&combined,
			MigrationRenderOptions {
				include_header: false,
			},
		)
		.unwrap();
	repo.create_new_source("docs", "0002_grants_and_rls", &source)
		.unwrap();
	let loaded = FilesystemSource::new(temp_dir.path())
		.all_migrations()
		.await
		.unwrap();
	let round_tripped = loaded
		.into_iter()
		.find(|m| m.name == "0002_grants_and_rls")
		.expect("combined migration reloaded from source");
	assert_eq!(round_tripped.operations, combined.operations);

	let mut executor = DatabaseMigrationExecutor::new(fixture.connection.clone())
		.with_migration_history(vec![table.clone(), round_tripped.clone()]);

	// Act
	executor
		.apply_migrations(&[table, round_tripped.clone()])
		.await
		.unwrap();
	sqlx::query("INSERT INTO documents VALUES (1, 1), (2, 2)")
		.execute(&fixture.pool)
		.await
		.unwrap();
	let during = (
		visible_rows(&fixture.pool, "app_reader").await,
		row_security_flags(&fixture.pool).await,
		policies(&fixture.pool).await.len(),
	);
	executor
		.rollback_migrations(&[round_tripped])
		.await
		.unwrap();
	let after_flags = row_security_flags(&fixture.pool).await;
	let after_policies = policies(&fixture.pool).await;
	let reader_still_has_select: bool =
		sqlx::query_scalar("SELECT has_table_privilege('app_reader', 'documents', 'SELECT')")
			.fetch_one(&fixture.pool)
			.await
			.unwrap();

	// Assert
	assert_eq!(during, (1, (true, false), 1));
	assert_eq!(after_flags, (false, false));
	assert!(after_policies.is_empty());
	assert!(!reader_still_has_select);
}
