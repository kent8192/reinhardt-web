//! SQLite-backed `migrate` and `sqlmigrate` tests for migration files that
//! contain `RunRust`.
//!
//! Migration files are parsed, not compiled, so `RunRust` never executes. The
//! commands must refuse to apply, plan, or render it forward, still allow
//! `--fake`, and still roll back a migration that an earlier release recorded as
//! applied.

#![cfg(feature = "sqlite")]

use reinhardt_commands::{
	BaseCommand, CommandContext, MigrateCommand, MigrationVisibilityWriter, SqlMigrateCommand,
};
use reinhardt_db::backends::DatabaseConnection;
use reinhardt_db::migrations::DatabaseMigrationRecorder;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

const REJECTION: &str = "migration 'myapp.0001_seed' contains RunRust, which never executes \
	because migration files are parsed, not compiled; replace it with RunSQL or remove it, or \
	mark the migration as applied with `migrate --fake` if its change was applied by other means";

/// Write `myapp/0001_seed.rs`, whose only operation is `RunRust`.
fn arrange_run_rust_migration() -> (TempDir, PathBuf, String) {
	let tempdir = tempfile::tempdir().expect("create temporary migration project");
	let migrations_dir = tempdir.path().join("migrations");
	let app_dir = migrations_dir.join("myapp");
	std::fs::create_dir_all(&app_dir).expect("create migration app directory");
	std::fs::write(
		app_dir.join("0001_seed.rs"),
		"use reinhardt::db::migrations::prelude::*;\n\
		 pub(super) fn migration() -> Migration {\n\
		 \tMigration {\n\
		 \t\tapp_label: \"myapp\".to_string(),\n\
		 \t\tname: \"0001_seed\".to_string(),\n\
		 \t\toperations: vec![Operation::RunRust {\n\
		 \t\t\tcode: \"seed_items(&conn).await?;\".to_string(),\n\
		 \t\t\treverse_code: None,\n\
		 \t\t}],\n\
		 \t\tdependencies: vec![],\n\
		 \t\tatomic: true,\n\
		 \t\treplaces: vec![],\n\
		 \t\tinitial: None,\n\
		 \t\tstate_only: false,\n\
		 \t\tdatabase_only: false,\n\
		 \t\tswappable_dependencies: vec![],\n\
		 \t\toptional_dependencies: vec![],\n\
		 \t}\n\
		 }\n",
	)
	.expect("write migration file");
	let database_url = format!(
		"sqlite:{}",
		tempdir.path().join("migrations.sqlite3").display()
	);
	(tempdir, migrations_dir, database_url)
}

fn migration_context(
	migrations_dir: &Path,
	database_url: &str,
	target: Option<&str>,
	plan: bool,
	fake: bool,
) -> CommandContext {
	let mut ctx = CommandContext::default();
	if let Some(target) = target {
		ctx.add_arg("myapp".to_string());
		ctx.add_arg(target.to_string());
	}
	ctx.set_option("database".to_string(), database_url.to_string());
	ctx.set_option(
		"migrations-dir".to_string(),
		migrations_dir.to_string_lossy().into_owned(),
	);
	if plan {
		ctx.set_option("plan".to_string(), "true".to_string());
	}
	if fake {
		ctx.set_option("fake".to_string(), "true".to_string());
	}
	ctx
}

async fn recorder(database_url: &str) -> DatabaseMigrationRecorder {
	let connection = DatabaseConnection::connect_sqlite(database_url)
		.await
		.expect("connect SQLite database");
	DatabaseMigrationRecorder::new(connection)
}

async fn applied_names(database_url: &str) -> Vec<String> {
	recorder(database_url)
		.await
		.get_applied_migrations()
		.await
		.expect("query applied migrations")
		.into_iter()
		.filter(|record| record.app == "myapp")
		.map(|record| record.name)
		.collect()
}

