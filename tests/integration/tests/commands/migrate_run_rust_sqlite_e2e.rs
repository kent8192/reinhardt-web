//! SQLite-backed `migrate` and `sqlmigrate` tests for migration files that
//! contain leftover `Operation::RunRust` operations.
//!
//! `Operation::RunRust` was removed because migration files are parsed rather
//! than compiled. Loading any migration directory containing a leftover
//! `Operation::RunRust` source must fail at parse time with actionable fix
//! guidance before any DDL executes or the recorder table is created.

#![cfg(feature = "sqlite")]

use reinhardt_commands::{
	BaseCommand, CommandContext, MigrateCommand, MigrationVisibilityWriter, SqlMigrateCommand,
};
use reinhardt_db::backends::DatabaseConnection;
use reinhardt_db::migrations::{
	DatabaseMigrationRecorder, FilesystemSource, MigrationError, MigrationSource,
};
use rstest::rstest;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

const EXPECTED_REMEDY: &str = "contains Operation::RunRust, which was removed because migration \
	files are parsed rather than compiled; replace it with Operation::RunSQL or delete it (for an \
	already-applied migration, record any still-needed data change in a new migration and delete \
	the RunRust operation from the applied file)";

const LEGACY_RUN_RUST_SOURCE: &str = "use reinhardt::db::migrations::prelude::*;\n\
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
	}\n";

const FORMAT_1_RUN_RUST_SOURCE: &str = "// reinhardt-migration-source: 1\n\
	use reinhardt::db::migrations::prelude::*;\n\
	pub(super) fn migration() -> Migration {\n\
	\tMigration::new(\"0001_seed\", \"myapp\").add_operation(Operation::RunRust {\n\
	\t\tcode: \"seed_items(&conn).await?;\".to_string(),\n\
	\t\treverse_code: None,\n\
	\t})\n\
	}\n";

const QUALIFIED_RUN_RUST_SOURCE: &str = "use reinhardt::db::migrations::prelude::*;\n\
	pub(super) fn migration() -> Migration {\n\
	\tMigration::new(\"0001_seed\", \"myapp\").add_operation(\n\
	\t\treinhardt_db::migrations::Operation::RunRust {\n\
	\t\t\tcode: \"seed_items(&conn).await?;\".into(),\n\
	\t\t\treverse_code: Some(\"clear_items(&conn).await?;\".into()),\n\
	\t\t}\n\
	\t)\n\
	}\n";

/// Write `myapp/0001_seed.rs` with the given source content.
fn arrange_run_rust_migration(source: &str) -> (TempDir, PathBuf, String) {
	let tempdir = tempfile::tempdir().expect("create temporary migration project");
	let migrations_dir = tempdir.path().join("migrations");
	let app_dir = migrations_dir.join("myapp");
	std::fs::create_dir_all(&app_dir).expect("create migration app directory");
	std::fs::write(app_dir.join("0001_seed.rs"), source).expect("write migration file");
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

#[rstest]
#[case::legacy_struct(LEGACY_RUN_RUST_SOURCE)]
#[case::format_1_builder(FORMAT_1_RUN_RUST_SOURCE)]
#[case::qualified_path(QUALIFIED_RUN_RUST_SOURCE)]
#[tokio::test]
async fn filesystem_source_rejects_leftover_run_rust_at_parse_time(#[case] source_code: &str) {
	// Arrange
	let (_tempdir, migrations_dir, _database_url) = arrange_run_rust_migration(source_code);
	let source = FilesystemSource::new(&migrations_dir);

	// Act
	let error = source
		.all_migrations()
		.await
		.expect_err("leftover RunRust file must fail at parse time");

	// Assert
	assert!(matches!(error, MigrationError::InvalidMigration(_)));
	let message = error.to_string();
	assert!(message.contains("myapp.0001_seed"), "{message}");
	assert!(message.contains(EXPECTED_REMEDY), "{message}");
}

#[rstest]
#[case::apply(None, false, false)]
#[case::plan(None, true, false)]
#[case::fake(None, false, true)]
#[case::forward_target_plan(Some("0001_seed"), true, false)]
#[case::target_zero(Some("zero"), false, false)]
#[tokio::test]
async fn migrate_modes_reject_leftover_run_rust_without_creating_recorder_table(
	#[case] target: Option<&str>,
	#[case] plan: bool,
	#[case] fake: bool,
) {
	// Arrange
	let (_tempdir, migrations_dir, database_url) =
		arrange_run_rust_migration(LEGACY_RUN_RUST_SOURCE);

	// Act
	let error = MigrateCommand
		.execute(&migration_context(
			&migrations_dir,
			&database_url,
			target,
			plan,
			fake,
		))
		.await
		.expect_err("leftover RunRust file must fail before running migrate");

	// Assert
	let message = error.to_string();
	assert!(message.contains("myapp.0001_seed"), "{message}");
	assert!(message.contains(EXPECTED_REMEDY), "{message}");
	assert!(
		recorder(&database_url)
			.await
			.get_applied_migrations()
			.await
			.is_err(),
		"parse-time rejection must not create the recorder table"
	);
}

#[rstest]
#[case::forward(false)]
#[case::backwards(true)]
#[tokio::test]
async fn sqlmigrate_rejects_leftover_run_rust_before_writing_sql(#[case] backwards: bool) {
	// Arrange
	let (tempdir, migrations_dir, database_url) =
		arrange_run_rust_migration(FORMAT_1_RUN_RUST_SOURCE);
	create_database(&tempdir);
	let writer = Arc::new(RecordingWriter::default());

	// Act
	let error = SqlMigrateCommand::with_writer(writer.clone())
		.execute(&sqlmigrate_context(
			&migrations_dir,
			&database_url,
			backwards,
		))
		.await
		.expect_err("leftover RunRust file must fail at parse time");

	// Assert
	let message = error.to_string();
	assert!(message.contains("myapp.0001_seed"), "{message}");
	assert!(message.contains(EXPECTED_REMEDY), "{message}");
	assert!(writer.outputs.lock().unwrap().is_empty());
}

#[tokio::test]
async fn migrate_rejects_later_leftover_run_rust_before_earlier_migration_runs() {
	// Arrange: 0001_initial creates a table, 0002_seed contains leftover RunRust with `.into()`.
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
		.expect_err("leftover RunRust migration must reject loading the entire batch");

	// Assert: 0001_initial was neither recorded nor executed.
	let message = error.to_string();
	assert!(message.contains("myapp.0002_seed"), "{message}");
	assert!(message.contains(EXPECTED_REMEDY), "{message}");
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