#[tokio::test]
async fn apply_rejects_run_rust_without_recording_it() {
	// Arrange
	let (_tempdir, migrations_dir, database_url) = arrange_run_rust_migration();

	// Act
	let error = MigrateCommand
		.execute(&migration_context(
			&migrations_dir,
			&database_url,
			None,
			false,
			false,
		))
		.await
		.expect_err("RunRust must not be applied");

	// Assert
	assert_eq!(
		error.to_string(),
		format!("Execution error: Failed to apply migrations: InvalidMigration({REJECTION:?})")
	);
	assert!(applied_names(&database_url).await.is_empty());
}

#[tokio::test]
async fn plan_rejects_run_rust_without_creating_the_recorder_table() {
	// Arrange
	let (_tempdir, migrations_dir, database_url) = arrange_run_rust_migration();

	// Act
	let error = MigrateCommand
		.execute(&migration_context(
			&migrations_dir,
			&database_url,
			None,
			true,
			false,
		))
		.await
		.expect_err("planning RunRust must fail");

	// Assert
	assert_eq!(
		error.to_string(),
		format!("Execution error: Invalid migration: {REJECTION}")
	);
	assert!(
		recorder(&database_url)
			.await
			.get_applied_migrations()
			.await
			.is_err(),
		"planning must not create the recorder table"
	);
}

#[tokio::test]
async fn forward_target_plan_rejects_run_rust() {
	// Arrange
	let (_tempdir, migrations_dir, database_url) = arrange_run_rust_migration();

	// Act
	let error = MigrateCommand
		.execute(&migration_context(
			&migrations_dir,
			&database_url,
			Some("0001_seed"),
			true,
			false,
		))
		.await
		.expect_err("planning RunRust must fail");

	// Assert
	assert_eq!(
		error.to_string(),
		format!("Execution error: Invalid migration: {REJECTION}")
	);
}

#[tokio::test]
async fn fake_records_run_rust_migration() {
	// Arrange
	let (_tempdir, migrations_dir, database_url) = arrange_run_rust_migration();

	// Act
	MigrateCommand
		.execute(&migration_context(
			&migrations_dir,
			&database_url,
			None,
			false,
			true,
		))
		.await
		.expect("--fake records without executing");

	// Assert
	assert_eq!(applied_names(&database_url).await, vec!["0001_seed"]);
}

#[tokio::test]
async fn target_zero_unapplies_recorded_run_rust_migration() {
	// Arrange: an earlier release recorded the migration although RunRust never ran.
	let (_tempdir, migrations_dir, database_url) = arrange_run_rust_migration();
	let recorder = recorder(&database_url).await;
	recorder
		.ensure_schema_table()
		.await
		.expect("create migration recorder table");
	recorder
		.record_applied("myapp", "0001_seed")
		.await
		.expect("record applied migration");

	// Act
	MigrateCommand
		.execute(&migration_context(
			&migrations_dir,
			&database_url,
			Some("zero"),
			false,
			false,
		))
		.await
		.expect("rolling back an unexecuted operation succeeds");

	// Assert
	assert!(applied_names(&database_url).await.is_empty());
}

#[derive(Default)]
struct RecordingWriter {
	outputs: Mutex<Vec<String>>,
}

impl MigrationVisibilityWriter for RecordingWriter {
	fn write_stdout(&self, content: &str) -> io::Result<()> {
		self.outputs
			.lock()
			.expect("sqlmigrate output lock should not be poisoned")
			.push(content.to_string());
		Ok(())
	}
}

/// `sqlmigrate` only inspects an existing database, so create the empty file.
fn create_database(tempdir: &TempDir) {
	std::fs::write(tempdir.path().join("migrations.sqlite3"), b"")
		.expect("create SQLite database file");
}

fn sqlmigrate_context(
	migrations_dir: &Path,
	database_url: &str,
	backwards: bool,
) -> CommandContext {
	let mut ctx = CommandContext::new(vec!["myapp".to_string(), "0001_seed".to_string()]);
	ctx.set_option("database-url".to_string(), database_url.to_string());
	ctx.set_option(
		"migrations-dir".to_string(),
		migrations_dir.to_string_lossy().into_owned(),
	);
	if backwards {
		ctx.set_option("backwards".to_string(), "true".to_string());
	}
	ctx
}

#[tokio::test]
async fn sqlmigrate_rejects_run_rust_before_writing_sql() {
	// Arrange
	let (tempdir, migrations_dir, database_url) = arrange_run_rust_migration();
	create_database(&tempdir);
	let writer = Arc::new(RecordingWriter::default());

	// Act
	let error = SqlMigrateCommand::with_writer(writer.clone())
		.execute(&sqlmigrate_context(&migrations_dir, &database_url, false))
		.await
		.expect_err("RunRust has no SQL to render");

	// Assert
	assert_eq!(
		error.to_string(),
		format!(
			"Invalid arguments: sqlmigrate for myapp.0001_seed on database alias `default`: \
			 Invalid migration: {REJECTION}"
		)
	);
	assert!(writer.outputs.lock().unwrap().is_empty());
}

#[tokio::test]
async fn sqlmigrate_backwards_renders_run_rust_as_unexecuted_operation() {
	// Arrange
	let (tempdir, migrations_dir, database_url) = arrange_run_rust_migration();
	create_database(&tempdir);
	let writer = Arc::new(RecordingWriter::default());

	// Act
	SqlMigrateCommand::with_writer(writer.clone())
		.execute(&sqlmigrate_context(&migrations_dir, &database_url, true))
		.await
		.expect("rolling back an unexecuted operation renders a comment");

	// Assert
	assert_eq!(
		*writer.outputs.lock().unwrap(),
		vec![
			"BEGIN;\n-- RunRust (unexecuted operation): its code never ran, so there is nothing \
			 to reverse\nCOMMIT;\n"
				.to_string()
		]
	);
}

/// Write `myapp/0002_plain.rs`, an ordinary migration that follows `0001_seed`.
fn write_follow_up_migration(migrations_dir: &Path) {
	std::fs::write(
		migrations_dir.join("myapp").join("0002_plain.rs"),
		"use reinhardt::db::migrations::prelude::*;\n\
		 pub(super) fn migration() -> Migration {\n\
		 \tMigration {\n\
		 \t\tapp_label: \"myapp\".to_string(),\n\
		 \t\tname: \"0002_plain\".to_string(),\n\
		 \t\toperations: vec![],\n\
		 \t\tdependencies: vec![(\"myapp\".to_string(), \"0001_seed\".to_string())],\n\
		 \t\tatomic: true,\n\
		 \t\treplaces: vec![],\n\
		 \t\tinitial: None,\n\
		 \t\tstate_only: false,\n\
		 \t\tdatabase_only: false,\n\
		 \t\tswappable_dependencies: vec![],\n\
		 \t\toptional_dependencies: vec![],\n\
		 \t}\n\
		 }\n",
	)
	.expect("write follow-up migration file");
}

/// A database where an earlier release recorded `0001_seed` although its
/// RunRust never ran, with the ordinary `0002_plain` still pending.
async fn arrange_recorded_run_rust_with_pending_follow_up() -> (TempDir, PathBuf, String) {
	let (tempdir, migrations_dir, database_url) = arrange_run_rust_migration();
	write_follow_up_migration(&migrations_dir);
	let recorder = recorder(&database_url).await;
	recorder
		.ensure_schema_table()
		.await
		.expect("create migration recorder table");
	recorder
		.record_applied("myapp", "0001_seed")
		.await
		.expect("record applied migration");
	(tempdir, migrations_dir, database_url)
}

#[tokio::test]
async fn migrate_applies_follow_up_after_recorded_run_rust_migration() {
	// Arrange
	let (_tempdir, migrations_dir, database_url) =
		arrange_recorded_run_rust_with_pending_follow_up().await;

	// Act
	MigrateCommand
		.execute(&migration_context(
			&migrations_dir,
			&database_url,
			None,
			false,
			false,
		))
		.await
		.expect("an applied RunRust migration must not block later migrations");

	// Assert
	let mut applied = applied_names(&database_url).await;
	applied.sort();
	assert_eq!(applied, vec!["0001_seed", "0002_plain"]);
}

#[tokio::test]
async fn plan_succeeds_after_recorded_run_rust_migration() {
	// Arrange
	let (_tempdir, migrations_dir, database_url) =
		arrange_recorded_run_rust_with_pending_follow_up().await;

	// Act
	MigrateCommand
		.execute(&migration_context(
			&migrations_dir,
			&database_url,
			None,
			true,
			false,
		))
		.await
		.expect("an applied RunRust migration must not fail the plan");

	// Assert
	assert_eq!(applied_names(&database_url).await, vec!["0001_seed"]);
}

#[tokio::test]
async fn apply_rejects_later_run_rust_with_into_before_earlier_migration_runs() {
	// Arrange: 0001_initial creates a table, 0002_seed uses RunRust with `.into()`.
	let tempdir = tempfile::tempdir().expect("create temporary migration project");
	let migrations_dir = tempdir.path().join("migrations");
	let app_dir = migrations_dir.join("myapp");
	std::fs::create_dir_all(&app_dir).expect("create migration app directory");
	std::fs::write(
		app_dir.join("0001_initial.rs"),
		"use reinhardt::db::migrations::prelude::*;\n\
		 pub(super) fn migration() -> Migration {\n\
		 \tMigration {\n\
		 \t\tapp_label: \"myapp\".to_string(),\n\
		 \t\tname: \"0001_initial\".to_string(),\n\
		 \t\toperations: vec![Operation::RunSQL {\n\
		 \t\t\tsql: \"CREATE TABLE preflight_items (id INTEGER PRIMARY KEY)\".to_string(),\n\
		 \t\t\treverse_sql: Some(\"DROP TABLE preflight_items\".to_string()),\n\
		 \t\t}],\n\
		 \t\tdependencies: vec![],\n\
		 \t\tatomic: true,\n\
		 \t\treplaces: vec![],\n\
		 \t\tinitial: None,\n\
		 \t\tstate_only: false,\n\
		 \t\tdatabase_only: false,\n\
		 \t\tswappable_dependencies: vec![],\n\
		 \t\toptional_dependencies: vec![],\n\
		 \t}\n\
		 }\n",
	)
	.expect("write initial migration");
	std::fs::write(
		app_dir.join("0002_seed.rs"),
		"use reinhardt::db::migrations::prelude::*;\n\
		 pub(super) fn migration() -> Migration {\n\
		 \tMigration {\n\
		 \t\tapp_label: \"myapp\".to_string(),\n\
		 \t\tname: \"0002_seed\".to_string(),\n\
		 \t\toperations: vec![Operation::RunRust {\n\
		 \t\t\tcode: \"seed_admin(&conn).await?;\".into(),\n\
		 \t\t\treverse_code: None,\n\
		 \t\t}],\n\
		 \t\tdependencies: vec![(\"myapp\".to_string(), \"0001_initial\".to_string())],\n\
		 \t\tatomic: true,\n\
		 \t\treplaces: vec![],\n\
		 \t\tinitial: None,\n\
		 \t\tstate_only: false,\n\
		 \t\tdatabase_only: false,\n\
		 \t\tswappable_dependencies: vec![],\n\
		 \t\toptional_dependencies: vec![],\n\
		 \t}\n\
		 }\n",
	)
	.expect("write seed migration");
	let database_url = format!(
		"sqlite:{}",
		tempdir.path().join("migrations.sqlite3").display()
	);

	// Act
	let error = MigrateCommand
		.execute(&migration_context(
			&migrations_dir,
			&database_url,
			None,
			false,
			false,
		))
		.await
		.expect_err("pending RunRust migration must reject entire batch");

	// Assert: 0001_initial was neither recorded nor executed.
	assert!(
		error.to_string().contains("myapp.0002_seed"),
		"unexpected error: {error}"
	);
	assert!(applied_names(&database_url).await.is_empty());
	let conn = DatabaseConnection::connect_sqlite(&database_url)
		.await
		.expect("connect SQLite database");
	let rows = conn
		.fetch_all(
			"SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'preflight_items'",
			vec![],
		)
		.await
		.expect("inspect sqlite_master");
	assert!(rows.is_empty(), "earlier migration DDL must not have run");
}
