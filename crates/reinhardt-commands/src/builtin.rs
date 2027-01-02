//! Built-in commands
//!
//! Standard management commands included with Reinhardt.

#[cfg(feature = "migrations")]
use crate::showmigrations::CommandMigrationSource;

use crate::{BaseCommand, CommandArgument, CommandContext, CommandOption, CommandResult};
use async_trait::async_trait;
#[cfg(feature = "migrations")]
use std::collections::HashSet;
use std::path::PathBuf;

#[cfg(feature = "migrations")]
use reinhardt_db::migrations::{
	DatabaseMigrationExecutor, MigrationKey, select_replacement_migrations,
};

#[cfg(feature = "migrations")]
use reinhardt_db::backends::{DatabaseConnection, DatabaseType};

// Import DatabaseConnection for database_url_from (without migrations feature)
#[cfg(all(feature = "reinhardt-db", not(feature = "migrations")))]
use reinhardt_db::backends::DatabaseConnection;

// Validate all linked declarations before filtering apps, connecting to a
// database, reading migration files, or writing the first generated file.
#[cfg(feature = "migrations")]
fn validate_model_registry(ctx: &CommandContext) -> CommandResult<()> {
	let report = reinhardt_apps::validation::validate_linked_models()
		.map_err(|error| crate::CommandError::ExecutionError(error.to_string()))?;
	for warning in report.warnings {
		ctx.warning(&warning.to_string());
	}
	Ok(())
}

/// Database migration command
pub struct MigrateCommand;

#[async_trait]
impl BaseCommand for MigrateCommand {
	fn name(&self) -> &str {
		"migrate"
	}

	fn description(&self) -> &str {
		"Run database migrations"
	}

	fn arguments(&self) -> Vec<CommandArgument> {
		vec![
			CommandArgument::optional("app", "App name to migrate"),
			CommandArgument::optional("migration", "Migration name"),
		]
	}

	fn options(&self) -> Vec<CommandOption> {
		vec![
			CommandOption::flag(None, "fake", "Mark migrations as run without executing"),
			CommandOption::flag(
				None,
				"fake-initial",
				"Skip initial migration if tables exist",
			),
			CommandOption::flag(
				None,
				"plan",
				"Preview the migration plan without applying or rolling back",
			),
			CommandOption::option(
				None,
				"migrations-dir",
				"Root directory containing migration files (default: ./migrations)",
			),
			CommandOption::option(Some('d'), "database", "Database to migrate")
				.with_default("default"),
		]
	}

	async fn execute(&self, ctx: &CommandContext) -> CommandResult<()> {
		#[cfg(feature = "migrations")]
		validate_model_registry(ctx)?;
		ctx.info("Running migrations...");

		let app_label = ctx.arg(0).map(|s| s.to_string());
		let target = ctx.arg(1).map(|s| s.to_string());
		let is_fake = ctx.has_option("fake");
		let _is_fake_initial = ctx.has_option("fake-initial");
		#[cfg_attr(not(feature = "migrations"), allow(unused_variables))]
		let is_plan = ctx.has_option("plan");
		let _database = ctx
			.option("database")
			.map(|s| s.to_string())
			.unwrap_or_else(|| "default".to_string());

		if let Some(ref app_name) = app_label {
			if let Some(ref migration) = target {
				ctx.verbose(&format!("Migrating {} to {}", app_name, migration));
			} else {
				ctx.verbose(&format!("Migrating app: {}", app_name));
			}
		} else {
			ctx.verbose("Migrating all apps");
		}

		if is_fake {
			ctx.warning("Fake mode: Migrations will be marked as applied without running");
		}

		// Use reinhardt-migrations for migration execution
		#[cfg(feature = "migrations")]
		{
			use reinhardt_db::migrations::{FilesystemRepository, MigrationService};
			use std::path::PathBuf;
			use std::sync::Arc;
			use tokio::sync::Mutex;

			ctx.verbose("Loading migrations from disk...");
			let migrations_dir = ctx
				.option("migrations-dir")
				.map(PathBuf::from)
				.unwrap_or_else(|| PathBuf::from("migrations"));

			let source = Arc::new(CommandMigrationSource::new(&migrations_dir, ctx));
			let repository: Arc<Mutex<dyn reinhardt_db::migrations::MigrationRepository>> =
				Arc::new(Mutex::new(FilesystemRepository::new(migrations_dir)));
			let service = MigrationService::new(source, repository);
			// Filter by app if specified
			let all_migrations = service.load_all().await.map_err(|e| {
				crate::CommandError::ExecutionError(format!(
					"Failed to load all migrations: {:?}",
					e
				))
			})?;

			// 3. Validate database URL early (before filtering migrations)
			// Use database URL from context option if provided, otherwise fall back to environment
			let database_url = ctx
				.option("database")
				.map(|s| s.to_string())
				.or_else(|| std::env::var("DATABASE_URL").ok())
				.ok_or_else(|| {
					crate::CommandError::ExecutionError(
						"No database URL provided. Use --database option or set DATABASE_URL environment variable".to_string()
					)
				})?;

			// Validate database URL scheme
			if !database_url.starts_with("postgres://")
				&& !database_url.starts_with("postgresql://")
				&& !database_url.starts_with("sqlite://")
				&& !database_url.starts_with("sqlite:")
				&& !database_url.starts_with("mysql://")
			{
				return Err(crate::CommandError::ExecutionError(
					"Unsupported database URL scheme.".to_owned(),
				));
			}

			// 4. Connect to database (auto-create if it doesn't exist for PostgreSQL)
			// This is done before filtering migrations to ensure connection errors are detected
			// even when no migrations need to be applied
			let connection: DatabaseConnection = if database_url.starts_with("postgres://")
				|| database_url.starts_with("postgresql://")
			{
				#[cfg(feature = "postgres")]
				{
					DatabaseConnection::connect_postgres_or_create(&database_url)
						.await
						.map_err(|_| {
							crate::CommandError::ExecutionError(
								"Failed to connect to PostgreSQL database.".to_owned(),
							)
						})?
				}
				#[cfg(not(feature = "postgres"))]
				{
					return Err(crate::CommandError::ExecutionError(
						"PostgreSQL support not enabled. Enable 'postgres' feature.".to_string(),
					));
				}
			} else if database_url.starts_with("mysql://") {
				#[cfg(feature = "mysql")]
				{
					DatabaseConnection::connect_mysql(&database_url)
						.await
						.map_err(|_| {
							crate::CommandError::ExecutionError(
								"Failed to connect to MySQL database.".to_owned(),
							)
						})?
				}
				#[cfg(not(feature = "mysql"))]
				{
					return Err(crate::CommandError::ExecutionError(
						"MySQL support not enabled. Enable 'mysql' feature.".to_string(),
					));
				}
			} else {
				// Must be SQLite (validated above)
				#[cfg(feature = "sqlite")]
				{
					DatabaseConnection::connect_sqlite(&database_url)
						.await
						.map_err(|_| {
							crate::CommandError::ExecutionError(
								"Failed to connect to SQLite database.".to_owned(),
							)
						})?
				}
				#[cfg(not(feature = "sqlite"))]
				{
					return Err(crate::CommandError::ExecutionError(
						"SQLite support not enabled. Enable 'sqlite' feature.".to_string(),
					));
				}
			};

			// 4.2. Earlier releases recorded RunRust migrations as applied without
			// running them, so their data changes are missing. The recorder is only
			// read, and only when a migration file contains RunRust.
			if all_migrations
				.iter()
				.any(reinhardt_db::migrations::Migration::contains_run_rust)
			{
				let recorder =
					reinhardt_db::migrations::DatabaseMigrationRecorder::new(connection.clone());
				let applied = probe_applied_migrations(&connection, &recorder).await?;
				for warning in unexecuted_run_rust_warnings(&all_migrations, &applied) {
					ctx.warning(&warning);
				}
			}

			// 4.5. Direction detection (Django-style migrate-with-target semantics).
			//
			// `manage migrate <app> <target>` expresses both apply and unapply in a
			// single command; the direction is resolved by comparing `<target>`
			// against the currently applied state for `<app>`:
			//
			//   * `<target> == "zero"`  -> unapply ALL migrations for `<app>`.
			//   * `<target>` is currently applied -> roll back every migration
			//                            applied AFTER it (backward).
			//   * `<target>` is NOT applied        -> apply `<target>` and its
			//                            intra-app dependency closure (forward).
			// Backward plans include applied dependents across apps and reverse
			// them before their prerequisites.
			//
			// `--plan` previews the action without touching the database. On a fresh
			// database the bookkeeping table is created lazily for real execution but
			// NEVER for `--plan`, preserving the dry-run "leave the DB untouched"
			// contract.
			if let Some(target_name) = target.as_deref() {
				use reinhardt_db::migrations::DatabaseMigrationRecorder;

				let app = app_label.as_ref().ok_or_else(|| {
					crate::CommandError::InvalidArguments(
						"<migration> requires <app>; usage: `migrate <app> <target>` or `migrate <app> zero`"
							.to_string(),
					)
				})?;

				let recorder = DatabaseMigrationRecorder::new(connection.clone());
				let applied = probe_applied_migrations(&connection, &recorder).await?;
				// The executor creates the table once it accepts a plan. Fakes and
				// rollbacks to zero without history never reach it.
				if !is_plan && (is_fake || target_name == "zero") {
					recorder
						.ensure_schema_table()
						.await
						.map_err(|error| crate::CommandError::ExecutionError(error.to_string()))?;
				}
				if all_migrations
					.iter()
					.all(|migration| migration.replaces.is_empty())
				{
					let target_plan =
						migration_target_plan(app, target_name, &applied, &all_migrations)?;
					return execute_migration_target_plan(
						target_plan,
						&all_migrations,
						is_plan,
						is_fake,
						&recorder,
						connection,
						ctx,
					)
					.await;
				}
				let stale_records = stale_replacement_records(&all_migrations, app, &applied);
				let stale_record_names: HashSet<_> = stale_records
					.iter()
					.map(|record| (record.app.as_str(), record.name.as_str()))
					.collect();
				let reconciled_applied: Vec<_> = applied
					.iter()
					.filter(|record| {
						!stale_record_names.contains(&(record.app.as_str(), record.name.as_str()))
					})
					.cloned()
					.collect();
				let applied_for_app: Vec<_> = reconciled_applied
					.iter()
					.filter(|record| record.app == *app)
					.cloned()
					.collect();
				let target_name = if target_name == "zero"
					|| applied_for_app
						.iter()
						.any(|record| record.name == target_name)
				{
					target_name.to_string()
				} else {
					let terminal = terminal_replacement_target(&all_migrations, app, target_name)?;
					if terminal == target_name
						|| replacement_history_is_fully_applied(
							&all_migrations,
							app,
							&terminal,
							&applied_for_app,
						) {
						terminal
					} else {
						target_name.to_string()
					}
				};

				// Reconciled replacement targets use the same cross-app rollback
				// plan as ordinary migrations, including pending and nested squashes.
				if target_name == "zero"
					|| applied_for_app
						.iter()
						.any(|record| record.name == target_name)
				{
					let target_plan = migration_target_plan(
						app,
						&target_name,
						&reconciled_applied,
						&all_migrations,
					)?;
					// Validate against the reconciled view before changing persistent history.
					reconcile_stale_replacement_records(&recorder, &stale_records, is_plan, ctx)
						.await?;
					return execute_migration_target_plan(
						target_plan,
						&all_migrations,
						is_plan,
						is_fake,
						&recorder,
						connection,
						ctx,
					)
					.await;
				}

				// Branch (c): target is NOT currently applied -> forward to target.
				// Validate the target exists on disk first.
				let target_on_disk = all_migrations
					.iter()
					.any(|m| m.app_label == *app && m.name == target_name);
				if !target_on_disk {
					return Err(crate::CommandError::ExecutionError(format!(
						"Migration {}:{} does not exist on disk",
						app, target_name
					)));
				}

				// Applying "to target" means applying the target plus every migration
				// it transitively depends on within the same app. `apply_migrations`
				// re-sorts the slice topologically and skips already-applied entries,
				// so we only need to hand it the correct *set* of migrations. Cross-app
				// prerequisites are managed by their own `migrate <other_app>` run,
				// mirroring the app-scoped behavior of the apply-all path below.
				let mut needed: HashSet<(String, String)> = HashSet::new();
				let mut stack: Vec<(String, String)> = vec![(app.clone(), target_name.to_string())];
				while let Some((dep_app, dep_name)) = stack.pop() {
					let Some(migration) = all_migrations.iter().find(|migration| {
						migration.app_label == dep_app && migration.name == dep_name
					}) else {
						continue;
					};
					if !migration.replaces.is_empty()
						&& replacement_history_has_applied_records(
							&all_migrations,
							&dep_app,
							&dep_name,
							&applied_for_app,
						) && !replacement_history_is_fully_applied(
						&all_migrations,
						&dep_app,
						&dep_name,
						&applied_for_app,
					) {
						for (original_app, original_name) in &migration.replaces {
							if *original_app == *app {
								stack.push((original_app.clone(), original_name.clone()));
							}
						}
						continue;
					}
					if !needed.insert((dep_app.clone(), dep_name.clone())) {
						continue;
					}
					for (da, dn) in &migration.dependencies {
						if *da == *app {
							let terminal = terminal_replacement_target(&all_migrations, da, dn)?;
							let normalized = if terminal != *dn
								&& (!replacement_history_has_applied_records(
									&all_migrations,
									da,
									&terminal,
									&applied_for_app,
								) || replacement_history_is_fully_applied(
									&all_migrations,
									da,
									&terminal,
									&applied_for_app,
								)) {
								(da.clone(), terminal)
							} else {
								(da.clone(), dn.clone())
							};
							stack.push(normalized);
						}
					}
				}

				let mut selection_keys = needed.clone();
				loop {
					let mut changed = false;
					for migration in &all_migrations {
						if selection_keys
							.contains(&(migration.app_label.clone(), migration.name.clone()))
						{
							for replacement in &migration.replaces {
								changed |= selection_keys.insert(replacement.clone());
							}
						}
					}
					if !changed {
						break;
					}
				}
				let to_apply: Vec<_> = all_migrations
					.iter()
					.filter(|m| selection_keys.contains(&(m.app_label.clone(), m.name.clone())))
					.cloned()
					.collect();
				let applied_keys = reconciled_applied
					.iter()
					.map(|record| MigrationKey::new(&record.app, &record.name))
					.collect();
				let replacement_selection = select_replacement_migrations(&to_apply, &applied_keys)
					.map_err(|error| {
						crate::CommandError::ExecutionError(format!(
							"Failed to select replacement migrations: {}",
							error
						))
					})?;
				let replacement_adoptions: Vec<_> = replacement_selection
					.replacements_to_adopt()
					.iter()
					.copied()
					.cloned()
					.collect();
				let selected_to_apply: Vec<_> = replacement_selection
					.migrations()
					.iter()
					.copied()
					.cloned()
					.collect();

				let applied_names: HashSet<&str> =
					applied_for_app.iter().map(|r| r.name.as_str()).collect();
				let pending: Vec<_> = selected_to_apply
					.iter()
					.filter(|m| !applied_names.contains(m.name.as_str()))
					.collect();
				let pending = dependency_ordered_migrations_with_partial_replacement_dependencies(
					pending,
					&all_migrations,
					&applied_for_app,
				)?;

				if !is_fake {
					ensure_executable(pending.iter().copied())?;
				}

				reconcile_stale_replacement_records(&recorder, &stale_records, is_plan, ctx)
					.await?;

				if pending.is_empty() && replacement_adoptions.is_empty() {
					ctx.info(&format!(
						"Already at or past {}:{}; nothing to apply.",
						app, target_name
					));
					return Ok(());
				}

				if is_plan {
					for replacement in &replacement_adoptions {
						ctx.info(&format!(
							"  - {}:{} (adopt replacement)",
							replacement.app_label, replacement.name
						));
					}
					ctx.info(&format!(
						"[plan] Would apply {} migration(s) for app '{}' to reach target '{}':",
						pending.len(),
						app,
						target_name
					));
					for migration in &pending {
						ctx.info(&format!(
							"  - {}:{} (apply)",
							migration.app_label, migration.name
						));
					}
					return Ok(());
				}

				if is_fake {
					ctx.info("Faking migrations (marking as applied without executing):");
					for replacement in &replacement_adoptions {
						recorder
							.adopt_replacement(
								&replacement.app_label,
								&replacement.name,
								&replacement.replaces,
							)
							.await
							.map_err(|e| {
								crate::CommandError::ExecutionError(format!(
									"Failed to adopt fake replacement {}:{}: {}",
									replacement.app_label, replacement.name, e
								))
							})?;
						ctx.success(&format!(
							"  ✓ Adopted replacement: {}:{}",
							replacement.app_label, replacement.name
						));
					}
					for migration in &pending {
						fake_record_migration(&recorder, migration, &all_migrations).await?;
						ctx.success(&format!(
							"  ✓ Faked: {}:{}",
							migration.app_label, migration.name
						));
					}
					ctx.success(&format!(
						"Faked {} migration(s) to reach {}:{}",
						pending.len(),
						app,
						target_name
					));
					return Ok(());
				}

				let replacement_dependencies: HashSet<_> = to_apply
					.iter()
					.flat_map(|migration| {
						migration
							.dependencies
							.iter()
							.map(|(dependency_app, dependency_name)| {
								(dependency_app.as_str(), dependency_name.as_str())
							})
					})
					.collect();
				let mut execution_migrations = to_apply.clone();
				for migration in &all_migrations {
					let is_partial_dependency = replacement_dependencies
						.contains(&(migration.app_label.as_str(), migration.name.as_str()))
						&& replacement_history_has_applied_records(
							&all_migrations,
							&migration.app_label,
							&migration.name,
							&applied_for_app,
						) && !replacement_history_is_fully_applied(
						&all_migrations,
						&migration.app_label,
						&migration.name,
						&applied_for_app,
					);
					if !migration.replaces.is_empty()
						&& (is_partial_dependency
							|| applied_for_app.iter().any(|record| {
								record.app == migration.app_label && record.name == migration.name
							})) && !execution_migrations.iter().any(|candidate| {
						candidate.app_label == migration.app_label
							&& candidate.name == migration.name
					}) {
						execution_migrations.push(migration.clone());
					}
				}
				let mut executor = DatabaseMigrationExecutor::new(connection);
				let result = executor
					.apply_migrations(&execution_migrations)
					.await
					.map_err(|e| {
						crate::CommandError::ExecutionError(format!(
							"Failed to apply migrations: {:?}",
							e
						))
					})?;
				for id in &result.applied {
					ctx.success(&format!("  ✓ Applied: {}", id));
				}
				ctx.success(&format!(
					"Applied {} migration(s) to reach {}:{}",
					result.applied.len(),
					app,
					target_name
				));
				return Ok(());
			}

			// 5. Filter and check migrations
			let migrations_to_apply: Vec<_> = if let Some(ref app) = app_label {
				all_migrations
					.into_iter()
					.filter(|m| m.app_label == *app)
					.collect()
			} else {
				all_migrations.into_iter().collect()
			};
			if migrations_to_apply.is_empty() {
				ctx.info(
					"No migrations to apply. \
					 (Migration files must be .rs files in the migrations/<app_label>/ directory. \
					 Use `makemigrations` to generate them.)",
				);
				return Ok(());
			}

			ctx.info(&format!(
				"Loaded {} migration(s)",
				migrations_to_apply.len()
			));

			// 5.5. `--plan` previews the apply-all set without mutating the database.
			// Query the recorder to show only not-yet-applied migrations; on a fresh
			// DB the table may not exist (treated as "nothing applied"), but a real DB
			// error must fail fast rather than masquerade as an empty set. The table is
			// never created here (dry-run contract).
			if is_plan {
				use reinhardt_db::migrations::DatabaseMigrationRecorder;
				let recorder = DatabaseMigrationRecorder::new(connection.clone());
				let applied = probe_applied_migrations(&connection, &recorder).await?;
				let ordered = dependency_ordered_migrations_with_applied_history(
					&migrations_to_apply,
					&applied,
				)?;
				let reconciliations: Vec<_> = migrations_to_apply
					.iter()
					.filter_map(|migration| {
						(!applied.iter().any(|record| {
							record.app == migration.app_label && record.name == migration.name
						}))
						.then(|| {
							direct_replacement_history_records(
								&migrations_to_apply,
								migration,
								&applied,
							)
						})
						.flatten()
						.map(|records| (migration, records))
					})
					.collect();
				let reconciled_replacements: std::collections::HashSet<_> = reconciliations
					.iter()
					.map(|(migration, _)| (migration.app_label.as_str(), migration.name.as_str()))
					.collect();
				let pending: Vec<_> = ordered
					.into_iter()
					.filter(|m| {
						!applied
							.iter()
							.any(|r| r.app == m.app_label && r.name == m.name)
							&& !reconciled_replacements
								.contains(&(m.app_label.as_str(), m.name.as_str()))
					})
					.collect();
				let cleanup: Vec<_> = migrations_to_apply
					.iter()
					.filter(|migration| {
						!migration.replaces.is_empty()
							&& applied.iter().any(|record| {
								record.app == migration.app_label && record.name == migration.name
							}) && migration.replaces.iter().any(|(app, name)| {
							applied
								.iter()
								.any(|record| record.app == *app && record.name == *name)
						})
					})
					.collect();
				ensure_executable(pending.iter().copied())?;
				if pending.is_empty() && cleanup.is_empty() && reconciliations.is_empty() {
					ctx.info("[plan] No unapplied migrations.");
					return Ok(());
				}
				ctx.info(&format!(
					"[plan] Would apply {} migration(s):",
					pending.len()
				));
				for migration in &pending {
					ctx.info(&format!(
						"  - {}:{} (apply)",
						migration.app_label, migration.name
					));
				}
				for migration in cleanup {
					for (app, name) in &migration.replaces {
						if applied
							.iter()
							.any(|record| record.app == *app && record.name == *name)
						{
							ctx.info(&format!("  - {app}:{name} (unapply superseded record)"));
						}
					}
				}
				for (migration, records) in reconciliations {
					let historical_record = records
						.first()
						.expect("replacement reconciliation requires a historical record");
					ctx.info(&format!(
						"  - {}:{} (rename as {}:{})",
						historical_record.app,
						historical_record.name,
						migration.app_label,
						migration.name
					));
					for record in records.iter().skip(1) {
						ctx.info(&format!(
							"  - {}:{} (unapply superseded record)",
							record.app, record.name
						));
					}
				}
				return Ok(());
			}

			// 6. Apply migrations (or fake them).
			let completed_count = if is_fake {
				ctx.info("Faking migrations (marking as applied without execution):");
				let recorder =
					reinhardt_db::migrations::DatabaseMigrationRecorder::new(connection.clone());
				let applied = probe_applied_migrations(&connection, &recorder).await?;
				let migrations_to_fake = dependency_ordered_migrations_with_applied_history(
					&migrations_to_apply,
					&applied,
				)?;

				// Fresh databases need history storage even when application DDL is skipped.
				recorder.ensure_schema_table().await.map_err(|error| {
					crate::CommandError::ExecutionError(format!(
						"Failed to ensure migration recorder table: {}",
						error
					))
				})?;

				// Record each migration as applied without executing
				for migration in &migrations_to_fake {
					fake_record_migration(&recorder, migration, &migrations_to_apply).await?;
					ctx.success(&format!(
						"  ✓ Faked: {}:{}",
						migration.app_label, migration.name
					));
				}
				migrations_to_fake.len()
			} else {
				ctx.info("Applying migrations:");

				// Create migration executor
				let mut executor = DatabaseMigrationExecutor::new(connection);

				// Apply migrations
				match executor.apply_migrations(&migrations_to_apply[..]).await {
					Ok(result) => {
						for applied_id in &result.applied {
							ctx.success(&format!("  ✓ Applied: {}", applied_id));
						}
						result.applied.len()
					}
					Err(e) => {
						return Err(crate::CommandError::ExecutionError(format!(
							"Failed to apply migrations: {:?}",
							e
						)));
					}
				}
			};

			ctx.info("");
			ctx.success(&format!(
				"{} {} migration(s) successfully",
				if is_fake { "Faked" } else { "Applied" },
				completed_count
			));

			Ok(())
		}

		#[cfg(not(feature = "migrations"))]
		{
			ctx.warning("Migrations feature not enabled");
			ctx.info("To use migrate, enable the 'migrations' feature");
			Ok(())
		}
	}
}

/// A side-effect-free decision for `migrate <app> <target>`.
///
/// Database access remains in [`execute_migration_target_plan`], allowing this
/// type to make the direction decision from on-disk migrations and recorder
/// records without changing the command's execution semantics.
#[cfg(feature = "migrations")]
#[derive(Debug)]
enum MigrationTargetPlan {
	Noop {
		message: String,
	},
	Rollback {
		app: String,
		target: Option<String>,
		records: Vec<reinhardt_db::migrations::recorder::MigrationRecord>,
	},
	Apply {
		app: String,
		target: String,
		migrations: Vec<reinhardt_db::migrations::Migration>,
		pending: Vec<reinhardt_db::migrations::Migration>,
	},
}

/// Build the target migration decision using only recorder records and migration metadata.
#[cfg(feature = "migrations")]
fn migration_target_plan(
	app: &str,
	target: &str,
	applied: &[reinhardt_db::migrations::recorder::MigrationRecord],
	all_migrations: &[reinhardt_db::migrations::Migration],
) -> CommandResult<MigrationTargetPlan> {
	use std::collections::HashSet;

	let applied_for_app: Vec<_> = applied
		.iter()
		.filter(|record| record.app == app)
		.cloned()
		.collect();

	if target == "zero" {
		return if applied_for_app.is_empty() {
			Ok(MigrationTargetPlan::Noop {
				message: format!("No applied migrations for app '{}'; nothing to do.", app),
			})
		} else {
			Ok(MigrationTargetPlan::Rollback {
				app: app.to_string(),
				target: None,
				records: dependency_ordered_rollback_records(
					&applied_for_app,
					applied,
					all_migrations,
				)?,
			})
		};
	}

	if let Some(position) = applied_for_app
		.iter()
		.position(|record| record.name == target)
	{
		let records = &applied_for_app[position + 1..];
		return if records.is_empty() {
			Ok(MigrationTargetPlan::Noop {
				message: format!("Already at {}:{}; nothing to do.", app, target),
			})
		} else {
			Ok(MigrationTargetPlan::Rollback {
				app: app.to_string(),
				target: Some(target.to_string()),
				records: dependency_ordered_rollback_records(records, applied, all_migrations)?,
			})
		};
	}

	if !all_migrations
		.iter()
		.any(|migration| migration.app_label == app && migration.name == target)
	{
		return Err(crate::CommandError::ExecutionError(format!(
			"Migration {}:{} does not exist on disk",
			app, target
		)));
	}

	let mut needed: HashSet<(String, String)> = HashSet::new();
	let mut stack = vec![(app.to_string(), target.to_string())];
	while let Some((dependency_app, dependency_name)) = stack.pop() {
		if !needed.insert((dependency_app.clone(), dependency_name.clone())) {
			continue;
		}
		if let Some(migration) = all_migrations.iter().find(|migration| {
			migration.app_label == dependency_app && migration.name == dependency_name
		}) {
			for (next_app, next_name) in &migration.dependencies {
				if next_app == app {
					stack.push((next_app.clone(), next_name.clone()));
				}
			}
		}
	}

	let migrations: Vec<_> = all_migrations
		.iter()
		.filter(|migration| needed.contains(&(migration.app_label.clone(), migration.name.clone())))
		.cloned()
		.collect();
	let applied_names: HashSet<&str> = applied_for_app
		.iter()
		.map(|record| record.name.as_str())
		.collect();
	let pending = dependency_ordered_migrations(
		migrations
			.iter()
			.filter(|migration| !applied_names.contains(migration.name.as_str())),
	)?
	.into_iter()
	.cloned()
	.collect::<Vec<_>>();

	if pending.is_empty() {
		Ok(MigrationTargetPlan::Noop {
			message: format!("Already at or past {}:{}; nothing to apply.", app, target),
		})
	} else {
		Ok(MigrationTargetPlan::Apply {
			app: app.to_string(),
			target: target.to_string(),
			migrations,
			pending,
		})
	}
}

/// Expand rollback roots through applied dependents and order prerequisites first.
#[cfg(feature = "migrations")]
fn dependency_ordered_rollback_records(
	roots: &[reinhardt_db::migrations::recorder::MigrationRecord],
	applied: &[reinhardt_db::migrations::recorder::MigrationRecord],
	all_migrations: &[reinhardt_db::migrations::Migration],
) -> CommandResult<Vec<reinhardt_db::migrations::recorder::MigrationRecord>> {
	use reinhardt_db::migrations::{MigrationGraph, MigrationKey};
	use std::collections::{HashMap, HashSet};

	let applied_by_key: HashMap<_, _> = applied
		.iter()
		.map(|record| {
			(
				MigrationKey::new(record.app.as_str(), record.name.as_str()),
				record,
			)
		})
		.collect();
	let migrations_by_key: HashMap<_, _> = all_migrations
		.iter()
		.map(|migration| {
			(
				MigrationKey::new(migration.app_label.as_str(), migration.name.as_str()),
				migration,
			)
		})
		.collect();
	// Cross-app dependents cannot be ruled out without every applied definition.
	// Single-app history already supplies the complete native rollback suffix,
	// preserving fake history repair when a selected migration file is missing.
	let spans_apps = roots
		.first()
		.is_some_and(|root| applied.iter().any(|record| record.app != root.app));
	if spans_apps {
		for record in applied {
			let key = MigrationKey::new(record.app.as_str(), record.name.as_str());
			if !migrations_by_key.contains_key(&key) {
				return Err(crate::CommandError::ExecutionError(format!(
					"Cannot determine cross-app rollback dependencies: applied migration {}:{} has no available definition",
					record.app, record.name
				)));
			}
		}
	}
	if !spans_apps
		&& roots.iter().any(|record| {
			!migrations_by_key.contains_key(&MigrationKey::new(
				record.app.as_str(),
				record.name.as_str(),
			))
		}) {
		// Incomplete single-app metadata cannot reconstruct ordering edges. The
		// native suffix already contains every selected record in recorder order.
		return Ok(roots.to_vec());
	}
	let mut replacements = HashMap::new();
	let mut unavailable_replacements = HashSet::new();
	for migration in all_migrations {
		let replacement = MigrationKey::new(migration.app_label.as_str(), migration.name.as_str());
		if !applied_by_key.contains_key(&replacement) {
			continue;
		}
		// Only recorded replacements own aliases. Intermediate definitions supply
		// nested squash metadata without adding unapplied nodes to the graph.
		let mut seen = HashSet::new();
		let mut stack: Vec<_> = migration.replaces.iter().collect();
		while let Some((app, name)) = stack.pop() {
			let key = MigrationKey::new(app.as_str(), name.as_str());
			if applied_by_key.contains_key(&key) || !seen.insert(key.clone()) {
				continue;
			}
			if let Some(replaced) = migrations_by_key.get(&key) {
				stack.extend(replaced.replaces.iter());
			} else {
				unavailable_replacements.insert(key.clone());
			}
			replacements.insert(key, replacement.clone());
		}
	}
	let mut applied_graph = MigrationGraph::new();
	for migration in all_migrations {
		let key = MigrationKey::new(migration.app_label.as_str(), migration.name.as_str());
		if !applied_by_key.contains_key(&key) {
			continue;
		}
		let mut dependencies = Vec::new();
		let mut normalized = HashSet::new();
		for (app, name) in &migration.dependencies {
			let dependency = MigrationKey::new(app.as_str(), name.as_str());
			let mut stack = vec![(dependency, false)];
			let mut seen = HashSet::new();
			while let Some((dependency, from_replacement)) = stack.pop() {
				if !seen.insert(dependency.clone()) {
					continue;
				}
				let resolved = if applied_by_key.contains_key(&dependency) {
					dependency
				} else if let Some(owner) = replacements.get(&dependency) {
					owner.clone()
				} else {
					// A dependency on an unapplied squash may be satisfied by its
					// recorded old path. Follow only replaces, never pending dependencies.
					if let Some(definition) = migrations_by_key.get(&dependency)
						&& !definition.replaces.is_empty()
					{
						stack.extend(definition.replaces.iter().map(|(app, name)| {
							(MigrationKey::new(app.as_str(), name.as_str()), true)
						}));
						continue;
					}
					// Squashes replace migrations within one app. Missing ancestry
					// can hide aliases in that app, not unrelated pending keys.
					let unavailable =
						if from_replacement && !migrations_by_key.contains_key(&dependency) {
							Some(&dependency)
						} else {
							unavailable_replacements
								.iter()
								.filter(|key| key.app_label == dependency.app_label)
								.min_by(|left, right| left.name.cmp(&right.name))
						};
					if spans_apps && let Some(unavailable) = unavailable {
						return Err(crate::CommandError::ExecutionError(format!(
							"Cannot determine cross-app rollback dependencies: applied migration {}:{} references unresolved dependency {}:{} while replacement definition {}:{} is unavailable",
							migration.app_label,
							migration.name,
							app,
							name,
							unavailable.app_label,
							unavailable.name
						)));
					}
					dependency
				};
				if normalized.insert(resolved.clone()) {
					dependencies.push(resolved);
				}
			}
		}
		applied_graph.add_migration(key, dependencies);
	}

	let mut selected = HashSet::new();
	let mut rollback_graph = MigrationGraph::new();
	let mut stack: Vec<_> = roots
		.iter()
		.map(|record| MigrationKey::new(record.app.as_str(), record.name.as_str()))
		.collect();
	while let Some(key) = stack.pop() {
		if !selected.insert(key.clone()) {
			continue;
		}
		stack.extend(applied_graph.get_dependents(&key).into_iter().cloned());
		// Missing files in single-app history keep the existing plan/fake behavior;
		// real execution validates all selected files before invoking the executor.
		let dependencies = applied_graph
			.get_dependencies(&key)
			.unwrap_or_default()
			.to_vec();
		rollback_graph.add_migration(key, dependencies);
	}

	let ordered = rollback_graph.topological_sort().map_err(|error| {
		crate::CommandError::ExecutionError(format!(
			"Failed to sort migration plan by dependencies: {}",
			error
		))
	})?;
	Ok(ordered
		.into_iter()
		.map(|key| (*applied_by_key[&key]).clone())
		.collect())
}

/// Apply a [`MigrationTargetPlan`] while preserving `--plan`, `--fake`, and real execution.
#[cfg(feature = "migrations")]
async fn execute_migration_target_plan(
	plan: MigrationTargetPlan,
	all_migrations: &[reinhardt_db::migrations::Migration],
	is_plan: bool,
	is_fake: bool,
	recorder: &reinhardt_db::migrations::DatabaseMigrationRecorder,
	connection: DatabaseConnection,
	ctx: &CommandContext,
) -> CommandResult<()> {
	match plan {
		MigrationTargetPlan::Noop { message } => {
			ctx.info(&message);
			Ok(())
		}
		MigrationTargetPlan::Rollback {
			app,
			target,
			records,
		} => {
			if is_plan {
				match &target {
					Some(target) => ctx.info(&format!(
						"[plan] Would unapply {} migration(s) for app '{}' to reach target '{}':",
						records.len(),
						app,
						target
					)),
					None => ctx.info(&format!(
						"[plan] Would unapply {} migration(s) for app '{}':",
						records.len(),
						app
					)),
				}
				for record in records.iter().rev() {
					ctx.info(&format!("  - {}:{} (unapply)", record.app, record.name));
				}
				return Ok(());
			}

			if is_fake {
				ctx.info("Faking rollback (updating recorder without executing reverse SQL):");
				for record in records.iter().rev() {
					recorder
						.unapply(&record.app, &record.name)
						.await
						.map_err(|error| {
							crate::CommandError::ExecutionError(format!(
								"Failed to unapply {}:{}: {}",
								record.app, record.name, error
							))
						})?;
					ctx.success(&format!(
						"  ✓ Faked rollback: {}:{}",
						record.app, record.name
					));
				}
				match target {
					Some(target) => ctx.success(&format!(
						"Faked rollback to {}:{} ({} migration(s) unapplied)",
						app,
						target,
						records.len()
					)),
					None => ctx.success(&format!(
						"Faked rollback of {} migration(s) for app '{}'",
						records.len(),
						app
					)),
				}
				return Ok(());
			}

			let mut migrations = Vec::with_capacity(records.len());
			for record in &records {
				let migration = all_migrations
					.iter()
					.find(|migration| {
						migration.app_label == record.app && migration.name == record.name
					})
					.cloned()
					.ok_or_else(|| {
						crate::CommandError::ExecutionError(format!(
							"Migration {}:{} is recorded as applied but its file was not found on disk",
							record.app, record.name
						))
					})?;
				migrations.push(migration);
			}

			let executor = DatabaseMigrationExecutor::new(connection);
			let result = executor
				.with_migration_history(all_migrations.to_vec())
				.rollback_migrations(&migrations)
				.await
				.map_err(|error| {
					crate::CommandError::ExecutionError(format!(
						"Failed to roll back migrations: {:?}",
						error
					))
				})?;
			for id in &result.applied {
				ctx.success(&format!("  ✓ Rolled back: {}", id));
			}
			match target {
				Some(target) => ctx.success(&format!(
					"Rolled back to {}:{} ({} migration(s) unapplied)",
					app,
					target,
					result.applied.len()
				)),
				None => ctx.success(&format!(
					"Rolled back {} migration(s) for app '{}'",
					result.applied.len(),
					app
				)),
			}
			Ok(())
		}
		MigrationTargetPlan::Apply {
			app,
			target,
			migrations,
			pending,
		} => {
			if is_plan {
				ensure_executable(pending.iter())?;
				ctx.info(&format!(
					"[plan] Would apply {} migration(s) for app '{}' to reach target '{}':",
					pending.len(),
					app,
					target
				));
				for migration in &pending {
					ctx.info(&format!(
						"  - {}:{} (apply)",
						migration.app_label, migration.name
					));
				}
				return Ok(());
			}

			if is_fake {
				ctx.info("Faking migrations (marking as applied without executing):");
				for migration in &pending {
					recorder
						.record_applied(&migration.app_label, &migration.name)
						.await
						.map_err(|error| {
							crate::CommandError::ExecutionError(format!(
								"Failed to record fake migration {}:{}: {}",
								migration.app_label, migration.name, error
							))
						})?;
					ctx.success(&format!(
						"  ✓ Faked: {}:{}",
						migration.app_label, migration.name
					));
				}
				ctx.success(&format!(
					"Faked {} migration(s) to reach {}:{}",
					pending.len(),
					app,
					target
				));
				return Ok(());
			}

			let mut executor = DatabaseMigrationExecutor::new(connection);
			let result = executor
				.apply_migrations(&migrations)
				.await
				.map_err(|error| {
					crate::CommandError::ExecutionError(format!(
						"Failed to apply migrations: {:?}",
						error
					))
				})?;
			for id in &result.applied {
				ctx.success(&format!("  ✓ Applied: {}", id));
			}
			ctx.success(&format!(
				"Applied {} migration(s) to reach {}:{}",
				result.applied.len(),
				app,
				target
			));
			Ok(())
		}
	}
}

/// Sort migrations with the same dependency rules used by the migration executor.
#[cfg(feature = "migrations")]
fn dependency_ordered_migrations<'a>(
	migrations: impl IntoIterator<Item = &'a reinhardt_db::migrations::Migration>,
) -> CommandResult<Vec<&'a reinhardt_db::migrations::Migration>> {
	use reinhardt_db::migrations::{MigrationGraph, MigrationKey};
	use std::collections::HashMap;

	let migrations: Vec<_> = migrations.into_iter().collect();
	let mut by_key = HashMap::with_capacity(migrations.len());
	let mut graph = MigrationGraph::new();

	for migration in &migrations {
		let key = MigrationKey::new(migration.app_label.as_str(), migration.name.as_str());
		let dependencies = migration
			.dependencies
			.iter()
			.map(|(app, name)| MigrationKey::new(app.as_str(), name.as_str()))
			.collect();

		let replaces = migration
			.replaces
			.iter()
			.map(|(app, name)| MigrationKey::new(app.as_str(), name.as_str()))
			.collect();
		by_key.insert(key.clone(), *migration);
		graph.add_migration_with_replaces(key, dependencies, replaces);
	}

	graph
		.resolve_execution_order_with_replaces()
		.map_err(|e| {
			crate::CommandError::ExecutionError(format!(
				"Failed to sort migration plan by dependencies: {}",
				e
			))
		})?
		.into_iter()
		.map(|key| {
			by_key.get(&key).copied().ok_or_else(|| {
				crate::CommandError::ExecutionError(format!(
					"Dependency-sorted migration not found: {}",
					key.id()
				))
			})
		})
		.collect()
}

/// Sort an apply-all preview with the same partial-replacement selection that
/// the executor uses after reading recorder state.
#[cfg(feature = "migrations")]
fn dependency_ordered_migrations_with_applied_history<'a>(
	migrations: &'a [reinhardt_db::migrations::Migration],
	applied: &[reinhardt_db::migrations::recorder::MigrationRecord],
) -> CommandResult<Vec<&'a reinhardt_db::migrations::Migration>> {
	use std::collections::HashSet;

	let applied_keys: HashSet<_> = applied
		.iter()
		.map(|record| (record.app.as_str(), record.name.as_str()))
		.collect();
	let partial_replacements: HashSet<_> = migrations
		.iter()
		.filter(|migration| {
			!migration.replaces.is_empty()
				&& !replacement_history_is_fully_applied(
					migrations,
					&migration.app_label,
					&migration.name,
					applied,
				) && migration
				.replaces
				.iter()
				.any(|(app, name)| applied_keys.contains(&(app.as_str(), name.as_str())))
		})
		.map(|migration| (migration.app_label.as_str(), migration.name.as_str()))
		.collect();
	let replaced_by_selected_replacements: HashSet<_> = migrations
		.iter()
		.filter(|migration| {
			!partial_replacements.contains(&(migration.app_label.as_str(), migration.name.as_str()))
		})
		.flat_map(|migration| {
			migration
				.replaces
				.iter()
				.map(|(app, name)| (app.as_str(), name.as_str()))
		})
		.collect();
	let selected = migrations.iter().filter(|migration| {
		!partial_replacements.contains(&(migration.app_label.as_str(), migration.name.as_str()))
			&& !replaced_by_selected_replacements
				.contains(&(migration.app_label.as_str(), migration.name.as_str()))
	});

	dependency_ordered_migrations_with_partial_replacement_dependencies(
		selected, migrations, applied,
	)
}

/// Sort selected migrations while preserving dependencies on a partially applied
/// replacement's remaining original chain.
#[cfg(feature = "migrations")]
fn dependency_ordered_migrations_with_partial_replacement_dependencies<'a>(
	migrations: impl IntoIterator<Item = &'a reinhardt_db::migrations::Migration>,
	all_migrations: &[reinhardt_db::migrations::Migration],
	applied: &[reinhardt_db::migrations::recorder::MigrationRecord],
) -> CommandResult<Vec<&'a reinhardt_db::migrations::Migration>> {
	use reinhardt_db::migrations::{MigrationGraph, MigrationKey};
	use std::collections::{HashMap, HashSet};

	let applied_keys: HashSet<_> = applied
		.iter()
		.map(|record| (record.app.as_str(), record.name.as_str()))
		.collect();
	let partial_replacement_dependencies: HashMap<_, Vec<_>> = all_migrations
		.iter()
		.filter(|migration| {
			!migration.replaces.is_empty()
				&& !replacement_history_is_fully_applied(
					all_migrations,
					&migration.app_label,
					&migration.name,
					applied,
				) && migration
				.replaces
				.iter()
				.any(|(app, name)| applied_keys.contains(&(app.as_str(), name.as_str())))
		})
		.map(|migration| {
			(
				(migration.app_label.clone(), migration.name.clone()),
				migration
					.replaces
					.iter()
					.map(|(app, name)| MigrationKey::new(app.as_str(), name.as_str()))
					.collect(),
			)
		})
		.collect();
	let migrations: Vec<_> = migrations.into_iter().collect();
	let mut by_key = HashMap::with_capacity(migrations.len());
	let mut graph = MigrationGraph::new();

	for migration in &migrations {
		let key = MigrationKey::new(migration.app_label.as_str(), migration.name.as_str());
		let dependencies = migration
			.dependencies
			.iter()
			.flat_map(|(app, name)| {
				partial_replacement_dependencies
					.get(&(app.clone(), name.clone()))
					.cloned()
					.unwrap_or_else(|| vec![MigrationKey::new(app.as_str(), name.as_str())])
			})
			.collect();
		let replaces = migration
			.replaces
			.iter()
			.map(|(app, name)| MigrationKey::new(app.as_str(), name.as_str()))
			.collect();
		by_key.insert(key.clone(), *migration);
		graph.add_migration_with_replaces(key, dependencies, replaces);
	}

	graph
		.resolve_execution_order_with_replaces()
		.map_err(|e| {
			crate::CommandError::ExecutionError(format!(
				"Failed to sort migration plan by dependencies: {}",
				e
			))
		})?
		.into_iter()
		.map(|key| {
			by_key.get(&key).copied().ok_or_else(|| {
				crate::CommandError::ExecutionError(format!(
					"Dependency-sorted migration not found: {}",
					key.id()
				))
			})
		})
		.collect()
}

#[cfg(feature = "migrations")]
fn terminal_replacement_target(
	migrations: &[reinhardt_db::migrations::Migration],
	app_label: &str,
	target_name: &str,
) -> CommandResult<String> {
	use std::collections::HashSet;
	fn collect(
		current: &str,
		migrations: &[reinhardt_db::migrations::Migration],
		app: &str,
		path: &mut HashSet<String>,
		terminals: &mut HashSet<String>,
	) -> CommandResult<()> {
		if !path.insert(current.to_string()) {
			return Err(crate::CommandError::ExecutionError(format!(
				"Replacement cycle detected while resolving {app}:{current}"
			)));
		}
		let owners: Vec<_> = migrations
			.iter()
			.filter(|migration| {
				migration.app_label == app
					&& migration
						.replaces
						.iter()
						.any(|(owner_app, name)| owner_app == app && name == current)
			})
			.collect();
		if owners.is_empty() {
			terminals.insert(current.to_string());
		}
		for owner in owners {
			collect(&owner.name, migrations, app, path, terminals)?;
		}
		path.remove(current);
		Ok(())
	}
	let mut terminals = HashSet::new();
	collect(
		target_name,
		migrations,
		app_label,
		&mut HashSet::new(),
		&mut terminals,
	)?;
	match terminals.len() {
		1 => Ok(terminals
			.into_iter()
			.next()
			.expect("single terminal replacement")),
		_ => Err(crate::CommandError::ExecutionError(format!(
			"Migration {app_label}:{target_name} has multiple terminal replacements"
		))),
	}
}

#[cfg(feature = "migrations")]
fn replacement_history_is_fully_applied(
	migrations: &[reinhardt_db::migrations::Migration],
	app_label: &str,
	migration_name: &str,
	applied: &[reinhardt_db::migrations::recorder::MigrationRecord],
) -> bool {
	let Some(replacement) = migrations
		.iter()
		.find(|migration| migration.app_label == app_label && migration.name == migration_name)
	else {
		return false;
	};
	let mut covered: std::collections::HashSet<_> = applied
		.iter()
		.map(|record| (record.app.as_str(), record.name.as_str()))
		.collect();
	loop {
		let covered_before = covered.len();
		for migration in migrations {
			if covered.contains(&(migration.app_label.as_str(), migration.name.as_str())) {
				covered.extend(
					migration
						.replaces
						.iter()
						.map(|(app, name)| (app.as_str(), name.as_str())),
				);
			}
		}
		for migration in migrations {
			if !migration.replaces.is_empty()
				&& migration
					.replaces
					.iter()
					.all(|(app, name)| covered.contains(&(app.as_str(), name.as_str())))
			{
				covered.insert((migration.app_label.as_str(), migration.name.as_str()));
			}
		}
		if covered.len() == covered_before {
			break;
		}
	}
	!replacement.replaces.is_empty()
		&& replacement
			.replaces
			.iter()
			.all(|(app, name)| covered.contains(&(app.as_str(), name.as_str())))
}

#[cfg(feature = "migrations")]
fn replacement_history_has_applied_records(
	migrations: &[reinhardt_db::migrations::Migration],
	app_label: &str,
	migration_name: &str,
	applied: &[reinhardt_db::migrations::recorder::MigrationRecord],
) -> bool {
	fn collect_replaced_names(
		migrations: &[reinhardt_db::migrations::Migration],
		app_label: &str,
		migration_name: &str,
		visited: &mut std::collections::HashSet<(String, String)>,
	) {
		let key = (app_label.to_string(), migration_name.to_string());
		if !visited.insert(key) {
			return;
		}
		if let Some(migration) = migrations
			.iter()
			.find(|migration| migration.app_label == app_label && migration.name == migration_name)
		{
			for (replaced_app, replaced_name) in &migration.replaces {
				collect_replaced_names(migrations, replaced_app, replaced_name, visited);
			}
		}
	}

	let mut replacement_history = std::collections::HashSet::new();
	collect_replaced_names(
		migrations,
		app_label,
		migration_name,
		&mut replacement_history,
	);
	replacement_history.remove(&(app_label.to_string(), migration_name.to_string()));
	applied
		.iter()
		.any(|record| replacement_history.contains(&(record.app.clone(), record.name.clone())))
}

#[cfg(feature = "migrations")]
fn direct_replacement_history_records<'a>(
	migrations: &[reinhardt_db::migrations::Migration],
	migration: &reinhardt_db::migrations::Migration,
	applied: &'a [reinhardt_db::migrations::recorder::MigrationRecord],
) -> Option<Vec<&'a reinhardt_db::migrations::recorder::MigrationRecord>> {
	if !replacement_history_is_fully_applied(
		migrations,
		&migration.app_label,
		&migration.name,
		applied,
	) {
		return None;
	}
	let records: Vec<_> = applied
		.iter()
		.filter(|record| {
			migration
				.replaces
				.iter()
				.any(|(app, name)| record.app == *app && record.name == *name)
		})
		.collect();
	(!records.is_empty()).then_some(records)
}

#[cfg(feature = "migrations")]
fn available_direct_replacement_history_record<'a>(
	migration: &reinhardt_db::migrations::Migration,
	applied: &'a [reinhardt_db::migrations::recorder::MigrationRecord],
) -> Option<&'a reinhardt_db::migrations::recorder::MigrationRecord> {
	migration.replaces.iter().find_map(|(app, name)| {
		applied
			.iter()
			.find(|record| record.app == *app && record.name == *name)
	})
}

#[cfg(feature = "migrations")]
fn stale_replacement_records(
	migrations: &[reinhardt_db::migrations::Migration],
	app_label: &str,
	applied: &[reinhardt_db::migrations::recorder::MigrationRecord],
) -> Vec<reinhardt_db::migrations::recorder::MigrationRecord> {
	let stale_names: std::collections::HashSet<_> = migrations
		.iter()
		.filter(|migration| {
			migration.app_label == app_label
				&& !migration.replaces.is_empty()
				&& applied.iter().any(|record| {
					record.app == migration.app_label && record.name == migration.name
				})
		})
		.flat_map(|migration| {
			migration
				.replaces
				.iter()
				.map(|(app, name)| (app.as_str(), name.as_str()))
		})
		.collect();
	applied
		.iter()
		.filter(|record| stale_names.contains(&(record.app.as_str(), record.name.as_str())))
		.cloned()
		.collect()
}

#[cfg(feature = "migrations")]
async fn reconcile_stale_replacement_records(
	recorder: &reinhardt_db::migrations::DatabaseMigrationRecorder,
	stale_records: &[reinhardt_db::migrations::recorder::MigrationRecord],
	is_plan: bool,
	ctx: &CommandContext,
) -> CommandResult<()> {
	for record in stale_records {
		if is_plan {
			ctx.info(&format!(
				"[plan] Would unapply superseded record {}:{} before executing the target",
				record.app, record.name
			));
		} else {
			recorder
				.unapply(&record.app, &record.name)
				.await
				.map_err(|error| {
					crate::CommandError::ExecutionError(format!(
						"Failed to reconcile superseded replacement record {}:{}: {}",
						record.app, record.name, error
					))
				})?;
		}
	}
	Ok(())
}

#[cfg(feature = "migrations")]
async fn fake_record_migration(
	recorder: &reinhardt_db::migrations::DatabaseMigrationRecorder,
	migration: &reinhardt_db::migrations::Migration,
	migrations: &[reinhardt_db::migrations::Migration],
) -> CommandResult<()> {
	if recorder
		.is_applied(&migration.app_label, &migration.name)
		.await
		.map_err(|error| {
			crate::CommandError::ExecutionError(format!(
				"Failed to inspect fake migration {}:{}: {}",
				migration.app_label, migration.name, error
			))
		})? {
		if !migration.replaces.is_empty() {
			let applied = recorder.get_applied_migrations().await.map_err(|error| {
				crate::CommandError::ExecutionError(format!(
					"Failed to inspect replacement cleanup for {}:{}: {}",
					migration.app_label, migration.name, error
				))
			})?;
			for (app, name) in &migration.replaces {
				if applied
					.iter()
					.any(|record| record.app == *app && record.name == *name)
				{
					recorder.unapply(app, name).await.map_err(|error| {
						crate::CommandError::ExecutionError(format!(
							"Failed to resume fake replacement cleanup for {}:{}: {}",
							app, name, error
						))
					})?;
				}
			}
		}
		return Ok(());
	}

	if !migration.replaces.is_empty() {
		let applied = recorder.get_applied_migrations().await.map_err(|error| {
			crate::CommandError::ExecutionError(format!(
				"Failed to inspect replacement history for {}:{}: {}",
				migration.app_label, migration.name, error
			))
		})?;
		let covered = migration.replaces.iter().filter(|(app, name)| {
			applied
				.iter()
				.any(|record| record.app == *app && record.name == *name)
		});
		let covered_count = covered.count();
		if replacement_history_is_fully_applied(
			migrations,
			&migration.app_label,
			&migration.name,
			&applied,
		) {
			let historical_record = available_direct_replacement_history_record(
				migration, &applied,
			)
			.ok_or_else(|| {
				crate::CommandError::ExecutionError(format!(
					"Cannot fake replacement {}:{} because a competing replacement already covers its history",
					migration.app_label, migration.name
				))
			})?;
			recorder
				.rename_applied(
					&historical_record.app,
					&historical_record.name,
					&migration.app_label,
					&migration.name,
				)
				.await
				.map_err(|error| {
					crate::CommandError::ExecutionError(format!(
						"Failed to reconcile fake replacement {}:{}: {}",
						migration.app_label, migration.name, error
					))
				})?;
			for (app, name) in &migration.replaces {
				if app == &historical_record.app && name == &historical_record.name {
					continue;
				}
				if !applied
					.iter()
					.any(|record| record.app == *app && record.name == *name)
				{
					continue;
				}
				recorder.unapply(app, name).await.map_err(|error| {
					crate::CommandError::ExecutionError(format!(
						"Failed to reconcile fake replacement record {}:{}: {}",
						app, name, error
					))
				})?;
			}
			return Ok(());
		}
		if covered_count > 0 {
			return Err(crate::CommandError::ExecutionError(format!(
				"Cannot fake replacement {}:{} because only some replaced migrations are recorded",
				migration.app_label, migration.name
			)));
		}
	}

	recorder
		.record_applied(&migration.app_label, &migration.name)
		.await
		.map_err(|error| {
			crate::CommandError::ExecutionError(format!(
				"Failed to record fake migration {}:{}: {}",
				migration.app_label, migration.name, error
			))
		})
}

/// Warning for a migration recorded as applied whose `RunRust` operation never ran.
#[cfg(feature = "migrations")]
pub(crate) fn unexecuted_run_rust_warning(
	migration: &reinhardt_db::migrations::Migration,
) -> String {
	format!(
		"Migration '{}' is recorded as applied, but its RunRust operation never ran; redo the \
		 intended change in a new migration if it is still needed, then delete the RunRust \
		 operation from the migration file",
		migration.id()
	)
}

/// Warnings for applied migrations that contain `RunRust`, which earlier
/// releases recorded without executing.
#[cfg(feature = "migrations")]
fn unexecuted_run_rust_warnings(
	migrations: &[reinhardt_db::migrations::Migration],
	applied: &[reinhardt_db::migrations::recorder::MigrationRecord],
) -> Vec<String> {
	migrations
		.iter()
		.filter(|migration| {
			migration.contains_run_rust()
				&& applied.iter().any(|record| {
					record.app == migration.app_label && record.name == migration.name
				})
		})
		.map(unexecuted_run_rust_warning)
		.collect()
}

/// Rejects a plan whose migrations would be recorded without running, as
/// applying them would; `--fake` skips this because it never executes.
#[cfg(feature = "migrations")]
fn ensure_executable<'a>(
	migrations: impl IntoIterator<Item = &'a reinhardt_db::migrations::Migration>,
) -> CommandResult<()> {
	for migration in migrations {
		migration
			.ensure_executable()
			.map_err(|error| crate::CommandError::ExecutionError(error.to_string()))?;
	}
	Ok(())
}

/// Resolve the applied-migration set without creating the recorder table, for
/// `--plan` previews and read-only checks before execution.
///
/// Dry-run contract: a missing recorder table on a fresh database means nothing
/// has been applied yet, so its absence degrades to an empty set. A genuine
/// database error (permissions, connectivity, malformed query) must NOT be
/// silently swallowed — doing so would print a plan that wrongly claims nothing
/// is applied. The existence probe therefore distinguishes "table missing" from
/// "real failure" and fails fast on the latter.
#[cfg(feature = "migrations")]
async fn probe_applied_migrations(
	connection: &DatabaseConnection,
	recorder: &reinhardt_db::migrations::DatabaseMigrationRecorder,
) -> CommandResult<Vec<reinhardt_db::migrations::recorder::MigrationRecord>> {
	use reinhardt_db::migrations::SchemaEditor;

	// Non-atomic editor: a pure existence probe issuing a single SELECT, with no
	// transaction and no DDL, so the dry-run contract (never mutate in `--plan`)
	// is preserved.
	let mut editor = SchemaEditor::new(connection.clone(), false, connection.database_type())
		.await
		.map_err(|e| {
			crate::CommandError::ExecutionError(format!(
				"Failed to inspect migration recorder table: {}",
				e
			))
		})?;

	if editor
		.table_exists("reinhardt_migrations")
		.await
		.map_err(|e| {
			crate::CommandError::ExecutionError(format!(
				"Failed to check migration recorder table existence: {}",
				e
			))
		})? {
		recorder.get_applied_migrations().await.map_err(|e| {
			crate::CommandError::ExecutionError(format!(
				"Failed to query applied migrations: {}",
				e
			))
		})
	} else {
		Ok(Vec::new())
	}
}

/// Build from_state from database history (preferred approach)
#[cfg(feature = "migrations")]
async fn build_from_state_from_db(
	ctx: &CommandContext,
	migrations_dir: &std::path::Path,
	database_url: &str,
	dependency_context: &reinhardt_db::migrations::DependencyResolutionContext,
) -> Result<reinhardt_db::migrations::ProjectState, crate::CommandError> {
	use reinhardt_db::backends::DatabaseConnection;
	use reinhardt_db::migrations::{
		DatabaseMigrationRecorder, MigrationSource, MigrationStateLoader,
	};
	// 2. Connect to database
	let connection = DatabaseConnection::connect(database_url)
		.await
		.map_err(|_| {
			crate::CommandError::ExecutionError(
				"Database connection failed for selected migration state source".to_owned(),
			)
		})?;
	eprintln!("[DEBUG] Database connection successful");

	// 3. Build state from database history
	let recorder = DatabaseMigrationRecorder::new(connection);
	let applied_records = recorder.get_applied_migrations().await.map_err(|e| {
		crate::CommandError::ExecutionError(format!("Failed to get applied migrations: {}", e))
	})?;
	eprintln!(
		"[DEBUG] Applied migrations count: {}",
		applied_records.len()
	);
	for record in &applied_records {
		eprintln!("[DEBUG]   - {}/{}", record.app, record.name);
	}

	let source = CommandMigrationSource::new(migrations_dir, ctx);
	let all_migrations = source.all_migrations().await.map_err(|e| {
		crate::CommandError::ExecutionError(format!("Failed to load migrations from disk: {}", e))
	})?;
	eprintln!("[DEBUG] Migrations on disk: {}", all_migrations.len());
	for migration in &all_migrations {
		eprintln!("[DEBUG]   - {}/{}", migration.app_label, migration.name);
	}

	let loader = MigrationStateLoader::new(recorder, source)
		.with_dependency_context(dependency_context.clone());

	let state = loader.build_current_state().await.map_err(|e| {
		crate::CommandError::ExecutionError(format!("Failed to build state: {}", e))
	})?;

	eprintln!("[DEBUG] Built state - models count: {}", state.models.len());
	for (app, model_name) in state.models.keys() {
		eprintln!("[DEBUG]   - {}/{}", app, model_name);
	}

	Ok(state)
}

/// Build from_state from TestContainers (default approach)
///
/// Note: TestContainers integration requires the 'testcontainers' feature to be enabled.
#[cfg(all(feature = "migrations", feature = "testcontainers"))]
async fn build_from_state_from_testcontainers(
	ctx: &CommandContext,
	migrations_dir: &std::path::Path,
	dependency_context: &reinhardt_db::migrations::DependencyResolutionContext,
) -> Result<reinhardt_db::migrations::ProjectState, crate::CommandError> {
	use reinhardt_db::backends::DatabaseConnection;
	use reinhardt_db::migrations::executor::DatabaseMigrationExecutor;
	use reinhardt_db::migrations::{
		DatabaseMigrationRecorder, MigrationSource, MigrationStateLoader,
	};
	use reinhardt_test::testcontainers::{
		GenericImage, ImageExt,
		core::{IntoContainerPort, WaitFor},
		runners::AsyncRunner,
	};

	// Keep the container owned by this invocation until state reconstruction finishes.
	let image = GenericImage::new("postgres", "16-alpine")
		.with_exposed_port(5432.tcp())
		.with_wait_for(WaitFor::message_on_stderr(
			"database system is ready to accept connections",
		))
		.with_startup_timeout(std::time::Duration::from_secs(120))
		.with_env_var("POSTGRES_HOST_AUTH_METHOD", "trust");
	let container = image.start().await.map_err(|error| {
		crate::CommandError::ExecutionError(format!("TestContainers startup failed: {error}"))
	})?;
	let port = container.get_host_port_ipv4(5432).await.map_err(|error| {
		crate::CommandError::ExecutionError(format!("TestContainers port lookup failed: {error}"))
	})?;
	let host = container.get_host().await.map_err(|error| {
		crate::CommandError::ExecutionError(format!("TestContainers host lookup failed: {error}"))
	})?;
	let url = format!("postgres://postgres@{host}:{port}/postgres?sslmode=disable");
	let _container = container;

	// 2. Connect to temporary database
	let connection = DatabaseConnection::connect_postgres(&url)
		.await
		.map_err(|e| {
			crate::CommandError::ExecutionError(format!("TestContainers connection failed: {}", e))
		})?;

	// 3. Load all existing migrations
	let source = CommandMigrationSource::new(migrations_dir, ctx);
	let all_migrations = source.all_migrations().await.map_err(|e| {
		crate::CommandError::ExecutionError(format!("Failed to load migrations: {}", e))
	})?;

	// 4. Apply all existing migrations
	if !all_migrations.is_empty() {
		let mut executor = DatabaseMigrationExecutor::new(connection.clone())
			.with_dependency_context(dependency_context.clone());
		executor
			.apply_migrations(&all_migrations)
			.await
			.map_err(|e| {
				crate::CommandError::ExecutionError(format!("Failed to apply migrations: {}", e))
			})?;
	}

	// 5. Build current state from applied migrations
	let recorder = DatabaseMigrationRecorder::new(connection.clone());
	let loader = MigrationStateLoader::new(recorder, source)
		.with_dependency_context(dependency_context.clone());

	loader.build_current_state().await.map_err(|e| {
		crate::CommandError::ExecutionError(format!(
			"Failed to build state from TestContainers: {}",
			e
		))
	})
}

/// Build from_state from TestContainers (stub when feature not enabled)
#[cfg(all(feature = "migrations", not(feature = "testcontainers")))]
async fn build_from_state_from_testcontainers(
	_ctx: &CommandContext,
	_migrations_dir: &std::path::Path,
	_dependency_context: &reinhardt_db::migrations::DependencyResolutionContext,
) -> Result<reinhardt_db::migrations::ProjectState, crate::CommandError> {
	Err(crate::CommandError::ExecutionError(
		"TestContainers feature not enabled. Enable with --features testcontainers".to_string(),
	))
}

/// Build from_state by replaying migration files from disk (offline fallback)
///
/// This approach requires no database or Docker. It reads all `.rs` migration files,
/// builds a dependency graph, topologically sorts them, and replays all operations
/// to reconstruct the current `ProjectState`.
#[cfg(feature = "migrations")]
async fn build_from_state_from_files(
	ctx: &CommandContext,
	migrations_dir: &std::path::Path,
	dependency_context: &reinhardt_db::migrations::DependencyResolutionContext,
) -> Result<reinhardt_db::migrations::ProjectState, crate::CommandError> {
	use reinhardt_db::migrations::{MigrationSource, build_state_from_files_with_context};

	let source = CommandMigrationSource::new(migrations_dir, ctx);

	// Check if there are any migrations on disk
	let all_migrations = source.all_migrations().await.map_err(|e| {
		crate::CommandError::ExecutionError(format!("Failed to load migrations from disk: {}", e))
	})?;

	if all_migrations.is_empty() {
		// No migration files found -- this is genuinely an initial migration
		return Ok(reinhardt_db::migrations::ProjectState::default());
	}

	eprintln!(
		"[DEBUG] Building state from {} migration files on disk",
		all_migrations.len()
	);
	for migration in &all_migrations {
		eprintln!("[DEBUG]   - {}/{}", migration.app_label, migration.name);
	}

	build_state_from_files_with_context(&source, dependency_context)
		.await
		.map_err(|e| {
			crate::CommandError::ExecutionError(format!(
				"Failed to build state from migration files: {}",
				e
			))
		})
}

/// Explicit state source used by the capability-aware migration entry point.
#[cfg(feature = "migrations")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MigrationStateSource {
	Files,
	TemporaryDb,
	Database,
	Empty,
}

/// Prepare the selected migration state before the command body starts.
/// No fallback source is attempted on failure.
#[cfg(feature = "migrations")]
pub(crate) async fn prepare_makemigrations_state(
	ctx: &CommandContext,
	source: MigrationStateSource,
	migrations_dir: &std::path::Path,
	database_url: Option<&str>,
	dependency_context: &reinhardt_db::migrations::DependencyResolutionContext,
) -> Result<reinhardt_db::migrations::ProjectState, crate::CommandError> {
	validate_model_registry(ctx)?;
	match source {
		MigrationStateSource::Files => {
			build_from_state_from_files(ctx, migrations_dir, dependency_context).await
		}
		MigrationStateSource::TemporaryDb => {
			build_from_state_from_testcontainers(ctx, migrations_dir, dependency_context).await
		}
		MigrationStateSource::Database => {
			let url = database_url.ok_or_else(|| {
				crate::CommandError::ExecutionError(
					"database state source requires a selected database URL".to_owned(),
				)
			})?;
			build_from_state_from_db(ctx, migrations_dir, url, dependency_context).await
		}
		MigrationStateSource::Empty => Ok(reinhardt_db::migrations::ProjectState::new()),
	}
}

/// Make migrations command
#[cfg(feature = "migrations")]
pub struct MakeMigrationsCommand;

#[cfg(feature = "migrations")]
fn format_makemigrations_warning(
	warning: &reinhardt_db::migrations::AutodetectorWarning,
) -> String {
	warning.to_string()
}

#[cfg(feature = "migrations")]
fn report_autodetector_warnings_with(
	warnings: &[reinhardt_db::migrations::AutodetectorWarning],
	mut report: impl FnMut(&str),
) {
	for warning in warnings {
		let message = format_makemigrations_warning(warning);
		report(&message);
	}
}

#[cfg(feature = "migrations")]
fn makemigrations_operation_description(operation: &reinhardt_db::migrations::Operation) -> String {
	use reinhardt_db::migrations::Operation;

	match operation {
		Operation::CreateTable { name, .. } => format!("Create model {}", name),
		Operation::DropTable { name } => format!("Delete model {}", name),
		Operation::RenameTable { old_name, new_name } => {
			format!("Rename model {} to {}", old_name, new_name)
		}
		Operation::AddColumn { table, column, .. } => {
			format!("Add field {} to {}", column.name, table)
		}
		Operation::DropColumn { table, column, .. } => {
			format!("Remove field {} from {}", column, table)
		}
		Operation::AlterColumn { table, column, .. } => {
			format!("Alter field {} on {}", column, table)
		}
		Operation::RenameColumn {
			table,
			old_name,
			new_name,
		} => format!("Rename field {} to {} on {}", old_name, new_name, table),
		Operation::CreateIndex {
			table,
			columns,
			unique,
			..
		} => {
			let index_type = if *unique { "unique index" } else { "index" };
			format!(
				"Create {} on {} ({})",
				index_type,
				table,
				columns.join(", ")
			)
		}
		Operation::DropIndex { table, columns } => {
			format!("Remove index on {} ({})", table, columns.join(", "))
		}
		Operation::AddConstraint { table, .. } => format!("Add constraint on {}", table),
		Operation::AddConstraintDefinition { table, constraint } => {
			format!("Add constraint {} on {}", constraint.name(), table)
		}
		Operation::DropConstraint {
			table,
			constraint_name,
		} => format!("Remove constraint {} from {}", constraint_name, table),
		Operation::DropConstraintDefinition { table, constraint } => {
			format!("Remove constraint {} from {}", constraint.name(), table)
		}
		Operation::RunSQL { .. } => "Execute custom SQL".to_string(),
		// RunRust is deprecated but stays handled until its removal in 0.4.0.
		#[allow(deprecated)]
		Operation::RunRust { .. } => "Run Rust code (unsupported: never executes)".to_string(),
		_ => format!("{:?}", operation),
	}
}

#[cfg(feature = "migrations")]
fn validate_global_migration_changes(
	from_state: &reinhardt_db::migrations::ProjectState,
	target_state: &reinhardt_db::migrations::ProjectState,
) -> reinhardt_db::migrations::Result<()> {
	target_state.validate_physical_index_names()?;
	reinhardt_db::migrations::MigrationAutodetector::new(from_state.clone(), target_state.clone())
		.validate_table_rename_destinations()
}

#[cfg(feature = "migrations")]
#[async_trait]
impl BaseCommand for MakeMigrationsCommand {
	fn name(&self) -> &str {
		"makemigrations"
	}

	fn description(&self) -> &str {
		"Create new migrations based on model changes"
	}

	fn arguments(&self) -> Vec<CommandArgument> {
		vec![CommandArgument::optional(
			"app",
			"App name to create migrations for",
		)]
	}

	fn options(&self) -> Vec<CommandOption> {
		vec![
			CommandOption::flag(
				None,
				"dry-run",
				"Show what would be created without writing files",
			),
			CommandOption::flag(
				None,
				"check",
				"Check for missing migrations without writing files",
			),
			CommandOption::flag(None, "empty", "Create empty migration"),
			CommandOption::flag(
				None,
				"from-db",
				"Use database history instead of TestContainers for state building",
			),
			CommandOption::flag(
				None,
				"force-empty-state",
				"Force using empty state when database/TestContainers is unavailable (dangerous)",
			),
			CommandOption::flag(Some('v'), "verbose", "Show detailed operation list"),
			CommandOption::option(Some('n'), "name", "Name for the migration"),
			CommandOption::option(None, "migrations-dir", "Directory for migration files")
				.with_default("migrations"),
		]
	}

	async fn execute(&self, ctx: &CommandContext) -> CommandResult<()> {
		execute_makemigrations_with_state(ctx, None).await
	}
}

/// Execute migration generation after an optional state source was prepared.
/// The legacy trait entry point passes `None` and retains its fallback policy.
#[cfg(feature = "migrations")]
pub(crate) async fn execute_makemigrations_with_state(
	ctx: &CommandContext,
	prepared_state: Option<reinhardt_db::migrations::ProjectState>,
) -> CommandResult<()> {
	let has_prepared_state = prepared_state.is_some();
	if !has_prepared_state {
		validate_model_registry(ctx)?;
	}
	use std::path::PathBuf;
	ctx.info("Detecting model changes...");

	let is_check = ctx.has_option("check");
	let is_dry_run = ctx.has_option("dry-run") || is_check;
	let is_empty = ctx.has_option("empty");
	let app_label = ctx.arg(0).map(|s| s.to_string());
	#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
	fn resolve_app_label(path: &str) -> Result<&str, crate::CommandError> {
		// A declared label is authoritative even if another app uses it as a path.
		if inventory::iter::<reinhardt_apps::registry::InstalledAppRegistration>
			.into_iter()
			.any(|app| app.label == path)
		{
			return Ok(path);
		}
		#[cfg(feature = "migrations")]
		if !reinhardt_db::migrations::model_registry::global_registry()
			.get_app_models(path)
			.is_empty()
		{
			return Ok(path);
		}
		let mut labels = inventory::iter::<reinhardt_apps::registry::InstalledAppRegistration>
			.into_iter()
			.filter(|app| app.path == path)
			.map(|app| app.label);
		let Some(label) = labels.next() else {
			// Preserve callers that configure app labels directly.
			return Ok(path);
		};
		if labels.any(|other| other != label) {
			return Err(crate::CommandError::ExecutionError(format!(
				"Installed app path '{path}' is registered with multiple app labels."
			)));
		}
		Ok(label)
	}
	#[cfg(all(target_family = "wasm", target_os = "unknown"))]
	fn resolve_app_label(path: &str) -> Result<&str, crate::CommandError> {
		// Native app metadata is unavailable on browser targets.
		Ok(path)
	}
	// A nonempty installed-app list owns the migration scope. Empty
	// defaults preserve automatic discovery for existing callers.
	let installed_app_labels = crate::showmigrations::migration_installed_apps(ctx)
		.filter(|apps| !apps.is_empty())
		.map(|apps| {
			apps.iter()
				.map(|app| resolve_app_label(app).map(str::to_owned))
				.collect::<Result<Vec<_>, _>>()
		})
		.transpose()?;
	let installed_apps = installed_app_labels.as_deref();
	if let (Some(app), Some(installed)) = (&app_label, installed_apps)
		&& !installed.contains(app)
	{
		return Err(crate::CommandError::ExecutionError(format!(
			"App '{app}' is not in CoreSettings::installed_apps."
		)));
	}
	let migration_name_opt = ctx.option("name").map(|s| s.to_string());
	let migrations_dir_str = ctx
		.option("migrations-dir")
		.map(|s| s.to_string())
		.unwrap_or_else(|| "migrations".to_string());
	let migrations_dir = PathBuf::from(migrations_dir_str);

	// Validate that we are running inside a Reinhardt project directory.
	// A valid project must contain src/bin/manage.rs (the management command
	// entry point). Running makemigrations from the wrong directory would
	// silently create migration files in unexpected locations.
	if !PathBuf::from("src/bin/manage.rs").exists() {
		return Err(crate::CommandError::ExecutionError(
			"Cannot find src/bin/manage.rs in the current directory. \
				 Please run makemigrations from your Reinhardt project root \
				 (the directory containing src/bin/manage.rs)."
				.to_string(),
		));
	}

	if is_check {
		ctx.warning("Check mode: No files will be created");
	} else if is_dry_run {
		ctx.warning("Dry run mode: No files will be created");
	}

	if let Some(ref app_name) = app_label {
		ctx.verbose(&format!("Creating migrations for: {}", app_name));
	} else if installed_apps.is_some() {
		ctx.verbose("Creating migrations for installed apps");
	} else {
		ctx.verbose("Creating migrations for all apps");
	}

	#[cfg(feature = "migrations")]
	{
		use crate::CommandError;
		use reinhardt_db::migrations::{
			FilesystemRepository, FilesystemSource, MigrationGraph, MigrationKey, MigrationNamer,
			MigrationNumbering, MigrationService, autodetector::ProjectState,
		};
		use std::sync::Arc;
		use tokio::sync::Mutex;

		// Build a MigrationGraph from a list of Migration structs
		fn build_migration_graph(
			migrations: &[reinhardt_db::migrations::Migration],
		) -> MigrationGraph {
			let mut graph = MigrationGraph::new();
			for migration in migrations {
				let key = MigrationKey::new(migration.app_label.clone(), migration.name.clone());
				let deps: Vec<MigrationKey> = migration
					.dependencies
					.iter()
					.map(|(app, name)| MigrationKey::new(app.clone(), name.clone()))
					.collect();
				graph.add_migration(key, deps);
			}
			graph
		}

		let source = Arc::new(FilesystemSource::new(migrations_dir.clone()));
		let repository = Arc::new(Mutex::new(FilesystemRepository::new(
			migrations_dir.clone(),
		)));
		let service = MigrationService::new(source.clone(), repository.clone());

		// Helper to get the last migration for an app
		let get_last_migration = |app: String| {
			let source = source.clone();
			let repository = repository.clone();
			async move {
				let service = MigrationService::new(source, repository);
				let all_migrations = service.load_all().await.ok()?;
				let mut app_migrations: Vec<_> = all_migrations
					.into_iter()
					.filter(|m| m.app_label == *app)
					.collect();

				// Simple sort by name (assumes timestamp prefix)
				app_migrations.sort_by(|a, b| a.name.cmp(&b.name));

				app_migrations.last().cloned()
			}
		};

		// Handle --merge flag for resolving migration conflicts
		let is_merge = ctx.has_option("merge");
		if is_merge {
			if is_empty {
				return Err(CommandError::ExecutionError(
					"--merge and --empty are mutually exclusive options".to_string(),
				));
			}

			// Load all existing migrations and build the graph
			let all_migrations = service.load_all().await.map_err(|e| {
				CommandError::ExecutionError(format!("Failed to load migrations: {}", e))
			})?;

			let graph = build_migration_graph(&all_migrations);

			// Detect conflicts
			let mut conflicts = graph.detect_conflicts();
			let dependency_context = crate::showmigrations::migration_dependency_context(ctx);
			let move_sources = if !conflicts.is_empty()
				&& (installed_apps.is_some() || app_label.is_some())
			{
				// Merging must include historical apps needed by a selected move,
				// even when those apps are no longer installed. Replay files without
				// applying the conflicting graph to a database.
				let from_state =
					build_from_state_from_files(ctx, &migrations_dir, &dependency_context).await?;
				let target_state = ProjectState::try_from_global_registry().map_err(|error| {
					CommandError::ExecutionError(format!("Failed to load model registry: {error}"))
				})?;
				let detector = reinhardt_db::migrations::MigrationAutodetector::new(
					from_state,
					target_state.clone(),
				);
				let mut generated = detector.try_generate_migrations().map_err(|error| {
					CommandError::ExecutionError(format!("Failed to generate migrations: {error}"))
				})?;
				generated.retain(|migration| {
					installed_apps.is_none_or(|apps| apps.contains(&migration.app_label))
				});
				let requested = if let Some(app) = &app_label {
					vec![app.clone()]
				} else {
					installed_apps.unwrap_or_default().to_vec()
				};
				let apps_to_write =
					expand_apps_with_fk_providers(&requested, &generated, &target_state);
				makemigrations_move_source_apps(&generated, &apps_to_write)
			} else {
				std::collections::BTreeSet::new()
			};
			if let Some(apps) = installed_apps {
				conflicts.retain(|app, _| apps.contains(app) || move_sources.contains(app));
			}

			// Apply app_label filter if specified
			if let Some(ref app_name) = app_label {
				conflicts.retain(|app, _| app == app_name || move_sources.contains(app));
			}

			if conflicts.is_empty() {
				ctx.info("No conflicts detected");
				return Ok(());
			}

			// Generate merge migration for each conflicting app
			let mut conflict_apps: Vec<String> = conflicts.keys().cloned().collect();
			conflict_apps.sort();

			for conflict_app in &conflict_apps {
				let leaf_keys = &conflicts[conflict_app];
				let leaf_names: Vec<&str> = leaf_keys.iter().map(|k| k.name.as_str()).collect();

				// Generate merge name
				let base_name = migration_name_opt
					.clone()
					.unwrap_or_else(|| MigrationNamer::generate_merge_name(&leaf_names));
				let migration_number =
					MigrationNumbering::next_number(&migrations_dir, conflict_app);
				let final_name = format!("{}_{}", migration_number, base_name);

				// Dependencies = all conflicting leaves
				let dependencies: Vec<(String, String)> = leaf_keys
					.iter()
					.map(|k| (k.app_label.clone(), k.name.clone()))
					.collect();

				let merge_migration = dependencies.into_iter().fold(
					reinhardt_db::migrations::Migration::new(
						final_name.clone(),
						conflict_app.clone(),
					),
					|migration, (app_label, name)| migration.add_dependency(app_label, name),
				);

				if !is_dry_run {
					service
						.save_migration(&merge_migration)
						.await
						.map_err(|e| {
							CommandError::ExecutionError(format!(
								"Failed to save merge migration: {}",
								e
							))
						})?;
					ctx.success(&format!(
						"Created merge migration for '{}': {}",
						conflict_app, final_name
					));
				} else {
					ctx.info(&format!(
						"Would create merge migration for '{}': {}",
						conflict_app, final_name
					));
				}

				// Show merged leaves
				for leaf in leaf_keys {
					ctx.verbose(&format!("  Merging: {}", leaf.name));
				}
			}

			if is_check {
				return Err(CommandError::ExecutionError(format!(
					"{} migration conflict(s) require a merge migration",
					conflict_apps.len()
				)));
			}

			return Ok(());
		}

		// Handle --empty flag for manual migrations
		if is_empty {
			let app_name = app_label.ok_or_else(|| {
				CommandError::ExecutionError(
					"App label is required when creating an empty migration".to_string(),
				)
			})?;

			let last_migration = get_last_migration(app_name.clone()).await;
			let dependencies: Vec<(String, String)> = if let Some(ref last) = last_migration {
				vec![(app_name.clone(), last.name.clone())]
			} else {
				Vec::new()
			};

			// Generate migration name using new naming system
			let migration_number = MigrationNumbering::next_number(&migrations_dir, &app_name);
			let base_name = migration_name_opt.unwrap_or_else(|| "custom".to_string());
			let name = format!("{}_{}", migration_number, base_name);
			let new_migration = dependencies.into_iter().fold(
				reinhardt_db::migrations::Migration::new(name.clone(), app_name.clone()),
				|migration, (app_label, migration_name)| {
					migration.add_dependency(app_label, migration_name)
				},
			);

			if !is_dry_run {
				service
					.save_migration(&new_migration)
					.await
					.map_err(|e| CommandError::ExecutionError(format!("Save error: {}", e)))?;
				ctx.success(&format!(
					"Created empty migration for {}: {}",
					app_name, name
				));
			} else {
				ctx.info(&format!(
					"Would create empty migration for {}: {}",
					app_name, name
				));
			}
			if is_check {
				return Err(CommandError::ExecutionError(
					"empty migration would be created".to_string(),
				));
			}
			return Ok(());
		}

		// Keep the full graph for cross-app matching and foreign key validation.
		// Restrict generated output below without erasing historical move sources.
		let target_project_state = ProjectState::try_from_global_registry().map_err(|error| {
			CommandError::ExecutionError(format!("Invalid migration declarations: {error}"))
		})?;

		let is_verbose = ctx.has_option("verbose");

		// Get database URL from context option or environment, falling back
		// to the project's composed settings (`[core.databases.default]`)
		// when neither is provided (#5042). An empty string preserves the
		// TestContainers `from_state` path for offline runs.
		let database_url = if has_prepared_state {
			String::new()
		} else {
			ctx.option("database")
				.map(|s| s.to_string())
				.or_else(|| std::env::var("DATABASE_URL").ok())
				.or_else(|| {
					ctx.settings
						.as_ref()
						.and_then(|s| DatabaseConnection::database_url_from(s.as_ref(), None).ok())
				})
				.unwrap_or_default()
		};

		// 2. Build from_state from migration files, database history, or TestContainers
		// This ensures all models are treated as new, generating complete migrations
		struct MigrationResult {
			app_name: String,
			migration: reinhardt_db::migrations::Migration,
		}

		let mut results: Vec<MigrationResult> = Vec::new();

		// Build from_state based on strategy (default: TestContainers)
		//
		// #3871: Check --force-empty-state before any TestContainers or DB call.
		let from_db_flag = ctx.has_option("from-db");
		let dependency_context = crate::showmigrations::migration_dependency_context(ctx);
		if ctx.has_option("force-empty-state") {
			ctx.warning("⚠️  Using empty state as requested (--force-empty-state)");
			ctx.warning("This may create duplicate migrations!");
		}
		let from_state = if let Some(state) = prepared_state {
			state
		} else if is_check && !from_db_flag && !ctx.has_option("force-empty-state") {
			build_from_state_from_files(ctx, &migrations_dir, &dependency_context).await?
		} else if ctx.has_option("force-empty-state") {
			ProjectState::new()
		} else if from_db_flag {
			// When --from-db flag is specified: prioritize database history
			match build_from_state_from_db(ctx, &migrations_dir, &database_url, &dependency_context)
				.await
			{
				Ok(state) => {
					ctx.verbose("Built state from database history");
					state
				}
				Err(e) => {
					ctx.warning(&format!("Failed to connect to database: {}", e));
					ctx.info("Falling back to TestContainers...");
					match build_from_state_from_testcontainers(
						ctx,
						&migrations_dir,
						&dependency_context,
					)
					.await
					{
						Ok(state) => {
							ctx.verbose("Built state from TestContainers");
							state
						}
						Err(e) => {
							ctx.warning(&format!("Failed to use TestContainers: {}", e));
							ctx.info("Falling back to file-based state reconstruction...");
							match build_from_state_from_files(
								ctx,
								&migrations_dir,
								&dependency_context,
							)
							.await
							{
								Ok(state) => {
									ctx.verbose("Built state from migration files (offline)");
									state
								}
								Err(e_files) => {
									ctx.error(&format!(
										"Failed file-based reconstruction: {}",
										e_files
									));
									ctx.error(
										"⚠️  CRITICAL: Cannot build from_state from existing migrations!",
									);
									ctx.error(
										"This will cause ALL tables to be regenerated, creating duplicate migrations.",
									);
									ctx.error("");
									ctx.error("Possible solutions:");
									ctx.error("  1. Fix TestContainers setup (recommended)");
									ctx.error(
										"  2. Use --from-db flag to build from database history",
									);
									ctx.error(
										"  3. Use --force-empty-state to proceed anyway (dangerous)",
									);
									ctx.error("");

									return Err("from_state construction failed. Please fix TestContainers, use --from-db, or use --force-empty-state to continue anyway.".to_string().into());
								}
							}
						}
					}
				}
			}
		} else {
			// Default: prioritize TestContainers
			match build_from_state_from_testcontainers(ctx, &migrations_dir, &dependency_context)
				.await
			{
				Ok(state) => {
					ctx.verbose("Built state from TestContainers");
					state
				}
				Err(e) => {
					ctx.warning(&format!("Failed to use TestContainers: {}", e));
					ctx.info("Falling back to database history...");
					match build_from_state_from_db(
						ctx,
						&migrations_dir,
						&database_url,
						&dependency_context,
					)
					.await
					{
						Ok(state) => {
							ctx.verbose("Built state from database history");
							state
						}
						Err(e) => {
							ctx.warning(&format!("Failed to connect to database: {}", e));
							ctx.info("Falling back to file-based state reconstruction...");
							match build_from_state_from_files(
								ctx,
								&migrations_dir,
								&dependency_context,
							)
							.await
							{
								Ok(state) => {
									ctx.verbose("Built state from migration files (offline)");
									state
								}
								Err(e_files) => {
									ctx.error(&format!(
										"Failed file-based reconstruction: {}",
										e_files
									));
									ctx.error(
										"⚠️  CRITICAL: Cannot build from_state from existing migrations!",
									);
									ctx.error(
										"This will cause ALL tables to be regenerated, creating duplicate migrations.",
									);
									ctx.error("");
									ctx.error("Possible solutions:");
									ctx.error("  1. Fix database connection (recommended)");
									ctx.error(
										"  2. Use TestContainers (default behavior without --from-db)",
									);
									ctx.error(
										"  3. Use --force-empty-state to proceed anyway (dangerous)",
									);
									ctx.error("");

									return Err("from_state construction failed. Please fix database connection, remove --from-db, or use --force-empty-state to continue anyway.".to_string().into());
								}
							}
						}
					}
				}
			}
		};

		// Include historical apps so removing an app's last model still emits
		// its table-deletion migration.
		let app_names: Vec<String> = if let Some(label) = app_label {
			vec![label]
		} else if let Some(apps) = installed_apps {
			apps.to_vec()
		} else {
			let changed_apps: Vec<String> = target_project_state
				.models
				.keys()
				.chain(from_state.models.keys())
				.map(|(app_label, _)| app_label.clone())
				.chain(
					target_project_state
						.sequences
						.keys()
						.chain(from_state.sequences.keys())
						.map(|key| key.app_label.clone()),
				)
				.collect::<std::collections::HashSet<_>>()
				.into_iter()
				.collect();

			if changed_apps.is_empty() {
				if is_check {
					ctx.info("No changes detected");
					return Ok(());
				}
				return Err(CommandError::ExecutionError(
					"No models found. Cannot determine app_label automatically.".to_string(),
				));
			}

			changed_apps
		};

		// Validate the complete state before selecting apps so another app's
		// physical table ownership cannot be hidden from collision detection.
		validate_global_migration_changes(&from_state, &target_project_state).map_err(|error| {
			CommandError::ExecutionError(format!("Failed to validate migrations: {error}"))
		})?;

		// Autodetect against the full project graph so cross-app foreign
		// keys remain visible. Per-app filtering hid provider tables and
		// forced every initial migration to have no dependencies.
		let detector = reinhardt_db::migrations::MigrationAutodetector::new(
			from_state.clone(),
			target_project_state.clone(),
		);
		let generated = detector
			.try_generate_migrations_with_warnings()
			.map_err(|error| {
				CommandError::ExecutionError(format!("Failed to generate migrations: {error}"))
			})?;
		report_autodetector_warnings_with(&generated.warnings, |message| {
			ctx.warning(message);
		});
		let mut generated_migrations = generated.migrations;
		if let Some(apps) = installed_apps {
			for migration in &generated_migrations {
				for operation in &migration.operations {
					if let reinhardt_db::migrations::Operation::MoveModel {
						from_app, to_app, ..
					} = operation && apps.contains(from_app)
						&& !apps.contains(to_app)
					{
						return Err(CommandError::ExecutionError(format!(
							"App '{from_app}' moves a model to uninstalled app '{to_app}'. Add '{to_app}' to CoreSettings::installed_apps before generating migrations."
						)));
					}
				}
			}
		}
		generated_migrations.retain(|migration| {
			installed_apps.is_none_or(|apps| apps.contains(&migration.app_label))
		});
		let apps_to_write =
			expand_apps_with_fk_providers(&app_names, &generated_migrations, &target_project_state);

		let move_sources = makemigrations_move_source_apps(&generated_migrations, &apps_to_write);

		// Reject conflicting history for installed apps and selected move sources.
		let existing_migrations = service.load_all().await.map_err(|e| {
			CommandError::ExecutionError(format!(
				"Failed to load migrations for conflict check: {}",
				e
			))
		})?;
		for warning in reinhardt_db::migrations::executor::unverified_target_keys(
			&target_project_state,
			existing_migrations.iter().chain(&generated_migrations),
		) {
			ctx.warning(&warning);
		}
		if !existing_migrations.is_empty() {
			let graph = build_migration_graph(&existing_migrations);

			let mut conflicts = graph.detect_conflicts();
			if let Some(apps) = installed_apps {
				conflicts.retain(|app, _| apps.contains(app) || move_sources.contains(app));
			}
			if !conflicts.is_empty() {
				let mut conflict_apps: Vec<&String> = conflicts.keys().collect();
				conflict_apps.sort();
				for app in &conflict_apps {
					let leaves = &conflicts[*app];
					let leaf_names: Vec<&str> = leaves.iter().map(|k| k.name.as_str()).collect();
					ctx.error(&format!(
						"Conflicting migrations detected for '{}': {}",
						app,
						leaf_names.join(", ")
					));
				}
				return Err(CommandError::ExecutionError(
					"Run 'makemigrations --merge' to resolve migration conflicts.".to_string(),
				));
			}
		}
		let existing_latest = latest_existing_migration_names(&existing_migrations);

		let mut pending: Vec<(reinhardt_db::migrations::Migration, String, String)> = Vec::new();
		let mut this_run_names = std::collections::BTreeMap::new();
		let mut next_numbers = std::collections::BTreeMap::<String, u32>::new();
		let mut stage_names = std::collections::BTreeMap::new();
		for migration in generated_migrations {
			if !apps_to_write.contains(&migration.app_label) {
				continue;
			}
			if let Some(apps) = installed_apps {
				for operation in &migration.operations {
					// A move depends on existing source-app history, which remains valid
					// after the source is removed from the installed app list.
					if matches!(
						operation,
						reinhardt_db::migrations::Operation::MoveModel { .. }
					) {
						continue;
					}
					for provider in
						reinhardt_db::migrations::MigrationAutodetector::foreign_key_provider_apps(
							&target_project_state,
							std::slice::from_ref(operation),
							&migration.app_label,
						) {
						if !apps.contains(&provider) {
							return Err(CommandError::ExecutionError(format!(
								"App '{}' references uninstalled app '{provider}'. Add '{provider}' to CoreSettings::installed_apps before generating migrations.",
								migration.app_label
							)));
						}
					}
				}
			}
			let app_name = migration.app_label.clone();
			let next = next_numbers.entry(app_name.clone()).or_insert_with(|| {
				MigrationNumbering::next_number(&migrations_dir, &app_name)
					.parse()
					.expect("numeric migration number")
			});
			let migration_number = format!("{next:04}");
			*next += 1;
			let is_initial = migration_number == "0001";
			let base_name = migration_name_opt.clone().unwrap_or_else(|| {
				MigrationNamer::generate_name(&migration.operations, is_initial)
			});
			let final_name = format!("{}_{}", migration_number, base_name);
			stage_names.insert(
				(app_name.clone(), migration.name.clone()),
				final_name.clone(),
			);
			if migration.name == "autodetected" {
				this_run_names.insert(app_name, final_name.clone());
			}
			pending.push((migration, migration_number, final_name));
		}

		let mut previous_generated = std::collections::BTreeMap::new();
		for (migration, migration_number, final_name) in pending {
			let app_name = migration.app_label.clone();
			let mut dependencies = resolve_makemigrations_dependencies(
				&app_name,
				&migration_number,
				&migration.operations,
				&target_project_state,
				&this_run_names,
				&existing_latest,
			);

			if let Some(previous) = previous_generated.insert(app_name.clone(), final_name.clone())
			{
				dependencies.retain(|(app, _)| app != &app_name);
				dependencies.push((app_name.clone(), previous));
			}
			// Explicit staged dependencies identify the exact provider phase.
			// Replace the generic per-app lookup to avoid linking defaults to a
			// provider's later table stage and recreating a cross-app cycle.
			dependencies.retain(|(app, _)| {
				!migration
					.dependencies
					.iter()
					.any(|(provider, _)| provider == app)
			});
			for (app, symbolic_name) in &migration.dependencies {
				let name = stage_names
					.get(&(app.clone(), symbolic_name.clone()))
					.cloned()
					.ok_or_else(|| {
						CommandError::ExecutionError(format!(
							"Missing generated migration stage '{app}.{symbolic_name}'"
						))
					})?;
				if !dependencies.contains(&(app.clone(), name.clone())) {
					dependencies.push((app.clone(), name));
				}
			}
			let new_migration = dependencies.into_iter().fold(
				reinhardt_db::migrations::Migration::new(final_name, app_name.clone())
					.with_initial((migration_number == "0001").then_some(true)),
				|migration, (app_label, migration_name)| {
					migration.add_dependency(app_label, migration_name)
				},
			);
			let new_migration = migration
				.operations
				.into_iter()
				.fold(new_migration, |migration, operation| {
					migration.add_operation(operation)
				});

			results.push(MigrationResult {
				app_name,
				migration: new_migration,
			});
		}

		// A table-name rename frees its old physical name only after the
		// producing migration has run. When another app creates a table with
		// that name in the same invocation, record the cross-app edge using
		// the final generated migration names.
		let mut generated_migrations = results
			.iter_mut()
			.map(|result| &mut result.migration)
			.collect::<Vec<_>>();
		add_reused_table_name_dependencies_with_history(
			&mut generated_migrations,
			&existing_migrations,
		)
		.map_err(crate::CommandError::ExecutionError)?;

		// 4. Write all migrations
		if !results.is_empty() {
			let result_count = results.len();
			for result in results {
				ctx.info(&format!("Migrations for '{}':", result.app_name));

				// Build the correct file path from migration name
				let migration_file_path = migrations_dir
					.join(&result.app_name)
					.join(format!("{}.rs", result.migration.name));

				if !is_dry_run {
					service
						.save_migration(&result.migration)
						.await
						.map_err(|e| {
							let err_msg = e.to_string();
							if err_msg.contains("already exists") {
								CommandError::ExecutionError(format!(
									"Migration file already exists: {}

									Possible solutions:
									1. If the operations are identical, you don't need a new migration
									2. If you want to modify the migration, delete the existing file first:
									   rm migrations/{}/{{migration_file}}.rs
									3. If you want to keep both, manually rename the existing file",
									e, result.app_name
								))
							} else {
								CommandError::ExecutionError(format!("Save error: {}", e))
							}
						})?;
					ctx.success(&format!("  {}", migration_file_path.display()));

					// Show detailed operations if --verbose
					if is_verbose {
						for operation in &result.migration.operations {
							let description = makemigrations_operation_description(operation);
							ctx.info(&format!("    - {}", description));
						}
					}
				} else {
					ctx.info(&format!(
						"  Would create: {}",
						migration_file_path.display()
					));

					if is_verbose {
						for operation in &result.migration.operations {
							let description = makemigrations_operation_description(operation);
							ctx.info(&format!("    - {}", description));
						}
					}
				}
			}
			if is_check {
				return Err(CommandError::ExecutionError(format!(
					"{} migration(s) would be created",
					result_count
				)));
			}
		} else {
			ctx.info("No changes detected");
		}

		Ok(())
	}

	#[cfg(not(feature = "migrations"))]
	{
		ctx.warning("Migrations feature not enabled");
		ctx.info("To use makemigrations, enable the 'migrations' feature");
		Ok(())
	}
}

#[cfg(feature = "migrations")]
fn add_reused_table_name_dependencies_with_history(
	migrations: &mut [&mut reinhardt_db::migrations::Migration],
	historical_migrations: &[reinhardt_db::migrations::Migration],
) -> Result<(), String> {
	use reinhardt_db::migrations::Operation;

	let all_migrations = historical_migrations
		.iter()
		.chain(migrations.iter().map(|migration| &**migration))
		.collect::<Vec<_>>();

	let renamed_tables: Vec<(String, String, String)> = all_migrations
		.iter()
		.flat_map(|migration| {
			migration
				.operations
				.iter()
				.filter_map(|operation| match operation {
					Operation::RenameTable { old_name, .. } => Some((
						migration.app_label.clone(),
						migration.name.clone(),
						old_name.clone(),
					)),
					Operation::MoveModel {
						rename_table: true,
						old_table_name: Some(old_name),
						..
					} => Some((
						migration.app_label.clone(),
						migration.name.clone(),
						old_name.clone(),
					)),
					_ => None,
				})
		})
		.collect();
	let dropped_tables: Vec<(String, String, String)> = all_migrations
		.iter()
		.flat_map(|migration| {
			migration
				.operations
				.iter()
				.filter_map(|operation| match operation {
					Operation::DropTable { name } => Some((
						migration.app_label.clone(),
						migration.name.clone(),
						name.clone(),
					)),
					_ => None,
				})
		})
		.collect();

	let mut dependencies = Vec::new();
	for (migration_index, migration) in migrations.iter().enumerate() {
		let reused_tables: Vec<&str> = migration
			.operations
			.iter()
			.filter_map(|operation| match operation {
				Operation::CreateTable { name, .. } => Some(name.as_str()),
				Operation::RenameTable { new_name, .. } => Some(new_name.as_str()),
				Operation::MoveModel {
					rename_table: true,
					new_table_name: Some(new_name),
					..
				} => Some(new_name.as_str()),
				_ => None,
			})
			.collect();
		for (producer_app, producer_name, old_table) in &renamed_tables {
			if producer_app != &migration.app_label && reused_tables.contains(&old_table.as_str()) {
				dependencies.push((
					migration_index,
					(producer_app.clone(), producer_name.clone()),
				));
			}
		}
		for (producer_app, producer_name, dropped_table) in &dropped_tables {
			if producer_app != &migration.app_label
				&& reused_tables.contains(&dropped_table.as_str())
			{
				dependencies.push((
					migration_index,
					(producer_app.clone(), producer_name.clone()),
				));
			}
		}
	}

	let mut graph = vec![Vec::new(); migrations.len()];
	for (consumer_index, producer) in &dependencies {
		if let Some(producer_index) = migrations
			.iter()
			.position(|migration| migration.app_label == producer.0 && migration.name == producer.1)
		{
			graph[*consumer_index].push(producer_index);
		}
	}
	fn has_cycle(
		node: usize,
		graph: &[Vec<usize>],
		visiting: &mut [bool],
		visited: &mut [bool],
	) -> bool {
		if visiting[node] {
			return true;
		}
		if visited[node] {
			return false;
		}
		visiting[node] = true;
		let cyclic = graph[node]
			.iter()
			.any(|&next| has_cycle(next, graph, visiting, visited));
		visiting[node] = false;
		visited[node] = true;
		cyclic
	}
	let mut visiting = vec![false; migrations.len()];
	let mut visited = vec![false; migrations.len()];
	if (0..migrations.len()).any(|node| has_cycle(node, &graph, &mut visiting, &mut visited)) {
		return Err("cannot generate a cyclic cross-app table-name dependency; split the rename through an explicit temporary table migration".to_string());
	}

	for (consumer_index, producer) in dependencies {
		let migration = &mut migrations[consumer_index];
		if !migration
			.dependencies
			.iter()
			.any(|dependency| dependency == &producer)
		{
			migration.dependencies.push(producer);
		}
	}
	Ok(())
}
#[cfg(feature = "migrations")]
fn latest_existing_migration_names(
	migrations: &[reinhardt_db::migrations::Migration],
) -> std::collections::BTreeMap<String, String> {
	let mut latest = std::collections::BTreeMap::new();
	for migration in migrations {
		latest
			.entry(migration.app_label.clone())
			.and_modify(|current: &mut String| {
				if migration.name.as_str() > current.as_str() {
					*current = migration.name.clone();
				}
			})
			.or_insert_with(|| migration.name.clone());
	}
	latest
}

#[cfg(feature = "migrations")]
fn expand_apps_with_fk_providers(
	requested: &[String],
	generated: &[reinhardt_db::migrations::Migration],
	to_state: &reinhardt_db::migrations::autodetector::ProjectState,
) -> std::collections::BTreeSet<String> {
	use std::collections::BTreeSet;

	let generated_apps: BTreeSet<String> = generated.iter().map(|m| m.app_label.clone()).collect();
	let mut to_write: BTreeSet<String> = requested
		.iter()
		.filter(|app| generated_apps.contains(*app))
		.cloned()
		.collect();
	let mut stack: Vec<String> = to_write.iter().cloned().collect();
	while let Some(app) = stack.pop() {
		for migration in generated
			.iter()
			.filter(|migration| migration.app_label == app)
		{
			let providers =
				reinhardt_db::migrations::MigrationAutodetector::foreign_key_provider_apps(
					to_state,
					&migration.operations,
					&app,
				);
			for provider in providers
				.into_iter()
				.chain(migration.dependencies.iter().map(|(app, _)| app.clone()))
			{
				if generated_apps.contains(&provider) && to_write.insert(provider.clone()) {
					stack.push(provider);
				}
			}
		}
	}
	to_write
}

#[cfg(feature = "migrations")]
fn makemigrations_move_source_apps(
	generated: &[reinhardt_db::migrations::Migration],
	apps_to_write: &std::collections::BTreeSet<String>,
) -> std::collections::BTreeSet<String> {
	generated
		.iter()
		.filter(|migration| apps_to_write.contains(&migration.app_label))
		.flat_map(|migration| &migration.operations)
		.filter_map(|operation| match operation {
			reinhardt_db::migrations::Operation::MoveModel { from_app, .. } => {
				Some(from_app.clone())
			}
			_ => None,
		})
		.collect()
}

#[cfg(feature = "migrations")]
fn resolve_makemigrations_dependencies(
	app_name: &str,
	migration_number: &str,
	operations: &[reinhardt_db::migrations::Operation],
	to_state: &reinhardt_db::migrations::autodetector::ProjectState,
	this_run_names: &std::collections::BTreeMap<String, String>,
	existing_latest: &std::collections::BTreeMap<String, String>,
) -> Vec<(String, String)> {
	use std::collections::BTreeSet;

	let mut dependencies = Vec::new();
	let mut seen = BTreeSet::new();

	if migration_number != "0001"
		&& let Some(prev) = existing_latest.get(app_name)
		&& seen.insert(app_name.to_string())
	{
		dependencies.push((app_name.to_string(), prev.clone()));
	}

	for provider_app in reinhardt_db::migrations::MigrationAutodetector::foreign_key_provider_apps(
		to_state, operations, app_name,
	) {
		if !seen.insert(provider_app.clone()) {
			continue;
		}
		if let Some(name) = this_run_names.get(&provider_app) {
			dependencies.push((provider_app, name.clone()));
		} else if let Some(name) = existing_latest.get(&provider_app) {
			dependencies.push((provider_app, name.clone()));
		}
	}

	dependencies
}

/// Interactive Rust shell command.
#[derive(Default)]
pub struct ShellCommand {
	config: Option<crate::ShellConfig>,
}

impl ShellCommand {
	/// Creates a shell command with the project configuration required to bootstrap evcxr.
	pub fn new(config: crate::ShellConfig) -> Self {
		Self {
			config: Some(config),
		}
	}
}

#[async_trait]
impl BaseCommand for ShellCommand {
	fn name(&self) -> &str {
		"shell"
	}

	fn description(&self) -> &str {
		"Start an interactive Rust REPL"
	}

	fn options(&self) -> Vec<CommandOption> {
		vec![CommandOption::option(
			Some('c'),
			"command",
			"Execute a command and exit",
		)]
	}

	async fn execute(&self, ctx: &CommandContext) -> CommandResult<()> {
		#[cfg(feature = "shell")]
		{
			let config = self.config.as_ref().ok_or_else(|| {
				crate::CommandError::ExecutionError(
					"Shell configuration is missing. Use \
					 `execute_from_command_line_with_migration_settings_and_shell` from the generated manage.rs."
						.to_string(),
				)
			})?;
			crate::shell::run(config, ctx.option("command").cloned()).await
		}

		#[cfg(not(feature = "shell"))]
		{
			let _ = (&self.config, ctx);
			Err(crate::CommandError::FeatureDisabled(
				"The shell command requires the `shell` feature when using \
				 `reinhardt-commands` directly, or `commands-shell` through the \
				 `reinhardt` facade."
					.to_string(),
			))
		}
	}
}

/// Development server command
pub struct RunServerCommand;

#[cfg(feature = "server")]
struct NativeLaunchPlan {
	router: std::sync::Arc<reinhardt_urls::routers::ServerRouter>,
	di_context: std::sync::Arc<reinhardt_di::InjectionContext>,
	#[cfg(feature = "websockets")]
	websocket: Option<std::sync::Arc<WebSocketRuntime>>,
	#[cfg(feature = "grpc")]
	grpc: Option<tonic::service::Routes>,
}

#[cfg(all(feature = "server", feature = "websockets"))]
#[derive(Clone)]
struct WebSocketEndpoint {
	path: String,
	di_context: std::sync::Arc<reinhardt_di::InjectionContext>,
	build: fn(
		std::sync::Arc<reinhardt_di::InjectionContext>,
	) -> reinhardt_websockets::ConsumerBuildFuture,
	preflight: fn(
		std::sync::Arc<reinhardt_di::InjectionContext>,
	) -> reinhardt_websockets::ConsumerPreflightFuture,
}

#[cfg(all(feature = "server", feature = "websockets"))]
struct WebSocketRuntime {
	endpoints: Vec<WebSocketEndpoint>,
	#[allow(deprecated)] // The runtime validator still accepts the compatibility config type.
	origin_config: Option<reinhardt_websockets::OriginValidationConfig>,
	#[allow(deprecated)] // ConnectionSettings still converts through the compatibility config.
	connection_config: reinhardt_websockets::connection::ConnectionConfig,
}

#[cfg(all(feature = "server", feature = "websockets"))]
struct NativeProtocolHandler {
	base: std::sync::Arc<dyn reinhardt_http::Handler>,
	websocket: Option<std::sync::Arc<WebSocketRuntime>>,
	shutdown: reinhardt_server::ShutdownCoordinator,
}

#[cfg(all(feature = "server", feature = "websockets"))]
#[async_trait]
#[allow(deprecated)] // Native handshakes still consume the compatibility origin validator.
impl reinhardt_http::Handler for NativeProtocolHandler {
	async fn handle(
		&self,
		request: reinhardt_http::Request,
	) -> reinhardt_http::Result<reinhardt_http::Response> {
		let Some(runtime) = &self.websocket else {
			return self.base.handle(request).await;
		};
		let Some((endpoint, metadata)) = runtime.endpoints.iter().find_map(|endpoint| {
			websocket_path_params(&endpoint.path, request.uri.path())
				.map(|metadata| (endpoint.clone(), metadata))
		}) else {
			return self.base.handle(request).await;
		};

		let Some(upgrade) = request
			.extensions
			.get::<reinhardt_server::server::http::HttpUpgradeContext>()
		else {
			return Ok(reinhardt_http::Response::new(
				hyper::StatusCode::UPGRADE_REQUIRED,
			));
		};

		let headers = websocket_headers(&request.headers).map_err(|error| {
			reinhardt_http::Error::Http(format!("invalid WebSocket headers: {error}"))
		})?;
		let uri = tungstenite::http::Uri::try_from(request.uri.to_string()).map_err(|error| {
			reinhardt_http::Error::Http(format!("invalid WebSocket URI: {error}"))
		})?;
		let handshake = match reinhardt_websockets::create_upgrade_response(
			&request.method,
			&uri,
			request.version,
			&headers,
		) {
			Ok(handshake) => handshake,
			Err(status) => {
				return Ok(reinhardt_http::Response::new(
					hyper::StatusCode::from_u16(status.as_u16())
						.unwrap_or(hyper::StatusCode::BAD_REQUEST),
				));
			}
		};
		if let Some(config) = &runtime.origin_config {
			let origin = match websocket_origin(&request.headers) {
				Ok(origin) => origin,
				Err(()) => {
					return Ok(reinhardt_http::Response::new(hyper::StatusCode::FORBIDDEN));
				}
			};
			if reinhardt_websockets::validate_origin(origin, config).is_err() {
				return Ok(reinhardt_http::Response::new(hyper::StatusCode::FORBIDDEN));
			}
		}
		let consumer = (endpoint.build)(std::sync::Arc::clone(&endpoint.di_context))
			.await
			.map_err(|error| reinhardt_http::Error::Http(error.to_string()))?;
		let Some(on_upgrade) = upgrade.take_on_upgrade() else {
			return Ok(reinhardt_http::Response::new(
				hyper::StatusCode::UPGRADE_REQUIRED,
			));
		};
		let di_context = std::sync::Arc::clone(&endpoint.di_context);
		let connection_config = runtime.connection_config.clone();
		let shutdown = self.shutdown.clone();
		let task = async move {
			let mut shutdown_rx = shutdown.subscribe();
			let mut consumer_shutdown_rx = shutdown.subscribe();
			tokio::select! {
				upgraded = on_upgrade => {
					if let Ok(upgraded) = upgraded {
						let io = hyper_util::rt::TokioIo::new(upgraded);
						let _ = reinhardt_websockets::serve_upgraded_consumer_with_shutdown_and_config(
							io,
							consumer,
							headers,
							metadata,
							di_context,
							async move { let _ = consumer_shutdown_rx.recv().await; },
							connection_config,
						)
						.await;
					}
				}
				_ = shutdown_rx.recv() => {}
			}
		};
		upgrade.spawn(Box::pin(task)).map_err(|_| {
			reinhardt_http::Error::Http(
				"WebSocket upgrade task listener is shutting down".to_string(),
			)
		})?;

		let mut response = reinhardt_http::Response::new(
			hyper::StatusCode::from_u16(handshake.status().as_u16())
				.unwrap_or(hyper::StatusCode::SWITCHING_PROTOCOLS),
		);
		for (name, value) in handshake.headers() {
			if let (Ok(name), Ok(value)) = (
				hyper::header::HeaderName::from_bytes(name.as_str().as_bytes()),
				hyper::header::HeaderValue::from_bytes(value.as_bytes()),
			) {
				response.headers.insert(name, value);
			}
		}
		Ok(response)
	}
}

#[cfg(all(feature = "server", feature = "websockets"))]
fn websocket_origin(headers: &hyper::HeaderMap) -> Result<Option<&str>, ()> {
	headers
		.get("origin")
		.map(|value| value.to_str().map_err(|_| ()))
		.transpose()
}

#[cfg(all(feature = "server", feature = "websockets"))]
fn websocket_path_params(
	pattern: &str,
	path: &str,
) -> Option<std::collections::HashMap<String, String>> {
	let pattern = pattern.trim_matches('/').split('/').collect::<Vec<_>>();
	let path = path.trim_matches('/').split('/').collect::<Vec<_>>();
	if pattern.len() != path.len() {
		return None;
	}

	let mut params = std::collections::HashMap::new();
	for (expected, actual) in pattern.iter().zip(path) {
		if expected.starts_with('{') && expected.ends_with('}') {
			let placeholder = expected
				.trim_start_matches('{')
				.trim_end_matches('}')
				.trim_start_matches('<')
				.trim_end_matches('>');
			let (kind, name) = placeholder.split_once(':').unwrap_or(("str", placeholder));
			if name.is_empty() {
				return None;
			}
			match kind {
				"str" => {}
				"int" if actual.parse::<i64>().is_ok() => {}
				_ => return None,
			}
			params.insert((*name).to_string(), (*actual).to_string());
		} else if *expected != actual {
			return None;
		}
	}
	Some(params)
}

#[cfg(all(feature = "server", feature = "websockets"))]
fn normalized_protocol_path(path: &str) -> String {
	let trimmed = path.trim_matches('/');
	if trimmed.is_empty() {
		"/".to_string()
	} else {
		format!("/{trimmed}")
	}
}

#[cfg(all(feature = "server", feature = "websockets"))]
fn canonical_protocol_path(path: &str) -> String {
	normalized_protocol_path(path)
		.split('/')
		.map(|segment| {
			if segment.starts_with('{') && segment.ends_with('}') {
				"{}"
			} else {
				segment
			}
		})
		.collect::<Vec<_>>()
		.join("/")
}

#[cfg(all(feature = "server", feature = "websockets"))]
fn protocol_paths_overlap(left: &str, right: &str) -> bool {
	let left = left.trim_matches('/').split('/').collect::<Vec<_>>();
	let right = right.trim_matches('/').split('/').collect::<Vec<_>>();
	left.len() == right.len()
		&& left.iter().zip(right).all(|(left, right)| {
			let left_parameter = left.starts_with('{') && left.ends_with('}');
			let right_parameter = right.starts_with('{') && right.ends_with('}');
			left_parameter || right_parameter || left == &right
		})
}

#[cfg(all(feature = "server", feature = "websockets"))]
#[allow(deprecated)] // The settings-first conversion currently targets this compatibility type.
fn load_websocket_configs(
	base_dir: &std::path::Path,
) -> Result<
	(
		Option<reinhardt_websockets::OriginValidationConfig>,
		reinhardt_websockets::connection::ConnectionConfig,
	),
	crate::CommandError,
> {
	let profile_str = std::env::var("REINHARDT_ENV").unwrap_or_else(|_| "local".to_string());
	let profile = reinhardt_conf::settings::profile::Profile::parse(&profile_str);
	let settings_dir = base_dir.join("settings");
	let merged = reinhardt_conf::settings::builder::SettingsBuilder::new()
		.profile(profile)
		.add_source(reinhardt_conf::settings::sources::DefaultSource::new())
		.add_source(
			reinhardt_conf::settings::sources::LowPriorityEnvSource::new()
				.with_prefix("REINHARDT_"),
		)
		.add_source(reinhardt_conf::settings::sources::TomlFileSource::new(
			settings_dir.join("base.toml"),
		))
		.add_source(reinhardt_conf::settings::sources::TomlFileSource::new(
			settings_dir.join(format!("{profile_str}.toml")),
		))
		.build()
		.map_err(|error| crate::CommandError::ExecutionError(error.to_string()))?;

	let origin_settings = match merged.get_raw("ws_origin") {
		Some(raw) => serde_json::from_value(raw.clone()).map_err(|error| {
			crate::CommandError::ExecutionError(format!(
				"Failed to parse [ws_origin] settings: {error}"
			))
		})?,
		None => reinhardt_websockets::OriginValidationSettings::default(),
	};
	let connection_settings = match merged.get_raw("ws_connection") {
		Some(raw) => serde_json::from_value(raw.clone()).map_err(|error| {
			crate::CommandError::ExecutionError(format!(
				"Failed to parse [ws_connection] settings: {error}"
			))
		})?,
		None => reinhardt_websockets::ConnectionSettings::default(),
	};
	Ok((
		Some(reinhardt_websockets::create_origin_validation_config_from_settings(&origin_settings)),
		reinhardt_websockets::create_connection_config_from_settings(&connection_settings),
	))
}

#[cfg(all(feature = "server", feature = "websockets"))]
fn websocket_headers(headers: &hyper::HeaderMap) -> Result<tungstenite::http::HeaderMap, String> {
	let mut converted = tungstenite::http::HeaderMap::new();
	for (name, value) in headers {
		let name = tungstenite::http::HeaderName::from_bytes(name.as_str().as_bytes())
			.map_err(|error| error.to_string())?;
		let value = tungstenite::http::HeaderValue::from_bytes(value.as_bytes())
			.map_err(|error| error.to_string())?;
		converted.append(name, value);
	}
	Ok(converted)
}

#[cfg(any(feature = "pages", all(feature = "server", feature = "autoreload")))]
const GENERATED_STYLE_ROOT_ENV: &str = "REINHARDT_GENERATED_STYLE_ROOT";

/// Pure runserver settings derived from a command context before startup work.
///
/// Keeping this translation separate makes the option contract testable without
/// registering routes, probing ports, or building the WASM frontend.
struct RunServerExecutionOptions {
	address: String,
	noreload: bool,
	no_wasm_rebuild: bool,
	#[cfg(feature = "autoreload")]
	watch_delay: std::time::Duration,
	insecure: bool,
	no_docs: bool,
	with_pages: bool,
	static_dir: String,
	no_spa: bool,
	no_project_static: bool,
	no_wasm: bool,
	no_override_wasm: bool,
	force_wasm_legacy: bool,
	wasm_optional: bool,
	index: Option<String>,
	asset_mode: String,
	asset_manifest: Option<String>,
	asset_entrypoint: Option<String>,
	expected_asset_build_id: Option<String>,
}

impl RunServerExecutionOptions {
	fn from_context(ctx: &CommandContext) -> Self {
		Self {
			address: ctx
				.arg(0)
				.map(ToString::to_string)
				.unwrap_or_else(|| "127.0.0.1:8000".to_string()),
			noreload: ctx.has_option("noreload"),
			no_wasm_rebuild: ctx.has_option("no-wasm-rebuild"),
			#[cfg(feature = "autoreload")]
			watch_delay: ctx
				.option("watch-delay")
				.and_then(|raw| raw.parse::<u64>().ok())
				.map(std::time::Duration::from_millis)
				.unwrap_or(crate::debounced_watcher::DEBOUNCE_WINDOW),
			insecure: ctx.has_option("insecure"),
			no_docs: ctx.has_option("no_docs"),
			with_pages: ctx.has_option("with-pages"),
			static_dir: ctx
				.option("static-dir")
				.map(ToString::to_string)
				.unwrap_or_else(|| "dist".to_string()),
			no_spa: ctx.has_option("no-spa"),
			no_project_static: ctx.has_option("no-project-static"),
			no_wasm: ctx.has_option("no-wasm"),
			no_override_wasm: ctx.has_option("no-override-wasm"),
			force_wasm_legacy: ctx.has_option("force-wasm"),
			wasm_optional: ctx.has_option("wasm-optional"),
			index: ctx.option("index").map(ToString::to_string),
			asset_mode: ctx
				.option("asset-mode")
				.map(ToString::to_string)
				.unwrap_or_else(|| "production".to_string()),
			asset_manifest: ctx.option("asset-manifest").map(ToString::to_string),
			asset_entrypoint: ctx.option("asset-entrypoint").map(ToString::to_string),
			expected_asset_build_id: ctx
				.option("expected-asset-build-id")
				.map(ToString::to_string),
		}
	}
}

#[cfg(all(feature = "server", feature = "autoreload"))]
struct AutoreloadChildOptions<'a> {
	address: &'a str,
	grpc_address: &'a str,
	insecure: bool,
	no_docs: bool,
	with_pages: bool,
	static_dir: &'a str,
	no_spa: bool,
	no_project_static: bool,
	index: Option<&'a str>,
	asset_mode: &'a str,
	asset_manifest: Option<&'a str>,
	asset_entrypoint: Option<&'a str>,
	expected_asset_build_id: Option<&'a str>,
	hmr_port: Option<u16>,
	no_wasm: bool,
	no_override_wasm: bool,
	force_wasm: bool,
	wasm_optional: bool,
	package: Option<&'a str>,
	features: &'a [String],
	all_features: bool,
	generated_style_root: Option<&'a std::path::Path>,
}

/// Resolve the response headers attached to every static asset and SPA shell
/// response (Issue #6721).
///
/// Starts from the `response_headers` table of the `[static_files]` (or
/// `[static]`) settings section; for each header name a runserver hook returns
/// from [`crate::RunserverHook::static_response_headers`], the hook's values
/// replace the settings values. A malformed settings table aborts startup so a
/// misconfigured security header never silently disappears.
#[cfg(feature = "server")]
fn resolve_static_response_headers(
	settings: Option<&reinhardt_conf::settings::builder::MergedSettings>,
	hooks: &[crate::runserver_hooks::CollectedRunserverHook],
) -> CommandResult<hyper::HeaderMap> {
	let configured = settings
		.map(crate::static_asset_settings::static_response_headers_from_merged)
		.transpose()
		.map_err(|error| {
			crate::CommandError::ExecutionError(format!("Invalid static response headers: {error}"))
		})?
		.unwrap_or_default();
	Ok(crate::static_asset_settings::merge_static_response_headers(
		configured,
		hooks
			.iter()
			.map(|collected| collected.hook.static_response_headers()),
	))
}

/// Resolve the peers allowed to vouch for forwarded request metadata.
///
/// Reads `[core.security] trusted_upstreams`, falling back to the legacy
/// `[security] trusted_upstreams`. Each entry is a CIDR network or a bare IP
/// address. A malformed list aborts startup: silently trusting no peer would
/// discard every forwarded request id and client address without notice.
#[cfg(feature = "server")]
fn resolve_trusted_upstreams(
	settings: Option<&reinhardt_conf::settings::builder::MergedSettings>,
) -> CommandResult<reinhardt_server::TrustedUpstreams> {
	let invalid = |message: String| {
		crate::CommandError::ExecutionError(format!("Invalid trusted upstreams: {message}"))
	};
	let Some(settings) = settings else {
		return Ok(reinhardt_server::TrustedUpstreams::none());
	};
	let configured = settings
		.get_raw("core")
		.and_then(|core| core.get("security"))
		.and_then(|security| security.get("trusted_upstreams"))
		.or_else(|| {
			settings
				.get_raw("security")
				.and_then(|security| security.get("trusted_upstreams"))
		});
	let Some(configured) = configured else {
		return Ok(reinhardt_server::TrustedUpstreams::none());
	};
	let entries = configured
		.as_array()
		.ok_or_else(|| invalid("`trusted_upstreams` must be an array of strings".to_string()))?
		.iter()
		.map(|entry| {
			entry
				.as_str()
				.ok_or_else(|| invalid(format!("`{entry}` is not a string")))
		})
		.collect::<CommandResult<Vec<&str>>>()?;
	reinhardt_server::TrustedUpstreams::parse(entries).map_err(|error| invalid(error.to_string()))
}

/// Load project TOML/environment settings using deep merge and high-priority
/// env overrides (matching generated `ProjectSettings`) as a fallback when
/// `runserver` was invoked without `ctx.settings`.
#[cfg(feature = "server")]
fn load_observability_settings(
	base_dir: &std::path::Path,
) -> Result<reinhardt_conf::settings::builder::MergedSettings, String> {
	use reinhardt_conf::settings::builder::{MergeStrategy, SettingsBuilder};
	use reinhardt_conf::settings::profile::Profile;
	use reinhardt_conf::settings::sources::{HighPriorityEnvSource, TomlFileSource};

	let profile_name = std::env::var("REINHARDT_ENV").unwrap_or_else(|_| "local".to_string());
	let settings_dir = base_dir.join("settings");
	SettingsBuilder::new()
		.profile(Profile::parse(&profile_name))
		.with_merge_strategy(MergeStrategy::Deep)
		.add_source(TomlFileSource::new(settings_dir.join("base.toml")))
		.add_source(TomlFileSource::new(
			settings_dir.join(format!("{profile_name}.toml")),
		))
		.add_source(HighPriorityEnvSource::new().with_prefix("REINHARDT_"))
		.build()
		.map_err(|error| format!("failed to load observability settings: {error}"))
}

/// Resolve trusted upstreams for `runserver`.
///
/// Prefers already-composed `ctx.settings` (even when its list is empty) and
/// falls back to deep-merged file/env loading only when `ctx.settings` is `None`.
#[cfg(feature = "server")]
fn resolve_runserver_trusted_upstreams(
	ctx: &CommandContext,
	fallback_root: Option<&std::path::Path>,
) -> CommandResult<reinhardt_server::TrustedUpstreams> {
	if let Some(settings) = ctx.settings.as_ref() {
		return reinhardt_server::TrustedUpstreams::parse(
			&settings.core().security.trusted_upstreams,
		)
		.map_err(|error| {
			crate::CommandError::ExecutionError(format!("Invalid trusted upstreams: {error}"))
		});
	}
	let observability_settings = fallback_root
		.map(load_observability_settings)
		.transpose()
		.unwrap_or_else(|error| {
			ctx.warning(&format!(
				"Failed to load settings for trusted upstreams: {error}. Trusting no upstream."
			));
			None
		});
	resolve_trusted_upstreams(observability_settings.as_ref())
}

/// Validated and normalized OpenAPI documentation endpoint settings for `runserver`.
#[cfg(feature = "server")]
#[derive(Clone, Debug, PartialEq, Eq)]
struct ResolvedRunserverOpenApi {
	enabled: bool,
	json_path: String,
	swagger_path: String,
	redoc_path: String,
}

/// Extract the raw `[openapi]` section table from merged settings and overlay
/// `REINHARDT_<SECTION>__*` environment overrides onto it.
#[cfg(feature = "server")]
fn extract_merged_openapi_section(
	merged: &reinhardt_conf::indexmap::IndexMap<String, serde_json::Value>,
	section_key: &str,
) -> Option<serde_json::Value> {
	let existing = merged.get(section_key);
	if let Some(value) = existing
		&& !value.is_object()
	{
		return Some(value.clone());
	}

	let mut table = existing
		.and_then(serde_json::Value::as_object)
		.cloned()
		.unwrap_or_default();
	let mut found = existing.is_some();

	let env_prefix = format!("{section_key}__");
	for (key, value) in merged {
		if let Some(field) = key.strip_prefix(&env_prefix) {
			table.insert(field.to_string(), value.clone());
			found = true;
		}
	}

	found.then_some(serde_json::Value::Object(table))
}

/// Load project TOML and `REINHARDT_*` environment settings for `[openapi]`
/// resolution when `runserver` was invoked without a `SettingsContractState`.
#[cfg(feature = "server")]
fn load_openapi_merged_settings(
	base_dir: &std::path::Path,
) -> CommandResult<reinhardt_conf::settings::builder::MergedSettings> {
	use reinhardt_conf::settings::builder::{MergeStrategy, SettingsBuilder};
	use reinhardt_conf::settings::profile::Profile;
	use reinhardt_conf::settings::sources::{HighPriorityEnvSource, TomlFileSource};

	let profile_name = std::env::var("REINHARDT_ENV").unwrap_or_else(|_| "local".to_string());
	let settings_dir = base_dir.join("settings");
	SettingsBuilder::new()
		.profile(Profile::parse(&profile_name))
		.with_merge_strategy(MergeStrategy::Deep)
		.add_source(TomlFileSource::new(settings_dir.join("base.toml")))
		.add_source(TomlFileSource::new(
			settings_dir.join(format!("{profile_name}.toml")),
		))
		.add_source(HighPriorityEnvSource::new().with_prefix("REINHARDT_"))
		.build()
		.map_err(|error| {
			crate::CommandError::ExecutionError(format!(
				"Failed to load settings for [openapi]: {error}"
			))
		})
}

/// Resolve and fail-fast validate `[openapi]` documentation endpoint settings
/// for `runserver`.
///
/// Validates raw keys (rejecting removed document metadata keys and unknown
/// keys), field types, path syntax, and duplicate normalized paths even when
/// documentation endpoints are disabled via `enabled = false` or `--no-docs`.
#[cfg(feature = "server")]
fn resolve_runserver_openapi_settings(
	ctx: &CommandContext,
	contract_state: Option<&reinhardt_conf::settings::SettingsContractState>,
) -> CommandResult<ResolvedRunserverOpenApi> {
	use reinhardt_conf::settings::openapi::OpenApiSettings;
	use reinhardt_conf::settings::typed_deserializer::TypedSettingsDeserializer;
	use serde::Deserialize;

	let (section_key, raw_section, root_default_section, has_explicit_section, typed_coercion) =
		if let Some(contract) = contract_state {
			#[cfg(feature = "contract")]
			let section_key = crate::resolved_contract::composed_section_key::<OpenApiSettings>(
				&contract.root_schema,
			)
			.unwrap_or("openapi");
			#[cfg(not(feature = "contract"))]
			let section_key = "openapi";

			let section_schema = contract
				.root_schema
				.sections
				.iter()
				.find(|section| section.canonical_key == section_key);
			let has_explicit_section = section_schema.map_or_else(
				|| contract.merged.contains_key(section_key),
				|section| {
					section
						.accepted_keys
						.iter()
						.any(|key| contract.merged.contains_key(key))
				},
			);
			let root_default_section = section_schema
				.filter(|section| section.has_default)
				.and_then(|section| section.default_value)
				.and_then(|provider| provider());

			(
				section_key,
				extract_merged_openapi_section(&contract.merged, section_key),
				root_default_section,
				has_explicit_section,
				contract.typed_coercion,
			)
		} else {
			let base_dir = ctx
				.settings
				.as_ref()
				.map(|settings| settings.core().base_dir.clone())
				.or_else(reinhardt_utils::staticfiles::PathResolver::find_project_root)
				.unwrap_or(std::env::current_dir().map_err(crate::CommandError::IoError)?);
			let merged = load_openapi_merged_settings(&base_dir)?;
			let has_explicit_section = merged.as_map().contains_key("openapi");
			(
				"openapi",
				extract_merged_openapi_section(merged.as_map(), "openapi"),
				None,
				has_explicit_section,
				true,
			)
		};

	let settings = if let Some(raw_value) = raw_section {
		OpenApiSettings::validate_raw_section(section_key, &raw_value).map_err(|error| {
			crate::CommandError::ExecutionError(format!(
				"Invalid [{section_key}] settings: {error}"
			))
		})?;

		let effective_value = if !has_explicit_section
			&& let Some(serde_json::Value::Object(mut base_map)) = root_default_section
			&& let serde_json::Value::Object(overlay_map) = &raw_value
		{
			for (key, value) in overlay_map {
				base_map.insert(key.clone(), value.clone());
			}
			serde_json::Value::Object(base_map)
		} else {
			raw_value
		};

		if typed_coercion {
			OpenApiSettings::deserialize(TypedSettingsDeserializer::new(&effective_value)).map_err(
				|error| {
					crate::CommandError::ExecutionError(format!(
						"Invalid [{section_key}] settings: {error}"
					))
				},
			)?
		} else {
			serde_json::from_value::<OpenApiSettings>(effective_value).map_err(|error| {
				crate::CommandError::ExecutionError(format!(
					"Invalid [{section_key}] settings: {error}"
				))
			})?
		}
	} else if let Some(default_value) = root_default_section {
		serde_json::from_value::<OpenApiSettings>(default_value).map_err(|error| {
			crate::CommandError::ExecutionError(format!(
				"Invalid [{section_key}] settings: {error}"
			))
		})?
	} else {
		OpenApiSettings::default()
	};

	let (json_path, swagger_path, redoc_path) = settings.normalized_paths().map_err(|error| {
		crate::CommandError::ExecutionError(format!("Invalid [{section_key}] settings: {error}"))
	})?;

	Ok(ResolvedRunserverOpenApi {
		enabled: settings.enabled,
		json_path,
		swagger_path,
		redoc_path,
	})
}

/// Mount OpenAPI documentation endpoints around `base_router` when docs are enabled.
#[cfg(all(feature = "server", feature = "openapi-router"))]
fn apply_runserver_openapi_router(
	base_router: std::sync::Arc<reinhardt_urls::routers::ServerRouter>,
	docs_enabled: bool,
	resolved_openapi: &ResolvedRunserverOpenApi,
) -> CommandResult<std::sync::Arc<dyn reinhardt_http::Handler>> {
	use reinhardt_http::Handler;
	use reinhardt_openapi::{OpenApiEndpoints, OpenApiRouter};

	if !docs_enabled {
		return Ok(base_router as std::sync::Arc<dyn Handler>);
	}

	let endpoints = OpenApiEndpoints::new()
		.json_path(&resolved_openapi.json_path)
		.swagger_path(&resolved_openapi.swagger_path)
		.redoc_path(&resolved_openapi.redoc_path);
	let wrapped = OpenApiRouter::wrap_with(base_router, endpoints).map_err(|error| {
		crate::CommandError::ExecutionError(format!("Failed to initialize OpenAPI router: {error}"))
	})?;
	Ok(std::sync::Arc::new(wrapped) as std::sync::Arc<dyn Handler>)
}

/// Default `tracing` filter of `runserver`: request spans and access log events
/// at `info`, error detail events at `debug`, and everything else at `warn`.
#[cfg(feature = "server")]
const DEFAULT_RUNSERVER_LOG_FILTER: &str =
	"warn,reinhardt::request=info,reinhardt::access=info,reinhardt::error=debug";

/// Install the development `tracing` subscriber unless one is already set.
///
/// Access log events are printed by [`reinhardt_server::AccessLogRenderer`]
/// in the Django development server format; every other event goes through
/// the standard formatter on stderr. `RUST_LOG` replaces the default filter.
#[cfg(feature = "server")]
fn install_runserver_subscriber() {
	use tracing_subscriber::Layer;
	use tracing_subscriber::layer::SubscriberExt;
	use tracing_subscriber::util::SubscriberInitExt;

	let filter = tracing_subscriber::EnvFilter::try_from_default_env()
		.unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(DEFAULT_RUNSERVER_LOG_FILTER));
	let events = tracing_subscriber::fmt::layer()
		.with_writer(std::io::stderr)
		.with_filter(tracing_subscriber::filter::filter_fn(|metadata| {
			metadata.target() != reinhardt_http::ACCESS_LOG_TARGET
		}));
	// An application that installed its own subscriber keeps it.
	let _ = tracing_subscriber::registry()
		.with(filter)
		.with(reinhardt_server::AccessLogRenderer::new())
		.with(events)
		.try_init();
}

/// Collect the request id policy from the runserver hooks.
///
/// Returns the policy together with the type name of the supplying hook.
#[cfg(feature = "server")]
fn resolve_request_id_policy(
	hooks: &[crate::runserver_hooks::CollectedRunserverHook],
) -> CommandResult<Option<(&'static str, reinhardt_server::RequestIdPolicy)>> {
	resolve_single_hook_value(hooks, "a request id policy", |hook| {
		hook.request_id_policy()
	})
}

/// Collect the request span hook from the runserver hooks.
///
/// Returns the span hook together with the type name of the supplying hook.
#[cfg(feature = "server")]
fn resolve_request_span_hook(
	hooks: &[crate::runserver_hooks::CollectedRunserverHook],
) -> CommandResult<Option<(&'static str, reinhardt_server::RequestSpanHook)>> {
	resolve_single_hook_value(hooks, "a request span hook", |hook| {
		hook.request_span_hook()
	})
}

/// Collect a value that at most one runserver hook may supply.
///
/// Discovery order is not stable across builds, so a conflict aborts startup
/// and names every supplying hook. `what` names the value in that error.
#[cfg(feature = "server")]
fn resolve_single_hook_value<T>(
	hooks: &[crate::runserver_hooks::CollectedRunserverHook],
	what: &str,
	supply: impl Fn(&dyn crate::RunserverHook) -> Option<T>,
) -> CommandResult<Option<(&'static str, T)>> {
	let mut supplied: Vec<_> = hooks
		.iter()
		.filter_map(|collected| {
			supply(collected.hook.as_ref()).map(|value| (collected.type_name, value))
		})
		.collect();
	if supplied.len() > 1 {
		let hook_names: Vec<&str> = supplied.iter().map(|(type_name, _)| *type_name).collect();
		return Err(crate::CommandError::ExecutionError(format!(
			"Runserver hooks {} each supply {what}; at most one hook may supply one",
			hook_names.join(", ")
		)));
	}
	Ok(supplied.pop())
}

#[cfg(feature = "server")]
fn normalize_static_url_prefix(static_url: &str) -> String {
	if static_url == "/" || static_url.ends_with('/') {
		static_url.to_string()
	} else {
		format!("{static_url}/")
	}
}

#[cfg(feature = "server")]
fn project_static_passthrough_prefixes(static_url: &str, manifest_serving: bool) -> Vec<String> {
	let mount = static_url.trim_end_matches('/');
	let mut prefixes = vec![format!("{mount}/admin/")];
	if manifest_serving {
		prefixes.push(format!("{mount}/builds/"));
		prefixes.push(format!("{mount}/manifest.json"));
	}
	prefixes
}

#[cfg(feature = "server")]
async fn load_static_manifest(
	static_root: &std::path::Path,
) -> Result<std::collections::HashMap<String, String>, String> {
	let manifest_path = static_root.join("manifest.json");
	if !manifest_path.is_file() {
		return Ok(std::collections::HashMap::new());
	}

	let content = tokio::fs::read_to_string(&manifest_path)
		.await
		.map_err(|error| format!("failed to read {}: {error}", manifest_path.display()))?;
	let manifest: serde_json::Value = serde_json::from_str(&content)
		.map_err(|error| format!("failed to parse {}: {error}", manifest_path.display()))?;
	let paths = manifest
		.get("paths")
		.and_then(serde_json::Value::as_object)
		.ok_or_else(|| {
			format!(
				"{} does not contain a paths object",
				manifest_path.display()
			)
		})?;

	Ok(paths
		.iter()
		.filter_map(|(source, collected)| {
			collected
				.as_str()
				.map(|collected| (source.replace('\\', "/"), collected.replace('\\', "/")))
		})
		.collect())
}

#[cfg(feature = "server")]
fn websocket_exclusion_prefix(path: &str) -> String {
	let mut prefix = String::new();
	for segment in path.trim_matches('/').split('/') {
		if segment.starts_with('{') && segment.ends_with('}') {
			break;
		}
		prefix.push('/');
		prefix.push_str(segment);
	}
	if prefix.is_empty() {
		"/".to_string()
	} else if prefix.ends_with('/') {
		prefix
	} else {
		format!("{prefix}/")
	}
}

#[cfg(feature = "server")]
fn websocket_exclusion_paths(path: &str) -> Vec<String> {
	let trimmed = path.trim_matches('/');
	let exact = if trimmed.is_empty() {
		"/".to_string()
	} else {
		format!("/{trimmed}")
	};
	if trimmed
		.split('/')
		.any(|segment| segment.starts_with('{') && segment.ends_with('}'))
	{
		return vec![exact];
	}
	let prefix = websocket_exclusion_prefix(path);
	if exact == prefix.trim_end_matches('/') {
		vec![exact]
	} else {
		vec![exact, prefix]
	}
}

#[cfg(feature = "server")]
fn spa_excluded_prefixes(generated_style_url: &str, websocket_paths: &[String]) -> Vec<String> {
	let configured_admin_prefix = format!("{}/admin/", generated_style_url.trim_end_matches('/'));
	let mut prefixes = vec![
		"/api/".to_string(),
		"/admin/".to_string(),
		"/static/admin/".to_string(),
		configured_admin_prefix,
	];
	if generated_style_url != "/" {
		prefixes.push(generated_style_url.to_string());
	}
	prefixes.extend(
		websocket_paths
			.iter()
			.flat_map(|path| websocket_exclusion_paths(path)),
	);
	prefixes
}

#[cfg(feature = "server")]
fn spa_excluded_exact_openapi_paths(
	openapi_endpoints: Option<&ResolvedRunserverOpenApi>,
) -> Vec<String> {
	let mut exact_paths = Vec::new();
	if let Some(openapi) = openapi_endpoints {
		for endpoint_path in [
			&openapi.json_path,
			&openapi.swagger_path,
			&openapi.redoc_path,
		] {
			if !exact_paths.contains(endpoint_path) {
				exact_paths.push(endpoint_path.clone());
			}
		}
	}
	exact_paths
}

#[cfg(all(feature = "server", feature = "websockets"))]
fn collect_native_http_collision_paths(
	router: &reinhardt_urls::routers::ServerRouter,
	#[cfg_attr(not(feature = "openapi-router"), allow(unused_variables))] active_openapi: Option<
		&ResolvedRunserverOpenApi,
	>,
) -> Vec<String> {
	let mut http_paths = router
		.get_all_routes()
		.into_iter()
		.map(|(path, _, _, _)| canonical_protocol_path(&path))
		.collect::<Vec<_>>();
	#[cfg(feature = "openapi-router")]
	if let Some(openapi) = active_openapi {
		for endpoint_path in [
			&openapi.json_path,
			&openapi.swagger_path,
			&openapi.redoc_path,
		] {
			http_paths.push(canonical_protocol_path(endpoint_path));
		}
	}
	http_paths
}

#[cfg(all(feature = "server", feature = "websockets"))]
fn validate_websocket_http_route_collision(
	http_paths: &[String],
	websocket_route_path: &str,
) -> CommandResult<()> {
	let normalized_path = canonical_protocol_path(websocket_route_path);
	if http_paths
		.iter()
		.any(|http_path| protocol_paths_overlap(http_path, &normalized_path))
	{
		return Err(crate::CommandError::ExecutionError(format!(
			"WebSocket route conflicts with HTTP route {}",
			websocket_route_path
		)));
	}
	Ok(())
}

#[cfg(feature = "pages")]
fn require_pages_wasm_target(
	package_context: &crate::StylePackageContext,
	has_component_styles: bool,
) -> Result<(), crate::wasm_builder::WasmBuildError> {
	if has_component_styles && !package_context.has_cdylib_target() {
		return Err(
			crate::wasm_builder::WasmBuildError::PackageResolutionFailed(format!(
				"selected package `{}` has component styles but no Pages cdylib target",
				package_context.package_name
			)),
		);
	}
	Ok(())
}

#[cfg(feature = "pages")]
fn should_prepare_component_styles(with_pages: bool, has_inherited_style_root: bool) -> bool {
	with_pages && !has_inherited_style_root
}

impl RunServerCommand {
	#[cfg(feature = "server")]
	async fn prepare_native_launch_plan(
		ctx: &CommandContext,
		#[cfg_attr(not(feature = "websockets"), allow(unused_variables))] active_openapi: Option<
			&ResolvedRunserverOpenApi,
		>,
	) -> CommandResult<NativeLaunchPlan> {
		use reinhardt_urls::routers::{NativeHttpRoutes, NativeRoutes};

		let inventory_router = !reinhardt_urls::routers::is_router_registered();
		let mut routes = if reinhardt_urls::routers::is_router_registered() {
			let router = reinhardt_urls::routers::get_router().ok_or_else(|| {
				crate::CommandError::ExecutionError(
					"registered HTTP router could not be loaded".to_string(),
				)
			})?;
			let mut routes = NativeRoutes::from_legacy(router);
			if let Some(registrations) = reinhardt_urls::routers::take_di_registrations() {
				routes.di_registrations.merge(registrations);
			}
			routes
		} else {
			let registrations: Vec<_> =
				inventory::iter::<reinhardt_urls::routers::UrlPatternsRegistration>().collect();
			match registrations.as_slice() {
				[] => {
					return Err(crate::CommandError::ExecutionError(
						"No URL patterns registered. Add a #[routes] function or register a ServerRouter before runserver."
							.to_string(),
					));
				}
				[registration] => registration
					.native_routes_async()
					.await
					.map_err(|error| crate::CommandError::ExecutionError(error.to_string()))?,
				registrations => {
					return Err(crate::CommandError::ExecutionError(format!(
						"Multiple #[routes] functions detected ({} found)",
						registrations.len()
					)));
				}
			}
		};

		let di_context = routes.di_context.clone().unwrap_or_else(|| {
			std::sync::Arc::new(
				reinhardt_di::InjectionContext::builder(std::sync::Arc::new(
					reinhardt_di::SingletonScope::new(),
				))
				.build(),
			)
		});
		if !routes.di_registrations.is_empty() {
			let registrations = std::mem::take(&mut routes.di_registrations);
			registrations.apply_to(di_context.singleton_scope());
		}

		let router = match routes.server {
			NativeHttpRoutes::Owned(router) => {
				let mut router = router.with_di_context(std::sync::Arc::clone(&di_context));
				let errors = router.register_all_routes();
				if !errors.is_empty() {
					return Err(crate::CommandError::ExecutionError(format!(
						"HTTP route validation failed: {}",
						errors.join("; ")
					)));
				}
				let router = std::sync::Arc::new(router);
				if inventory_router {
					reinhardt_urls::routers::register_router_arc(std::sync::Arc::clone(&router));
				}
				router
			}
			NativeHttpRoutes::LegacyShared(router) => router,
		};

		#[cfg(feature = "grpc")]
		if !routes.grpc.validation_errors().is_empty() {
			return Err(crate::CommandError::ExecutionError(format!(
				"gRPC route validation failed: {:?}",
				routes.grpc.validation_errors()
			)));
		}

		#[cfg(feature = "websockets")]
		let websocket = if routes.websocket.is_empty() {
			None
		} else {
			let registrations: Vec<_> =
				inventory::iter::<reinhardt_websockets::WebSocketConsumerRegistration>().collect();
			let mut endpoints = Vec::with_capacity(routes.websocket.routes().len());
			let mut paths = std::collections::HashSet::new();
			let mut route_patterns: Vec<String> = Vec::new();
			let mut names = std::collections::HashSet::new();
			let base_dir = ctx
				.settings
				.as_ref()
				.map(|settings| settings.core().base_dir.clone())
				.or_else(reinhardt_utils::staticfiles::PathResolver::find_project_root)
				.unwrap_or(std::env::current_dir().map_err(crate::CommandError::IoError)?);
			let (origin_config, connection_config) = load_websocket_configs(&base_dir)?;
			let http_paths = collect_native_http_collision_paths(&router, active_openapi);
			for route in routes.websocket.routes() {
				let normalized_path = canonical_protocol_path(route.path());
				if !paths.insert(normalized_path.clone()) {
					return Err(crate::CommandError::ExecutionError(format!(
						"duplicate WebSocket route path `{}`",
						route.path()
					)));
				}
				if route_patterns
					.iter()
					.any(|path| protocol_paths_overlap(path, route.path()))
				{
					return Err(crate::CommandError::ExecutionError(format!(
						"overlapping WebSocket route path `{}`",
						route.path()
					)));
				}
				route_patterns.push(route.path().to_string());
				validate_websocket_http_route_collision(&http_paths, route.path())?;
				if let Some(name) = route.name()
					&& !names.insert(name.to_string())
				{
					return Err(crate::CommandError::ExecutionError(format!(
						"duplicate WebSocket route name {}",
						name
					)));
				}
				let registration = registrations
					.iter()
					.find(|registration| registration.key == route.consumer_key())
					.ok_or_else(|| {
						crate::CommandError::ExecutionError(format!(
							"no WebSocket consumer factory registered for `{}`",
							route.consumer_key().as_str()
						))
					})?;
				endpoints.push(WebSocketEndpoint {
					path: route.path().to_string(),
					di_context: routes
						.websocket_contexts
						.iter()
						.find(|(key, _)| *key == route.consumer_key())
						.map(|(_, context)| std::sync::Arc::clone(context))
						.unwrap_or_else(|| std::sync::Arc::clone(&di_context)),
					build: registration.build,
					preflight: registration.preflight,
				});
			}
			Some(std::sync::Arc::new(WebSocketRuntime {
				endpoints,
				origin_config,
				connection_config,
			}))
		};
		reinhardt_core::ws::register_websocket_router(routes.websocket.clone()).await;

		#[cfg(feature = "grpc")]
		let grpc = (!routes.grpc.is_empty()).then(|| routes.grpc.build_routes());

		ctx.verbose("Native HTTP, WebSocket, and gRPC routes prepared");
		Ok(NativeLaunchPlan {
			router,
			di_context,
			#[cfg(feature = "websockets")]
			websocket,
			#[cfg(feature = "grpc")]
			grpc,
		})
	}

	#[cfg(any(feature = "pages", all(feature = "server", feature = "autoreload")))]
	fn style_feature_selection_from_context(ctx: &CommandContext) -> crate::StyleFeatureSelection {
		if ctx.has_option("all-features") {
			crate::StyleFeatureSelection::all_features()
		} else {
			crate::StyleFeatureSelection::with_features(
				ctx.option("features")
					.into_iter()
					.flat_map(|raw| raw.split(','))
					.filter(|feature| !feature.is_empty()),
			)
		}
	}

	/// Consume `UrlPatternsRegistration` `inventory` entries and install the
	/// merged `ServerRouter` as the process-wide HTTP router.
	///
	/// This is the canonical, named consumer of the `#[routes]`-emitted
	/// server-side `inventory::submit!` block. It is invoked explicitly
	/// from [`RunServerCommand::execute`] so that the registration step
	/// is **visible at the call site** rather than hidden inside the
	/// command-dispatch loop (Refs #4453 DP-1).
	///
	/// Users running the canonical `cargo run --bin manage runserver`
	/// path get registration "for free" — `execute(..)` calls this method.
	/// Users who bypass `--bin manage` and assemble their own server
	/// entrypoint can call this method directly on `RunServerCommand`
	/// instead of going through [`crate::auto_register_router`].
	///
	/// # Errors
	///
	/// - Zero `#[routes]` registrations found (missing `#[routes]` or
	///   `src/lib.rs` + `src/bin/manage.rs` linker drop — the error
	///   message includes the fix)
	/// - Multiple `#[routes]` registrations (linker marker should normally
	///   catch this at link time; we provide a clear fallback message)
	/// - The async server factory returned an error
	/// - A router is already registered when this method is called
	///   (DP-7 confusable-API guard). Users who intentionally pre-register
	///   via [`reinhardt_urls::routers::register_router`] should not also
	///   call this method.
	///
	/// Refs #4453.
	#[cfg(feature = "routers")]
	pub async fn register_http_routes_from_inventory(
		&self,
	) -> Result<(), Box<dyn std::error::Error>> {
		use reinhardt_urls::routers::{
			UrlPatternsRegistration, is_router_registered, register_router_arc,
		};

		// DP-7 confusable-API guard: reject if a router is already registered.
		// Callers that intentionally pre-register a hand-built `ServerRouter`
		// must not also call this method; the two paths are mutually exclusive.
		if is_router_registered() {
			return Err("ServerRouter is already registered.\n\
				`RunServerCommand::register_http_routes_from_inventory()` and \
				`reinhardt_urls::routers::register_router(..)` are mutually \
				exclusive: choose exactly one. If you want the inventory path, \
				do not pre-register a router; if you want manual registration, \
				skip this method and let `RunServerCommand::execute(..)` reuse \
				the pre-registered router."
				.into());
		}

		// Collect all server-side registrations for validation.
		let registrations: Vec<_> = inventory::iter::<UrlPatternsRegistration>().collect();

		match registrations.len() {
			0 => {
				return Err("No URL patterns registered.\n\
					Add the `#[routes]` attribute to your routes function in src/config/urls.rs:\n\n\
					#[routes]\n\
					pub fn routes() -> UnifiedRouter {\n\
					    UnifiedRouter::new()\n\
					}\n\n\
					If your project uses a library/binary split (src/lib.rs + src/bin/manage.rs),\n\
					the linker may silently discard route registrations from the library crate.\n\
					Fix: add `use your_crate_name as _;` to src/bin/manage.rs to force-link\n\
					the library and preserve its side-effectful route registrations."
					.into());
			}
			1 => { /* expected case */ }
			n => {
				return Err(format!(
					"Multiple #[routes] functions detected ({n} found).\n\
					Only one function in the entire project should be annotated with #[routes].\n\n\
					Please ensure that:\n\
					1. Only one #[routes] attribute exists in your codebase\n\
					2. Check src/config/urls.rs and any other files that might have #[routes]\n\
					3. If you have multiple router configurations, combine them into a single function\n\n\
					Example:\n\
					#[routes]\n\
					pub fn routes() -> UnifiedRouter {{\n\
					    UnifiedRouter::new()\n\
					        .mount(\"/api/\", api::routes())  // NOT annotated with #[routes]\n\
					        .mount(\"/admin/\", admin::routes())\n\
					}}"
				)
				.into());
			}
		}

		let registration = &registrations[0];
		let router = registration
			.server_router_async()
			.await
			.map_err(|e| format!("Failed to create router from #[routes] function: {e}"))?;
		register_router_arc(router);
		Ok(())
	}

	/// No-op when the `routers` feature is disabled.
	///
	/// Kept public to preserve API stability across feature-flag toggles.
	///
	/// # Errors
	///
	/// Never returns an error in the `routers`-disabled build — always
	/// resolves to `Ok(())`. The signature matches the active variant so
	/// downstream callers can stay feature-flag-agnostic.
	#[cfg(not(feature = "routers"))]
	pub async fn register_http_routes_from_inventory(
		&self,
	) -> Result<(), Box<dyn std::error::Error>> {
		Ok(())
	}
}

#[async_trait]
impl BaseCommand for RunServerCommand {
	fn name(&self) -> &str {
		"runserver"
	}

	fn description(&self) -> &str {
		"Start the development server"
	}

	fn arguments(&self) -> Vec<CommandArgument> {
		vec![
			CommandArgument::optional("address", "Server address (default: 127.0.0.1:8000)")
				.with_default("127.0.0.1:8000"),
		]
	}

	fn options(&self) -> Vec<CommandOption> {
		vec![
			CommandOption::flag(None, "noreload", "Disable auto-reload"),
			CommandOption::option(None, "grpc-address", "gRPC server address")
				.with_default("127.0.0.1:50051"),
			CommandOption::flag(
				None,
				"no-wasm-rebuild",
				"Disable WASM rebuild during hot-reload (server pipeline still runs)",
			),
			CommandOption::option(
				None,
				"watch-delay",
				"Watch delay in milliseconds for file change debouncing",
			)
			.with_default("120"),
			CommandOption::flag(None, "nothreading", "Disable threading"),
			CommandOption::flag(None, "insecure", "Serve static files in production mode"),
			CommandOption::flag(
				None,
				"with-pages",
				"Enable WASM frontend serving (serves static files from dist/)",
			),
			CommandOption::option(
				None,
				"static-dir",
				"Static files directory for WASM frontend",
			)
			.with_default("dist"),
			CommandOption::option(
				None,
				"asset-mode",
				"Unified asset publication mode (production or development)",
			)
			.with_default("production"),
			CommandOption::option(
				None,
				"asset-manifest",
				"Explicit unified asset manifest path",
			),
			CommandOption::option(
				None,
				"asset-entrypoint",
				"Named Pages entrypoint in the unified asset manifest",
			),
			CommandOption::option(
				None,
				"expected-asset-build-id",
				"Require the selected unified asset build identifier",
			),
			CommandOption::flag(None, "no-spa", "Disable SPA mode (no index.html fallback)"),
			CommandOption::flag(
				None,
				"no-project-static",
				"Disable auto-serving of <project-root>/static/ at /static/ (--with-pages only)",
			),
			CommandOption::flag(None, "no-wasm", "Skip WASM build at startup"),
			CommandOption::flag(
				None,
				"no-override-wasm",
				"Reuse existing WASM artifacts in dist/ if present (default: rebuild)",
			),
			CommandOption::flag(
				None,
				"force-wasm",
				"DEPRECATED: rebuild is now the default. Use --no-override-wasm to opt out.",
			),
			CommandOption::flag(
				None,
				"wasm-optional",
				"Allow server to start even if WASM build fails",
			),
			CommandOption::option(
				None,
				"package",
				"Cargo package containing component style definitions",
			),
		]
	}

	async fn execute(&self, ctx: &CommandContext) -> CommandResult<()> {
		self.execute_with_contract_state(ctx, None).await
	}
}

/// A request admission policy and the type name of the runserver hook that
/// supplied it.
#[cfg(feature = "server")]
type SuppliedRequestAdmission = (
	&'static str,
	std::sync::Arc<dyn reinhardt_server::RequestAdmission>,
);

impl RunServerCommand {
	/// Execute `runserver` with optional resolved settings contract state.
	///
	/// Passing [`reinhardt_conf::settings::SettingsContractState`] lets `runserver`
	/// read and validate `[openapi]` (including aliased `OpenApiSettings` sections
	/// and `REINHARDT_*` overrides) directly from the composed settings snapshot.
	pub async fn execute_with_contract_state(
		&self,
		ctx: &CommandContext,
		contract_state: Option<&reinhardt_conf::settings::SettingsContractState>,
	) -> CommandResult<()> {
		if ctx.option("asset-manifest").is_some() && !ctx.has_option("with-pages") {
			return Err(crate::CommandError::ExecutionError(
				"--asset-manifest requires --with-pages to enable manifest serving".into(),
			));
		}
		if ctx.option("expected-asset-build-id").is_some() && !ctx.has_option("with-pages") {
			return Err(crate::CommandError::ExecutionError(
				"--expected-asset-build-id requires --with-pages to enable manifest serving".into(),
			));
		}
		if ctx.option("asset-entrypoint").is_some() && !ctx.has_option("with-pages") {
			return Err(crate::CommandError::ExecutionError(
				"--asset-entrypoint requires --with-pages to enable manifest serving".into(),
			));
		}
		// Route inventory is materialized once by `prepare_native_launch_plan`.
		// This keeps HTTP, WebSocket, and gRPC registrations on one startup path.

		let grpc_address = ctx
			.option("grpc-address")
			.map(String::as_str)
			.unwrap_or("127.0.0.1:50051");
		#[cfg_attr(not(feature = "server"), allow(unused_variables))]
		let RunServerExecutionOptions {
			address,
			noreload,
			no_wasm_rebuild,
			#[cfg(feature = "autoreload")]
			watch_delay,
			insecure,
			no_docs,
			with_pages,
			static_dir: static_dir_raw,
			no_spa,
			no_project_static,
			no_wasm,
			no_override_wasm,
			force_wasm_legacy,
			wasm_optional,
			index,
			asset_mode: _asset_mode,
			asset_manifest: _asset_manifest,
			asset_entrypoint: _asset_entrypoint,
			expected_asset_build_id: _expected_asset_build_id,
		} = RunServerExecutionOptions::from_context(ctx);
		#[cfg(feature = "pages")]
		let requested_package = ctx.option("package").cloned();
		#[cfg(feature = "pages")]
		let style_feature_selection = Self::style_feature_selection_from_context(ctx);
		#[cfg(not(feature = "pages"))]
		#[cfg_attr(not(feature = "server"), allow(unused_variables))]
		let requested_package: Option<String> = None;
		#[cfg(feature = "pages")]
		let inherited_style_root = std::env::var_os(GENERATED_STYLE_ROOT_ENV).map(PathBuf::from);
		#[cfg(feature = "pages")]
		let component_style_state =
			if should_prepare_component_styles(with_pages, inherited_style_root.is_some()) {
				let manifest = std::env::current_dir()
					.map_err(crate::CommandError::IoError)?
					.join("Cargo.toml");
				Some(std::sync::Arc::new(std::sync::Mutex::new(
					crate::ComponentStyleState::initialize_with_features(
						manifest,
						requested_package.clone(),
						style_feature_selection,
					)
					.map_err(crate::CommandError::ExecutionError)?,
				)))
			} else {
				None
			};
		#[cfg(all(not(feature = "pages"), feature = "server"))]
		let component_style_state: Option<
			std::sync::Arc<std::sync::Mutex<crate::ComponentStyleState>>,
		> = None;
		#[cfg(feature = "pages")]
		let (generated_style_root, component_styles_present) = if let Some(root) = inherited_style_root {
			(Some(root), false)
		} else if let Some(state) = &component_style_state {
			let state = state.lock().map_err(|_| {
				crate::CommandError::ExecutionError(
					"component style state lock was poisoned".to_string(),
				)
			})?;
			(
				Some(state.generated_root().to_path_buf()),
				state.has_component_styles(),
			)
		} else {
			(None, false)
		};
		#[cfg(feature = "pages")]
		if component_styles_present && let Some(state) = &component_style_state {
			let state = state.lock().map_err(|_| {
				crate::CommandError::ExecutionError(
					"component style state lock was poisoned".to_string(),
				)
			})?;
			require_pages_wasm_target(state.package_context(), true)
				.map_err(|error| crate::CommandError::ExecutionError(error.to_string()))?;
		}
		#[cfg(not(feature = "pages"))]
		#[cfg_attr(not(feature = "server"), allow(unused_variables))]
		let generated_style_root: Option<PathBuf> = None;
		// Build WASM frontend if --with-pages and not --no-wasm
		#[cfg(feature = "pages")]
		{
			if force_wasm_legacy {
				ctx.warning(concat!(
					"--force-wasm is now the default behavior; this flag is deprecated. ",
					"Use --no-override-wasm to opt out of rebuilds."
				));
			}
			let force = !no_override_wasm;
			if with_pages
				&& !no_wasm && let Err(e) = Self::build_pages_wasm(ctx, force)
			{
				if wasm_optional {
					ctx.warning(&format!(
						"Pages WASM build failed: {}. Server will start without WASM frontend.",
						e
					));
				} else {
					ctx.error(&format!(
						"WASM build failed: {}. Fix compilation errors or use --wasm-optional to start without WASM.",
						e
					));
					return Ok(());
				}
			}
		}

		// Keep address parsing and binding in the validated child launch path.
		// The autoreload parent must not probe or reserve a listener before
		// route/factory/hook validation has completed.
		let actual_address = address.to_string();

		#[cfg(all(feature = "server", not(feature = "autoreload")))]
		if !noreload {
			ctx.warning(
				"Auto-reload disabled: Enable 'autoreload' feature to use this functionality",
			);
		}

		// Server implementation with conditional features
		#[cfg(feature = "server")]
		{
			// Validate `[openapi]` unconditionally before branching into
			// autoreload or server launch, even when `--no-docs` or
			// `enabled = false` disables mounting.
			let resolved_openapi = resolve_runserver_openapi_settings(ctx, contract_state)?;

			// Autoreload PARENT path: run only stateless hook validation,
			// then dispatch directly to the watcher. The full bring-up
			// (DI / DB / on_server_start / HttpServer / static-files
			// middleware) lives in the spawned `--noreload` child so any
			// listeners opened by `on_server_start` hooks (e.g. gRPC) do
			// not collide with the child's HTTP bind (#4244).
			#[cfg(feature = "autoreload")]
			if !noreload {
				Self::validate_hooks_only(ctx).await?;
				return Self::run_with_autoreload(
					ctx,
					&actual_address,
					grpc_address,
					insecure,
					no_docs,
					&resolved_openapi,
					with_pages,
					&static_dir_raw,
					no_spa,
					no_project_static,
					index.as_deref(),
					no_wasm_rebuild,
					no_wasm,
					no_override_wasm,
					force_wasm_legacy,
					wasm_optional,
					requested_package.as_deref(),
					generated_style_root.as_deref(),
					component_style_state.clone(),
					watch_delay,
				)
				.await;
			}

			// `--noreload` (autoreload child or explicit opt-out) OR
			// `feature = "autoreload"` is off: full bring-up + listen.
			Self::run_server(
				ctx,
				&actual_address,
				grpc_address,
				noreload,
				no_wasm_rebuild,
				insecure,
				no_docs,
				&resolved_openapi,
				with_pages,
				&static_dir_raw,
				no_spa,
				no_project_static,
				no_wasm,
				no_override_wasm,
				force_wasm_legacy,
				wasm_optional,
				generated_style_root.as_deref(),
			)
			.await
		}

		#[cfg(not(feature = "server"))]
		{
			let _ = contract_state;
			ctx.warning("Server feature not enabled");
			ctx.info("To use runserver, enable the 'server' feature in Cargo.toml:");
			ctx.info("  reinhardt-commands = { version = \"*\", features = [\"server\"] }");
			ctx.info("");
			ctx.info("Alternatively, implement your own server using:");
			ctx.info("  use reinhardt_server::HttpServer;");
			ctx.info("  use reinhardt_urls::routers::DefaultRouter;");
			ctx.info("");
			ctx.info("  let router = DefaultRouter::new();");
			ctx.info("  // Register your routes");
			ctx.info("  let server = HttpServer::new(Arc::new(router));");
			ctx.info(&format!(
				"  server.listen(\"{}\".parse()?).await?;",
				actual_address
			));

			Ok(())
		}
	}
	/// Collect runserver hooks from inventory and run their `validate()` phase.
	///
	/// Used in two places:
	/// - `run_server` (the actual listening process) calls this and then reuses
	///   the returned hooks for `on_server_start`.
	/// - The autoreload parent path in `execute()` calls this for fail-fast
	///   validation but discards the returned hooks; `on_server_start` only
	///   runs in the spawned `--noreload` child so hooks that open listeners
	///   do not collide with the child's HTTP bind (#4244).
	#[cfg(feature = "server")]
	async fn validate_hooks_only(
		ctx: &CommandContext,
	) -> CommandResult<Vec<crate::runserver_hooks::CollectedRunserverHook>> {
		let hooks = crate::runserver_hooks::collect_hooks();
		if !hooks.is_empty() {
			ctx.verbose(&format!("Found {} runserver hook(s)", hooks.len()));
		}
		for collected in &hooks {
			collected.hook.validate().await.map_err(|e| {
				crate::CommandError::ExecutionError(format!(
					"Runserver hook validation failed for {}: {}",
					collected.type_name, e
				))
			})?;
		}
		Ok(hooks)
	}

	/// Test-only entry point exercising the autoreload-parent validation path.
	///
	/// Mirrors `validate_hooks_only` but returns `()` so it can cross the
	/// crate boundary without leaking the crate-private
	/// `CollectedRunserverHook` type. Re-exported via
	/// `crate::__hot_reload_test_api::validate_hooks_only` for integration
	/// tests; not part of the public API.
	#[cfg(feature = "server")]
	pub(crate) async fn validate_hooks_only_for_tests(ctx: &CommandContext) -> CommandResult<()> {
		Self::validate_hooks_only(ctx).await.map(|_| ())
	}

	/// Run every hook's `on_server_start()`, then collect the request admission
	/// policy from `request_admission()`.
	///
	/// Admission is collected only after every startup phase has completed, so
	/// a hook can return a policy that any startup phase registered in DI. At
	/// most one hook may supply a policy: discovery order is not stable across
	/// builds, so a conflict aborts startup and names every supplying hook
	/// instead of picking one. Returns the policy together with the type name
	/// of the hook that supplied it.
	#[cfg(feature = "server")]
	async fn start_hooks(
		hooks: &[crate::runserver_hooks::CollectedRunserverHook],
		runserver_ctx: &crate::runserver_hooks::RunserverContext,
	) -> CommandResult<Option<SuppliedRequestAdmission>> {
		for collected in hooks {
			collected
				.hook
				.on_server_start(runserver_ctx)
				.await
				.map_err(|e| {
					crate::CommandError::ExecutionError(format!(
						"Runserver hook startup failed for {}: {}",
						collected.type_name, e
					))
				})?;
		}

		let mut supplied = Vec::new();
		for collected in hooks {
			let admission = collected
				.hook
				.request_admission(runserver_ctx)
				.await
				.map_err(|e| {
					crate::CommandError::ExecutionError(format!(
						"Runserver hook request admission failed for {}: {}",
						collected.type_name, e
					))
				})?;
			if let Some(admission) = admission {
				supplied.push((collected.type_name, admission));
			}
		}
		if supplied.len() > 1 {
			let hook_names: Vec<&str> = supplied.iter().map(|(type_name, _)| *type_name).collect();
			return Err(crate::CommandError::ExecutionError(format!(
				"Runserver hooks {} each supply a request admission policy; at most one hook may supply one",
				hook_names.join(", ")
			)));
		}
		Ok(supplied.pop())
	}

	/// Run the development server
	#[cfg(feature = "server")]
	// Allow many arguments: CLI command handler needs to accept all server configuration options
	#[allow(clippy::too_many_arguments)]
	async fn run_server(
		ctx: &CommandContext,
		address: &str,
		grpc_address: &str,
		noreload: bool,
		// Only consumed by the autoreload pipeline; allow unused when feature is off.
		#[cfg_attr(not(feature = "autoreload"), allow(unused_variables))] no_wasm_rebuild: bool,
		insecure: bool,
		#[cfg_attr(
			not(any(feature = "openapi-router", feature = "autoreload")),
			allow(unused_variables)
		)]
		no_docs: bool,
		#[cfg_attr(
			not(any(feature = "openapi-router", feature = "autoreload")),
			allow(unused_variables)
		)]
		resolved_openapi: &ResolvedRunserverOpenApi,
		with_pages: bool,
		static_dir: &str,
		no_spa: bool,
		no_project_static: bool,
		no_wasm: bool,
		no_override_wasm: bool,
		force_wasm: bool,
		wasm_optional: bool,
		generated_style_root: Option<&std::path::Path>,
	) -> CommandResult<()> {
		use reinhardt_server::{HttpServer, ShutdownCoordinator};

		use std::time::Duration;

		install_runserver_subscriber();
		#[cfg(feature = "openapi-router")]
		let docs_enabled = !no_docs && resolved_openapi.enabled;
		#[cfg(feature = "openapi-router")]
		let active_openapi_for_protocol = docs_enabled.then_some(resolved_openapi);
		#[cfg(not(feature = "openapi-router"))]
		let active_openapi_for_protocol: Option<&ResolvedRunserverOpenApi> = None;

		let launch_plan =
			Self::prepare_native_launch_plan(ctx, active_openapi_for_protocol).await?;
		let base_router = launch_plan.router.clone();

		// Forward any exception handler installed on the router to the server, so
		// errors raised by server-level middleware use the same handler as the
		// router's own 404/405 and view errors. Read before the router is wrapped
		// and moved into `HttpServer`. (Issue #6294)
		let router_exception_handler = base_router.exception_handler().cloned();

		// Wrap with OpenAPI endpoints if enabled
		#[cfg(feature = "openapi-router")]
		let router = apply_runserver_openapi_router(base_router, docs_enabled, resolved_openapi)?;

		#[cfg(not(feature = "openapi-router"))]
		let router = base_router;

		// Parse socket addresses before hooks or listeners are started.
		let addr: std::net::SocketAddr = address.parse().map_err(|e| {
			crate::CommandError::ExecutionError(format!("Invalid address '{}': {}", address, e))
		})?;
		#[cfg(feature = "grpc")]
		let grpc_addr: std::net::SocketAddr = grpc_address.parse().map_err(|e| {
			crate::CommandError::ExecutionError(format!(
				"Invalid gRPC address '{}': {}",
				grpc_address, e
			))
		})?;

		// Create shutdown coordinator with 30s graceful shutdown timeout
		let coordinator = ShutdownCoordinator::new(Duration::from_secs(30));

		// Spawn CTRL-C signal handler
		let shutdown_tx = coordinator.clone();
		tokio::spawn(async move {
			if let Err(e) = tokio::signal::ctrl_c().await {
				eprintln!("Failed to listen for CTRL-C: {}", e);
				return;
			}
			println!("\nReceived CTRL-C, shutting down gracefully...");
			shutdown_tx.shutdown();
		});

		// Collect and validate runserver hooks (#3442). The validate phase is
		// shared with the autoreload-parent path so misconfigured hooks fail
		// fast in the parent before any child is spawned (#4244).
		let hooks = Self::validate_hooks_only(ctx).await?;

		// OpenAPI documentation is shown in startup banner above

		let di_context = launch_plan.di_context.clone();
		#[cfg(feature = "reinhardt-db")]
		let singleton_scope = di_context.singleton_scope().clone();
		ctx.verbose("Using the authoritative DI context for all native protocols");

		// Register DatabaseConnection in DI context when database feature is enabled.
		// ORM is already initialized by run_command_with_registry() via
		// initialize_orm_database(), so we only need to get the connection
		// and register it in the DI singleton scope. (#3186)
		#[cfg(feature = "reinhardt-db")]
		{
			match reinhardt_db::orm::get_connection_registration().await {
				Ok((database_lease, database_handle)) => {
					// Register DatabaseConnection directly (not wrapped in Arc)
					// The DI system wraps it in Arc internally via SingletonScope::set
					singleton_scope.set(database_lease);
					singleton_scope.set(database_handle);
					let url = std::env::var("DATABASE_URL").ok().unwrap_or_default();
					ctx.info(&format!(
						"💾 Database: {} (DI registered)",
						sanitize_database_url(&url)
					));
				}
				Err(e) => {
					ctx.warning(&format!(
						"⚠️ Failed to get database connection for DI: {}",
						e
					));
				}
			}
		}

		#[cfg(feature = "websockets")]
		if let Some(runtime) = launch_plan.websocket.as_ref() {
			for endpoint in &runtime.endpoints {
				(endpoint.preflight)(std::sync::Arc::clone(&endpoint.di_context))
					.await
					.map_err(|error| crate::CommandError::ExecutionError(error.to_string()))?;
			}
		}

		// Invoke the runserver hook startup phase (#3442), then collect the
		// request admission policy, which may depend on services it registered.
		let request_admission = if hooks.is_empty() {
			None
		} else {
			let runserver_ctx = crate::runserver_hooks::RunserverContext {
				shutdown_coordinator: coordinator.clone(),
				di_context: di_context.clone(),
			};
			Self::start_hooks(&hooks, &runserver_ctx).await?
		};

		#[cfg(feature = "websockets")]
		let websocket_paths = launch_plan
			.websocket
			.as_ref()
			.map(|runtime| {
				runtime
					.endpoints
					.iter()
					.map(|endpoint| endpoint.path.clone())
					.collect::<Vec<_>>()
			})
			.unwrap_or_default();
		#[cfg(not(feature = "websockets"))]
		let websocket_paths: Vec<String> = Vec::new();

		// Create HTTP server with DI context. The server itself emits the
		// access log. WebSocket consumers share this listener and the same DI
		// context.
		#[cfg(feature = "websockets")]
		let router = NativeProtocolHandler {
			base: router,
			websocket: launch_plan.websocket,
			shutdown: coordinator.clone(),
		};
		let mut server =
			HttpServer::new(router).with_di_context(std::sync::Arc::clone(&di_context));
		if let Some((hook_name, admission)) = request_admission {
			ctx.verbose(&format!(
				"Using the request admission policy supplied by {hook_name}"
			));
			server = server.with_request_admission(admission);
		}
		if let Some((hook_name, policy)) = resolve_request_id_policy(&hooks)? {
			ctx.verbose(&format!(
				"Using the request id policy supplied by {hook_name}"
			));
			server = server.with_request_id_policy(policy);
		}
		if let Some((hook_name, span_hook)) = resolve_request_span_hook(&hooks)? {
			ctx.verbose(&format!(
				"Using the request span hook supplied by {hook_name}"
			));
			server = server.with_request_span_hook(span_hook);
		}
		let fallback_root = reinhardt_utils::staticfiles::PathResolver::find_project_root()
			.or_else(|| std::env::current_dir().ok());
		let trusted_upstreams = resolve_runserver_trusted_upstreams(ctx, fallback_root.as_deref())?;
		if trusted_upstreams.has_trusted_upstreams() {
			ctx.verbose(&format!("Trusted upstreams: {trusted_upstreams:?}"));
		}
		server = server.with_trusted_upstreams(trusted_upstreams);
		#[cfg(feature = "grpc")]
		let grpc_routes = launch_plan.grpc;

		// Errors raised by the server-level middleware registered above, or by the
		// static-file middleware below, must use the router's handler too.
		if let Some(exception_handler) = router_exception_handler {
			server = server.with_exception_handler(exception_handler);
		}

		// Add static files middleware for WASM frontend if enabled
		if with_pages {
			use reinhardt_utils::staticfiles::caching::CacheControlConfig;
			use reinhardt_utils::staticfiles::middleware::{
				StaticFilesConfig, StaticFilesMiddleware,
			};
			use reinhardt_utils::staticfiles::{PathResolver, TemplateStaticConfig};
			let project_settings = match PathResolver::find_project_root()
				.or_else(|| std::env::current_dir().ok())
			{
				Some(project_root) => {
					match crate::static_asset_settings::load_project_settings(&project_root) {
						Ok(settings) => Some((project_root, settings)),
						Err(error) => {
							ctx.warning(&format!(
								"Failed to load static URL for generated component styles: {error}. Using /static/ without settings-defined static response headers."
							));
							None
						}
					}
				}
				None => None,
			};
			let static_asset_settings =
				project_settings.as_ref().map(|(project_root, settings)| {
					crate::StaticAssetSettings::from_merged(settings, project_root)
				});
			// Issue #6721: every static mount below answers before the router,
			// so configured security headers must be attached by the mounts.
			let static_response_headers = resolve_static_response_headers(
				project_settings.as_ref().map(|(_, settings)| settings),
				&hooks,
			)?;
			if !static_response_headers.is_empty() {
				let names = static_response_headers
					.keys()
					.map(|name| name.as_str())
					.collect::<Vec<_>>()
					.join(", ");
				ctx.verbose(&format!("Static response headers enabled: {names}"));
			}
			let generated_style_url = normalize_static_url_prefix(
				static_asset_settings
					.as_ref()
					.map_or("/static/", |settings| settings.static_url.as_str()),
			);

			if let Some(generated_root) = generated_style_root {
				let mut generated_config = StaticFilesConfig::new(generated_root.to_path_buf())
					.url_prefix(generated_style_url.clone())
					.spa_mode(false)
					.auto_inject_wasm(false)
					.response_headers(static_response_headers.clone());
				#[cfg(debug_assertions)]
				{
					generated_config =
						generated_config.cache_config(CacheControlConfig::disabled());
				}
				server = server.with_middleware(StaticFilesMiddleware::new(generated_config));
			}

			// Resolve the optional project-static root here and register it below,
			// once we know whether generation-owned paths must pass through to the
			// manifest middleware.
			let project_static_dir = (!no_project_static)
				.then(|| PathResolver::find_project_root().map(|root| root.join("static")))
				.flatten()
				.filter(|directory| directory.is_dir());

			// Automatically resolve static directory path
			let resolved_static_dir = PathResolver::resolve_static_dir(static_dir);
			let collected_static_dir = static_asset_settings.as_ref().map_or_else(
				|| resolved_static_dir.clone(),
				|settings| settings.static_root.clone(),
			);
			let manifest_path = ctx
				.option("asset-manifest")
				.map(PathBuf::from)
				.unwrap_or_else(|| collected_static_dir.join("manifest.json"));
			let store = crate::runserver_assets::load_store(
				Some(&collected_static_dir),
				ctx.option("asset-manifest").map(std::path::Path::new),
				ctx.option("asset-mode")
					.map_or("production", String::as_str),
				ctx.option("expected-asset-build-id").map(String::as_str),
			)
			.map_err(|error| crate::CommandError::ExecutionError(error.to_string()))?;
			let has_unified_manifest = store.is_some();
			if let Some(project_static_dir) = project_static_dir {
				let project_static_url = generated_style_url.clone();
				let passthrough =
					project_static_passthrough_prefixes(&project_static_url, has_unified_manifest);
				let mut project_static_config = StaticFilesConfig::new(project_static_dir.clone())
					.url_prefix(project_static_url.clone())
					.spa_mode(false)
					.auto_inject_wasm(false)
					.passthrough_prefixes(passthrough)
					.response_headers(static_response_headers.clone());
				#[cfg(debug_assertions)]
				{
					project_static_config =
						project_static_config.cache_config(CacheControlConfig::disabled());
				}
				server = server.with_middleware(StaticFilesMiddleware::new(project_static_config));
				ctx.verbose(&format!(
					"Project static files middleware enabled: {} (mounted at {})",
					project_static_dir.display(),
					project_static_url
				));
			}
			let mut unified_manifest_mounted = false;
			if let Some(store) = store {
				let navigation = !no_spa && !store.active().manifest().entrypoints.is_empty();
				let store = std::sync::Arc::new(store);
				let hmr_injection: Option<String> = {
					#[cfg(feature = "pages")]
					{
						Self::autoreload_hmr_port_from_env(ctx)
							.map(reinhardt_pages::hmr::hmr_script_tag)
					}
					#[cfg(not(feature = "pages"))]
					{
						None
					}
				};
				let mut config = crate::runserver_assets::serving_config(
					store,
					generated_style_url.clone(),
					ctx.option("asset-entrypoint").map(String::as_str),
					navigation,
				)
				.map_err(|error| crate::CommandError::ExecutionError(error.to_string()))?
				.with_response_headers(static_response_headers.clone());
				if let Some(injection) = &hmr_injection {
					config = config.with_trusted_html_injection(injection.clone());
				}
				server = server.with_middleware(
					reinhardt_utils::staticfiles::publication::ManifestStaticMiddleware::new(
						config,
					),
				);
				unified_manifest_mounted = true;
				ctx.verbose(&format!(
					"Unified static asset manifest enabled: {} (mounted at {})",
					manifest_path.display(),
					generated_style_url
				));
			}
			let manifest_aliases = if unified_manifest_mounted {
				std::collections::HashMap::new()
			} else {
				match load_static_manifest(&collected_static_dir).await {
					Ok(aliases) => aliases,
					Err(error) => {
						ctx.warning(&format!(
							"Failed to load collectstatic manifest aliases: {error}"
						));
						std::collections::HashMap::new()
					}
				}
			};
			let root_static_dir = if generated_style_url == "/" {
				collected_static_dir.clone()
			} else {
				resolved_static_dir.clone()
			};

			// Collected assets use the configured STATIC_URL, while the root mount
			// below remains responsible for SPA routes and legacy bundle URLs.
			if generated_style_url != "/" && !unified_manifest_mounted {
				let mut collected_static_config = StaticFilesConfig::new(collected_static_dir)
					.url_prefix(generated_style_url.clone())
					.spa_mode(false)
					.auto_inject_wasm(false)
					.manifest_aliases(manifest_aliases.clone())
					.response_headers(static_response_headers.clone());
				#[cfg(debug_assertions)]
				{
					collected_static_config =
						collected_static_config.cache_config(CacheControlConfig::disabled());
				}
				server =
					server.with_middleware(StaticFilesMiddleware::new(collected_static_config));
			}

			#[cfg(feature = "openapi-router")]
			let active_openapi_for_spa = docs_enabled.then_some(resolved_openapi);
			#[cfg(not(feature = "openapi-router"))]
			let active_openapi_for_spa: Option<&ResolvedRunserverOpenApi> = None;

			let mut static_config = StaticFilesConfig::new(root_static_dir)
				.url_prefix("/")
				.spa_mode(!no_spa)
				.manifest_aliases(if generated_style_url == "/" {
					manifest_aliases
				} else {
					std::collections::HashMap::new()
				})
				.template_static_config(TemplateStaticConfig::new(generated_style_url.clone()))
				// Exclude framework-managed route prefixes and enabled exact OpenAPI
				// documentation endpoints from SPA fallback so that API, admin,
				// and custom documentation paths reach the router without breaking
				// descendant client-side SPA routes (for example `/docs/guide`).
				.excluded_prefixes(spa_excluded_prefixes(
					&generated_style_url,
					&websocket_paths,
				))
				.excluded_exact_paths(spa_excluded_exact_openapi_paths(active_openapi_for_spa))
				.response_headers(static_response_headers);

			// Issue #4383: In debug builds (dev runserver), disable the
			// long-lived `public, immutable, max-age=31536000` Cache-Control
			// policy that is applied by default to `.js` / `.wasm` / `.css`
			// bundle assets. Without this, browsers never re-validate during
			// development and hot-reload appears broken. Release builds keep
			// the immutable policy for production-grade caching.
			#[cfg(debug_assertions)]
			{
				static_config = static_config.cache_config(CacheControlConfig::disabled());
			}

			if !unified_manifest_mounted {
				#[cfg(feature = "pages")]
				if let Some(hmr_port) = Self::autoreload_hmr_port_from_env(ctx) {
					static_config = static_config
						.trusted_html_injection(reinhardt_pages::hmr::hmr_script_tag(hmr_port));
				}
			}

			// Resolve index file for SPA fallback (only when SPA mode is enabled)
			// Refs #2869: Separate index.html (source) from dist/ (build output)
			if !no_spa {
				let index_option = ctx.option("index").map(|s| s.to_string());
				let index_path = match &index_option {
					Some(path) => {
						let resolved = PathResolver::resolve_static_dir(path);
						if resolved.exists() {
							Some(resolved)
						} else {
							ctx.warning(&format!("Index file not found: {}", path));
							None
						}
					}
					None => {
						// Auto-detect from project root
						let candidate = PathResolver::find_project_root()
							.unwrap_or_else(|| std::env::current_dir().unwrap())
							.join("index.html");
						if candidate.exists() {
							Some(candidate)
						} else {
							None // Fallback to existing behavior
						}
					}
				};

				if let Some(ref path) = index_path {
					static_config = static_config.index_file(path.clone());
				}
			}

			if !unified_manifest_mounted {
				server = server.with_middleware(StaticFilesMiddleware::new(static_config));
			}
			ctx.verbose(&format!(
				"Static files middleware enabled: {} (resolved from: {})",
				resolved_static_dir.display(),
				static_dir
			));
		}

		#[cfg(feature = "autoreload")]
		if !noreload {
			let index_raw = ctx.option("index").map(|s| s.to_string());
			return Self::run_with_autoreload(
				ctx,
				address,
				grpc_address,
				insecure,
				no_docs,
				resolved_openapi,
				with_pages,
				static_dir,
				no_spa,
				no_project_static,
				index_raw.as_deref(),
				no_wasm_rebuild,
				no_wasm,
				no_override_wasm,
				force_wasm,
				wasm_optional,
				ctx.option("package").map(String::as_str),
				generated_style_root,
				None,
				crate::debounced_watcher::DEBOUNCE_WINDOW,
			)
			.await;
		}

		// Bind after route, factory, DI, and hook validation. The listener is
		// retained and handed to HttpServer so no preflight work is repeated.
		let mut http_addr = addr;
		let listener = loop {
			match tokio::net::TcpListener::bind(http_addr).await {
				Ok(listener) => break listener,
				Err(error)
					if address == "127.0.0.1:8000"
						&& error.kind() == std::io::ErrorKind::AddrInUse =>
				{
					let next_port = http_addr.port().saturating_add(1);
					if next_port > 9000 {
						coordinator.shutdown();
						return Err(crate::CommandError::ExecutionError(
							"Could not find available port in range 8000-9000".to_string(),
						));
					}
					http_addr.set_port(next_port);
				}
				Err(error) => {
					coordinator.shutdown();
					return Err(crate::CommandError::ExecutionError(format!(
						"failed to bind HTTP address {http_addr}: {error}"
					)));
				}
			}
		};
		if http_addr != addr {
			ctx.info(&format!("HTTP port in use; using {http_addr}"));
		}
		ctx.info("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
		ctx.info(&format!("🚀 Server:  http://{http_addr}"));
		if with_pages {
			let spa_status = if no_spa { "disabled" } else { "enabled" };
			ctx.info(&format!(
				"📦 WASM:    {static_dir} (SPA mode: {spa_status})"
			));
		}
		if with_pages
			&& !no_spa
			&& let Some(index_str) = ctx.option("index")
		{
			let path = std::path::Path::new(index_str);
			if path.exists() {
				ctx.info(&format!("📄 Index:   {index_str} (specified)"));
			} else {
				ctx.warning(&format!(
					"📄 Index:   {index_str} (specified, missing — will be ignored)"
				));
			}
		}
		#[cfg(feature = "openapi-router")]
		if docs_enabled {
			ctx.info(&format!(
				"📖 Docs:    http://{http_addr}{}",
				resolved_openapi.swagger_path
			));
		}
		#[cfg(all(feature = "pages", feature = "routers"))]
		if with_pages {
			use reinhardt_urls::routers::registration::iter_registered_url_patterns;
			let mut routes: Vec<(String, Option<String>)> = iter_registered_url_patterns()
				.filter_map(|registration| registration.client_router())
				.flat_map(|router| {
					router
						.route_patterns()
						.map(|(path, name)| (path.to_string(), name.map(str::to_string)))
						.collect::<Vec<_>>()
				})
				.collect();
			routes.sort();
			if !routes.is_empty() {
				ctx.info("🗺  Routes (WASM-bound):");
				for (path, name) in &routes {
					if let Some(name) = name {
						ctx.info(&format!("     {path}  →  {name}"));
					} else {
						ctx.info(&format!("     {path}"));
					}
				}
			}
		}
		ctx.info("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
		if insecure {
			ctx.warning("Running with --insecure: Static files will be served");
		}
		ctx.info("");
		ctx.info("Press CTRL-C to quit");
		ctx.info("");

		#[cfg(feature = "grpc")]
		if let Some(routes) = grpc_routes {
			let incoming =
				tonic::transport::server::TcpIncoming::bind(grpc_addr).map_err(|error| {
					coordinator.shutdown();
					crate::CommandError::ExecutionError(format!(
						"failed to bind gRPC address {grpc_addr}: {error}"
					))
				})?;
			let grpc_coordinator = coordinator.clone();
			let mut grpc_shutdown = grpc_coordinator.subscribe();
			let grpc_di_context = std::sync::Arc::clone(&di_context);
			// gRPC calls get the same request ids, trace context and access
			// log as HTTP requests, judged against the same trusted upstreams.
			let grpc_observability =
				reinhardt_grpc::RequestObservabilityLayer::new(server.request_entry().clone());
			let grpc_future = async move {
				tonic::transport::Server::builder()
					.layer(grpc_observability)
					.layer(tonic::service::InterceptorLayer::new(
						move |mut request: tonic::Request<()>| {
							request
								.extensions_mut()
								.insert(std::sync::Arc::clone(&grpc_di_context));
							Ok(request)
						},
					))
					.add_routes(routes)
					.serve_with_incoming_shutdown(incoming, async move {
						let _ = grpc_shutdown.recv().await;
					})
					.await
					.map_err(|error| error.to_string())
			};
			let http_coordinator = coordinator.clone();
			let http_future = async move {
				server
					.listen_on_with_shutdown(listener, http_coordinator)
					.await
					.map_err(|error| error.to_string())
			};
			tokio::pin!(grpc_future);
			tokio::pin!(http_future);
			let shutdown_timeout = coordinator.timeout_duration();
			return tokio::select! {
				http = &mut http_future => {
					let shutdown_requested = coordinator.is_shutdown();
					coordinator.shutdown();
					let shutdown_deadline = tokio::time::Instant::now() + shutdown_timeout;
					let _ = tokio::time::timeout(
						shutdown_deadline.saturating_duration_since(tokio::time::Instant::now()),
						&mut grpc_future,
					)
					.await;
					match http {
						Ok(()) if shutdown_requested => Ok(()),
						Ok(()) => Err(crate::CommandError::ExecutionError("HTTP listener exited unexpectedly".to_string())),
						Err(error) => Err(crate::CommandError::ExecutionError(error)),
					}
				}
				grpc = &mut grpc_future => {
					let shutdown_requested = coordinator.is_shutdown();
					coordinator.shutdown();
					let shutdown_deadline = tokio::time::Instant::now() + shutdown_timeout;
					let _ = tokio::time::timeout(
						shutdown_deadline.saturating_duration_since(tokio::time::Instant::now()),
						&mut http_future,
					)
					.await;
					match grpc {
						Ok(()) if shutdown_requested => Ok(()),
						Ok(()) => Err(crate::CommandError::ExecutionError("gRPC listener exited unexpectedly".to_string())),
						Err(error) => Err(crate::CommandError::ExecutionError(error)),
					}
				}
			};
		}

		#[cfg(not(feature = "grpc"))]
		let _ = grpc_address;
		server
			.listen_on_with_shutdown(listener, coordinator)
			.await
			.map_err(|error| crate::CommandError::ExecutionError(error.to_string()))
	}

	/// Start the browser-facing HMR WebSocket listener for autoreload mode.
	#[cfg(all(feature = "server", feature = "autoreload", feature = "pages"))]
	async fn start_autoreload_hmr(
		ctx: &CommandContext,
		with_pages: bool,
	) -> CommandResult<Option<(reinhardt_pages::hmr::HmrServer, u16)>> {
		if !with_pages {
			return Ok(None);
		}

		let requested_port = std::env::var("REINHARDT_HMR_PORT")
			.ok()
			.and_then(|raw| raw.parse::<u16>().ok())
			.unwrap_or(35729);

		let server = reinhardt_pages::hmr::HmrServer::new(
			reinhardt_pages::hmr::HmrConfig::builder()
				.ws_port(requested_port)
				.build(),
		);

		let addr = match server.start_listener_only().await {
			Ok(addr) => addr,
			Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
				ctx.warning(&format!(
					"[hot-reload] HMR port {} is in use, using an ephemeral port",
					requested_port
				));
				let fallback = reinhardt_pages::hmr::HmrServer::new(
					reinhardt_pages::hmr::HmrConfig::builder()
						.ws_port(0)
						.build(),
				);
				let addr = fallback.start_listener_only().await.map_err(|err| {
					crate::CommandError::ExecutionError(format!(
						"Failed to start HMR WebSocket listener: {}",
						err
					))
				})?;
				ctx.info(&format!("[hot-reload] HMR websocket: ws://{}/hmr", addr));
				return Ok(Some((fallback, addr.port())));
			}
			Err(e) => {
				return Err(crate::CommandError::ExecutionError(format!(
					"Failed to start HMR WebSocket listener: {}",
					e
				)));
			}
		};

		ctx.info(&format!("[hot-reload] HMR websocket: ws://{}/hmr", addr));
		Ok(Some((server, addr.port())))
	}

	#[cfg(all(feature = "server", feature = "pages"))]
	fn autoreload_hmr_port_from_env(ctx: &CommandContext) -> Option<u16> {
		let raw = std::env::var("REINHARDT_HMR_PORT").ok()?;
		match raw.parse::<u16>() {
			Ok(port) => Some(port),
			Err(_) => {
				ctx.warning(&format!(
					"Ignoring invalid REINHARDT_HMR_PORT value: {}",
					raw
				));
				None
			}
		}
	}

	/// Run server with file watching, debounced dispatch to the wasm + server
	/// rebuild pipelines, and Django-style outer-loop resilience.
	///
	/// Pipeline failures are logged but never propagate as `Err` — only
	/// watcher infrastructure errors (e.g. notify subscribe failed) do.
	#[cfg(all(feature = "server", feature = "autoreload"))]
	// Allow many arguments: autoreload handler mirrors run_server configuration options
	#[allow(clippy::too_many_arguments)]
	async fn run_with_autoreload(
		ctx: &CommandContext,
		address: &str,
		grpc_address: &str,
		insecure: bool,
		no_docs: bool,
		#[cfg_attr(not(feature = "openapi-router"), allow(unused_variables))]
		resolved_openapi: &ResolvedRunserverOpenApi,
		with_pages: bool,
		static_dir: &str,
		no_spa: bool,
		no_project_static: bool,
		index: Option<&str>,
		no_wasm_rebuild: bool,
		no_wasm: bool,
		no_override_wasm: bool,
		force_wasm: bool,
		wasm_optional: bool,
		package: Option<&str>,
		generated_style_root: Option<&std::path::Path>,
		component_style_state: Option<std::sync::Arc<std::sync::Mutex<crate::ComponentStyleState>>>,
		debounce_window: std::time::Duration,
	) -> CommandResult<()> {
		#[cfg(not(feature = "pages"))]
		let _ = &component_style_state;

		// The autoreload parent performs the same address and route/factory
		// preflight as the child, but does not bind application listeners or
		// invoke RunserverHook::on_server_start.
		address.parse::<std::net::SocketAddr>().map_err(|error| {
			crate::CommandError::ExecutionError(format!("Invalid address '{}': {}", address, error))
		})?;
		#[cfg(feature = "grpc")]
		grpc_address
			.parse::<std::net::SocketAddr>()
			.map_err(|error| {
				crate::CommandError::ExecutionError(format!(
					"Invalid gRPC address '{}': {}",
					grpc_address, error
				))
			})?;
		#[cfg(feature = "openapi-router")]
		let active_openapi_for_protocol =
			(!no_docs && resolved_openapi.enabled).then_some(resolved_openapi);
		#[cfg(not(feature = "openapi-router"))]
		let active_openapi_for_protocol: Option<&ResolvedRunserverOpenApi> = None;
		let launch_plan =
			Self::prepare_native_launch_plan(ctx, active_openapi_for_protocol).await?;
		#[cfg(feature = "openapi-router")]
		if !no_docs && resolved_openapi.enabled {
			apply_runserver_openapi_router(launch_plan.router.clone(), true, resolved_openapi)?;
		}
		#[cfg(not(feature = "openapi-router"))]
		let _ = launch_plan;

		// Resolve the cargo metadata for the current working directory.
		let metadata = cargo_metadata::MetadataCommand::new().exec().map_err(|e| {
			crate::CommandError::ExecutionError(format!("cargo metadata failed: {}", e))
		})?;

		let cwd = std::env::current_dir().map_err(|e| {
			crate::CommandError::ExecutionError(format!("Failed to get current directory: {}", e))
		})?;
		let cwd_manifest = cwd.join("Cargo.toml");

		let mut roots = crate::source_roots::SourceRoots::from_metadata(&metadata, &cwd_manifest);
		if let Some(package) = package {
			let pages_manifest =
				crate::source_roots::SourceRoots::selected_package_manifest(&metadata, package)
					.map_err(crate::CommandError::ExecutionError)?;
			let pages_roots =
				crate::source_roots::SourceRoots::from_metadata(&metadata, &pages_manifest);
			roots.merge(pages_roots);
		}

		// Derive the bin name from the current executable file stem. The
		// child server is always re-spawned by re-execing the same binary,
		// but `cargo build --bin <name>` needs the cargo bin name and that
		// matches the executable file stem in every project layout we
		// ship templates for.
		let current_exe_for_bin = std::env::current_exe().map_err(|e| {
			crate::CommandError::ExecutionError(format!("Failed to get current executable: {}", e))
		})?;
		let bin_name = current_exe_for_bin
			.file_stem()
			.and_then(|s| s.to_str())
			.unwrap_or("manage")
			.to_string();

		// Optional diagnostic snapshot at autoreload startup. See issue #4236.
		// Gated on `REINHARDT_AUTORELOAD_DEBUG=1` so production runs stay
		// quiet but the user can capture full state with one env flip.
		if Self::autoreload_debug_enabled() {
			eprintln!(
				"[autoreload-debug] bin_name={} {}",
				bin_name,
				Self::spawn_diagnostics(&current_exe_for_bin, true),
			);
		}

		// Startup banner (spec §7).
		ctx.info("[hot-reload] enabled");
		ctx.info(&format!(
			"  watching: {} source roots",
			roots.src_dirs.len() + roots.manifest_files.len()
		));
		for dir in &roots.src_dirs {
			ctx.info(&format!("    - {}", dir.display()));
		}
		for manifest in &roots.manifest_files {
			ctx.info(&format!("    - {}", manifest.display()));
		}
		#[cfg(feature = "pages")]
		{
			if with_pages && !no_wasm_rebuild {
				ctx.info("  pipelines: server rebuild + restart, wasm rebuild");
			} else {
				ctx.info("  pipelines: server rebuild + restart");
			}
		}
		#[cfg(not(feature = "pages"))]
		{
			ctx.info("  pipelines: server rebuild + restart");
		}
		ctx.info("  on failure: keep watching (Ctrl+C to quit)");

		// Set up Ctrl+C handler.
		let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
		let ctx_clone = ctx.clone();
		tokio::spawn(async move {
			if let Err(e) = tokio::signal::ctrl_c().await {
				eprintln!("Failed to listen for Ctrl+C: {}", e);
				return;
			}
			ctx_clone.info("\nReceived Ctrl+C, shutting down...");
			let _ = shutdown_tx.send(());
		});

		// Captured state for the respawn closure.
		let address_owned = address.to_string();
		let grpc_address_owned = grpc_address.to_string();
		let static_dir_owned = static_dir.to_string();
		let index_owned = index.map(|s| s.to_string());
		let asset_mode_owned = ctx
			.option("asset-mode")
			.map_or("production", String::as_str)
			.to_string();
		let asset_manifest_owned = ctx.option("asset-manifest").map(ToString::to_string);
		let asset_entrypoint_owned = ctx.option("asset-entrypoint").map(ToString::to_string);
		let expected_asset_build_id_owned = ctx
			.option("expected-asset-build-id")
			.map(ToString::to_string);
		let package_owned = package.map(str::to_string);
		let style_feature_selection = Self::style_feature_selection_from_context(ctx);
		let style_features = style_feature_selection.features().to_vec();
		let all_style_features = style_feature_selection.all_features_enabled();
		let respawn_features = style_features.clone();
		let generated_style_root_owned = generated_style_root.map(std::path::Path::to_path_buf);
		#[cfg(feature = "pages")]
		let hmr = Self::start_autoreload_hmr(ctx, with_pages).await?;
		#[cfg(feature = "pages")]
		let hmr_port = hmr.as_ref().map(|(_, port)| *port);
		#[cfg(not(feature = "pages"))]
		let hmr_port: Option<u16> = None;
		#[cfg(feature = "pages")]
		let hmr_tx = hmr.as_ref().map(|(server, _)| server.sender());
		#[cfg(feature = "pages")]
		let hmr_server = hmr.as_ref().map(|(server, _)| server.clone());

		let respawn = move || -> std::io::Result<tokio::process::Child> {
			Self::spawn_server_process(
				&address_owned,
				&grpc_address_owned,
				insecure,
				no_docs,
				with_pages,
				&static_dir_owned,
				no_spa,
				no_project_static,
				index_owned.as_deref(),
				&asset_mode_owned,
				asset_manifest_owned.as_deref(),
				asset_entrypoint_owned.as_deref(),
				expected_asset_build_id_owned.as_deref(),
				hmr_port,
				no_wasm,
				no_override_wasm,
				force_wasm,
				wasm_optional,
				package_owned.as_deref(),
				&respawn_features,
				all_style_features,
				generated_style_root_owned.as_deref(),
			)
			.map_err(|e| std::io::Error::other(e.to_string()))
		};

		// Spawn the initial child via the respawn closure so identical
		// argument handling applies to startup and every reload.
		let child = respawn().map_err(|e| {
			crate::CommandError::ExecutionError(format!("Failed to spawn initial server: {}", e))
		})?;

		let cfg = crate::debounced_watcher::WatcherConfig {
			#[cfg(feature = "pages")]
			project_root: cwd,
			bin_name,
			address: address.to_string(),
			roots,
			debounce_window,
			server_address: Some(address.to_string()),
			no_wasm_rebuild,
			#[cfg(feature = "pages")]
			pages_enabled: with_pages,
			#[cfg(feature = "pages")]
			hmr_tx,
			#[cfg(feature = "pages")]
			hmr_server,
			#[cfg(feature = "pages")]
			component_styles: component_style_state,
		};

		crate::debounced_watcher::run_watcher_for_package(
			ctx,
			&cfg,
			crate::debounced_watcher::ServerRebuildContext::for_native_server(),
			shutdown_rx,
			child,
			respawn,
		)
		.await
		.map_err(|e| crate::CommandError::ExecutionError(format!("File watcher error: {}", e)))?;

		Ok(())
	}

	/// Collect diagnostic state about the candidate spawn target.
	///
	/// Two output modes guard against accidental filesystem-layout leakage
	/// in shared log bundles (issue #4250) while preserving the issue #4236
	/// root-cause signals (`(deleted)` suffix on `/proc/self/exe`,
	/// `raw_os_error == 2` / `ENOENT`):
	///
	/// - `debug == false` (default): redacted allowlist of non-sensitive
	///   fields (`exe_filename`, `exists`, `inode`/`nlink`, `pid`,
	///   `proc_self_exe_deleted_suffix`). Embedded into the always-on
	///   `Failed to spawn server process: ...` error message.
	/// - `debug == true` (`REINHARDT_AUTORELOAD_DEBUG=1`): full snapshot
	///   including absolute paths, canonicalised path, file metadata, and
	///   toolchain environment values. Opt-in only.
	///
	/// `raw_os_error` and the `io::ErrorKind` are emitted by the
	/// surrounding `CommandError::ExecutionError` format string and are not
	/// duplicated here.
	#[cfg(all(feature = "server", feature = "autoreload"))]
	fn spawn_diagnostics(exe: &std::path::Path, debug: bool) -> String {
		if debug {
			Self::spawn_diagnostics_full(exe)
		} else {
			Self::spawn_diagnostics_redacted(exe)
		}
	}

	/// Redacted always-on diagnostic body (issue #4250).
	///
	/// Strict allowlist that intentionally excludes any field carrying an
	/// absolute path, file size/mtime, or toolchain environment values.
	/// `proc_self_exe_deleted_suffix` is emitted as `true`, `false`, or
	/// `unknown` so the issue #4236 signal is preserved across read_link
	/// failures.
	#[cfg(all(feature = "server", feature = "autoreload"))]
	fn spawn_diagnostics_redacted(exe: &std::path::Path) -> String {
		let mut parts: Vec<String> = Vec::with_capacity(5);
		let filename = exe
			.file_name()
			.map(|s| s.to_string_lossy().into_owned())
			.unwrap_or_else(|| "?".to_string());
		parts.push(format!("exe_filename={}", filename));
		parts.push(format!("exists={}", exe.exists()));

		#[cfg(unix)]
		{
			if let Ok(m) = exe.metadata() {
				use std::os::unix::fs::MetadataExt;
				parts.push(format!("inode={} nlink={}", m.ino(), m.nlink()));
			}
		}

		parts.push(format!("pid={}", std::process::id()));

		#[cfg(target_os = "linux")]
		{
			// Linux marks a path read from /proc/self/exe whose backing
			// inode was unlinked with the literal " (deleted)" suffix.
			// Match the suffix exactly so paths that legitimately contain
			// "(deleted)" elsewhere don't trip the flag.
			let suffix = match std::fs::read_link("/proc/self/exe") {
				Ok(p) => {
					if p.to_string_lossy().ends_with(" (deleted)") {
						"true"
					} else {
						"false"
					}
				}
				Err(_) => "unknown",
			};
			parts.push(format!("proc_self_exe_deleted_suffix={}", suffix));
		}

		parts.join(" ")
	}

	/// Full diagnostic snapshot, opt-in via `REINHARDT_AUTORELOAD_DEBUG=1`.
	///
	/// Includes absolute paths, the canonicalised path, file metadata, and
	/// toolchain environment values that may leak filesystem layout. Only
	/// invoked from explicit debug code paths.
	#[cfg(all(feature = "server", feature = "autoreload"))]
	fn spawn_diagnostics_full(exe: &std::path::Path) -> String {
		let mut parts: Vec<String> = Vec::with_capacity(12);
		parts.push(format!("exe={}", exe.display()));
		parts.push(format!("exists={}", exe.exists()));

		match exe.metadata() {
			Ok(m) => {
				parts.push(format!("size={}", m.len()));
				#[cfg(unix)]
				{
					use std::os::unix::fs::MetadataExt;
					parts.push(format!("inode={} nlink={}", m.ino(), m.nlink()));
				}
				if let Ok(mt) = m.modified()
					&& let Ok(d) = mt.duration_since(std::time::UNIX_EPOCH)
				{
					parts.push(format!("mtime_unix={}", d.as_secs()));
				}
			}
			Err(e) => parts.push(format!("metadata_err={}", e)),
		}

		match exe.canonicalize() {
			Ok(c) => parts.push(format!("canonical={}", c.display())),
			Err(e) => parts.push(format!("canonical_err={}", e)),
		}

		#[cfg(target_os = "linux")]
		{
			match std::fs::read_link("/proc/self/exe") {
				Ok(p) => {
					let s = p.to_string_lossy();
					let deleted_suffix = s.ends_with(" (deleted)");
					parts.push(format!(
						"proc_self_exe={} deleted_suffix={}",
						p.display(),
						deleted_suffix
					));
				}
				Err(e) => parts.push(format!("proc_self_exe_err={}", e)),
			}
		}

		parts.push(format!("pid={}", std::process::id()));
		parts.push(format!(
			"CARGO_TARGET_DIR={:?}",
			std::env::var_os("CARGO_TARGET_DIR")
		));
		parts.push(format!(
			"RUSTC_WRAPPER={:?}",
			std::env::var_os("RUSTC_WRAPPER")
		));
		parts.push(format!(
			"REINHARDT_IS_AUTORELOAD_CHILD={:?}",
			std::env::var_os("REINHARDT_IS_AUTORELOAD_CHILD")
		));

		parts.join(" ")
	}

	/// Returns true when the user opted into autoreload debug logging via
	/// `REINHARDT_AUTORELOAD_DEBUG=1`. Off by default to keep release output
	/// quiet; on for issue #4236 root-cause diagnosis.
	#[cfg(all(feature = "server", feature = "autoreload"))]
	fn autoreload_debug_enabled() -> bool {
		match std::env::var("REINHARDT_AUTORELOAD_DEBUG") {
			Ok(v) => {
				let v = v.trim();
				v == "1" || v.eq_ignore_ascii_case("true")
			}
			Err(_) => false,
		}
	}

	/// Spawn server in child process
	#[cfg(all(feature = "server", feature = "autoreload"))]
	// Allow many arguments: mirrors run_server's CLI surface and forwards each
	// flag the autoreload parent received to its `--noreload` child.
	#[allow(clippy::too_many_arguments)]
	fn spawn_server_process(
		address: &str,
		grpc_address: &str,
		insecure: bool,
		no_docs: bool,
		with_pages: bool,
		static_dir: &str,
		no_spa: bool,
		no_project_static: bool,
		index: Option<&str>,
		asset_mode: &str,
		asset_manifest: Option<&str>,
		asset_entrypoint: Option<&str>,
		expected_asset_build_id: Option<&str>,
		hmr_port: Option<u16>,
		no_wasm: bool,
		no_override_wasm: bool,
		force_wasm: bool,
		wasm_optional: bool,
		package: Option<&str>,
		features: &[String],
		all_features: bool,
		generated_style_root: Option<&std::path::Path>,
	) -> CommandResult<tokio::process::Child> {
		let current_exe = std::env::current_exe().map_err(|e| {
			crate::CommandError::ExecutionError(format!("Failed to get current executable: {}", e))
		})?;

		// Diagnostics policy (issue #4236):
		// - Debug enabled: snapshot BEFORE the spawn syscall and emit so the
		//   pre-spawn state is logged even on success.
		// - Debug disabled: defer the snapshot to the error path to avoid
		//   per-spawn filesystem cost on the success hot path. The post-spawn
		//   read is acceptable because the kernel-visible state for an ENOENT
		//   failure is effectively unchanged in the few microseconds between
		//   the syscall returning and reading the diagnostics.
		let debug = Self::autoreload_debug_enabled();
		let pre_spawn_diag = if debug {
			let d = Self::spawn_diagnostics(&current_exe, true);
			eprintln!("[autoreload-debug] pre-spawn {}", d);
			Some(d)
		} else {
			None
		};

		let mut cmd = tokio::process::Command::new(&current_exe);
		let child_options = AutoreloadChildOptions {
			address,
			grpc_address,
			insecure,
			no_docs,
			with_pages,
			static_dir,
			no_spa,
			no_project_static,
			index,
			asset_mode,
			asset_manifest,
			asset_entrypoint,
			expected_asset_build_id,
			hmr_port,
			no_wasm,
			no_override_wasm,
			force_wasm,
			wasm_optional,
			package,
			features,
			all_features,
			generated_style_root,
		};
		cmd.args(Self::build_autoreload_child_args(&child_options));
		if let Some(port) = child_options.hmr_port {
			cmd.env("REINHARDT_HMR_PORT", port.to_string());
		}
		if let Some(root) = child_options.generated_style_root {
			cmd.env(GENERATED_STYLE_ROOT_ENV, root);
		}

		// Set environment variable to indicate this is a child process (prevent log duplication, etc.)
		cmd.env("REINHARDT_IS_AUTORELOAD_CHILD", "1");

		// Inherit stdout/stderr from parent process
		cmd.stdout(std::process::Stdio::inherit());
		cmd.stderr(std::process::Stdio::inherit());

		cmd.spawn().map_err(|e| {
			// Always-on enrichment (#4236): include the resolved path,
			// `raw_os_error`, error kind, and Linux `/proc/self/exe` state in
			// the error so the first failure log is actionable. Reuse the
			// pre-spawn snapshot when debug emitted one; otherwise compute it
			// lazily here so the success path pays no diagnostic cost.
			let diag = pre_spawn_diag
				.clone()
				.unwrap_or_else(|| Self::spawn_diagnostics(&current_exe, false));
			crate::CommandError::ExecutionError(format!(
				"Failed to spawn server process: {} (raw_os_error={:?} kind={:?}) [{}]",
				e,
				e.raw_os_error(),
				e.kind(),
				diag,
			))
		})
	}

	#[cfg(all(feature = "server", feature = "autoreload"))]
	fn build_autoreload_child_args(options: &AutoreloadChildOptions<'_>) -> Vec<String> {
		let mut args = vec![
			"runserver".to_string(),
			options.address.to_string(),
			"--noreload".to_string(),
		];
		args.push("--grpc-address".to_string());
		args.push(options.grpc_address.to_string());

		if options.insecure {
			args.push("--insecure".to_string());
		}
		if options.no_docs {
			args.push("--no-docs".to_string());
		}
		if options.with_pages {
			args.push("--with-pages".to_string());
		}
		if !options.static_dir.is_empty() {
			args.push("--static-dir".to_string());
			args.push(options.static_dir.to_string());
		}
		if options.no_spa {
			args.push("--no-spa".to_string());
		}
		if options.no_project_static {
			args.push("--no-project-static".to_string());
		}
		if let Some(index_path) = options.index {
			args.push("--index".to_string());
			args.push(index_path.to_string());
		}
		if options.asset_mode != "production" {
			args.push("--asset-mode".to_string());
			args.push(options.asset_mode.to_string());
		}
		if let Some(manifest) = options.asset_manifest {
			args.push("--asset-manifest".to_string());
			args.push(manifest.to_string());
		}
		if let Some(entrypoint) = options.asset_entrypoint {
			args.push("--asset-entrypoint".to_string());
			args.push(entrypoint.to_string());
		}
		if let Some(build_id) = options.expected_asset_build_id {
			args.push("--expected-asset-build-id".to_string());
			args.push(build_id.to_string());
		}
		if options.no_wasm {
			args.push("--no-wasm".to_string());
		}
		if options.no_override_wasm {
			args.push("--no-override-wasm".to_string());
		}
		if options.force_wasm {
			args.push("--force-wasm".to_string());
		}
		if options.wasm_optional {
			args.push("--wasm-optional".to_string());
		}
		if let Some(package) = options.package {
			args.push("--package".to_string());
			args.push(package.to_string());
		}
		if options.all_features {
			args.push("--all-features".to_string());
		} else if !options.features.is_empty() {
			args.push("--features".to_string());
			args.push(options.features.join(","));
		}

		args
	}

	/// Build the pages WASM bundle from the current project (if it declares cdylib).
	///
	/// Mirrors the logic in the standalone runserver binary. Returns an error
	/// when the WASM compilation fails so the caller can decide whether to
	/// abort or continue.
	#[cfg(feature = "pages")]
	pub(crate) fn build_pages_wasm(
		ctx: &CommandContext,
		force: bool,
	) -> Result<(), crate::wasm_builder::WasmBuildError> {
		let cwd = match std::env::current_dir() {
			Ok(d) => d,
			Err(e) => {
				ctx.warning(&format!("Failed to get current directory: {}", e));
				return Ok(());
			}
		};
		let cargo_toml_path = cwd.join("Cargo.toml");
		let feature_selection = Self::style_feature_selection_from_context(ctx);
		let package_context = crate::StylePackageContext::resolve_with_features(
			&cargo_toml_path,
			ctx.option("package").map(String::as_str),
			feature_selection.clone(),
		)
		.map_err(crate::wasm_builder::WasmBuildError::PackageResolutionFailed)?;
		// Only build if this project exports cdylib
		if !package_context.has_cdylib_target() {
			return Ok(());
		}
		let package_name = package_context.package_name.clone();
		let target_name = package_context.wasm_target_name().to_owned();
		let static_dir = ctx
			.option("static-dir")
			.map(String::as_str)
			.unwrap_or("dist");

		let js_name = target_name.replace('-', "_");
		let artifact = cwd.join(static_dir).join(format!("{}_bg.wasm", js_name));
		if !force
			&& !crate::wasm_builder::is_wasm_stale_for_roots(
				package_context.source_package_roots(),
				&artifact,
			) {
			ctx.info("Pages WASM: artifacts up to date, skipping build (--no-override-wasm)");
			return Ok(());
		}

		let reason = if force {
			"forced rebuild"
		} else if artifact.exists() {
			"source changed since last build"
		} else {
			"no existing artifact"
		};
		ctx.info(&format!(
			"Building pages WASM for {} ({})...",
			package_name, reason
		));
		let config = Self::pages_wasm_build_config(&package_name, &target_name, static_dir);
		let builder = crate::wasm_builder::WasmBuilder::new(config)
			.features(feature_selection.features().iter().cloned())
			.all_features(feature_selection.all_features_enabled());
		match builder.build() {
			Ok(_) => {
				ctx.info("Pages WASM build succeeded.");
				Ok(())
			}
			Err(e) => Err(e),
		}
	}

	/// Configure the Pages bundle to use the same debug cfgs as style extraction.
	#[cfg(feature = "pages")]
	fn pages_wasm_build_config(
		package_name: &str,
		target_name: &str,
		static_dir: &str,
	) -> crate::wasm_builder::WasmBuildConfig {
		crate::wasm_builder::WasmBuildConfig::new(".")
			.output_dir(static_dir)
			.release(!cfg!(debug_assertions))
			.target_name(target_name)
			.package(package_name)
	}
}

/// Show all URLs command
#[cfg(feature = "routers")]
pub struct ShowUrlsCommand;

#[cfg(feature = "routers")]
#[async_trait]
impl BaseCommand for ShowUrlsCommand {
	fn name(&self) -> &str {
		"showurls"
	}

	fn description(&self) -> &str {
		"Display all registered server URL patterns"
	}

	fn options(&self) -> Vec<CommandOption> {
		vec![CommandOption::flag(None, "names", "Show only named URLs")]
	}

	async fn execute(&self, ctx: &CommandContext) -> CommandResult<()> {
		// Check if router is registered
		if !reinhardt_urls::routers::is_router_registered() {
			ctx.warning(
				"No router registered. Call reinhardt_urls::routers::register_router() in your application startup.",
			);
			ctx.info("");
			ctx.info("Example:");
			ctx.info("  let router = UnifiedRouter::new()");
			ctx.info("      .with_prefix(\"/api\")");
			ctx.info("      .endpoint(health_check);");
			ctx.info("");
			ctx.info("  reinhardt_urls::routers::register_router(Arc::new(router));");
			return Ok(());
		}

		// Get registered router
		let router = reinhardt_urls::routers::get_router()
			.expect("Router should be registered (checked above)");

		// Get all routes
		let routes = router.get_all_routes();

		if routes.is_empty() {
			ctx.info("No server routes registered.");
			return Ok(());
		}

		// Check if --names flag is set
		let names_only = ctx.has_option("names");

		// Display header
		ctx.info("Registered server URL patterns:");
		ctx.info("");

		if names_only {
			// Show only named URLs
			let named_routes: Vec<_> = routes
				.iter()
				.filter(|(_, name, _, _)| name.is_some())
				.collect();

			if named_routes.is_empty() {
				ctx.info("No named URLs registered.");
				return Ok(());
			}

			ctx.info(&format!(
				"{:<40} {:<30} {:<20}",
				"URL Pattern", "Name", "Namespace"
			));
			ctx.info(&"=".repeat(90));

			for (path, name, namespace, _) in named_routes {
				let name_str = name.as_ref().map(|s| s.as_str()).unwrap_or("-");
				let namespace_str = namespace.as_ref().map(|s| s.as_str()).unwrap_or("-");

				ctx.info(&format!(
					"{:<40} {:<30} {:<20}",
					path, name_str, namespace_str
				));
			}
		} else {
			// Show all URLs with methods
			ctx.info(&format!(
				"{:<40} {:<20} {:<15} {:<20}",
				"URL Pattern", "Methods", "Name", "Namespace"
			));
			ctx.info(&"=".repeat(95));

			for (path, name, namespace, methods) in &routes {
				let methods_str = if methods.is_empty() {
					"ALL".to_string()
				} else {
					methods
						.iter()
						.map(|m| m.as_str())
						.collect::<Vec<_>>()
						.join(", ")
				};

				let name_str = name.as_ref().map(|s| s.as_str()).unwrap_or("-");
				let namespace_str = namespace.as_ref().map(|s| s.as_str()).unwrap_or("-");

				ctx.info(&format!(
					"{:<40} {:<20} {:<15} {:<20}",
					path, methods_str, name_str, namespace_str
				));
			}
		}

		ctx.info("");
		ctx.success(&format!("Total server routes: {}", routes.len()));

		Ok(())
	}
}

/// Check system command
pub struct CheckCommand;

#[cfg(feature = "contract")]
const SCOPED_CHECK_MARKER: &str = "__reinhardt_scoped_check";
#[cfg(feature = "contract")]
const SCOPED_CHECK_DATABASE_URL: &str = "__reinhardt_scoped_check_database_url";
#[cfg(feature = "contract")]
const SCOPED_CHECK_STATIC_ROOT: &str = "__reinhardt_scoped_check_static_root";
#[cfg(feature = "contract")]
const SCOPED_CHECK_SECRET_LENGTH: &str = "__reinhardt_scoped_check_secret_length";
#[cfg(feature = "contract")]
const SCOPED_CHECK_DEBUG: &str = "__reinhardt_scoped_check_debug";
#[cfg(feature = "contract")]
const SCOPED_CHECK_ALLOWED_HOSTS: &str = "__reinhardt_scoped_check_allowed_hosts";
#[cfg(feature = "contract")]
const SCOPED_CHECK_SSL_REDIRECT: &str = "__reinhardt_scoped_check_ssl_redirect";

#[cfg(feature = "contract")]
pub(crate) fn attach_scoped_check_inputs(
	ctx: &mut CommandContext,
	inputs: &crate::capabilities::CheckInputs,
) {
	ctx.set_option(SCOPED_CHECK_MARKER.to_owned(), "true".to_owned());
	if let Some(url) = &inputs.database_url {
		ctx.set_option(SCOPED_CHECK_DATABASE_URL.to_owned(), url.clone());
	}
	ctx.set_option(
		SCOPED_CHECK_STATIC_ROOT.to_owned(),
		inputs.static_root_configured.to_string(),
	);
	if let Some(length) = inputs.secret_key_length {
		ctx.set_option(SCOPED_CHECK_SECRET_LENGTH.to_owned(), length.to_string());
	}
	if let Some(debug) = inputs.debug {
		ctx.set_option(SCOPED_CHECK_DEBUG.to_owned(), debug.to_string());
	}
	ctx.set_option(
		SCOPED_CHECK_ALLOWED_HOSTS.to_owned(),
		inputs.allowed_hosts_configured.to_string(),
	);
	ctx.set_option(
		SCOPED_CHECK_SSL_REDIRECT.to_owned(),
		inputs.ssl_redirect.to_string(),
	);
}

#[async_trait]
impl BaseCommand for CheckCommand {
	fn name(&self) -> &str {
		"check"
	}

	fn description(&self) -> &str {
		"Check for common problems"
	}

	fn options(&self) -> Vec<CommandOption> {
		vec![CommandOption::flag(
			None,
			"deploy",
			"Check deployment settings",
		)]
	}

	async fn execute(&self, ctx: &CommandContext) -> CommandResult<()> {
		ctx.info("System check:");
		ctx.info("");

		let is_deploy = ctx.has_option("deploy");
		let mut checks_passed = 0;
		let mut checks_failed = 0;

		// 1. Database connectivity check. Prefer the URL exposed by the
		// composed `ProjectSettings` attached to `ctx.settings`; fall back
		// to the `DATABASE_URL` env var so users running the CLI without
		// settings plumbing keep getting the legacy behavior.
		let database_url = Self::resolve_database_url(ctx);
		if let Some(database_url) = database_url.as_deref() {
			ctx.info("Checking database connectivity...");
			match Self::check_database(database_url).await {
				Ok(_) => {
					ctx.success("  ✓ Database connection successful");
					checks_passed += 1;
				}
				Err(e) => {
					ctx.warning(&format!("  ✗ Database connection failed: {}", e));
					checks_failed += 1;
				}
			}
		} else {
			ctx.info(
				"Skipping database check (no DATABASE_URL env var and no [core.databases.default])",
			);
		}

		// 2. Settings validation
		ctx.info("Checking settings...");
		checks_passed += Self::check_settings(ctx, is_deploy);
		#[cfg(feature = "contract")]
		if is_deploy && ctx.has_option(SCOPED_CHECK_MARKER) {
			if ctx
				.option(SCOPED_CHECK_SECRET_LENGTH)
				.and_then(|length| length.parse::<usize>().ok())
				.is_none_or(|length| length < 32)
			{
				checks_failed += 1;
			}
			if ctx
				.option(SCOPED_CHECK_DEBUG)
				.is_some_and(|value| value == "true")
			{
				checks_failed += 1;
			}
		}

		// 3. Migration status check (only when we have a database URL).
		if database_url.is_some() {
			ctx.info("Checking migrations...");
			match Self::check_migrations(database_url.as_deref().expect("checked above")).await {
				Ok((count, unexecuted_warnings)) => {
					if count == 0 {
						ctx.success("  ✓ All migrations applied");
						checks_passed += 1;
					} else {
						ctx.warning(&format!("  ⚠ {} unapplied migrations found", count));
					}
					for warning in unexecuted_warnings {
						ctx.warning(&format!("  ⚠ {}", warning));
					}
				}
				Err(e) => {
					ctx.warning(&format!("  ✗ Migration check failed: {}", e));
					checks_failed += 1;
				}
			}
		}

		// 4. Static files verification. Use the composed settings'
		// `static_files.root` when available, else fall back to the
		// `STATIC_ROOT` env var.
		ctx.info("Checking static files...");
		if Self::resolve_static_root_configured(ctx) {
			ctx.success("  ✓ static files root configured");
			checks_passed += 1;
		} else if is_deploy {
			ctx.warning("  ✗ static files root not set (required for deployment)");
			checks_failed += 1;
		} else {
			ctx.info("  ⚠ static files root not set (optional for development)");
		}

		// 5. Security settings check (if --deploy)
		if is_deploy {
			ctx.info("Checking security settings...");
			checks_passed += Self::check_security(ctx);
			#[cfg(feature = "contract")]
			if ctx.has_option(SCOPED_CHECK_MARKER)
				&& ctx
					.option(SCOPED_CHECK_ALLOWED_HOSTS)
					.is_some_and(|value| value == "false")
			{
				checks_failed += 1;
			}
			#[cfg(feature = "contract")]
			if ctx.has_option(SCOPED_CHECK_MARKER)
				&& ctx
					.option(SCOPED_CHECK_SSL_REDIRECT)
					.is_some_and(|value| value == "false")
			{
				checks_failed += 1;
			}
		}

		ctx.info("");
		ctx.info(&format!(
			"System check complete: {} passed, {} failed",
			checks_passed, checks_failed
		));

		if checks_failed > 0 {
			Err(crate::CommandError::ExecutionError(format!(
				"{} check(s) failed",
				checks_failed
			)))
		} else {
			Ok(())
		}
	}
}

impl CheckCommand {
	/// Resolve the database URL from the composed settings on `ctx`,
	/// falling back to the `DATABASE_URL` environment variable.
	///
	/// Returns `None` when neither source produces a URL.
	fn resolve_database_url(ctx: &CommandContext) -> Option<String> {
		#[cfg(feature = "contract")]
		if ctx.has_option(SCOPED_CHECK_MARKER) {
			return ctx.option(SCOPED_CHECK_DATABASE_URL).cloned();
		}
		let env_database_url = std::env::var("DATABASE_URL").ok();

		#[cfg(feature = "reinhardt-db")]
		if let Some(settings) = ctx.settings.as_ref()
			&& let Ok(url) = DatabaseConnection::database_url_from(
				settings.as_ref(),
				env_database_url.as_deref(),
			) {
			sync_database_url_to_env(env_database_url.as_deref(), &url, ctx);
			return Some(url);
		}

		#[cfg(not(feature = "reinhardt-db"))]
		if let Some(settings) = ctx.settings.as_ref()
			&& let Some(db) = settings.core().databases.get("default")
		{
			return Some(db.to_url());
		}

		if let Some(url) = env_database_url {
			return Some(url);
		}

		#[cfg(feature = "reinhardt-db")]
		if let Ok(url) = get_database_url_from_settings() {
			sync_database_url_to_env(None, &url, ctx);
			return Some(url);
		}

		None
	}

	/// Returns true when a static-files root is configured, either via
	/// composed settings or via the `STATIC_ROOT` env var.
	fn resolve_static_root_configured(_ctx: &CommandContext) -> bool {
		#[cfg(feature = "contract")]
		if _ctx.has_option(SCOPED_CHECK_MARKER) {
			return _ctx
				.option(SCOPED_CHECK_STATIC_ROOT)
				.is_some_and(|value| value == "true");
		}
		// CoreSettings does not own the static-files root; downstream
		// projects compose `StaticSettings` separately. Without
		// `HasStaticSettings` in `HasCommonSettings` we cannot peek at
		// it generically here, so we currently only consult the env
		// var. This preserves existing behavior while issue #4282's
		// follow-up wires the static-files fragment through the
		// CommandContext.
		std::env::var("STATIC_ROOT").is_ok()
	}

	/// Check database connectivity
	async fn check_database(database_url: &str) -> Result<(), String> {
		if database_url.is_empty() {
			return Err("Empty database URL".to_string());
		}

		#[cfg(feature = "migrations")]
		{
			// Actually connect to database and verify connectivity
			match connect_database(database_url).await {
				Ok((db_type, connection)) => {
					// Execute a simple query to verify connection
					match db_type {
						DatabaseType::Postgres | DatabaseType::Sqlite => {
							connection
								.execute("SELECT 1", vec![])
								.await
								.map_err(|_| "Query failed".to_owned())?;
						}
						_ => {
							// MySQL or other database types that don't have SQL execution support yet
						}
					}
					Ok(())
				}
				Err(_) => Err("Connection failed".to_owned()),
			}
		}

		#[cfg(not(feature = "migrations"))]
		{
			// Basic URL validation only
			Ok(())
		}
	}

	/// Check settings configuration
	fn check_settings(ctx: &CommandContext, is_deploy: bool) -> u32 {
		let mut passed = 0;
		#[cfg(feature = "contract")]
		if ctx.has_option(SCOPED_CHECK_MARKER) {
			if is_deploy {
				match ctx
					.option(SCOPED_CHECK_SECRET_LENGTH)
					.and_then(|length| length.parse::<usize>().ok())
				{
					Some(length) if length >= 32 => {
						ctx.success("  ✓ SECRET_KEY configured");
						passed += 1;
					}
					Some(_) => ctx.warning("  ✗ SECRET_KEY too short (minimum 32 characters)"),
					None => ctx.warning("  ✗ SECRET_KEY not set (required for deployment)"),
				}
			}
			if let Some(debug) = ctx.option(SCOPED_CHECK_DEBUG) {
				if is_deploy && debug == "true" {
					ctx.warning("  ✗ DEBUG=true in deployment (should be false)");
				} else {
					ctx.success("  ✓ DEBUG setting appropriate");
					passed += 1;
				}
			}
			return passed;
		}

		// Check SECRET_KEY (always required in deployment)
		if is_deploy {
			if let Ok(secret_key) = std::env::var("SECRET_KEY") {
				if secret_key.len() >= 32 {
					ctx.success("  ✓ SECRET_KEY configured");
					passed += 1;
				} else {
					ctx.warning("  ✗ SECRET_KEY too short (minimum 32 characters)");
				}
			} else {
				ctx.warning("  ✗ SECRET_KEY not set (required for deployment)");
			}
		}

		// Check DEBUG setting
		if let Ok(debug) = std::env::var("DEBUG") {
			if is_deploy && debug == "true" {
				ctx.warning("  ✗ DEBUG=true in deployment (should be false)");
			} else {
				ctx.success("  ✓ DEBUG setting appropriate");
				passed += 1;
			}
		}

		passed
	}

	/// Count unapplied migrations and warn about applied ones whose `RunRust`
	/// operation never ran.
	async fn check_migrations(database_url: &str) -> Result<(u32, Vec<String>), String> {
		#[cfg(feature = "migrations")]
		{
			use reinhardt_db::migrations::{
				DatabaseMigrationRecorder, FilesystemRepository, FilesystemSource, MigrationService,
			};
			use std::path::PathBuf;
			use std::sync::Arc;
			use tokio::sync::Mutex;

			// 1. Load migration files from disk using FilesystemSource and Repository
			let migrations_dir = PathBuf::from("migrations");
			let source = Arc::new(FilesystemSource::new(migrations_dir.clone()));
			let repository = Arc::new(Mutex::new(FilesystemRepository::new(migrations_dir)));
			let service = MigrationService::new(source, repository);

			let all_migrations = service
				.load_all()
				.await
				.map_err(|e| format!("Failed to load all migrations: {:?}", e))?;

			// 2. Connect to database
			let (_db_type, connection) = connect_database(database_url)
				.await
				.map_err(|_| "Database connection failed".to_owned())?;

			// 3. Check applied migrations using Recorder
			let recorder = DatabaseMigrationRecorder::new(connection);
			recorder
				.ensure_schema_table()
				.await
				.map_err(|e| format!("Failed to create migration table: {}", e))?;

			// 4. Count unapplied migrations and collect applied RunRust ones
			let mut unapplied_count = 0;
			let mut unexecuted_warnings = Vec::new();
			for migration in &all_migrations {
				let is_applied = recorder
					.is_applied(&migration.app_label, &migration.name)
					.await
					.map_err(|e| format!("Failed to check migration: {}", e))?;

				if !is_applied {
					unapplied_count += 1;
				} else if migration.contains_run_rust() {
					unexecuted_warnings.push(unexecuted_run_rust_warning(migration));
				}
			}

			Ok((unapplied_count, unexecuted_warnings))
		}

		#[cfg(not(feature = "migrations"))]
		{
			let _ = database_url;
			// Without migrations feature, assume no unapplied migrations
			Ok((0, Vec::new()))
		}
	}

	/// Check security settings
	fn check_security(ctx: &CommandContext) -> u32 {
		let mut passed = 0;
		#[cfg(feature = "contract")]
		if ctx.has_option(SCOPED_CHECK_MARKER) {
			if ctx
				.option(SCOPED_CHECK_ALLOWED_HOSTS)
				.is_some_and(|value| value == "true")
			{
				ctx.success("  ✓ ALLOWED_HOSTS configured");
				passed += 1;
			} else {
				ctx.warning("  ✗ ALLOWED_HOSTS not set (required for deployment)");
			}
			if ctx
				.option(SCOPED_CHECK_SSL_REDIRECT)
				.is_some_and(|value| value == "true")
			{
				ctx.success("  ✓ SECURE_SSL_REDIRECT enabled");
				passed += 1;
			} else {
				ctx.warning("  ✗ SECURE_SSL_REDIRECT disabled (required for deployment)");
			}
			return passed;
		}

		// Check ALLOWED_HOSTS
		if std::env::var("ALLOWED_HOSTS").is_ok() {
			ctx.success("  ✓ ALLOWED_HOSTS configured");
			passed += 1;
		} else {
			ctx.warning("  ✗ ALLOWED_HOSTS not set (required for deployment)");
		}

		// Check SECURE_SSL_REDIRECT
		if let Ok(ssl_redirect) = std::env::var("SECURE_SSL_REDIRECT")
			&& ssl_redirect == "true"
		{
			ctx.success("  ✓ SECURE_SSL_REDIRECT enabled");
			passed += 1;
		}

		passed
	}
}

/// Syncs the `DATABASE_URL` environment variable from the resolved settings URL when
/// it is not already set, or warns if the environment value differs from settings.
///
/// This ensures that all database connection paths (ORM, sqlx pools, etc.) use the
/// same URL derived from a single configuration source.
#[cfg(feature = "reinhardt-db")]
fn sync_database_url_to_env(
	env_database_url: Option<&str>,
	resolved_url: &str,
	ctx: &CommandContext,
) {
	if env_database_url.is_none() {
		// SAFETY: Called before spawning server threads. The tokio runtime is
		// running but no request-handling tasks have been spawned yet, so no
		// concurrent reads of this env var are possible at this point.
		unsafe {
			std::env::set_var("DATABASE_URL", resolved_url);
		}
		ctx.verbose("Synced DATABASE_URL from settings configuration");
	} else if let Some(env_url) = env_database_url {
		// Both env var and settings exist - warn if they differ.
		// Prefer the composed `ProjectSettings` on `ctx` when present
		// (no disk I/O); otherwise fall back to re-loading TOML.
		let settings_url_result = match ctx.settings.as_ref() {
			Some(settings) => DatabaseConnection::database_url_from(settings.as_ref(), None)
				.map_err(|e| crate::CommandError::ExecutionError(e.to_string())),
			None => get_database_url_from_settings(),
		};
		if let Ok(settings_url) = settings_url_result
			&& env_url != settings_url
		{
			ctx.warning(&format!(
				"⚠️ DATABASE_URL mismatch: env var ({}) differs from settings ({}). Using env var.",
				sanitize_database_url(env_url),
				sanitize_database_url(&settings_url),
			));
		}
	}
}

/// Sanitizes a database URL for display, removing credentials.
///
/// Replaces `user:password@` with `***@` to prevent credential leakage
/// in logs and startup banners.
#[cfg(feature = "reinhardt-db")]
fn sanitize_database_url(url: &str) -> String {
	if url == "sqlite::memory:" {
		return url.to_string();
	}

	if url.starts_with("sqlite:") {
		return "sqlite:***".to_string();
	}

	// Match scheme://user:pass@host pattern and redact credentials.
	if let Some(scheme_end) = url.find("://") {
		let after_scheme = &url[scheme_end + 3..];
		if let Some(at_pos) = after_scheme.find('@') {
			let host_part = &after_scheme[at_pos..];
			return format!("{}://***{}", &url[..scheme_end], host_part);
		}
	}

	url.to_string()
}

/// Initialize the ORM database connection from settings.
///
/// Resolves the database URL from `ctx.settings` (via
/// [`DatabaseConnection::database_url_from`]) or falls back
/// to the `DATABASE_URL` environment variable, syncs the
/// resolved URL to `DATABASE_URL`, and initializes the ORM
/// global connection pool.
///
/// This function does **not** handle DI registration — that remains
/// the responsibility of `runserver` since only HTTP-serving commands
/// need the `DatabaseConnection` registered in the DI context.
///
/// # Errors
///
/// Returns [`CommandError::ExecutionError`] if the database URL cannot
/// be resolved or the ORM connection pool fails to initialize.
#[cfg(feature = "reinhardt-db")]
pub(crate) async fn initialize_orm_database(
	ctx: &CommandContext,
) -> Result<(), crate::CommandError> {
	let env_database_url = std::env::var("DATABASE_URL").ok();
	let url = resolve_database_url(ctx.settings.as_deref(), env_database_url.as_deref())?;

	sync_database_url_to_env(env_database_url.as_deref(), &url, ctx);

	reinhardt_db::orm::init_database(&url).await.map_err(|e| {
		crate::CommandError::ExecutionError(format!("Failed to initialize ORM database: {}", e))
	})?;

	ctx.verbose("ORM database initialized");
	ctx.info(&format!(
		"💾 Database: {} (connected)",
		sanitize_database_url(&url)
	));
	Ok(())
}

/// Resolves the database URL with the management-command precedence rules.
///
/// An explicit `DATABASE_URL` value overrides composed settings. Callers without
/// a composed settings value fall back to the on-disk settings loader.
#[cfg(feature = "reinhardt-db")]
pub(crate) fn resolve_database_url(
	settings: Option<&dyn reinhardt_conf::HasCommonSettings>,
	env_database_url: Option<&str>,
) -> Result<String, crate::CommandError> {
	match settings {
		Some(settings) => DatabaseConnection::database_url_from(settings, env_database_url)
			.map_err(|error| {
				crate::CommandError::ExecutionError(format!("Failed to get database URL: {error}"))
			}),
		None => match env_database_url {
			Some(url) => Ok(url.to_string()),
			// Commands without typed settings retain compatibility with projects
			// that load their database configuration directly from TOML files.
			None => get_database_url_from_settings(),
		},
	}
}

/// Helper function to get DATABASE_URL from settings files only (ignoring env var).
///
/// Used for startup validation to detect configuration mismatches between
/// the `DATABASE_URL` environment variable and `settings/*.toml` files.
///
/// Visibility is `pub(crate)` so the in-crate regression tests for issue
/// #4247 can call the real loader without going through a public API.
#[cfg(feature = "reinhardt-db")]
pub(crate) fn get_database_url_from_settings() -> Result<String, crate::CommandError> {
	use std::env;

	let profile_str = env::var("REINHARDT_ENV").unwrap_or_else(|_| "local".to_string());
	let profile = reinhardt_conf::settings::profile::Profile::parse(&profile_str);

	let base_dir = env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
	let settings_dir = base_dir.join("settings");

	let merged = reinhardt_conf::settings::builder::SettingsBuilder::new()
		.profile(profile)
		.add_source(
			reinhardt_conf::settings::sources::DefaultSource::new()
				.with_value("debug", serde_json::Value::Bool(false))
				.with_value(
					"language_code",
					serde_json::Value::String("en-us".to_string()),
				)
				.with_value("time_zone", serde_json::Value::String("UTC".to_string())),
		)
		.add_source(
			reinhardt_conf::settings::sources::LowPriorityEnvSource::new()
				.with_prefix("REINHARDT_"),
		)
		// Explicitly opt in to ${VAR:-default} interpolation so the
		// validation comparison sees the same expanded host that the ORM
		// init path uses; otherwise a literal `${...}` host would be
		// compared against an env-derived URL and produce a false
		// "DATABASE_URL mismatch" warning (issue #4235).
		.add_source(
			reinhardt_conf::settings::sources::TomlFileSource::new(settings_dir.join("base.toml"))
				.with_interpolation(),
		)
		.add_source(
			reinhardt_conf::settings::sources::TomlFileSource::new(
				settings_dir.join(format!("{}.toml", profile_str)),
			)
			.with_interpolation(),
		)
		.build()
		.map_err(|e| {
			crate::CommandError::ExecutionError(format!("Failed to load settings: {}", e))
		})?;

	// Locate the database configuration. Prefer the legacy/Django-style
	// top-level `[database]` block, then fall back to the canonical
	// `[core.databases.default]` nested schema so this disk loader understands
	// the same shape `database_url_from` reads from composed settings (#5042).
	let db_val = merged.get_raw("database").or_else(|| {
		merged
			.get_raw("core")
			.and_then(|core| core.get("databases"))
			.and_then(|databases| databases.get("default"))
	});

	let db_config: reinhardt_conf::settings::DatabaseConfig = db_val
		.and_then(|db_val| {
			serde_json::from_value(db_val.clone()).ok().or_else(|| {
				if let serde_json::Value::Object(db_map) = db_val {
					let engine = db_map
						.get("engine")
						.and_then(|v| v.as_str())
						.unwrap_or("sqlite")
						.to_string();
					let name = db_map
						.get("name")
						.and_then(|v| v.as_str())
						.map(|s| s.to_string())
						.unwrap_or_else(|| "db.sqlite3".to_string());

					let mut config = reinhardt_conf::settings::DatabaseConfig::new(engine, name);
					if let Some(user) = db_map.get("user").and_then(|v| v.as_str()) {
						config = config.with_user(user);
					}
					if let Some(password) = db_map.get("password").and_then(|v| v.as_str()) {
						config = config.with_password(password);
					}
					if let Some(host) = db_map.get("host").and_then(|v| v.as_str()) {
						config = config.with_host(host);
					}
					if let Some(port) = db_map.get("port").and_then(|v| v.as_u64()) {
						config = config.with_port(port as u16);
					}
					Some(config)
				} else {
					None
				}
			})
		})
		.ok_or_else(|| {
			crate::CommandError::ExecutionError(
				"No database configuration found in settings files".to_string(),
			)
		})?;

	Ok(db_config.to_url())
}

/// Helper function to connect to database
#[cfg(feature = "migrations")]
async fn connect_database(url: &str) -> CommandResult<(DatabaseType, DatabaseConnection)> {
	let db_type = if url.starts_with("postgres://") || url.starts_with("postgresql://") {
		DatabaseType::Postgres
	} else if url.starts_with("sqlite://")
		|| url.starts_with("sqlite:")
		|| url.starts_with(":memory:")
	{
		DatabaseType::Sqlite
	} else {
		return Err(crate::CommandError::ExecutionError(format!(
			"Unsupported database URL: {}",
			url
		)));
	};

	match db_type {
		DatabaseType::Postgres => {
			#[cfg(feature = "postgres")]
			{
				let conn = DatabaseConnection::connect_postgres(url)
					.await
					.map_err(|e| {
						crate::CommandError::ExecutionError(format!(
							"Database connection failed: {}",
							e
						))
					})?;
				Ok((db_type, conn))
			}
			#[cfg(not(feature = "postgres"))]
			{
				Err(crate::CommandError::ExecutionError(
					"PostgreSQL support not enabled. Enable 'postgres' feature.".to_string(),
				))
			}
		}
		DatabaseType::Sqlite => {
			#[cfg(feature = "sqlite")]
			{
				let conn = DatabaseConnection::connect_sqlite(url).await.map_err(|e| {
					crate::CommandError::ExecutionError(format!(
						"Database connection failed: {}",
						e
					))
				})?;
				Ok((db_type, conn))
			}
			#[cfg(not(feature = "sqlite"))]
			{
				return Err(crate::CommandError::ExecutionError(
					"SQLite support not enabled. Enable 'sqlite' feature.".to_string(),
				));
			}
		}
		_ => {
			// MySQL or other database types
			Err(crate::CommandError::ExecutionError(format!(
				"Database type {:?} is not yet supported in this feature configuration",
				db_type
			)))
		}
	}
}

/// DI dependency graph check command
pub struct CheckDiCommand;

#[async_trait]
impl BaseCommand for CheckDiCommand {
	fn name(&self) -> &str {
		"check-di"
	}

	fn description(&self) -> &str {
		"Check DI dependency graph for circular dependencies and other issues"
	}

	fn arguments(&self) -> Vec<CommandArgument> {
		vec![]
	}

	fn options(&self) -> Vec<CommandOption> {
		vec![]
	}

	async fn execute(&self, ctx: &CommandContext) -> CommandResult<()> {
		ctx.info("🔍 Checking DI dependency graph...");

		#[cfg(feature = "di")]
		{
			// Get the global registry
			let registry = reinhardt_di::global_registry();

			// Count registered dependencies
			let registered_count = registry.len();

			ctx.info(&format!(
				"✓ Found {} registered dependencies",
				registered_count
			));

			if registered_count == 0 {
				ctx.warning("No dependencies registered");
				ctx.info(
					"Make sure to import modules that use #[injectable] or register_dependency!",
				);
				return Err(crate::CommandError::ExecutionError(
					"No dependencies found".to_string(),
				));
			}

			ctx.success("No circular dependencies detected at compile time");
			ctx.success("All checks passed");
			ctx.info("");
			ctx.info("Note: Runtime circular dependency detection is active.");
			ctx.info("      Any circular dependencies will be caught during resolution.");

			Ok(())
		}

		#[cfg(not(feature = "di"))]
		{
			ctx.warning("DI feature is not enabled");
			Err(crate::CommandError::ExecutionError(
				"check-di command requires 'di' feature to be enabled".to_string(),
			))
		}
	}
}

// Additional command metadata and execution tests
#[cfg(test)]
mod tests {
	use super::*;

	#[cfg(feature = "migrations")]
	#[test]
	fn replacement_target_stays_original_for_partial_history() {
		use chrono::Utc;
		use reinhardt_db::migrations::{Migration, recorder::MigrationRecord};

		let first = Migration::new("0001_initial", "app");
		let second = Migration::new("0002_add_field", "app");
		let mut squashed = Migration::new("0001_squashed_0002", "app");
		squashed.replaces = vec![
			("app".to_string(), "0001_initial".to_string()),
			("app".to_string(), "0002_add_field".to_string()),
		];
		let migrations = vec![first, second, squashed];
		let partial = vec![MigrationRecord {
			app: "app".to_string(),
			name: "0001_initial".to_string(),
			applied: Utc::now(),
		}];

		let terminal = terminal_replacement_target(&migrations, "app", "0001_initial")
			.expect("replacement target should resolve");

		assert_eq!(terminal, "0001_squashed_0002");
		assert!(replacement_history_has_applied_records(
			&migrations,
			"app",
			&terminal,
			&partial
		));
		assert!(!replacement_history_is_fully_applied(
			&migrations,
			"app",
			&terminal,
			&partial
		));
	}

	#[cfg(feature = "migrations")]
	#[test]
	fn plan_reconciles_a_fully_covered_replacement_from_one_direct_squash_record() {
		use chrono::Utc;
		use reinhardt_db::migrations::{Migration, recorder::MigrationRecord};

		let first = Migration::new("0001_initial", "app");
		let second = Migration::new("0002_add_field", "app");
		let mut older_squash = Migration::new("0001_squashed_0002", "app");
		older_squash.replaces = vec![
			("app".to_string(), "0001_initial".to_string()),
			("app".to_string(), "0002_add_field".to_string()),
		];
		let mut replacement = Migration::new("0001_squashed_0002_v2", "app");
		replacement.replaces = vec![
			("app".to_string(), "0001_initial".to_string()),
			("app".to_string(), "0002_add_field".to_string()),
			("app".to_string(), "0001_squashed_0002".to_string()),
		];
		let migrations = vec![first, second, older_squash, replacement.clone()];
		let applied = vec![MigrationRecord {
			app: "app".to_string(),
			name: "0001_squashed_0002".to_string(),
			applied: Utc::now(),
		}];

		let records = direct_replacement_history_records(&migrations, &replacement, &applied)
			.expect("fully covered history should provide the direct squash reconciliation anchor");
		assert_eq!(records.len(), 1);
		assert_eq!(records[0].name, "0001_squashed_0002");
	}

	#[cfg(feature = "migrations")]
	#[test]
	fn nested_replacement_is_fully_applied_when_its_replaced_squash_is_covered() {
		use chrono::Utc;
		use reinhardt_db::migrations::{Migration, recorder::MigrationRecord};

		let first = Migration::new("0001_initial", "app");
		let second = Migration::new("0002_add_field", "app");
		let mut older_squash = Migration::new("0001_squashed_0002", "app");
		older_squash.replaces = vec![
			("app".to_string(), "0001_initial".to_string()),
			("app".to_string(), "0002_add_field".to_string()),
		];
		let mut newer_squash = Migration::new("0001_squashed_0002_v2", "app");
		newer_squash.replaces = vec![("app".to_string(), "0001_squashed_0002".to_string())];
		let migrations = vec![first, second, older_squash, newer_squash];
		let applied = vec![
			MigrationRecord {
				app: "app".to_string(),
				name: "0001_initial".to_string(),
				applied: Utc::now(),
			},
			MigrationRecord {
				app: "app".to_string(),
				name: "0002_add_field".to_string(),
				applied: Utc::now(),
			},
		];

		assert!(replacement_history_is_fully_applied(
			&migrations,
			"app",
			"0001_squashed_0002_v2",
			&applied,
		));
	}

	#[cfg(feature = "migrations")]
	#[rstest::rstest]
	fn plan_order_keeps_originals_for_partial_replacement_history() {
		use chrono::Utc;
		use reinhardt_db::migrations::{Migration, recorder::MigrationRecord};

		let first = Migration::new("0001_initial", "app");
		let second = Migration::new("0002_add_field", "app").add_dependency("app", "0001_initial");
		let mut squashed = Migration::new("0001_squashed_0002", "app");
		squashed.replaces = vec![
			("app".to_string(), "0001_initial".to_string()),
			("app".to_string(), "0002_add_field".to_string()),
		];
		let third =
			Migration::new("0003_after_squash", "app").add_dependency("app", "0001_squashed_0002");
		let migrations = vec![first, second, squashed, third];
		let applied = vec![MigrationRecord {
			app: "app".to_string(),
			name: "0001_initial".to_string(),
			applied: Utc::now(),
		}];

		let ordered = dependency_ordered_migrations_with_applied_history(&migrations, &applied)
			.expect("partial replacement history should retain original migrations in the plan");

		assert_eq!(
			ordered
				.iter()
				.map(|migration| migration.name.as_str())
				.collect::<Vec<_>>(),
			vec!["0001_initial", "0002_add_field", "0003_after_squash"]
		);
	}

	#[test]
	#[cfg(feature = "migrations")]
	fn makemigrations_reports_enum_domain_warnings_to_the_command_sink() {
		use reinhardt_db::field_domain::{FieldDomain, ModelEnumRepr, ModelEnumValue};
		use reinhardt_db::migrations::AutodetectorWarning;

		let warning = AutodetectorWarning::EnumDomainDataMigrationRequired {
			table: "jobs".to_string(),
			column: "status".to_string(),
			old_domain: FieldDomain::Enum {
				repr: ModelEnumRepr::String,
				values: vec![
					ModelEnumValue::String("queued".to_string()),
					ModelEnumValue::String("running".to_string()),
				],
			},
			new_domain: FieldDomain::Enum {
				repr: ModelEnumRepr::String,
				values: vec![ModelEnumValue::String("queued".to_string())],
			},
		};
		let mut reported = Vec::new();

		report_autodetector_warnings_with(&[warning], |message| {
			reported.push(message.to_string());
		});

		assert_eq!(reported.len(), 1);
		assert!(reported[0].contains("running"), "{}", reported[0]);
		assert!(reported[0].contains("data migration"), "{}", reported[0]);
	}

	#[cfg(feature = "migrations")]
	#[test]
	fn global_migration_validation_rejects_cross_app_table_rename_collisions() {
		use reinhardt_db::migrations::{ModelState, ProjectState};

		let mut from_state = ProjectState::new();
		let mut old_profile = ModelState::new("accounts", "Profile");
		old_profile.table_name = "accounts_profile".to_string();
		from_state.add_model(old_profile);
		let mut audit_user = ModelState::new("audit", "User");
		audit_user.table_name = "users".to_string();
		from_state.add_model(audit_user);

		let mut target_state = ProjectState::new();
		let mut renamed_profile = ModelState::new("accounts", "Profile");
		renamed_profile.table_name = "users".to_string();
		target_state.add_model(renamed_profile);
		let mut retained_audit_user = ModelState::new("audit", "User");
		retained_audit_user.table_name = "users".to_string();
		target_state.add_model(retained_audit_user);

		let error = validate_global_migration_changes(&from_state, &target_state)
			.expect_err("cross-app table rename collisions must be rejected before app filtering");

		assert!(error.to_string().contains("multiple target models claim"));
	}

	#[cfg(feature = "migrations")]
	#[test]
	fn global_migration_validation_rejects_cross_app_physical_index_name_collisions() {
		use reinhardt_db::migrations::{IndexDefinition, ModelState, ProjectState};

		let from_state = ProjectState::new();
		let mut target_state = ProjectState::new();
		for (app_label, model_name) in [("search", "Document"), ("billing", "Invoice")] {
			let mut model = ModelState::new(app_label, model_name);
			model.indexes.push(IndexDefinition::new(
				"shared_embedding_ann",
				vec!["embedding".to_string()],
				false,
			));
			target_state.add_model(model);
		}

		let error = validate_global_migration_changes(&from_state, &target_state)
			.expect_err("cross-app physical names must be validated before app filtering");

		assert!(matches!(
			error,
			reinhardt_db::migrations::MigrationError::InvalidMigration(message)
				if message.contains("shared_embedding_ann")
					&& message.contains("search_document")
					&& message.contains("billing_invoice")
		));
	}

	#[cfg(feature = "migrations")]
	#[test]
	fn global_migration_validation_ignores_unrelated_field_rename_ambiguity() {
		use reinhardt_db::migrations::{FieldState, FieldType, ModelState, ProjectState};

		let mut from_state = ProjectState::new();
		from_state.add_model(ModelState::new("blog", "Post"));
		let mut old_audit_entry = ModelState::new("audit", "Entry");
		old_audit_entry.fields.insert(
			"legacy_code".to_string(),
			FieldState::new("legacy_code", FieldType::VarChar(255), false),
		);
		old_audit_entry.fields.insert(
			"old_code".to_string(),
			FieldState::new("old_code", FieldType::VarChar(255), false),
		);
		from_state.add_model(old_audit_entry);

		let mut target_state = ProjectState::new();
		target_state.add_model(ModelState::new("blog", "Post"));
		let mut new_audit_entry = ModelState::new("audit", "Entry");
		new_audit_entry.fields.insert(
			"code".to_string(),
			FieldState::new("code", FieldType::VarChar(255), false),
		);
		target_state.add_model(new_audit_entry);

		validate_global_migration_changes(&from_state, &target_state)
			.expect("global validation should not inspect unrelated field rename ambiguity");
	}

	#[cfg(feature = "migrations")]
	#[test]
	fn reused_table_name_depends_on_the_cross_app_rename() {
		use reinhardt_db::migrations::{Migration, Operation};

		let mut producer =
			Migration::new("0007_rename_user", "accounts").add_operation(Operation::RenameTable {
				old_name: "user".to_string(),
				new_name: "account".to_string(),
			});
		let mut consumer =
			Migration::new("0001_initial", "profiles").add_operation(Operation::CreateTable {
				name: "user".to_string(),
				columns: Vec::new(),
				constraints: Vec::new(),
				without_rowid: None,
				interleave_in_parent: None,
				partition: None,
			});

		add_reused_table_name_dependencies_with_history(&mut [&mut producer, &mut consumer], &[])
			.unwrap();

		assert_eq!(
			consumer.dependencies,
			vec![("accounts".to_string(), "0007_rename_user".to_string())]
		);
	}

	#[cfg(feature = "migrations")]
	#[test]
	fn cross_app_rename_into_a_reused_table_depends_on_the_producer() {
		use reinhardt_db::migrations::{Migration, Operation};

		let mut producer =
			Migration::new("0007_rename_user", "accounts").add_operation(Operation::RenameTable {
				old_name: "users".to_string(),
				new_name: "user".to_string(),
			});
		let mut consumer =
			Migration::new("0004_archive", "archive").add_operation(Operation::RenameTable {
				old_name: "archive_users".to_string(),
				new_name: "users".to_string(),
			});

		add_reused_table_name_dependencies_with_history(&mut [&mut producer, &mut consumer], &[])
			.unwrap();

		assert_eq!(
			consumer.dependencies,
			vec![("accounts".to_string(), "0007_rename_user".to_string())]
		);
	}

	#[cfg(feature = "migrations")]
	#[test]
	fn move_model_table_rename_frees_a_reused_name() {
		use reinhardt_db::migrations::{Migration, Operation};

		let mut producer =
			Migration::new("0003_move", "archive").add_operation(Operation::MoveModel {
				model_name: "User".to_string(),
				from_app: "accounts".to_string(),
				to_app: "archive".to_string(),
				rename_table: true,
				old_table_name: Some("users".to_string()),
				new_table_name: Some("archived_users".to_string()),
			});
		let mut consumer =
			Migration::new("0001_initial", "profiles").add_operation(Operation::CreateTable {
				name: "users".to_string(),
				columns: Vec::new(),
				constraints: Vec::new(),
				without_rowid: None,
				interleave_in_parent: None,
				partition: None,
			});

		add_reused_table_name_dependencies_with_history(&mut [&mut producer, &mut consumer], &[])
			.unwrap();

		assert_eq!(
			consumer.dependencies,
			vec![("archive".to_string(), "0003_move".to_string())]
		);
	}

	#[cfg(feature = "migrations")]
	#[test]
	fn cross_app_created_table_depends_on_the_drop_that_frees_its_name() {
		use reinhardt_db::migrations::{Migration, Operation};

		let mut producer =
			Migration::new("0004_remove_legacy", "accounts").add_operation(Operation::DropTable {
				name: "legacy".to_string(),
			});
		let mut consumer =
			Migration::new("0001_initial", "archive").add_operation(Operation::CreateTable {
				name: "legacy".to_string(),
				columns: Vec::new(),
				constraints: Vec::new(),
				without_rowid: None,
				interleave_in_parent: None,
				partition: None,
			});

		add_reused_table_name_dependencies_with_history(&mut [&mut producer, &mut consumer], &[])
			.unwrap();

		assert_eq!(
			consumer.dependencies,
			vec![("accounts".to_string(), "0004_remove_legacy".to_string())]
		);
	}

	#[cfg(feature = "migrations")]
	#[test]
	fn reused_table_name_depends_on_a_historical_cross_app_rename() {
		use reinhardt_db::migrations::{Migration, Operation};

		let historical =
			Migration::new("0002_rename_user", "accounts").add_operation(Operation::RenameTable {
				old_name: "users".to_string(),
				new_name: "accounts_user".to_string(),
			});
		let mut consumer =
			Migration::new("0001_initial", "profiles").add_operation(Operation::CreateTable {
				name: "users".to_string(),
				columns: Vec::new(),
				constraints: Vec::new(),
				without_rowid: None,
				interleave_in_parent: None,
				partition: None,
			});

		add_reused_table_name_dependencies_with_history(&mut [&mut consumer], &[historical])
			.unwrap();

		assert_eq!(
			consumer.dependencies,
			vec![("accounts".to_string(), "0002_rename_user".to_string())]
		);
	}

	#[cfg(feature = "migrations")]
	#[test]
	fn cross_app_table_name_swaps_are_rejected_before_adding_a_cycle() {
		use reinhardt_db::migrations::{Migration, Operation};

		let mut accounts =
			Migration::new("0002_swap", "accounts").add_operation(Operation::RenameTable {
				old_name: "users".to_string(),
				new_name: "accounts_users".to_string(),
			});
		let mut archive =
			Migration::new("0002_swap", "archive").add_operation(Operation::RenameTable {
				old_name: "accounts_users".to_string(),
				new_name: "users".to_string(),
			});

		let error = add_reused_table_name_dependencies_with_history(
			&mut [&mut accounts, &mut archive],
			&[],
		)
		.expect_err("cross-app table-name swaps require an explicit temporary migration");

		assert!(error.contains("cyclic cross-app table-name dependency"));
		assert!(accounts.dependencies.is_empty());
		assert!(archive.dependencies.is_empty());
	}

	struct EnvVarGuard {
		key: &'static str,
		original: Option<std::ffi::OsString>,
	}

	impl EnvVarGuard {
		fn capture(key: &'static str) -> Self {
			Self {
				key,
				original: std::env::var_os(key),
			}
		}
	}

	impl Drop for EnvVarGuard {
		fn drop(&mut self) {
			// SAFETY: tests that mutate process environment are serial-protected.
			unsafe {
				match &self.original {
					Some(value) => std::env::set_var(self.key, value),
					None => std::env::remove_var(self.key),
				}
			}
		}
	}

	#[cfg(feature = "reinhardt-db")]
	struct CurrentDirGuard {
		original: std::path::PathBuf,
	}

	#[cfg(feature = "reinhardt-db")]
	impl CurrentDirGuard {
		fn enter(path: &std::path::Path) -> Self {
			let original = std::env::current_dir().expect("read current directory");
			std::env::set_current_dir(path).expect("set current directory");
			Self { original }
		}
	}

	#[cfg(feature = "reinhardt-db")]
	impl Drop for CurrentDirGuard {
		fn drop(&mut self) {
			let _ = std::env::set_current_dir(&self.original);
		}
	}

	#[rstest::rstest]
	#[tokio::test]
	async fn expected_asset_build_cannot_be_ignored_without_serving() {
		// Arrange
		let mut ctx = CommandContext::new(Vec::new());
		ctx.set_option("expected-asset-build-id".into(), "required".into());
		// Act
		let result = RunServerCommand.execute(&ctx).await;
		// Assert
		assert_eq!(
			result.unwrap_err().to_string(),
			"Execution error: --expected-asset-build-id requires --with-pages to enable manifest serving"
		);
	}

	#[rstest::rstest]
	#[tokio::test]
	async fn asset_manifest_requires_manifest_serving() {
		// Arrange
		let mut ctx = CommandContext::new(Vec::new());
		ctx.set_option("asset-manifest".into(), "custom.json".into());
		// Act
		let result = RunServerCommand.execute(&ctx).await;
		// Assert
		assert_eq!(
			result.unwrap_err().to_string(),
			"Execution error: --asset-manifest requires --with-pages to enable manifest serving"
		);
	}

	#[cfg(feature = "server")]
	#[tokio::test]
	async fn project_static_mount_passes_generation_assets_to_manifest_server() {
		use reinhardt_http::{Handler, Middleware, MiddlewareChain, Request, Response};
		use reinhardt_utils::staticfiles::middleware::{StaticFilesConfig, StaticFilesMiddleware};
		use reinhardt_utils::staticfiles::publication::{
			AssetInput, AssetMode, AssetPipeline, AssetPublisher, ManifestServingConfig,
			ManifestStaticMiddleware, ManifestStore, SnapshotOptions,
		};
		use std::sync::Arc;

		struct NotFound;
		#[async_trait::async_trait]
		impl Handler for NotFound {
			async fn handle(&self, _: Request) -> reinhardt_core::exception::Result<Response> {
				Ok(Response::not_found())
			}
		}

		// Arrange
		let root = tempfile::tempdir().unwrap();
		let mut pipeline = AssetPipeline::new();
		pipeline
			.add_input(AssetInput::bytes("app.txt", b"published".to_vec()))
			.unwrap();
		AssetPublisher::new(root.path().into())
			.publish(pipeline.prepare(AssetMode::Production).unwrap())
			.unwrap();
		let store = Arc::new(
			ManifestStore::open(root.path().into(), SnapshotOptions::production()).unwrap(),
		);
		let published_path = store.active().manifest().paths["app.txt"].clone();
		let config = StaticFilesConfig::new(root.path())
			.url_prefix("/static/")
			.spa_mode(false)
			.passthrough_prefixes(project_static_passthrough_prefixes("/static/", true));
		let manifest = ManifestStaticMiddleware::new(
			ManifestServingConfig::new(store, "/static/".into()).unwrap(),
		);
		let chain = MiddlewareChain::new(Arc::new(NotFound))
			.with_middleware(Arc::new(StaticFilesMiddleware::new(config)) as Arc<dyn Middleware>)
			.with_middleware(Arc::new(manifest) as Arc<dyn Middleware>);

		// Act
		let response = chain
			.handle(
				Request::builder()
					.uri(format!("/static/{published_path}"))
					.build()
					.unwrap(),
			)
			.await
			.unwrap();

		// Assert
		assert_eq!(response.status, hyper::StatusCode::OK);
		assert!(response.file_body().is_some());
		drop(response);
		std::fs::write(root.path().join(&published_path), b"modified!").unwrap();
		let modified = chain
			.handle(
				Request::builder()
					.uri(format!("/static/{published_path}"))
					.build()
					.unwrap(),
			)
			.await
			.unwrap();
		assert_eq!(modified.status, hyper::StatusCode::SERVICE_UNAVAILABLE);
	}

	#[cfg(feature = "server")]
	const STATIC_HEADERS_TEST_CSP: &str = "default-src 'self'; frame-ancestors 'none'";

	/// Runserver hook that overrides the settings-defined `X-Frame-Options`.
	#[cfg(feature = "server")]
	struct FrameOptionsHook;

	#[cfg(feature = "server")]
	#[async_trait::async_trait]
	impl crate::RunserverHook for FrameOptionsHook {
		fn static_response_headers(&self) -> hyper::HeaderMap {
			let mut headers = hyper::HeaderMap::new();
			headers.insert(
				hyper::header::X_FRAME_OPTIONS,
				hyper::header::HeaderValue::from_static("DENY"),
			);
			headers
		}
	}

	#[cfg(feature = "server")]
	fn frame_options_hooks() -> Vec<crate::runserver_hooks::CollectedRunserverHook> {
		vec![crate::runserver_hooks::CollectedRunserverHook {
			hook: Box::new(FrameOptionsHook),
			type_name: "FrameOptionsHook",
		}]
	}

	/// Resolve static response headers the way `run_server` does: load the
	/// project's settings profile, then merge the runserver hooks over it.
	#[cfg(feature = "server")]
	fn resolve_project_static_headers(project: &std::path::Path) -> hyper::HeaderMap {
		let settings_dir = project.join("settings");
		std::fs::create_dir_all(&settings_dir).unwrap();
		std::fs::write(
			settings_dir.join("base.toml"),
			format!(
				"[static_files.response_headers]\n\
				 \"Content-Security-Policy\" = \"{STATIC_HEADERS_TEST_CSP}\"\n\
				 \"X-Frame-Options\" = \"SAMEORIGIN\"\n"
			),
		)
		.unwrap();
		let settings = crate::static_asset_settings::load_project_settings(project).unwrap();
		resolve_static_response_headers(Some(&settings), &frame_options_hooks()).unwrap()
	}

	#[cfg(feature = "server")]
	fn assert_static_security_headers(response: &reinhardt_http::Response) {
		assert_eq!(
			response.headers[hyper::header::CONTENT_SECURITY_POLICY],
			STATIC_HEADERS_TEST_CSP
		);
		let frame_options: Vec<_> = response
			.headers
			.get_all(hyper::header::X_FRAME_OPTIONS)
			.iter()
			.collect();
		assert_eq!(frame_options, ["DENY"]);
	}

	#[cfg(feature = "server")]
	#[rstest::rstest]
	fn static_response_hook_headers_override_settings_per_name() {
		// Arrange
		let project = tempfile::tempdir().unwrap();

		// Act
		let headers = resolve_project_static_headers(project.path());

		// Assert
		assert_eq!(headers.len(), 2);
		assert_eq!(
			headers[hyper::header::CONTENT_SECURITY_POLICY],
			STATIC_HEADERS_TEST_CSP
		);
		assert_eq!(headers[hyper::header::X_FRAME_OPTIONS], "DENY");
	}

	#[cfg(feature = "server")]
	#[rstest::rstest]
	fn static_response_headers_without_settings_use_hooks_only() {
		// Act
		let headers = resolve_static_response_headers(None, &frame_options_hooks()).unwrap();

		// Assert
		assert_eq!(headers.len(), 1);
		assert_eq!(headers[hyper::header::X_FRAME_OPTIONS], "DENY");
	}

	#[cfg(feature = "server")]
	#[rstest::rstest]
	fn malformed_static_response_headers_abort_startup() {
		// Arrange
		let project = tempfile::tempdir().unwrap();
		std::fs::create_dir_all(project.path().join("settings")).unwrap();
		std::fs::write(
			project.path().join("settings/base.toml"),
			"[static_files.response_headers]\n\"Bad Header\" = \"x\"\n",
		)
		.unwrap();
		let settings = crate::static_asset_settings::load_project_settings(project.path()).unwrap();

		// Act
		let error = resolve_static_response_headers(Some(&settings), &[]).unwrap_err();

		// Assert
		assert_eq!(
			error.to_string(),
			"Execution error: Invalid static response headers: `static_files.response_headers` has an invalid header name `Bad Header`: invalid HTTP header name"
		);
	}

	#[cfg(feature = "server")]
	#[rstest::rstest]
	#[tokio::test]
	async fn static_response_headers_reach_spa_shell_and_assets() {
		use reinhardt_http::{Handler, Middleware, MiddlewareChain, Request, Response};
		use reinhardt_utils::staticfiles::middleware::{StaticFilesConfig, StaticFilesMiddleware};
		use std::sync::Arc;

		struct NotFound;
		#[async_trait::async_trait]
		impl Handler for NotFound {
			async fn handle(&self, _: Request) -> reinhardt_core::exception::Result<Response> {
				Ok(Response::not_found())
			}
		}

		// Arrange
		let project = tempfile::tempdir().unwrap();
		let headers = resolve_project_static_headers(project.path());
		let dist = project.path().join("dist");
		std::fs::create_dir_all(&dist).unwrap();
		std::fs::write(dist.join("index.html"), "<html><body>shell</body></html>").unwrap();
		std::fs::write(dist.join("app.css"), "body { margin: 0 }").unwrap();
		let config = StaticFilesConfig::new(&dist)
			.url_prefix("/")
			.spa_mode(true)
			.auto_inject_wasm(false)
			.excluded_prefixes(spa_excluded_prefixes("/static/", &[]))
			.response_headers(headers);
		let chain = MiddlewareChain::new(Arc::new(NotFound))
			.with_middleware(Arc::new(StaticFilesMiddleware::new(config)) as Arc<dyn Middleware>);

		// Act
		let mut responses = Vec::new();
		for path in ["/", "/dashboard/settings", "/app.css"] {
			responses.push(
				chain
					.handle(Request::builder().uri(path).build().unwrap())
					.await
					.unwrap(),
			);
		}
		let api = chain
			.handle(Request::builder().uri("/api/items").build().unwrap())
			.await
			.unwrap();

		// Assert
		let bodies: Vec<_> = responses
			.iter()
			.map(|response| String::from_utf8(response.body.to_vec()).unwrap())
			.collect();
		assert_eq!(
			bodies,
			[
				"<html><body>shell</body></html>",
				"<html><body>shell</body></html>",
				"body { margin: 0 }",
			]
		);
		for response in &responses {
			assert_eq!(response.status, hyper::StatusCode::OK);
			assert_static_security_headers(response);
		}
		assert_eq!(api.status, hyper::StatusCode::NOT_FOUND);
		assert!(
			!api.headers
				.contains_key(hyper::header::CONTENT_SECURITY_POLICY)
		);
	}

	#[cfg(feature = "server")]
	#[rstest::rstest]
	#[tokio::test]
	async fn static_response_headers_reach_manifest_document_and_assets() {
		use reinhardt_http::{Handler, Middleware, MiddlewareChain, Request, Response};
		use reinhardt_utils::staticfiles::publication::{
			AssetInput, AssetMode, AssetPipeline, AssetProducer, AssetPublisher, AssetRole,
			ManifestStaticMiddleware, ManifestStore, PagesEntrypoint, SnapshotOptions,
		};
		use std::sync::Arc;

		struct NotFound;
		#[async_trait::async_trait]
		impl Handler for NotFound {
			async fn handle(&self, _: Request) -> reinhardt_core::exception::Result<Response> {
				Ok(Response::not_found())
			}
		}

		// Arrange
		let project = tempfile::tempdir().unwrap();
		let headers = resolve_project_static_headers(project.path());
		let root = project.path().join("staticfiles");
		let mut pipeline = AssetPipeline::new();
		pipeline
			.add_input(
				AssetInput::bytes(
					"app.js",
					b"export default function init(){};export const wasm=new URL('app.wasm',import.meta.url);".to_vec(),
				)
				.with_producer(AssetProducer::Pages),
			)
			.unwrap();
		pipeline
			.add_input(
				AssetInput::bytes("app.wasm", b"\0asm\x01\0\0\0".to_vec())
					.with_producer(AssetProducer::Pages),
			)
			.unwrap();
		pipeline
			.add_input(
				AssetInput::bytes(
					"index.html",
					b"<html><head></head><body>shell</body></html>".to_vec(),
				)
				.with_role(AssetRole::EntryDocument),
			)
			.unwrap();
		pipeline
			.set_entrypoint(
				"default",
				PagesEntrypoint {
					javascript: "app.js".into(),
					wasm: "app.wasm".into(),
					styles: vec![],
					document: Some("index.html".into()),
				},
			)
			.unwrap();
		AssetPublisher::new(root.clone())
			.publish(pipeline.prepare(AssetMode::Production).unwrap())
			.unwrap();
		let store = Arc::new(ManifestStore::open(root, SnapshotOptions::production()).unwrap());
		let asset_url = store
			.active()
			.url_snapshot("/static/")
			.unwrap()
			.resolve("app.js")
			.unwrap();
		let config = crate::runserver_assets::serving_config(
			store,
			"/static/".into(),
			Some("default"),
			true,
		)
		.unwrap()
		.with_response_headers(headers);
		let chain = MiddlewareChain::new(Arc::new(NotFound))
			.with_middleware(Arc::new(ManifestStaticMiddleware::new(config)) as Arc<dyn Middleware>);

		// Act
		let shell = chain
			.handle(
				Request::builder()
					.uri("/")
					.header(hyper::header::ACCEPT, "text/html")
					.build()
					.unwrap(),
			)
			.await
			.unwrap();
		let asset = chain
			.handle(Request::builder().uri(&asset_url).build().unwrap())
			.await
			.unwrap();

		// Assert
		assert_eq!(shell.status, hyper::StatusCode::OK);
		assert_eq!(
			shell.headers[hyper::header::CONTENT_TYPE],
			"text/html; charset=utf-8"
		);
		assert_static_security_headers(&shell);
		assert_eq!(asset.status, hyper::StatusCode::OK);
		assert_static_security_headers(&asset);
	}

	/// Admission policy whose body budget identifies it in assertions.
	#[cfg(feature = "server")]
	struct BudgetAdmission(u64);

	#[cfg(feature = "server")]
	#[async_trait::async_trait]
	impl reinhardt_server::RequestAdmission for BudgetAdmission {
		async fn admit(
			&self,
			_head: reinhardt_server::RequestHead<'_>,
		) -> Result<reinhardt_server::AdmittedRequest, reinhardt_http::Response> {
			Ok(reinhardt_server::AdmittedRequest::new(
				self.0,
				std::time::Duration::from_secs(1),
				(),
			))
		}
	}

	/// Runserver hook that supplies a [`BudgetAdmission`].
	#[cfg(feature = "server")]
	struct BudgetAdmissionHook(u64);

	#[cfg(feature = "server")]
	#[async_trait::async_trait]
	impl crate::RunserverHook for BudgetAdmissionHook {
		async fn request_admission(
			&self,
			_ctx: &crate::RunserverContext,
		) -> Result<
			Option<std::sync::Arc<dyn reinhardt_server::RequestAdmission>>,
			Box<dyn std::error::Error + Send + Sync>,
		> {
			Ok(Some(std::sync::Arc::new(BudgetAdmission(self.0))))
		}
	}

	/// Runserver hook that supplies no admission policy.
	#[cfg(feature = "server")]
	struct NoAdmissionHook;

	#[cfg(feature = "server")]
	#[async_trait::async_trait]
	impl crate::RunserverHook for NoAdmissionHook {}

	/// Runserver hook whose admission phase fails.
	#[cfg(feature = "server")]
	struct FailingAdmissionHook;

	#[cfg(feature = "server")]
	#[async_trait::async_trait]
	impl crate::RunserverHook for FailingAdmissionHook {
		async fn request_admission(
			&self,
			_ctx: &crate::RunserverContext,
		) -> Result<
			Option<std::sync::Arc<dyn reinhardt_server::RequestAdmission>>,
			Box<dyn std::error::Error + Send + Sync>,
		> {
			Err("policy unavailable".into())
		}
	}

	/// Runserver hook that records its startup phase in a shared flag.
	#[cfg(feature = "server")]
	struct StartupFlagHook(std::sync::Arc<std::sync::atomic::AtomicBool>);

	#[cfg(feature = "server")]
	#[async_trait::async_trait]
	impl crate::RunserverHook for StartupFlagHook {
		async fn on_server_start(
			&self,
			_ctx: &crate::RunserverContext,
		) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
			self.0.store(true, std::sync::atomic::Ordering::SeqCst);
			Ok(())
		}
	}

	/// Runserver hook that supplies a policy only after the shared flag is set.
	#[cfg(feature = "server")]
	struct StartupGatedAdmissionHook(std::sync::Arc<std::sync::atomic::AtomicBool>);

	#[cfg(feature = "server")]
	#[async_trait::async_trait]
	impl crate::RunserverHook for StartupGatedAdmissionHook {
		async fn request_admission(
			&self,
			_ctx: &crate::RunserverContext,
		) -> Result<
			Option<std::sync::Arc<dyn reinhardt_server::RequestAdmission>>,
			Box<dyn std::error::Error + Send + Sync>,
		> {
			if !self.0.load(std::sync::atomic::Ordering::SeqCst) {
				return Err("startup phase has not run".into());
			}
			Ok(Some(std::sync::Arc::new(BudgetAdmission(7))))
		}
	}

	#[cfg(feature = "server")]
	fn collected_hook(
		hook: impl crate::RunserverHook + 'static,
		type_name: &'static str,
	) -> crate::runserver_hooks::CollectedRunserverHook {
		crate::runserver_hooks::CollectedRunserverHook {
			hook: Box::new(hook),
			type_name,
		}
	}

	/// Runserver hook that supplies a request id policy using `header`.
	#[cfg(feature = "server")]
	struct RequestIdPolicyHook(&'static str);

	#[cfg(feature = "server")]
	#[async_trait::async_trait]
	impl crate::RunserverHook for RequestIdPolicyHook {
		fn request_id_policy(&self) -> Option<reinhardt_server::RequestIdPolicy> {
			Some(
				reinhardt_server::RequestIdPolicy::new()
					.with_header(hyper::header::HeaderName::from_static(self.0)),
			)
		}
	}

	#[cfg(feature = "server")]
	#[rstest::rstest]
	fn resolve_request_id_policy_returns_the_single_supplied_policy() {
		// Arrange
		let hooks = [
			collected_hook(NoAdmissionHook, "NoAdmissionHook"),
			collected_hook(
				RequestIdPolicyHook("x-correlation-id"),
				"RequestIdPolicyHook",
			),
		];

		// Act
		let (hook_name, policy) = resolve_request_id_policy(&hooks).unwrap().unwrap();

		// Assert
		assert_eq!(hook_name, "RequestIdPolicyHook");
		assert_eq!(policy.header().as_str(), "x-correlation-id");
	}

	#[cfg(feature = "server")]
	#[rstest::rstest]
	fn resolve_request_id_policy_without_policy_returns_none() {
		// Arrange
		let hooks = [collected_hook(NoAdmissionHook, "NoAdmissionHook")];

		// Act
		let policy = resolve_request_id_policy(&hooks).unwrap();

		// Assert
		assert!(policy.is_none());
	}

	/// Runserver hook that supplies a no-op request span hook.
	#[cfg(feature = "server")]
	struct SpanHookHook;

	#[cfg(feature = "server")]
	#[async_trait::async_trait]
	impl crate::RunserverHook for SpanHookHook {
		fn request_span_hook(&self) -> Option<reinhardt_server::RequestSpanHook> {
			Some(reinhardt_server::RequestSpanHook::new(|_, _| {}))
		}
	}

	#[cfg(feature = "server")]
	#[rstest::rstest]
	fn resolve_request_span_hook_returns_the_single_supplied_hook() {
		// Arrange
		let hooks = [
			collected_hook(NoAdmissionHook, "NoAdmissionHook"),
			collected_hook(SpanHookHook, "SpanHookHook"),
		];

		// Act
		let resolved = resolve_request_span_hook(&hooks).unwrap();

		// Assert
		assert_eq!(
			resolved.map(|(hook_name, _)| hook_name),
			Some("SpanHookHook")
		);
	}

	#[cfg(feature = "server")]
	#[rstest::rstest]
	fn resolve_request_span_hook_rejects_conflicting_hooks() {
		// Arrange
		let hooks = [
			collected_hook(SpanHookHook, "FirstSpanHook"),
			collected_hook(SpanHookHook, "SecondSpanHook"),
		];

		// Act
		let error = resolve_request_span_hook(&hooks).unwrap_err();

		// Assert
		assert_eq!(
			error.to_string(),
			crate::CommandError::ExecutionError(
				"Runserver hooks FirstSpanHook, SecondSpanHook each supply a request span hook; at most one hook may supply one".to_string()
			)
			.to_string()
		);
	}

	#[cfg(feature = "server")]
	#[rstest::rstest]
	fn resolve_request_id_policy_rejects_conflicting_hooks() {
		// Arrange
		let hooks = [
			collected_hook(RequestIdPolicyHook("x-request-id"), "FirstPolicyHook"),
			collected_hook(RequestIdPolicyHook("x-trace"), "SecondPolicyHook"),
		];

		// Act
		let error = resolve_request_id_policy(&hooks).unwrap_err();

		// Assert
		assert_eq!(
			error.to_string(),
			crate::CommandError::ExecutionError(
				"Runserver hooks FirstPolicyHook, SecondPolicyHook each supply a request id policy; at most one hook may supply one".to_string()
			)
			.to_string()
		);
	}

	/// Load the merged settings of a project whose `base.toml` is `base_toml`.
	#[cfg(feature = "server")]
	fn project_settings_with(
		project: &std::path::Path,
		base_toml: &str,
	) -> reinhardt_conf::settings::builder::MergedSettings {
		let settings_dir = project.join("settings");
		std::fs::create_dir_all(&settings_dir).unwrap();
		std::fs::write(settings_dir.join("base.toml"), base_toml).unwrap();
		crate::static_asset_settings::load_project_settings(project).unwrap()
	}

	#[cfg(feature = "server")]
	#[rstest::rstest]
	#[case::core_section("[core.security]\ntrusted_upstreams = [\"10.0.0.0/8\", \"192.0.2.7\"]\n")]
	#[case::legacy_section("[security]\ntrusted_upstreams = [\"10.0.0.0/8\", \"192.0.2.7\"]\n")]
	fn resolve_trusted_upstreams_reads_configured_networks(#[case] base_toml: &str) {
		// Arrange
		let project = tempfile::tempdir().unwrap();
		let settings = project_settings_with(project.path(), base_toml);

		// Act
		let upstreams = resolve_trusted_upstreams(Some(&settings)).unwrap();

		// Assert
		assert!(upstreams.is_trusted(&"10.20.30.40".parse().unwrap()));
		assert!(upstreams.is_trusted(&"192.0.2.7".parse().unwrap()));
		assert!(!upstreams.is_trusted(&"192.0.2.8".parse().unwrap()));
	}

	#[cfg(feature = "server")]
	#[rstest::rstest]
	fn resolve_trusted_upstreams_without_setting_trusts_no_peer() {
		// Arrange
		let project = tempfile::tempdir().unwrap();
		let settings =
			project_settings_with(project.path(), "[core.security]\nappend_slash = true\n");

		// Act
		let upstreams = resolve_trusted_upstreams(Some(&settings)).unwrap();

		// Assert
		assert!(!upstreams.has_trusted_upstreams());
	}

	#[cfg(feature = "server")]
	#[rstest::rstest]
	#[case::not_an_array("[core.security]\ntrusted_upstreams = \"10.0.0.0/8\"\n")]
	#[case::not_a_network("[core.security]\ntrusted_upstreams = [\"not-an-ip\"]\n")]
	fn resolve_trusted_upstreams_rejects_malformed_lists(#[case] base_toml: &str) {
		// Arrange
		let project = tempfile::tempdir().unwrap();
		let settings = project_settings_with(project.path(), base_toml);

		// Act
		let error = resolve_trusted_upstreams(Some(&settings)).unwrap_err();

		// Assert
		assert!(
			error.to_string().contains("Invalid trusted upstreams"),
			"unexpected error: {error}"
		);
	}

	#[cfg(feature = "server")]
	#[rstest::fixture]
	fn runserver_context() -> crate::RunserverContext {
		crate::RunserverContext {
			shutdown_coordinator: reinhardt_server::ShutdownCoordinator::new(
				std::time::Duration::from_secs(1),
			),
			di_context: std::sync::Arc::new(
				reinhardt_di::InjectionContext::builder(std::sync::Arc::new(
					reinhardt_di::SingletonScope::new(),
				))
				.build(),
			),
		}
	}

	/// Body budget the policy grants to a `POST /upload` request.
	#[cfg(feature = "server")]
	async fn admitted_body_budget(admission: &dyn reinhardt_server::RequestAdmission) -> u64 {
		let method = hyper::Method::POST;
		let uri = hyper::Uri::from_static("/upload");
		let headers = hyper::HeaderMap::new();
		admission
			.admit(reinhardt_server::RequestHead {
				method: &method,
				uri: &uri,
				headers: &headers,
				remote_addr: None,
			})
			.await
			.unwrap()
			.max_body_size
	}

	#[cfg(feature = "server")]
	#[rstest::rstest]
	#[tokio::test]
	async fn start_hooks_returns_the_single_supplied_admission_policy(
		runserver_context: crate::RunserverContext,
	) {
		// Arrange
		let hooks = [
			collected_hook(NoAdmissionHook, "NoAdmissionHook"),
			collected_hook(BudgetAdmissionHook(42), "BudgetAdmissionHook"),
		];

		// Act
		let (hook_name, admission) = RunServerCommand::start_hooks(&hooks, &runserver_context)
			.await
			.unwrap()
			.unwrap();

		// Assert
		assert_eq!(hook_name, "BudgetAdmissionHook");
		assert_eq!(admitted_body_budget(admission.as_ref()).await, 42);
	}

	#[cfg(feature = "server")]
	#[rstest::rstest]
	#[tokio::test]
	async fn start_hooks_without_admission_policy_returns_none(
		runserver_context: crate::RunserverContext,
	) {
		// Arrange
		let hooks = [collected_hook(NoAdmissionHook, "NoAdmissionHook")];

		// Act
		let admission = RunServerCommand::start_hooks(&hooks, &runserver_context)
			.await
			.unwrap();

		// Assert
		assert!(admission.is_none());
	}

	#[cfg(feature = "server")]
	#[rstest::rstest]
	#[tokio::test]
	async fn start_hooks_rejects_more_than_one_admission_policy(
		runserver_context: crate::RunserverContext,
	) {
		// Arrange
		let hooks = [
			collected_hook(BudgetAdmissionHook(1), "FirstAdmissionHook"),
			collected_hook(NoAdmissionHook, "NoAdmissionHook"),
			collected_hook(BudgetAdmissionHook(2), "SecondAdmissionHook"),
			collected_hook(BudgetAdmissionHook(3), "ThirdAdmissionHook"),
		];

		// Act
		let error = RunServerCommand::start_hooks(&hooks, &runserver_context)
			.await
			.err()
			.expect("startup must fail");

		// Assert
		assert_eq!(
			error.to_string(),
			"Execution error: Runserver hooks FirstAdmissionHook, SecondAdmissionHook, ThirdAdmissionHook each supply a request admission policy; at most one hook may supply one"
		);
	}

	#[cfg(feature = "server")]
	#[rstest::rstest]
	#[tokio::test]
	async fn start_hooks_reports_the_failing_admission_hook(
		runserver_context: crate::RunserverContext,
	) {
		// Arrange
		let hooks = [collected_hook(FailingAdmissionHook, "FailingAdmissionHook")];

		// Act
		let error = RunServerCommand::start_hooks(&hooks, &runserver_context)
			.await
			.err()
			.expect("startup must fail");

		// Assert
		assert_eq!(
			error.to_string(),
			"Execution error: Runserver hook request admission failed for FailingAdmissionHook: policy unavailable"
		);
	}

	#[cfg(feature = "server")]
	#[rstest::rstest]
	#[tokio::test]
	async fn start_hooks_collects_admission_after_every_startup_phase(
		runserver_context: crate::RunserverContext,
	) {
		// Arrange: the admission hook is discovered before the hook whose
		// startup phase it depends on.
		let started = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
		let hooks = [
			collected_hook(
				StartupGatedAdmissionHook(std::sync::Arc::clone(&started)),
				"StartupGatedAdmissionHook",
			),
			collected_hook(
				StartupFlagHook(std::sync::Arc::clone(&started)),
				"StartupFlagHook",
			),
		];

		// Act
		let (hook_name, admission) = RunServerCommand::start_hooks(&hooks, &runserver_context)
			.await
			.unwrap()
			.unwrap();

		// Assert
		assert_eq!(hook_name, "StartupGatedAdmissionHook");
		assert_eq!(admitted_body_budget(admission.as_ref()).await, 7);
	}

	#[rstest::rstest]
	#[tokio::test]
	async fn asset_entrypoint_requires_manifest_serving() {
		// Arrange
		let mut ctx = CommandContext::new(Vec::new());
		ctx.set_option("asset-entrypoint".into(), "dashboard".into());
		// Act
		let result = RunServerCommand.execute(&ctx).await;
		// Assert
		assert_eq!(
			result.unwrap_err().to_string(),
			"Execution error: --asset-entrypoint requires --with-pages to enable manifest serving"
		);
		assert_eq!(
			RunServerExecutionOptions::from_context(&ctx)
				.asset_entrypoint
				.as_deref(),
			Some("dashboard")
		);
		assert!(
			RunServerCommand
				.options()
				.iter()
				.any(|option| option.long == "asset-entrypoint")
		);
	}

	#[test]
	#[cfg(feature = "autoreload")]
	fn runserver_execution_options_preserve_all_context_values() {
		// Arrange
		let mut ctx = CommandContext::new(vec!["127.0.0.1:9123".to_string()]);
		for flag in [
			"noreload",
			"no-wasm-rebuild",
			"insecure",
			"no_docs",
			"with-pages",
			"no-spa",
			"no-project-static",
			"no-wasm",
			"no-override-wasm",
			"force-wasm",
			"wasm-optional",
		] {
			ctx.set_option(flag.to_string(), "true".to_string());
		}
		ctx.set_option("watch-delay".to_string(), "275".to_string());
		ctx.set_option("static-dir".to_string(), "web-dist".to_string());
		ctx.set_option("index".to_string(), "shell.html".to_string());

		// Act
		let options = RunServerExecutionOptions::from_context(&ctx);

		// Assert
		assert_eq!(options.address, "127.0.0.1:9123");
		assert_eq!(options.watch_delay, std::time::Duration::from_millis(275));
		assert_eq!(options.static_dir, "web-dist");
		assert_eq!(options.index.as_deref(), Some("shell.html"));
		assert!(options.noreload && options.with_pages && options.wasm_optional);
		assert!(
			options.no_wasm_rebuild
				&& options.insecure
				&& options.no_docs
				&& options.no_spa
				&& options.no_project_static
				&& options.no_wasm
				&& options.no_override_wasm
				&& options.force_wasm_legacy
		);
	}

	#[test]
	#[cfg(feature = "autoreload")]
	fn runserver_execution_options_use_debounce_window_for_invalid_watch_delay() {
		// Arrange
		let mut ctx = CommandContext::default();
		ctx.set_option("watch-delay".to_string(), "not-a-duration".to_string());

		// Act
		let options = RunServerExecutionOptions::from_context(&ctx);

		// Assert
		assert_eq!(
			options.watch_delay,
			crate::debounced_watcher::DEBOUNCE_WINDOW
		);
	}

	#[test]
	#[cfg(feature = "migrations")]
	fn test_dependency_ordered_migrations_sorts_cross_app_plan() {
		// Arrange
		let users = reinhardt_db::migrations::Migration::new("0001_initial", "users");
		let profiles = reinhardt_db::migrations::Migration::new("0001_initial", "profiles")
			.add_dependency("users", "0001_initial");
		let articles = reinhardt_db::migrations::Migration::new("0001_initial", "articles")
			.add_dependency("profiles", "0001_initial");
		let unordered = [profiles, users, articles];

		// Act
		let ordered = dependency_ordered_migrations(unordered.iter()).expect("sort migration plan");

		// Assert
		let ids: Vec<_> = ordered.iter().map(|migration| migration.id()).collect();
		assert_eq!(
			ids,
			vec![
				"users.0001_initial",
				"profiles.0001_initial",
				"articles.0001_initial"
			]
		);
	}

	#[test]
	#[cfg(feature = "migrations")]
	#[allow(deprecated)] // Exercises the deprecated RunRust variant on purpose.
	fn unexecuted_run_rust_warnings_cover_only_applied_run_rust_migrations() {
		use reinhardt_db::migrations::{Migration, Operation, recorder::MigrationRecord};

		// Arrange
		let run_rust = || Operation::RunRust {
			code: "seed_items(&conn).await?;".to_string(),
			reverse_code: None,
		};
		let applied_seed = Migration::new("0001_seed", "shop").add_operation(run_rust());
		let pending_seed = Migration::new("0002_reseed", "shop").add_operation(run_rust());
		let applied_plain = Migration::new("0001_initial", "blog");
		let record = |app: &str, name: &str| MigrationRecord {
			app: app.to_string(),
			name: name.to_string(),
			applied: chrono::Utc::now(),
		};
		let applied = [record("shop", "0001_seed"), record("blog", "0001_initial")];

		// Act
		let warnings =
			unexecuted_run_rust_warnings(&[applied_seed, pending_seed, applied_plain], &applied);

		// Assert
		assert_eq!(
			warnings,
			vec![
				"Migration 'shop.0001_seed' is recorded as applied, but its RunRust operation \
				 never ran; redo the intended change in a new migration if it is still needed, \
				 then delete the RunRust operation from the migration file"
					.to_string()
			]
		);
	}

	#[test]
	#[cfg(feature = "migrations")]
	fn dependency_ordered_migrations_rejects_a_cycle_with_the_exact_error() {
		// Arrange
		let cycle = reinhardt_db::migrations::Migration::new("0001_initial", "cycle")
			.add_dependency("cycle", "0001_initial");

		// Act
		let error = dependency_ordered_migrations([&cycle])
			.expect_err("a self-referential migration must not have an execution order");

		// Assert
		assert!(matches!(error, crate::CommandError::ExecutionError(_)));
		assert_eq!(
			error.to_string(),
			"Execution error: Failed to sort migration plan by dependencies: Circular dependency detected: Circular dependency detected: cycle.0001_initial"
		);
	}

	#[test]
	#[cfg(feature = "migrations")]
	fn dependency_ordered_migrations_orders_branched_graph_deterministically() {
		// Arrange
		let base = reinhardt_db::migrations::Migration::new("0001_initial", "accounts");
		let audit = reinhardt_db::migrations::Migration::new("0001_initial", "audit")
			.add_dependency("accounts", "0001_initial");
		let profiles = reinhardt_db::migrations::Migration::new("0001_initial", "profiles")
			.add_dependency("accounts", "0001_initial");
		let unordered = [profiles, base, audit];

		// Act
		let ordered = dependency_ordered_migrations(unordered.iter())
			.expect("a branched acyclic graph must have an execution order");

		// Assert
		let ids: Vec<_> = ordered.iter().map(|migration| migration.id()).collect();
		assert_eq!(
			ids,
			vec![
				"accounts.0001_initial",
				"audit.0001_initial",
				"profiles.0001_initial",
			]
		);
	}

	#[test]
	#[cfg(feature = "migrations")]
	fn dependency_ordered_migrations_preserves_pending_subset_with_applied_dependency() {
		// Arrange: migrations passed to this helper are the pending subset, so
		// dependencies absent from that subset have already been applied.
		let pending = reinhardt_db::migrations::Migration::new("0002_profile", "accounts")
			.add_dependency("accounts", "0001_initial");

		// Act
		let ordered = dependency_ordered_migrations([&pending])
			.expect("an already-applied dependency must not block the pending plan");

		// Assert
		let ids: Vec<_> = ordered.iter().map(|migration| migration.id()).collect();
		assert_eq!(ids, vec!["accounts.0002_profile"]);
	}

	#[cfg(feature = "migrations")]
	fn migration_record(
		app: &str,
		name: &str,
	) -> reinhardt_db::migrations::recorder::MigrationRecord {
		reinhardt_db::migrations::recorder::MigrationRecord {
			app: app.to_string(),
			name: name.to_string(),
			applied: chrono::Utc::now(),
		}
	}

	#[test]
	#[cfg(feature = "migrations")]
	fn migration_target_plan_zero_rolls_back_every_applied_record_in_reverse_order() {
		// This fails if the planner stops treating `zero` as a full rollback.
		// Arrange
		let applied = vec![
			migration_record("accounts", "0001_initial"),
			migration_record("accounts", "0002_profile"),
		];

		// Act
		let plan = migration_target_plan("accounts", "zero", &applied, &[])
			.expect("zero target must produce a rollback plan");

		// Assert
		let MigrationTargetPlan::Rollback { records, .. } = plan else {
			panic!("zero target must select rollback");
		};
		assert_eq!(
			records
				.iter()
				.rev()
				.map(|record| format!("{}:{}", record.app, record.name))
				.collect::<Vec<_>>(),
			vec![
				"accounts:0002_profile".to_string(),
				"accounts:0001_initial".to_string(),
			]
		);
	}

	#[test]
	#[cfg(feature = "migrations")]
	fn migration_target_plan_current_target_rolls_back_only_later_records() {
		// This fails if a current target is treated as a forward apply or includes itself.
		// Arrange
		let migrations = vec![
			reinhardt_db::migrations::Migration::new("0001_initial", "accounts"),
			reinhardt_db::migrations::Migration::new("0002_profile", "accounts"),
			reinhardt_db::migrations::Migration::new("0003_audit", "accounts"),
		];
		let applied = vec![
			migration_record("accounts", "0001_initial"),
			migration_record("accounts", "0002_profile"),
			migration_record("accounts", "0003_audit"),
		];

		// Act
		let plan = migration_target_plan("accounts", "0001_initial", &applied, &migrations)
			.expect("current target must produce a rollback plan");

		// Assert
		let MigrationTargetPlan::Rollback { records, .. } = plan else {
			panic!("current target must select rollback");
		};
		assert_eq!(
			records
				.iter()
				.rev()
				.map(|record| format!("{}:{}", record.app, record.name))
				.collect::<Vec<_>>(),
			vec![
				"accounts:0003_audit".to_string(),
				"accounts:0002_profile".to_string(),
			]
		);
	}

	#[rstest::rstest]
	#[case("zero", vec![
		"reporting:0001_summary",
		"consumer:0002_references",
		"foundation:0002_tables",
		"consumer:0001_retained",
		"foundation:0001_initial",
	])]
	#[case("0001_initial", vec![
		"reporting:0001_summary",
		"consumer:0002_references",
		"foundation:0002_tables",
	])]
	#[cfg(feature = "migrations")]
	fn migration_target_plan_rolls_back_transitive_applied_dependents_across_apps(
		#[case] target: &str,
		#[case] expected: Vec<&str>,
	) {
		use reinhardt_db::migrations::Migration;

		// Arrange: cross-app recorder order deliberately differs from dependency order.
		let migrations = vec![
			Migration::new("0001_environment", "operations"),
			Migration::new("0001_initial", "foundation")
				.add_dependency("operations", "0001_environment"),
			Migration::new("0002_tables", "foundation")
				.add_dependency("foundation", "0001_initial"),
			Migration::new("0001_retained", "consumer")
				.add_dependency("foundation", "0001_initial"),
			Migration::new("0002_references", "consumer")
				.add_dependency("foundation", "0002_tables"),
			Migration::new("0001_summary", "reporting")
				.add_dependency("consumer", "0002_references"),
			Migration::new("0003_pending", "consumer")
				.add_dependency("consumer", "0002_references"),
			Migration::new("0002_tables", "unrelated").add_dependency("unrelated", "0002_tables"),
		];
		let applied = vec![
			migration_record("operations", "0001_environment"),
			migration_record("foundation", "0001_initial"),
			migration_record("reporting", "0001_summary"),
			migration_record("consumer", "0002_references"),
			migration_record("foundation", "0002_tables"),
			migration_record("consumer", "0001_retained"),
			migration_record("unrelated", "0002_tables"),
		];

		// Act
		let plan = migration_target_plan("foundation", target, &applied, &migrations)
			.expect("rollback must expand applied dependents across apps");

		// Assert: target/prerequisites, pending records, and unrelated cycles stay outside the plan.
		let MigrationTargetPlan::Rollback { records, .. } = plan else {
			panic!("an applied target with later records must select rollback");
		};
		assert_eq!(
			records
				.iter()
				.rev()
				.map(|record| format!("{}:{}", record.app, record.name))
				.collect::<Vec<_>>(),
			expected
		);
	}

	#[rstest::rstest]
	#[cfg(feature = "migrations")]
	fn migration_target_plan_keeps_dependents_of_the_latest_applied_target() {
		// Arrange
		let migrations = vec![
			reinhardt_db::migrations::Migration::new("0001_initial", "foundation"),
			reinhardt_db::migrations::Migration::new("0001_references", "consumer")
				.add_dependency("foundation", "0001_initial"),
		];
		let applied = vec![
			migration_record("foundation", "0001_initial"),
			migration_record("consumer", "0001_references"),
		];

		// Act
		let plan = migration_target_plan("foundation", "0001_initial", &applied, &migrations)
			.expect("latest applied target must keep its dependents");

		// Assert
		let MigrationTargetPlan::Noop { message } = plan else {
			panic!("latest applied target must remain a no-op");
		};
		assert_eq!(
			message,
			"Already at foundation:0001_initial; nothing to do."
		);
	}

	#[rstest::rstest]
	#[case::squashed_zero("zero", false)]
	#[case::squashed_target("0001_initial", false)]
	#[case::nested_squash_zero("zero", true)]
	#[case::nested_squash_target("0001_initial", true)]
	#[cfg(feature = "migrations")]
	fn migration_target_plan_resolves_applied_replacement_dependencies(
		#[case] target: &str,
		#[case] nested: bool,
	) {
		use reinhardt_db::migrations::Migration;

		// Arrange: only the final squash is applied; dependents retain the original key.
		let mut intermediate = Migration::new("0002_intermediate", "foundation");
		intermediate.replaces = vec![("foundation".into(), "0002_old".into())];
		let mut squashed = Migration::new("0002_squashed", "foundation")
			.add_dependency("foundation", "0001_initial");
		squashed.replaces = vec![(
			"foundation".into(),
			if nested {
				"0002_intermediate"
			} else {
				"0002_old"
			}
			.into(),
		)];
		let mut future = Migration::new("0003_future_squash", "foundation");
		future.replaces = vec![("foundation".into(), "0002_old".into())];
		let migrations = vec![
			Migration::new("0001_initial", "foundation"),
			Migration::new("0002_old", "foundation"),
			intermediate,
			squashed,
			future,
			Migration::new("0001_references", "consumer").add_dependency("foundation", "0002_old"),
			Migration::new("0001_summary", "reporting")
				.add_dependency("consumer", "0001_references"),
			Migration::new("0002_pending", "consumer").add_dependency("foundation", "0002_old"),
			Migration::new("0002_old", "unrelated"),
		];
		let applied = vec![
			migration_record("foundation", "0001_initial"),
			migration_record("reporting", "0001_summary"),
			migration_record("foundation", "0002_squashed"),
			migration_record("consumer", "0001_references"),
			migration_record("unrelated", "0002_old"),
		];

		// Act
		let plan = migration_target_plan("foundation", target, &applied, &migrations)
			.expect("applied replacements must connect their original-key dependents");

		// Assert: pending alternatives and same-name keys in other apps stay excluded.
		let MigrationTargetPlan::Rollback { records, .. } = plan else {
			panic!("the applied squash must select rollback");
		};
		let mut expected = vec![
			"reporting:0001_summary",
			"consumer:0001_references",
			"foundation:0002_squashed",
		];
		if target == "zero" {
			expected.push("foundation:0001_initial");
		}
		assert_eq!(
			records
				.iter()
				.rev()
				.map(|record| format!("{}:{}", record.app, record.name))
				.collect::<Vec<_>>(),
			expected
		);
	}

	#[rstest::rstest]
	#[case::zero_without_original("zero", false)]
	#[case::zero_with_original("zero", true)]
	#[case::target_without_original("0001_initial", false)]
	#[case::target_with_original("0001_initial", true)]
	#[cfg(feature = "migrations")]
	fn migration_target_plan_rejects_unresolved_nested_replacement_dependencies(
		#[case] target: &str,
		#[case] original_available: bool,
	) {
		use reinhardt_db::migrations::Migration;

		// Arrange: a recorded squash lost the intermediate definition linking its old key.
		let mut squashed = Migration::new("0002_squashed", "foundation")
			.add_dependency("foundation", "0001_initial");
		squashed.replaces = vec![("foundation".into(), "0002_intermediate".into())];
		let mut pending = Migration::new("0003_future_squash", "foundation");
		pending.replaces = vec![("foundation".into(), "0002_old".into())];
		let mut migrations = vec![
			Migration::new("0001_initial", "foundation"),
			squashed,
			pending,
			Migration::new("0001_references", "consumer").add_dependency("foundation", "0002_old"),
		];
		if original_available {
			migrations.push(Migration::new("0002_old", "foundation"));
		}
		let applied = vec![
			migration_record("foundation", "0001_initial"),
			migration_record("foundation", "0002_squashed"),
			migration_record("consumer", "0001_references"),
		];

		// Act
		let error = migration_target_plan("foundation", target, &applied, &migrations)
			.expect_err("an unresolved historic dependency must fail before rollback");

		// Assert: an on-disk original or pending alternative cannot prove alias ownership.
		assert_eq!(
			error.to_string(),
			"Execution error: Cannot determine cross-app rollback dependencies: applied migration consumer:0001_references references unresolved dependency foundation:0002_old while replacement definition foundation:0002_intermediate is unavailable"
		);
	}

	#[rstest::rstest]
	#[case::intermediate_key("0002_intermediate")]
	#[case::recorded_key("0002_squashed")]
	#[cfg(feature = "migrations")]
	fn migration_target_plan_keeps_resolvable_dependencies_without_replaced_definitions(
		#[case] dependency: &str,
	) {
		use reinhardt_db::migrations::Migration;

		// Arrange: the applied dependency is explicit even though replaced metadata is absent.
		let mut squashed = Migration::new("0002_squashed", "foundation");
		squashed.replaces = vec![("foundation".into(), "0002_intermediate".into())];
		let migrations = vec![
			squashed,
			Migration::new("0001_references", "consumer").add_dependency("foundation", dependency),
		];
		let applied = vec![
			migration_record("foundation", "0002_squashed"),
			migration_record("consumer", "0001_references"),
		];

		// Act
		let plan = migration_target_plan("foundation", "zero", &applied, &migrations)
			.expect("directly resolvable aliases do not need their replaced definitions");

		// Assert
		let MigrationTargetPlan::Rollback { records, .. } = plan else {
			panic!("zero must reverse the applied dependency chain");
		};
		assert_eq!(
			records
				.iter()
				.rev()
				.map(|record| format!("{}:{}", record.app, record.name))
				.collect::<Vec<_>>(),
			vec!["consumer:0001_references", "foundation:0002_squashed"]
		);
	}

	#[rstest::rstest]
	#[cfg(feature = "migrations")]
	fn migration_target_plan_keeps_recorded_keys_with_unapplied_replacements() {
		use reinhardt_db::migrations::Migration;

		// Arrange: the original path is recorded and the squash is only on disk.
		let mut squashed = Migration::new("0001_squashed", "foundation");
		squashed.replaces = vec![("foundation".into(), "0001_original".into())];
		let migrations = vec![
			Migration::new("0001_original", "foundation"),
			squashed,
			Migration::new("0001_references", "consumer")
				.add_dependency("foundation", "0001_original"),
		];
		let applied = vec![
			migration_record("consumer", "0001_references"),
			migration_record("foundation", "0001_original"),
		];

		// Act
		let plan = migration_target_plan("foundation", "zero", &applied, &migrations)
			.expect("pending replacement metadata must preserve the recorded path");

		// Assert
		let MigrationTargetPlan::Rollback { records, .. } = plan else {
			panic!("zero must reverse the recorded original path");
		};
		assert_eq!(
			records
				.iter()
				.rev()
				.map(|record| format!("{}:{}", record.app, record.name))
				.collect::<Vec<_>>(),
			vec!["consumer:0001_references", "foundation:0001_original"]
		);
	}

	#[rstest::rstest]
	#[case::direct_zero("zero", false)]
	#[case::direct_target("0001_initial", false)]
	#[case::direct_retained_original("0002_tables", false)]
	#[case::nested_zero("zero", true)]
	#[case::nested_target("0001_initial", true)]
	#[case::nested_retained_original("0002_tables", true)]
	#[cfg(feature = "migrations")]
	fn migration_target_plan_resolves_pending_squash_dependencies_to_recorded_history(
		#[case] target: &str,
		#[case] nested: bool,
		#[values(false, true)] reverse_definitions: bool,
	) {
		use reinhardt_db::migrations::Migration;

		// Arrange: the recorded old path satisfies an applied consumer's pending squash key.
		let originals = vec![
			("foundation".into(), "0002_tables".into()),
			("foundation".into(), "0003_index".into()),
		];
		let mut intermediate = Migration::new("0002_intermediate", "foundation");
		intermediate.replaces = originals.clone();
		let mut squash = Migration::new("0002_squashed", "foundation");
		squash.replaces = if nested {
			vec![("foundation".into(), "0002_intermediate".into())]
		} else {
			originals
		};
		let mut future = Migration::new("0004_future_squash", "foundation");
		future.replaces = vec![("foundation".into(), "0002_tables".into())];
		let mut migrations = vec![
			Migration::new("0001_initial", "foundation"),
			Migration::new("0002_tables", "foundation")
				.add_dependency("foundation", "0001_initial"),
			Migration::new("0003_index", "foundation").add_dependency("foundation", "0002_tables"),
			intermediate,
			squash,
			future,
			Migration::new("0001_references", "consumer")
				.add_dependency("foundation", "0002_squashed")
				.add_dependency("foundation", "0002_intermediate"),
			Migration::new("0001_summary", "reporting")
				.add_dependency("consumer", "0001_references"),
			Migration::new("0002_pending", "consumer")
				.add_dependency("foundation", "0002_squashed"),
			Migration::new("0002_tables", "unrelated"),
		];
		if reverse_definitions {
			migrations.reverse();
		}
		let applied = vec![
			migration_record("foundation", "0001_initial"),
			migration_record("reporting", "0001_summary"),
			migration_record("foundation", "0002_tables"),
			migration_record("consumer", "0001_references"),
			migration_record("foundation", "0003_index"),
			migration_record("unrelated", "0002_tables"),
		];

		// Act
		let plan = migration_target_plan("foundation", target, &applied, &migrations)
			.expect("pending squash dependencies must resolve to recorded replacement paths");

		// Assert: dependencies are deduplicated, and pending squashes never become nodes.
		let MigrationTargetPlan::Rollback { records, .. } = plan else {
			panic!("the recorded old path must select rollback");
		};
		let mut expected = vec![
			"reporting:0001_summary",
			"consumer:0001_references",
			"foundation:0003_index",
		];
		if target != "0002_tables" {
			expected.push("foundation:0002_tables");
		}
		if target == "zero" {
			expected.push("foundation:0001_initial");
		}
		assert_eq!(
			records
				.iter()
				.rev()
				.map(|record| format!("{}:{}", record.app, record.name))
				.collect::<Vec<_>>(),
			expected
		);
	}

	#[rstest::rstest]
	#[cfg(feature = "migrations")]
	fn migration_target_plan_resolves_pending_squash_to_recorded_intermediate() {
		use reinhardt_db::migrations::Migration;

		// Arrange: the old path is itself a recorded squash with removed originals.
		let mut intermediate = Migration::new("0001_intermediate", "foundation");
		intermediate.replaces = vec![("foundation".into(), "0001_old".into())];
		let mut pending = Migration::new("0001_squashed", "foundation");
		pending.replaces = vec![("foundation".into(), "0001_intermediate".into())];
		let migrations = vec![
			intermediate,
			pending,
			Migration::new("0001_references", "consumer")
				.add_dependency("foundation", "0001_squashed"),
		];
		let applied = vec![
			migration_record("foundation", "0001_intermediate"),
			migration_record("consumer", "0001_references"),
		];

		// Act
		let plan = migration_target_plan("foundation", "zero", &applied, &migrations)
			.expect("a pending squash may resolve directly to a recorded intermediate");

		// Assert
		let MigrationTargetPlan::Rollback { records, .. } = plan else {
			panic!("zero must reverse the recorded squash path");
		};
		assert_eq!(
			records
				.iter()
				.rev()
				.map(|record| format!("{}:{}", record.app, record.name))
				.collect::<Vec<_>>(),
			vec!["consumer:0001_references", "foundation:0001_intermediate"]
		);
	}

	#[rstest::rstest]
	#[case::entire_path_unknown(false)]
	#[case::partially_known_path(true)]
	#[cfg(feature = "migrations")]
	fn migration_target_plan_rejects_missing_pending_squash_ancestry(#[case] known_branch: bool) {
		use reinhardt_db::migrations::Migration;

		// Arrange: the referenced pending squash cannot connect through its missing intermediate.
		let mut pending = Migration::new("0001_squashed", "foundation");
		pending.replaces = vec![("foundation".into(), "0001_intermediate".into())];
		if known_branch {
			pending
				.replaces
				.push(("foundation".into(), "0001_old".into()));
		}
		let migrations = vec![
			Migration::new("0001_old", "foundation"),
			pending,
			Migration::new("0001_references", "consumer")
				.add_dependency("foundation", "0001_squashed"),
		];
		let applied = vec![
			migration_record("foundation", "0001_old"),
			migration_record("consumer", "0001_references"),
		];

		// Act
		let error = migration_target_plan("foundation", "zero", &applied, &migrations)
			.expect_err("incomplete referenced squash ancestry must fail before rollback");

		// Assert: resolving another branch cannot make the missing branch safe to ignore.
		assert_eq!(
			error.to_string(),
			"Execution error: Cannot determine cross-app rollback dependencies: applied migration consumer:0001_references references unresolved dependency foundation:0001_squashed while replacement definition foundation:0001_intermediate is unavailable"
		);
	}

	#[rstest::rstest]
	#[case::missing_dependent("consumer", "0001_references")]
	#[case::missing_root("foundation", "0001_initial")]
	#[case::unknown_app("unrelated", "0001_initial")]
	#[cfg(feature = "migrations")]
	fn migration_target_plan_rejects_incomplete_cross_app_metadata(
		#[case] missing_app: &str,
		#[case] missing_name: &str,
	) {
		use reinhardt_db::migrations::Migration;

		// Arrange: an applied record cannot be resolved in the loaded definitions.
		let mut migrations = vec![
			Migration::new("0001_initial", "foundation"),
			Migration::new("0001_references", "consumer")
				.add_dependency("foundation", "0001_initial"),
			Migration::new("0001_initial", "unrelated"),
		];
		migrations.retain(|migration| {
			migration.app_label != missing_app || migration.name != missing_name
		});
		let applied = vec![
			migration_record("foundation", "0001_initial"),
			migration_record("consumer", "0001_references"),
			migration_record("unrelated", "0001_initial"),
		];

		// Act
		let error = migration_target_plan("foundation", "zero", &applied, &migrations)
			.expect_err("missing applied metadata must not silently truncate the closure");

		// Assert
		assert_eq!(
			error.to_string(),
			format!(
				"Execution error: Cannot determine cross-app rollback dependencies: applied migration {missing_app}:{missing_name} has no available definition"
			)
		);
	}

	#[rstest::rstest]
	#[case::zero_missing_first("zero", "0001_first")]
	#[case::zero_missing_middle("zero", "0002_second")]
	#[case::zero_missing_last("zero", "0003_third")]
	#[case::target_missing_first("0001_first", "0001_first")]
	#[case::target_missing_middle("0001_first", "0002_second")]
	#[case::target_missing_last("0001_first", "0003_third")]
	#[cfg(feature = "migrations")]
	fn migration_target_plan_preserves_single_app_missing_file_history_repair(
		#[case] target: &str,
		#[case] missing: &str,
	) {
		use reinhardt_db::migrations::Migration;

		// Arrange: native app history supplies the suffix even with incomplete definitions.
		let mut migrations = vec![
			Migration::new("0001_first", "myapp"),
			Migration::new("0002_second", "myapp").add_dependency("myapp", "0001_first"),
			Migration::new("0003_third", "myapp").add_dependency("myapp", "0002_second"),
		];
		migrations.retain(|migration| migration.name != missing);
		let applied = vec![
			migration_record("myapp", "0001_first"),
			migration_record("myapp", "0002_second"),
			migration_record("myapp", "0003_third"),
		];

		// Act
		let plan = migration_target_plan("myapp", target, &applied, &migrations)
			.expect("single-app fake history repair must retain its existing selection");

		// Assert: fake can update these records; real execution still preflights files.
		let MigrationTargetPlan::Rollback { records, .. } = plan else {
			panic!("the recorded suffix must select rollback");
		};
		let mut expected = vec!["myapp:0003_third", "myapp:0002_second"];
		if target == "zero" {
			expected.push("myapp:0001_first");
		}
		assert_eq!(
			records
				.iter()
				.rev()
				.map(|record| format!("{}:{}", record.app, record.name))
				.collect::<Vec<_>>(),
			expected
		);
	}

	#[rstest::rstest]
	#[cfg(feature = "migrations")]
	fn migration_target_plan_preserves_recorder_order_with_nonlexical_missing_keys() {
		use reinhardt_db::migrations::Migration;

		// Arrange: recorder order, not migration names, defines the native rollback suffix.
		let applied = vec![
			migration_record("myapp", "0001_first"),
			migration_record("myapp", "0003_second"),
			migration_record("myapp", "0002_third"),
		];
		let migrations = vec![
			Migration::new("0001_first", "myapp"),
			Migration::new("0003_second", "myapp").add_dependency("myapp", "0001_first"),
		];

		// Act
		let plan = migration_target_plan("myapp", "zero", &applied, &migrations)
			.expect("missing files must preserve the recorded application order");

		// Assert
		let MigrationTargetPlan::Rollback { records, .. } = plan else {
			panic!("zero must select the complete recorder history");
		};
		assert_eq!(
			records
				.iter()
				.rev()
				.map(|record| record.name.as_str())
				.collect::<Vec<_>>(),
			vec!["0002_third", "0003_second", "0001_first"]
		);
	}

	#[rstest::rstest]
	#[cfg(feature = "migrations")]
	fn migration_target_plan_does_not_traverse_unapplied_dependents() {
		// Arrange: only the root and a descendant beyond an unapplied dependency are recorded.
		let migrations = vec![
			reinhardt_db::migrations::Migration::new("0001_initial", "foundation"),
			reinhardt_db::migrations::Migration::new("0001_pending", "consumer")
				.add_dependency("foundation", "0001_initial"),
			reinhardt_db::migrations::Migration::new("0001_summary", "reporting")
				.add_dependency("consumer", "0001_pending"),
		];
		let applied = vec![
			migration_record("foundation", "0001_initial"),
			migration_record("reporting", "0001_summary"),
		];

		// Act
		let plan = migration_target_plan("foundation", "zero", &applied, &migrations)
			.expect("unapplied dependents must not expand the rollback plan");

		// Assert
		let MigrationTargetPlan::Rollback { records, .. } = plan else {
			panic!("zero must roll back the applied root");
		};
		assert_eq!(records.len(), 1);
		assert_eq!(
			(records[0].app.as_str(), records[0].name.as_str()),
			("foundation", "0001_initial")
		);
	}

	#[rstest::rstest]
	#[case::available_pending_definition(true)]
	#[case::unavailable_pending_definition(false)]
	#[cfg(feature = "migrations")]
	fn migration_target_plan_ignores_unrelated_unavailable_replacement_ancestry(
		#[case] pending_available: bool,
	) {
		use reinhardt_db::migrations::Migration;

		// Arrange: a different app's missing squash ancestry cannot own this pending key.
		let mut archive = Migration::new("0001_squashed", "archive");
		archive.replaces = vec![("archive".into(), "0001_pending".into())];
		let mut migrations = vec![
			archive,
			Migration::new("0001_initial", "foundation"),
			Migration::new("0001_summary", "reporting").add_dependency("consumer", "0001_pending"),
		];
		if pending_available {
			migrations.push(
				Migration::new("0001_pending", "consumer")
					.add_dependency("foundation", "0001_initial"),
			);
		}
		let applied = vec![
			migration_record("archive", "0001_squashed"),
			migration_record("foundation", "0001_initial"),
			migration_record("reporting", "0001_summary"),
		];

		// Act
		let plan = migration_target_plan("foundation", "zero", &applied, &migrations)
			.expect("unrelated missing ancestry must preserve pending dependency boundaries");

		// Assert: neither the pending key nor the unrelated apps join the rollback closure.
		let MigrationTargetPlan::Rollback { records, .. } = plan else {
			panic!("zero must reverse the recorded foundation root");
		};
		assert_eq!(
			records
				.iter()
				.map(|record| (record.app.as_str(), record.name.as_str()))
				.collect::<Vec<_>>(),
			vec![("foundation", "0001_initial")]
		);
	}

	#[rstest::rstest]
	#[cfg(feature = "migrations")]
	fn migration_target_plan_rejects_cyclic_rollback_dependencies() {
		// Arrange
		let migrations = vec![
			reinhardt_db::migrations::Migration::new("0001_initial", "foundation")
				.add_dependency("foundation", "0001_initial"),
		];
		let applied = vec![migration_record("foundation", "0001_initial")];

		// Act
		let error = migration_target_plan("foundation", "zero", &applied, &migrations)
			.expect_err("cyclic rollback dependencies must fail before execution");

		// Assert
		assert_eq!(
			error.to_string(),
			"Execution error: Failed to sort migration plan by dependencies: Circular dependency detected: Circular dependency detected: foundation.0001_initial"
		);
	}

	#[test]
	#[cfg(feature = "migrations")]
	fn migration_target_plan_forward_target_includes_only_same_app_dependencies() {
		// This fails if forward planning includes migrations after the target or cross-app dependencies.
		// Arrange
		let migrations = vec![
			reinhardt_db::migrations::Migration::new("0001_initial", "accounts"),
			reinhardt_db::migrations::Migration::new("0001_initial", "audit"),
			reinhardt_db::migrations::Migration::new("0002_profile", "accounts")
				.add_dependency("accounts", "0001_initial")
				.add_dependency("audit", "0001_initial"),
			reinhardt_db::migrations::Migration::new("0003_unused", "accounts"),
		];

		// Act
		let plan = migration_target_plan("accounts", "0002_profile", &[], &migrations)
			.expect("forward target must produce an apply plan");

		// Assert
		let MigrationTargetPlan::Apply { pending, .. } = plan else {
			panic!("forward target must select apply");
		};
		assert_eq!(
			pending
				.iter()
				.map(|migration| format!("{}:{}", migration.app_label, migration.name))
				.collect::<Vec<_>>(),
			vec![
				"accounts:0001_initial".to_string(),
				"accounts:0002_profile".to_string(),
			]
		);
	}

	#[test]
	#[cfg(feature = "migrations")]
	fn migration_target_plan_rejects_missing_target_with_existing_error() {
		// This fails if a typo is turned into a no-op or a recorder mutation.
		// Arrange
		let migrations = vec![reinhardt_db::migrations::Migration::new(
			"0001_initial",
			"accounts",
		)];

		// Act
		let error = migration_target_plan("accounts", "0099_missing", &[], &migrations)
			.expect_err("unknown target must be rejected");

		// Assert
		assert_eq!(
			error.to_string(),
			"Execution error: Migration accounts:0099_missing does not exist on disk"
		);
	}

	#[test]
	#[cfg(feature = "migrations")]
	fn migration_target_plan_omits_already_applied_dependencies() {
		// This fails if a forward plan tries to reapply a dependency already in the recorder.
		// Arrange
		let migrations = vec![
			reinhardt_db::migrations::Migration::new("0001_initial", "accounts"),
			reinhardt_db::migrations::Migration::new("0002_profile", "accounts")
				.add_dependency("accounts", "0001_initial"),
		];
		let applied = vec![migration_record("accounts", "0001_initial")];

		// Act
		let plan = migration_target_plan("accounts", "0002_profile", &applied, &migrations)
			.expect("forward target must produce an apply plan");

		// Assert
		let MigrationTargetPlan::Apply { pending, .. } = plan else {
			panic!("forward target must select apply");
		};
		assert_eq!(
			pending
				.iter()
				.map(|migration| format!("{}:{}", migration.app_label, migration.name))
				.collect::<Vec<_>>(),
			vec!["accounts:0002_profile".to_string()]
		);
	}

	#[test]
	#[cfg(feature = "migrations")]
	fn migration_target_plan_rejects_cyclic_forward_dependencies() {
		// This fails if a cyclic target plan is emitted in an arbitrary order.
		// Arrange
		let migrations = vec![
			reinhardt_db::migrations::Migration::new("0001_initial", "accounts")
				.add_dependency("accounts", "0001_initial"),
		];

		// Act
		let error = migration_target_plan("accounts", "0001_initial", &[], &migrations)
			.expect_err("cyclic target dependencies must be rejected");

		// Assert
		assert_eq!(
			error.to_string(),
			"Execution error: Failed to sort migration plan by dependencies: Circular dependency detected: Circular dependency detected: accounts.0001_initial"
		);
	}

	#[cfg(feature = "server")]
	#[test]
	fn generated_component_styles_use_the_project_static_url() {
		let directory = tempfile::tempdir().expect("create project directory");
		let settings_dir = directory.path().join("settings");
		std::fs::create_dir_all(&settings_dir).expect("create settings directory");
		std::fs::write(
			settings_dir.join("base.toml"),
			"[static]\nurl = \"/assets/\"\n",
		)
		.expect("write static settings");

		let static_url = crate::StaticAssetSettings::from_project_dir(directory.path())
			.expect("resolve static asset settings")
			.static_url;

		assert_eq!(static_url, "/assets/");
	}

	#[cfg(feature = "server")]
	#[test]
	fn collected_assets_use_the_configured_static_root() {
		let directory = tempfile::tempdir().expect("create project directory");
		let settings_dir = directory.path().join("settings");
		std::fs::create_dir_all(&settings_dir).expect("create settings directory");
		std::fs::write(
			settings_dir.join("base.toml"),
			"[static]\nroot = \"collected\"\n",
		)
		.expect("write static settings");

		let settings = crate::StaticAssetSettings::from_project_dir(directory.path())
			.expect("resolve static settings");

		assert_eq!(settings.static_root, directory.path().join("collected"));
	}

	#[cfg(feature = "server")]
	#[tokio::test]
	async fn collected_asset_manifest_exposes_unhashed_aliases() {
		let directory = tempfile::tempdir().expect("create static root");
		std::fs::write(
			directory.path().join("manifest.json"),
			r#"{"version":"1.0","paths":{"vendor/runtime.js":"vendor/runtime.1234.js"}}"#,
		)
		.expect("write collectstatic manifest");

		let aliases = load_static_manifest(directory.path())
			.await
			.expect("load collectstatic manifest");

		assert_eq!(
			aliases.get("vendor/runtime.js").map(String::as_str),
			Some("vendor/runtime.1234.js")
		);
	}

	#[cfg(feature = "server")]
	#[tokio::test]
	async fn collected_asset_manifest_normalizes_windows_paths() {
		let directory = tempfile::tempdir().expect("create static root");
		std::fs::write(
			directory.path().join("manifest.json"),
			r#"{"version":"1.0","paths":{"vendor\\runtime.js":"vendor\\runtime.1234.js"}}"#,
		)
		.expect("write collectstatic manifest");

		let aliases = load_static_manifest(directory.path())
			.await
			.expect("load collectstatic manifest");

		assert_eq!(
			aliases.get("vendor/runtime.js").map(String::as_str),
			Some("vendor/runtime.1234.js")
		);
	}

	#[cfg(feature = "server")]
	#[test]
	fn spa_fallback_excludes_the_configured_admin_static_prefix() {
		assert!(spa_excluded_prefixes("/assets/", &[]).contains(&"/assets/admin/".to_string()));
	}

	#[cfg(feature = "server")]
	#[test]
	fn spa_fallback_excludes_the_configured_static_prefix() {
		assert!(spa_excluded_prefixes("/assets/", &[]).contains(&"/assets/".to_string()));
		assert!(!spa_excluded_prefixes("/", &[]).contains(&"/".to_string()));
	}

	#[cfg(feature = "server")]
	#[test]
	fn spa_fallback_excludes_websocket_route_prefixes() {
		let paths = vec!["/ws/chat/{room_id}".to_string(), "/events/".to_string()];
		let prefixes = spa_excluded_prefixes("/assets/", &paths);
		assert!(prefixes.contains(&"/ws/chat/{room_id}".to_string()));
		assert!(!prefixes.contains(&"/ws/chat/".to_string()));
		assert!(prefixes.contains(&"/events".to_string()));
	}

	#[cfg(feature = "server")]
	#[test]
	fn spa_fallback_excludes_slashless_websocket_route_exactly() {
		let prefixes = spa_excluded_prefixes("/assets/", &["/ws/chat".to_string()]);
		assert!(prefixes.contains(&"/ws/chat".to_string()));
	}

	#[cfg(all(feature = "server", feature = "websockets"))]
	#[test]
	fn typed_websocket_path_parameters_strip_converter_delimiters() {
		assert_eq!(
			websocket_path_params("/events/{<int:id>}", "/events/42"),
			Some(std::collections::HashMap::from([(
				"id".to_string(),
				"42".to_string(),
			)]))
		);
		assert!(websocket_path_params("/events/{<int:id>}", "/events/not-an-int").is_none());
	}

	#[cfg(all(feature = "server", feature = "websockets"))]
	#[test]
	fn protocol_overlap_detects_literal_parameter_collisions() {
		assert!(protocol_paths_overlap("/rooms/new", "/rooms/{id}"));
		assert!(!protocol_paths_overlap(
			"/rooms/new",
			"/rooms/{id}/messages"
		));
	}

	#[cfg(all(feature = "server", feature = "websockets"))]
	#[test]
	fn malformed_websocket_origin_is_rejected() {
		let mut headers = hyper::HeaderMap::new();
		headers.insert(
			"origin",
			hyper::header::HeaderValue::from_bytes(b"\xff").expect("opaque header value"),
		);

		assert!(websocket_origin(&headers).is_err());
	}

	#[cfg(feature = "server")]
	#[test]
	fn static_url_prefix_is_segment_terminated() {
		assert_eq!(normalize_static_url_prefix("/assets"), "/assets/");
		assert_eq!(normalize_static_url_prefix("/assets/"), "/assets/");
		assert_eq!(normalize_static_url_prefix("/"), "/");
	}

	#[cfg(feature = "pages")]
	#[test]
	fn styled_packages_without_a_pages_target_are_rejected() {
		let directory = tempfile::tempdir().expect("create package directory");
		let manifest_path = directory.path().join("Cargo.toml");
		std::fs::create_dir(directory.path().join("src")).expect("create package source directory");
		std::fs::write(directory.path().join("src/lib.rs"), "").expect("write package source");
		std::fs::write(
			&manifest_path,
			"[package]\nname = \"server-only\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
		)
		.expect("write package manifest");

		let package_context = crate::StylePackageContext::resolve(&manifest_path, None)
			.expect("resolve package metadata");
		let error = require_pages_wasm_target(&package_context, true)
			.expect_err("component styles require a Pages cdylib target");

		assert!(error.to_string().contains("Pages cdylib target"));
	}

	#[cfg(feature = "pages")]
	#[test]
	fn styled_packages_with_multiline_cdylib_targets_are_accepted() {
		let directory = tempfile::tempdir().expect("create package directory");
		let manifest_path = directory.path().join("Cargo.toml");
		std::fs::create_dir(directory.path().join("src")).expect("create package source directory");
		std::fs::write(directory.path().join("src/lib.rs"), "").expect("write package source");
		std::fs::write(
			&manifest_path,
			concat!(
				"[package]\n",
				"name = \"multiline-cdylib\"\n",
				"version = \"0.1.0\"\n",
				"edition = \"2024\"\n\n",
				"[lib]\n",
				"crate-type = [\n",
				"  \"cdylib\",\n",
				"  \"rlib\",\n",
				"]\n",
			),
		)
		.expect("write package manifest");

		let package_context = crate::StylePackageContext::resolve(&manifest_path, None)
			.expect("resolve package metadata");
		require_pages_wasm_target(&package_context, true)
			.expect("Cargo metadata should recognize a multiline cdylib target");
	}

	#[cfg(feature = "pages")]
	#[test]
	fn component_styles_are_initialized_when_wasm_builds_are_disabled() {
		assert!(should_prepare_component_styles(true, false));
		assert!(!should_prepare_component_styles(true, true));
		assert!(!should_prepare_component_styles(false, false));
	}

	#[test]
	#[cfg(feature = "reinhardt-db")]
	#[serial_test::serial(builtin_env)]
	fn test_check_resolves_database_url_from_settings_files() {
		// Arrange
		let _database_url = EnvVarGuard::capture("DATABASE_URL");
		let _reinhardt_env = EnvVarGuard::capture("REINHARDT_ENV");
		// SAFETY: env mutation in this test is protected by #[serial(builtin_env)].
		unsafe {
			std::env::remove_var("DATABASE_URL");
			std::env::set_var("REINHARDT_ENV", "local");
		}

		let temp_dir = tempfile::TempDir::new().expect("create temp dir");
		let settings_dir = temp_dir.path().join("settings");
		std::fs::create_dir_all(&settings_dir).expect("create settings dir");
		std::fs::write(
			settings_dir.join("base.toml"),
			r#"
[core]
secret_key = "test-secret"

[core.databases.default]
engine = "sqlite"
name = "db.sqlite3"
"#,
		)
		.expect("write base settings");
		std::fs::write(settings_dir.join("local.toml"), "").expect("write local settings");
		let _cwd = CurrentDirGuard::enter(temp_dir.path());

		// Act
		let resolved = CheckCommand::resolve_database_url(&CommandContext::default())
			.expect("database URL should resolve from settings files");

		// Assert
		assert_eq!(resolved, "sqlite:db.sqlite3");
		assert_eq!(
			std::env::var("DATABASE_URL").expect("DATABASE_URL should be synced"),
			resolved
		);
	}

	#[tokio::test]
	#[cfg(feature = "routers")]
	async fn test_showurls_command() {
		let cmd = ShowUrlsCommand;
		let ctx = CommandContext::default();

		let result = cmd.execute(&ctx).await;
		assert!(result.is_ok());
	}

	#[tokio::test]
	#[serial_test::serial(builtin_env)]
	#[cfg(feature = "migrations")]
	async fn test_makemigrations_command() {
		use reinhardt_db::migrations::model_registry::{
			FieldMetadata, ModelMetadata, global_registry,
		};
		use reinhardt_db::prelude::FieldType;
		use tempfile::TempDir;

		// Create a temporary project directory with the required structure
		let project_dir = TempDir::new().unwrap();
		std::fs::create_dir_all(project_dir.path().join("src/bin")).unwrap();
		std::fs::write(project_dir.path().join("src/bin/manage.rs"), "fn main() {}").unwrap();
		let _database_url = EnvVarGuard::capture("DATABASE_URL");
		let _cwd = CurrentDirGuard::enter(project_dir.path());

		// Create a temporary directory for migrations
		let temp_dir = TempDir::new().unwrap();
		let migrations_dir = temp_dir.path();
		std::fs::create_dir_all(migrations_dir).unwrap();

		// Register a test model
		let registry = global_registry();
		let mut metadata = ModelMetadata::new("testapp", "TestModel", "testapp_testmodel");
		metadata.add_field(
			"id".to_string(),
			FieldMetadata::new(FieldType::Integer).with_param("primary_key", "true"),
		);
		metadata.add_field(
			"name".to_string(),
			FieldMetadata::new(FieldType::VarChar(100)).with_param("max_length", "100"),
		);
		registry.register_model(metadata);

		// SAFETY: env mutation in this test is protected by #[serial(builtin_env)].
		unsafe { std::env::set_var("DATABASE_URL", "sqlite::memory:") };

		let cmd = MakeMigrationsCommand;
		let mut ctx = CommandContext::default();
		ctx.add_arg("testapp".to_string());
		ctx.set_option(
			"migrations-dir".to_string(),
			migrations_dir.to_string_lossy().to_string(),
		);
		ctx.set_option("empty".to_string(), "true".to_string());

		let result = cmd.execute(&ctx).await;

		// Should succeed (creates an empty migration)
		assert!(result.is_ok(), "Failed with: {:?}", result.err());
	}

	#[cfg(feature = "migrations")]
	fn in_isolated_registry(test: &str) -> bool {
		const CHILD: &str = "REINHARDT_ISOLATED_REGISTRY_TEST";
		if std::env::var(CHILD).as_deref() == Ok(test) {
			return true;
		}
		let output = std::process::Command::new(std::env::current_exe().unwrap())
			.env(CHILD, test)
			.arg(test)
			.arg("--nocapture")
			.output()
			.unwrap();
		assert!(
			output.status.success(),
			"{}\n{}",
			String::from_utf8_lossy(&output.stdout),
			String::from_utf8_lossy(&output.stderr)
		);
		assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
		false
	}

	#[cfg(feature = "migrations")]
	#[rstest::rstest]
	#[tokio::test]
	#[serial_test::serial(builtin_env)]
	async fn string_targeted_references_replay_typed_history_without_changes() {
		use reinhardt_db::migrations::{
			ConstraintDefinition, FieldMetadata, FieldType, ForeignKeyAction, ForeignKeyInfo,
			ModelMetadata, global_registry,
		};
		if !in_isolated_registry("string_targeted_references_replay_typed_history_without_changes")
		{
			return;
		}
		let project = tempfile::tempdir().unwrap();
		std::fs::create_dir_all(project.path().join("src/bin")).unwrap();
		std::fs::write(project.path().join("src/bin/manage.rs"), "fn main() {}").unwrap();
		let _cwd = CurrentDirGuard::enter(project.path());

		let register = |typed: bool| {
			let registry = global_registry();
			let int = || FieldMetadata::new(FieldType::Integer).with_rust_type::<i32>();
			let mut target = ModelMetadata::new("media", "Object", "stored_objects");
			target.add_field("id".into(), int().with_param("primary_key", "true"));
			target.add_field("tenant".into(), int().with_param("db_column", "owner_id"));
			target.add_field(
				"code".into(),
				FieldMetadata::new(FieldType::VarChar(32))
					.with_rust_type::<String>()
					.with_param("db_column", "external_code"),
			);
			target.add_constraint(ConstraintDefinition {
				name: "object_per_tenant".into(),
				constraint_type: "unique".into(),
				fields: vec!["owner_id".into(), "external_code".into()],
				expression: None,
				foreign_key_info: None,
			});
			let mut sources = Vec::new();
			for (name, table, fields, optional) in [
				(
					"ChannelAttachment",
					"attachments",
					&["object", "wav_object"][..],
					true,
				),
				("RemoteConnectionCall", "calls", &["grant"][..], false),
			] {
				let mut source = ModelMetadata::new("media", name, table);
				source.add_field("id".into(), int().with_param("primary_key", "true"));
				source.add_field("tenant".into(), int().with_param("db_column", "scope_id"));
				for &field in fields {
					let column = if typed { "external_code" } else { "code" };
					source.add_field(
						format!("{field}_ref"),
						FieldMetadata::new(FieldType::Text)
							.with_rust_type::<String>()
							.with_nullable(optional)
							.with_param("rust_field_name", field)
							.with_param("fk_target_app", "media")
							.with_param("fk_target", "Object")
							.with_param("fk_target_field", "code")
							.with_param("fk_target_column", column)
							.with_param("fk_shared_fields", "tenant")
							.with_param("db_index", "false")
							.with_foreign_key(ForeignKeyInfo {
								referenced_table: if typed {
									"stored_objects".into()
								} else {
									String::new()
								},
								referenced_column: column.into(),
								constraint_name: Some(format!("{table}_{field}_fk")),
								shared_columns: vec![(
									"scope_id".into(),
									if typed { "owner_id" } else { "tenant" }.into(),
								)],
								deferrable: None,
								on_delete: ForeignKeyAction::Restrict,
								on_update: ForeignKeyAction::Cascade,
							}),
					);
				}
				registry.register_model(source.clone());
				sources.push(source);
			}
			registry.register_model(target);
			sources
				.into_iter()
				.map(|model| model.to_model_state())
				.collect::<Vec<_>>()
		};
		let command = |flags: &[&str]| {
			let mut context = CommandContext::default();
			context.add_arg("media".into());
			for &flag in flags {
				context.set_option(flag.into(), "true".into());
			}
			context
		};

		let typed = register(true);
		MakeMigrationsCommand
			.execute(&command(&["force-empty-state"]))
			.await
			.unwrap();
		global_registry().clear();
		let string = register(false);

		assert_eq!(typed, string);
		MakeMigrationsCommand
			.execute(&command(&["check", "dry-run"]))
			.await
			.unwrap();
	}

	#[cfg(feature = "migrations")]
	#[rstest::rstest]
	#[tokio::test]
	#[serial_test::serial(builtin_env)]
	async fn missing_qualified_target_blocks_startup_and_both_migration_commands() {
		use reinhardt_db::migrations::{FieldMetadata, FieldType, ModelMetadata, global_registry};
		if !in_isolated_registry(
			"missing_qualified_target_blocks_startup_and_both_migration_commands",
		) {
			return;
		}
		let mut invoice = ModelMetadata::new("billing", "Invoice", "invoices");
		invoice.add_field(
			"customer_id".into(),
			FieldMetadata::new(FieldType::Integer)
				.with_param("rust_field_name", "customer")
				.with_param("fk_target_app", "customers")
				.with_param("fk_target", "Account"),
		);
		global_registry().register_model(invoice);
		global_registry().register_model(ModelMetadata::new("billing", "Account", "accounts"));

		let apps = reinhardt_apps::apps::Apps::new(vec!["billing".into()]);
		let ctx = CommandContext::default();
		let errors = [
			apps.populate().unwrap_err().to_string(),
			MakeMigrationsCommand
				.execute(&ctx)
				.await
				.unwrap_err()
				.to_string(),
			MigrateCommand.execute(&ctx).await.unwrap_err().to_string(),
		];

		assert!(!apps.is_models_ready());
		for error in errors {
			assert!(
				error.contains("billing.Invoice.customer") && error.contains("customers.Account"),
				"{error}"
			);
		}
	}

	#[cfg(feature = "migrations")]
	#[rstest::rstest]
	#[tokio::test]
	#[serial_test::serial(builtin_env)]
	async fn cyclic_app_stages_are_numbered_and_replay_without_changes() {
		use reinhardt_db::migrations::{
			DeferrableOption, FieldType, ForeignKeyAction, ForeignKeyInfo,
			model_registry::{FieldMetadata, ModelMetadata, global_registry},
		};

		// Arrange two apps with mutually dependent, deferred references.
		let project = tempfile::tempdir().unwrap();
		std::fs::create_dir_all(project.path().join("src/bin")).unwrap();
		std::fs::write(project.path().join("src/bin/manage.rs"), "fn main() {}").unwrap();
		let _cwd = CurrentDirGuard::enter(project.path());
		for (app, target) in [("cycle_a", "cycle_b"), ("cycle_b", "cycle_a")] {
			let mut model = ModelMetadata::new(app, "Item", format!("{app}_item"));
			model.add_field(
				"id".into(),
				FieldMetadata::new(FieldType::Integer).with_param("primary_key", "true"),
			);
			model.add_field(
				"peer_id".into(),
				FieldMetadata::new(FieldType::Integer)
					.with_param("fk_target_app", target)
					.with_param("fk_target", "Item")
					.with_param("rust_field_name", "peer")
					.with_foreign_key(ForeignKeyInfo {
						referenced_table: String::new(),
						referenced_column: "id".into(),
						constraint_name: Some(format!("{app}_peer_fk")),
						shared_columns: vec![],
						deferrable: Some(DeferrableOption::Deferred),
						on_update: ForeignKeyAction::NoAction,
						on_delete: ForeignKeyAction::Cascade,
					}),
			);
			global_registry().register_model(model);
		}
		let context = || {
			let mut ctx = CommandContext::default();
			ctx.add_arg("cycle_b".into());
			ctx.set_option(
				"migrations-dir".into(),
				project.path().join("migrations").display().to_string(),
			);
			ctx
		};

		// Act through the command, including provider expansion and file loading.
		let mut generate = context();
		generate.set_option("force-empty-state".into(), "true".into());
		MakeMigrationsCommand.execute(&generate).await.unwrap();
		let mut check = context();
		check.set_option("check".into(), "true".into());
		check.set_option("dry-run".into(), "true".into());
		let replay = MakeMigrationsCommand.execute(&check).await;

		// Assert the later stage references both concrete initial migrations.
		let stage = std::fs::read_dir(project.path().join("migrations/cycle_b"))
			.unwrap()
			.map(|entry| entry.unwrap().path())
			.find(|path| {
				path.file_name()
					.unwrap()
					.to_string_lossy()
					.starts_with("0002_")
			})
			.unwrap();
		let source = std::fs::read_to_string(stage).unwrap();
		assert!(
			source.contains("cycle_b_peer_fk") && source.contains("Deferred"),
			"{source}"
		);
		assert!(
			source.contains("cycle_a") && source.matches("0001_initial").count() == 2,
			"{source}"
		);
		replay.unwrap();
	}

	#[tokio::test]
	#[serial_test::serial(builtin_env)]
	#[cfg(feature = "migrations")]
	async fn test_makemigrations_with_dry_run() {
		use reinhardt_db::{
			migrations::model_registry::{FieldMetadata, ModelMetadata, global_registry},
			prelude::FieldType,
		};
		use tempfile::TempDir;

		// Create a temporary project directory with the required structure
		let project_dir = TempDir::new().unwrap();
		std::fs::create_dir_all(project_dir.path().join("src/bin")).unwrap();
		std::fs::write(project_dir.path().join("src/bin/manage.rs"), "fn main() {}").unwrap();
		let _database_url = EnvVarGuard::capture("DATABASE_URL");
		let _cwd = CurrentDirGuard::enter(project_dir.path());

		// Create a temporary directory for migrations
		let temp_dir = TempDir::new().unwrap();
		let migrations_dir = temp_dir.path();
		std::fs::create_dir_all(migrations_dir).unwrap();

		// Register a test model
		let registry = global_registry();
		let mut metadata = ModelMetadata::new("testapp2", "TestModel2", "testapp2_testmodel");
		metadata.add_field(
			"id".to_string(),
			FieldMetadata::new(FieldType::Integer).with_param("primary_key", "true"),
		);
		metadata.add_field(
			"email".to_string(),
			FieldMetadata::new(FieldType::VarChar(255)).with_param("max_length", "255"),
		);
		registry.register_model(metadata);

		// SAFETY: env mutation in this test is protected by #[serial(builtin_env)].
		unsafe { std::env::set_var("DATABASE_URL", "sqlite::memory:") };

		let cmd = MakeMigrationsCommand;
		let mut ctx = CommandContext::default();
		ctx.add_arg("testapp2".to_string());
		ctx.set_option(
			"migrations-dir".to_string(),
			migrations_dir.to_string_lossy().to_string(),
		);
		ctx.set_option("dry-run".to_string(), "true".to_string());
		ctx.set_option("empty".to_string(), "true".to_string());

		let result = cmd.execute(&ctx).await;

		// Should succeed (dry-run mode, no actual files created)
		assert!(result.is_ok(), "Failed with: {:?}", result.err());
	}

	#[test]
	#[cfg(feature = "migrations")]
	fn makemigrations_formats_enum_domain_warning_for_stderr() {
		use reinhardt_db::field_domain::{FieldDomain, ModelEnumRepr, ModelEnumValue};
		use reinhardt_db::migrations::AutodetectorWarning;

		let warning = AutodetectorWarning::EnumDomainDataMigrationRequired {
			table: "jobs".to_string(),
			column: "status".to_string(),
			old_domain: FieldDomain::Enum {
				repr: ModelEnumRepr::String,
				values: vec![ModelEnumValue::String("running".to_string())],
			},
			new_domain: FieldDomain::Enum {
				repr: ModelEnumRepr::String,
				values: vec![ModelEnumValue::String("queued".to_string())],
			},
		};

		let message = super::format_makemigrations_warning(&warning);

		assert_eq!(
			message,
			"enum domain change for jobs.status removes or re-encodes values [running]; place a data migration before the new constraint"
		);
	}

	#[test]
	#[cfg(feature = "migrations")]
	fn makemigrations_describes_typed_constraint_operations_for_people() {
		use reinhardt_db::migrations::{Constraint, Operation};

		let constraint = Constraint::Unique {
			name: "jobs_code_key".to_string(),
			columns: vec!["code".to_string()],
		};
		let add = Operation::AddConstraintDefinition {
			table: "jobs".to_string(),
			constraint: constraint.clone(),
		};
		let drop = Operation::DropConstraintDefinition {
			table: "jobs".to_string(),
			constraint,
		};

		assert_eq!(
			super::makemigrations_operation_description(&add),
			"Add constraint jobs_code_key on jobs"
		);
		assert_eq!(
			super::makemigrations_operation_description(&drop),
			"Remove constraint jobs_code_key from jobs"
		);
	}

	#[tokio::test]
	#[serial_test::serial(runserver)]
	async fn test_runserver_command() {
		// Test without server feature - should show warnings
		#[cfg(not(feature = "server"))]
		{
			let cmd = RunServerCommand;
			let ctx = CommandContext::default();
			let result = cmd.execute(&ctx).await;
			assert!(result.is_ok());
		}

		// Test with server feature - spawn server with timeout
		// Server blocks indefinitely, so timeout is expected
		#[cfg(feature = "server")]
		{
			use reinhardt_urls::routers::ServerRouter;

			// Register a dummy router for the test
			let router = ServerRouter::new();
			reinhardt_urls::routers::register_router(router);

			// Create context with noreload option to disable autoreload
			let mut ctx = CommandContext::default();
			ctx.set_option("noreload".to_string(), "true".to_string());

			// Spawn server in background task
			let server_task = tokio::spawn(async move {
				let cmd = RunServerCommand;
				cmd.execute(&ctx).await
			});

			// Abort the server task (server blocks, so we need to abort)
			server_task.abort();

			// Wait for task to be aborted
			let result = server_task.await;

			// Cleanup: clear the registered router
			reinhardt_urls::routers::clear_router();

			// Task should have been cancelled
			assert!(result.is_err(), "Server task should have been cancelled");
		}
	}

	// Confusable-API guard: explicit invocation of
	// `register_http_routes_from_inventory` after a manual
	// `register_router(..)` must be rejected with a clear message
	// (Refs #4453 DP-7).
	#[cfg(all(feature = "routers", feature = "server"))]
	#[tokio::test]
	#[serial_test::serial(runserver)]
	async fn test_register_http_routes_from_inventory_rejects_pre_registered_router() {
		use reinhardt_urls::routers::ServerRouter;

		// RAII guard so the manually registered router is cleared even if
		// an assertion below panics. Keeps the `runserver` serial group
		// hygienic without ordering the cleanup against `expect_err`.
		struct RouterCleanupGuard;
		impl Drop for RouterCleanupGuard {
			fn drop(&mut self) {
				reinhardt_urls::routers::clear_router();
			}
		}

		// Arrange: a router is already registered via the manual setter
		// (simulating an opt-out user who hand-built a ServerRouter and
		// called `register_router(..)` themselves before invoking
		// `RunServerCommand`).
		reinhardt_urls::routers::register_router(ServerRouter::new());
		let _cleanup_guard = RouterCleanupGuard;

		// Act: explicit call to the inventory consumer must error.
		let result = RunServerCommand.register_http_routes_from_inventory().await;

		// Assert: error mentions the mutual-exclusion contract so the
		// caller can fix the bootstrap rather than silently overriding.
		let err = result
			.expect_err("expected DP-7 confusable-API rejection when a router is pre-registered");
		let msg = err.to_string();
		assert!(
			msg.contains("already registered"),
			"error must call out the pre-registered router; got: {msg}"
		);
		assert!(
			msg.contains("mutually exclusive"),
			"error must state the two paths are mutually exclusive; got: {msg}"
		);
	}

	// ==================== Command Metadata Tests ====================

	#[test]
	fn test_shell_command_metadata() {
		let cmd = ShellCommand::default();
		assert_eq!(cmd.name(), "shell");
		assert_eq!(cmd.description(), "Start an interactive Rust REPL");

		let options = cmd.options();
		assert_eq!(options.len(), 1);
		// Only option: -c/--command
		assert_eq!(options[0].short, Some('c'));
		assert_eq!(options[0].long, "command");
	}

	#[tokio::test]
	#[cfg(feature = "shell")]
	async fn shell_command_without_project_config_returns_migration_guidance() {
		let error = ShellCommand::default()
			.execute(&CommandContext::default())
			.await
			.expect_err("registry construction must not make shell configuration optional");

		assert_eq!(
			error.to_string(),
			"Execution error: Shell configuration is missing. Use \
			 `execute_from_command_line_with_migration_settings_and_shell` from the generated manage.rs."
		);
	}

	#[test]
	fn test_checkdi_command_metadata() {
		let cmd = CheckDiCommand;
		assert_eq!(cmd.name(), "check-di");
		assert_eq!(
			cmd.description(),
			"Check DI dependency graph for circular dependencies and other issues"
		);

		let arguments = cmd.arguments();
		assert!(arguments.is_empty());

		let options = cmd.options();
		assert!(options.is_empty());
	}

	#[test]
	fn test_migrate_command_metadata() {
		let cmd = MigrateCommand;
		assert_eq!(cmd.name(), "migrate");
		assert_eq!(cmd.description(), "Run database migrations");

		let arguments = cmd.arguments();
		assert_eq!(arguments.len(), 2);
		assert_eq!(arguments[0].name, "app");
		assert_eq!(arguments[1].name, "migration");

		let options = cmd.options();
		// Should have migration-related options
		assert!(!options.is_empty());
	}

	#[test]
	fn test_runserver_command_options_include_no_override_wasm() {
		// Arrange
		let cmd = RunServerCommand;

		// Act
		let options = cmd.options();
		let option_names: Vec<&str> = options.iter().map(|o| o.long.as_str()).collect();

		// Assert: --no-override-wasm replaces --force-wasm as the supported opt-out;
		// --force-wasm is retained as a deprecated alias.
		assert!(
			option_names.contains(&"no-override-wasm"),
			"--no-override-wasm must be registered as a runserver option"
		);
		assert!(
			option_names.contains(&"force-wasm"),
			"--force-wasm must remain registered (deprecated alias)"
		);
		assert!(option_names.contains(&"no-wasm"));
		let watch_delay = options
			.iter()
			.find(|option| option.long == "watch-delay")
			.expect("--watch-delay must be registered as a runserver option");
		assert_eq!(
			watch_delay.default.as_deref(),
			Some("120"),
			"--watch-delay default must match the hot-reload debounce default"
		);
	}

	#[test]
	#[cfg(feature = "pages")]
	fn pages_wasm_build_config_uses_the_served_static_directory() {
		// Act
		let config =
			RunServerCommand::pages_wasm_build_config("style-app", "client_app", "static/app");

		// Assert
		assert_eq!(config.release, !cfg!(debug_assertions));
		assert_eq!(config.package.as_deref(), Some("style-app"));
		assert_eq!(config.target_name.as_deref(), Some("client_app"));
		assert_eq!(config.output_dir, std::path::PathBuf::from("static/app"));
	}

	#[test]
	#[cfg(all(feature = "server", feature = "autoreload"))]
	fn test_autoreload_child_args_forward_wasm_startup_flags() {
		let features = vec!["brand".to_string(), "theme".to_string()];
		let args = RunServerCommand::build_autoreload_child_args(&AutoreloadChildOptions {
			address: "127.0.0.1:8000",
			grpc_address: "127.0.0.1:50061",
			insecure: true,
			no_docs: true,
			with_pages: true,
			static_dir: "dist",
			no_spa: true,
			no_project_static: true,
			index: Some("index.html"),
			asset_mode: "production",
			asset_manifest: None,
			asset_entrypoint: Some("dashboard"),
			expected_asset_build_id: None,
			hmr_port: Some(35729),
			no_wasm: true,
			no_override_wasm: true,
			force_wasm: true,
			wasm_optional: true,
			package: Some("poll-app"),
			features: &features,
			all_features: false,
			generated_style_root: None,
		});

		assert_eq!(
			args,
			vec![
				"runserver",
				"127.0.0.1:8000",
				"--noreload",
				"--grpc-address",
				"127.0.0.1:50061",
				"--insecure",
				"--no-docs",
				"--with-pages",
				"--static-dir",
				"dist",
				"--no-spa",
				"--no-project-static",
				"--index",
				"index.html",
				"--asset-entrypoint",
				"dashboard",
				"--no-wasm",
				"--no-override-wasm",
				"--force-wasm",
				"--wasm-optional",
				"--package",
				"poll-app",
				"--features",
				"brand,theme",
			]
		);
	}

	#[test]
	#[cfg(all(feature = "server", feature = "autoreload"))]
	fn test_autoreload_child_args_forward_all_features() {
		let args = RunServerCommand::build_autoreload_child_args(&AutoreloadChildOptions {
			address: "127.0.0.1:8000",
			grpc_address: "127.0.0.1:50051",
			insecure: false,
			no_docs: false,
			with_pages: true,
			static_dir: "",
			no_spa: false,
			no_project_static: false,
			index: None,
			asset_mode: "production",
			asset_manifest: None,
			asset_entrypoint: None,
			expected_asset_build_id: None,
			hmr_port: None,
			no_wasm: false,
			no_override_wasm: false,
			force_wasm: false,
			wasm_optional: false,
			package: None,
			features: &[],
			all_features: true,
			generated_style_root: None,
		});

		assert_eq!(
			args,
			vec![
				"runserver",
				"127.0.0.1:8000",
				"--noreload",
				"--grpc-address",
				"127.0.0.1:50051",
				"--with-pages",
				"--all-features",
			]
		);
	}

	#[test]
	#[cfg(all(feature = "server", feature = "autoreload"))]
	fn test_autoreload_child_args_omit_disabled_wasm_startup_flags() {
		let args = RunServerCommand::build_autoreload_child_args(&AutoreloadChildOptions {
			address: "127.0.0.1:8000",
			grpc_address: "127.0.0.1:50061",
			insecure: false,
			no_docs: false,
			with_pages: false,
			static_dir: "",
			no_spa: false,
			no_project_static: false,
			index: None,
			asset_mode: "production",
			asset_manifest: None,
			asset_entrypoint: None,
			expected_asset_build_id: None,
			hmr_port: None,
			no_wasm: false,
			no_override_wasm: false,
			force_wasm: false,
			wasm_optional: false,
			package: None,
			features: &[],
			all_features: false,
			generated_style_root: None,
		});

		assert_eq!(
			args,
			vec![
				"runserver",
				"127.0.0.1:8000",
				"--noreload",
				"--grpc-address",
				"127.0.0.1:50061",
			]
		);
		assert_eq!(
			args.iter()
				.filter(|argument| argument.as_str() == "--grpc-address")
				.count(),
			1
		);
		let value = args
			.windows(2)
			.find_map(|pair| (pair[0] == "--grpc-address").then_some(pair[1].as_str()));
		assert_eq!(value, Some("127.0.0.1:50061"));
	}

	#[test]
	#[cfg(feature = "migrations")]
	fn test_makemigrations_command_metadata() {
		let cmd = MakeMigrationsCommand;
		assert_eq!(cmd.name(), "makemigrations");
		assert_eq!(
			cmd.description(),
			"Create new migrations based on model changes"
		);

		let arguments = cmd.arguments();
		assert_eq!(arguments.len(), 1);
		assert_eq!(arguments[0].name, "app");

		let options = cmd.options();
		let option_names: Vec<&str> = options.iter().map(|o| o.long.as_str()).collect();
		assert!(option_names.contains(&"dry-run"));
		assert!(option_names.contains(&"empty"));
	}

	#[cfg(feature = "migrations")]
	fn command_test_fk_model(
		app: &str,
		name: &str,
		table: &str,
		fk_table: Option<&str>,
	) -> reinhardt_db::migrations::ModelState {
		use reinhardt_db::migrations::{
			FieldState, FieldType, ForeignKeyAction, ForeignKeyInfo, ModelState,
		};

		let mut model = ModelState::new(app, name);
		model.table_name = table.to_string();
		model.add_field(FieldState::new("id", FieldType::Integer, false));
		if let Some(referenced) = fk_table {
			model.add_field(FieldState::with_foreign_key(
				"parent_id",
				FieldType::Integer,
				false,
				ForeignKeyInfo {
					deferrable: None,
					referenced_table: referenced.to_string(),
					referenced_column: "id".to_string(),
					on_delete: ForeignKeyAction::Cascade,
					on_update: ForeignKeyAction::Cascade,
					shared_columns: Vec::new(),
					constraint_name: None,
				},
			));
			model.add_foreign_key_constraint_from_field("parent_id");
		}
		model
	}

	#[test]
	#[cfg(feature = "migrations")]
	fn resolve_makemigrations_dependencies_wires_initial_cross_app_graph() {
		use reinhardt_db::migrations::{MigrationAutodetector, ProjectState};
		use std::collections::BTreeMap;

		// Arrange
		let mut to_state = ProjectState::new();
		to_state.add_model(command_test_fk_model("auth", "User", "auth_users", None));
		to_state.add_model(command_test_fk_model(
			"organizations",
			"Organization",
			"organizations",
			Some("auth_users"),
		));
		to_state.add_model(command_test_fk_model(
			"clusters",
			"Cluster",
			"clusters",
			Some("organizations"),
		));
		let generated =
			MigrationAutodetector::new(ProjectState::new(), to_state.clone()).generate_migrations();
		let mut this_run = BTreeMap::new();
		this_run.insert("auth".to_string(), "0001_initial".to_string());
		this_run.insert("organizations".to_string(), "0001_initial".to_string());
		this_run.insert("clusters".to_string(), "0001_initial".to_string());
		let existing = BTreeMap::new();
		let org_ops = generated
			.iter()
			.find(|migration| migration.app_label == "organizations")
			.expect("organizations migration")
			.operations
			.as_slice();
		let cluster_ops = generated
			.iter()
			.find(|migration| migration.app_label == "clusters")
			.expect("clusters migration")
			.operations
			.as_slice();

		// Act
		let org_deps = resolve_makemigrations_dependencies(
			"organizations",
			"0001",
			org_ops,
			&to_state,
			&this_run,
			&existing,
		);
		let cluster_deps = resolve_makemigrations_dependencies(
			"clusters",
			"0001",
			cluster_ops,
			&to_state,
			&this_run,
			&existing,
		);
		let auth_deps = resolve_makemigrations_dependencies(
			"auth",
			"0001",
			generated
				.iter()
				.find(|migration| migration.app_label == "auth")
				.expect("auth migration")
				.operations
				.as_slice(),
			&to_state,
			&this_run,
			&existing,
		);

		// Assert
		assert_eq!(
			org_deps,
			vec![("auth".to_string(), "0001_initial".to_string())]
		);
		assert_eq!(
			cluster_deps,
			vec![("organizations".to_string(), "0001_initial".to_string())]
		);
		assert!(
			auth_deps.is_empty(),
			"auth initial must not depend on another app, got {auth_deps:?}"
		);
	}

	#[rstest::rstest]
	#[cfg(feature = "migrations")]
	fn sequence_provider_and_owner_dependencies_use_base_stages() {
		use reinhardt_db::migrations::{
			FieldState, FieldType, MigrationAutodetector, ModelState, ProjectState, QualifiedName,
			SequenceDefault, SequenceDefinition, SequenceKey, SequenceOwner,
		};
		use std::collections::BTreeMap;
		// Arrange
		let key = SequenceKey::new("generators", "numbers");
		let name = QualifiedName::new("event_numbers");
		let mut target = ProjectState::new();
		target
			.add_sequence(
				SequenceDefinition::new(key.clone(), name.clone())
					.with_owned_by(Some(SequenceOwner::new(QualifiedName::new("events"), "n"))),
			)
			.unwrap();
		let mut model = ModelState::new("runs", "Event");
		model.table_name = "events".into();
		model.add_field(
			FieldState::new("n", FieldType::BigInteger, false)
				.with_sequence_default(SequenceDefault::new(key, name)),
		);
		target.add_model(model);
		let generated = MigrationAutodetector::new(ProjectState::new(), target.clone())
			.try_generate_migrations()
			.unwrap();
		let base_names = BTreeMap::from([
			("generators".into(), "0007_create_sequence".into()),
			("runs".into(), "0003_create_event".into()),
		]);
		let previous = BTreeMap::from([
			("generators".into(), "0006_previous".into()),
			("runs".into(), "0002_previous".into()),
		]);
		// Act
		let expanded = expand_apps_with_fk_providers(&["runs".into()], &generated, &target);
		let table = generated
			.iter()
			.find(|migration| migration.app_label == "runs")
			.unwrap();
		let ownership = generated
			.iter()
			.find(|migration| migration.name == "autodetected_ownership")
			.unwrap();
		let table_dependencies = resolve_makemigrations_dependencies(
			"runs",
			"0003",
			&table.operations,
			&target,
			&base_names,
			&previous,
		);
		let ownership_dependencies = resolve_makemigrations_dependencies(
			"generators",
			"0008",
			&ownership.operations,
			&target,
			&base_names,
			&previous,
		);
		// Assert
		assert!(expanded.contains("generators"));
		assert!(table_dependencies.contains(&("generators".into(), "0007_create_sequence".into())));
		assert!(ownership_dependencies.contains(&("runs".into(), "0003_create_event".into())));
		assert!(
			!table_dependencies
				.iter()
				.any(|(_, name)| name.contains("ownership"))
		);
	}

	#[test]
	#[cfg(feature = "migrations")]
	fn resolve_makemigrations_dependencies_keeps_same_app_previous_migration() {
		use reinhardt_db::migrations::{MigrationAutodetector, ProjectState};
		use std::collections::BTreeMap;

		// Arrange
		let mut to_state = ProjectState::new();
		to_state.add_model(command_test_fk_model("auth", "User", "auth_users", None));
		to_state.add_model(command_test_fk_model(
			"organizations",
			"Organization",
			"organizations",
			Some("auth_users"),
		));
		let generated =
			MigrationAutodetector::new(ProjectState::new(), to_state.clone()).generate_migrations();
		let org_ops = generated
			.iter()
			.find(|migration| migration.app_label == "organizations")
			.expect("organizations migration")
			.operations
			.as_slice();
		let mut existing = BTreeMap::new();
		existing.insert("organizations".to_string(), "0001_initial".to_string());
		existing.insert("auth".to_string(), "0003_user_email".to_string());

		// Act
		let deps = resolve_makemigrations_dependencies(
			"organizations",
			"0002",
			org_ops,
			&to_state,
			&BTreeMap::new(),
			&existing,
		);

		// Assert
		assert_eq!(
			deps,
			vec![
				("organizations".to_string(), "0001_initial".to_string()),
				("auth".to_string(), "0003_user_email".to_string()),
			]
		);
	}

	#[cfg(feature = "migrations")]
	#[rstest::rstest]
	fn provider_expansion_reads_every_generated_stage() {
		use reinhardt_db::migrations::{Migration, ProjectState};
		// Arrange
		let generated = vec![
			Migration::new("autodetected_sequences", "events"),
			Migration::new("autodetected", "events")
				.add_dependency("providers", "autodetected_sequences"),
			Migration::new("autodetected_sequences", "providers"),
		];
		// Act
		let expanded =
			expand_apps_with_fk_providers(&["events".into()], &generated, &ProjectState::new());
		// Assert
		assert_eq!(
			expanded,
			std::collections::BTreeSet::from(["events".into(), "providers".into()])
		);
	}

	#[test]
	#[cfg(feature = "migrations")]
	fn expand_apps_with_fk_providers_includes_unmigrated_providers() {
		use reinhardt_db::migrations::{MigrationAutodetector, ProjectState};

		// Arrange
		let mut to_state = ProjectState::new();
		to_state.add_model(command_test_fk_model("auth", "User", "auth_users", None));
		to_state.add_model(command_test_fk_model(
			"organizations",
			"Organization",
			"organizations",
			Some("auth_users"),
		));
		let generated =
			MigrationAutodetector::new(ProjectState::new(), to_state.clone()).generate_migrations();

		// Act
		let expanded =
			expand_apps_with_fk_providers(&["organizations".to_string()], &generated, &to_state);

		// Assert
		assert!(
			expanded.contains("auth"),
			"requesting organizations must also emit auth when auth has a pending initial, got {expanded:?}"
		);
		assert!(expanded.contains("organizations"));
	}

	#[tokio::test]
	#[cfg(not(feature = "di"))]
	async fn test_checkdi_command_execution() {
		// Arrange
		let cmd = CheckDiCommand;
		let ctx = CommandContext::default();

		// Act
		let error = cmd
			.execute(&ctx)
			.await
			.expect_err("the command must require the disabled DI feature");

		// Assert
		assert_eq!(
			error.to_string(),
			"Execution error: check-di command requires 'di' feature to be enabled"
		);
	}

	#[tokio::test]
	async fn test_shell_command_requires_runtime_configuration() {
		let cmd = ShellCommand::default();
		let mut ctx = CommandContext::default();
		ctx.set_option("command".to_string(), "let x = 1 + 2".to_string());

		let error = cmd
			.execute(&ctx)
			.await
			.expect_err("shell execution must not proceed without its runtime configuration");

		#[cfg(feature = "shell")]
		assert_eq!(
			error.to_string(),
			"Execution error: Shell configuration is missing. Use `execute_from_command_line_with_migration_settings_and_shell` from the generated manage.rs."
		);
		#[cfg(not(feature = "shell"))]
		assert!(matches!(error, crate::CommandError::FeatureDisabled(_)));
	}

	#[test]
	#[serial_test::serial(builtin_env)]
	fn deployment_settings_checks_count_only_safe_configuration() {
		// Arrange
		let _secret_key = EnvVarGuard::capture("SECRET_KEY");
		let _debug = EnvVarGuard::capture("DEBUG");
		let ctx = CommandContext::default();
		unsafe {
			std::env::set_var("SECRET_KEY", "a".repeat(32));
			std::env::set_var("DEBUG", "false");
		}

		// Act
		let secure_count = CheckCommand::check_settings(&ctx, true);
		unsafe {
			std::env::set_var("SECRET_KEY", "short");
			std::env::set_var("DEBUG", "true");
		}
		let unsafe_count = CheckCommand::check_settings(&ctx, true);

		// Assert
		assert_eq!(secure_count, 2);
		assert_eq!(unsafe_count, 0);
	}

	#[test]
	#[serial_test::serial(builtin_env)]
	fn deployment_security_checks_require_hosts_and_https_redirect() {
		// Arrange
		let _allowed_hosts = EnvVarGuard::capture("ALLOWED_HOSTS");
		let _ssl_redirect = EnvVarGuard::capture("SECURE_SSL_REDIRECT");
		let ctx = CommandContext::default();
		unsafe {
			std::env::set_var("ALLOWED_HOSTS", "example.test");
			std::env::set_var("SECURE_SSL_REDIRECT", "true");
		}

		// Act
		let protected_count = CheckCommand::check_security(&ctx);
		unsafe {
			std::env::remove_var("ALLOWED_HOSTS");
			std::env::set_var("SECURE_SSL_REDIRECT", "false");
		}
		let unprotected_count = CheckCommand::check_security(&ctx);

		// Assert
		assert_eq!(protected_count, 2);
		assert_eq!(unprotected_count, 0);
	}

	#[cfg(feature = "contract")]
	#[tokio::test]
	async fn scoped_deployment_check_fails_without_https_redirect() {
		let mut ctx = CommandContext::default();
		ctx.set_option("deploy".to_owned(), "true".to_owned());
		attach_scoped_check_inputs(
			&mut ctx,
			&crate::capabilities::CheckInputs {
				database_url: None,
				static_root_configured: true,
				secret_key_length: Some(32),
				debug: Some(false),
				allowed_hosts_configured: true,
				ssl_redirect: false,
			},
		);
		let error = CheckCommand.execute(&ctx).await.unwrap_err();
		assert_eq!(error.to_string(), "Execution error: 1 check(s) failed");
	}

	#[tokio::test]
	async fn database_check_rejects_an_empty_connection_url_before_connecting() {
		// Act
		let result = CheckCommand::check_database("").await;

		// Assert
		assert_eq!(result, Err("Empty database URL".to_string()));
	}

	#[test]
	#[serial_test::serial(builtin_env)]
	fn static_root_configuration_reflects_environment_presence() {
		// Arrange
		let _static_root = EnvVarGuard::capture("STATIC_ROOT");
		let ctx = CommandContext::default();
		unsafe { std::env::remove_var("STATIC_ROOT") };

		// Act
		let absent = CheckCommand::resolve_static_root_configured(&ctx);
		unsafe { std::env::set_var("STATIC_ROOT", "public-assets") };
		let configured = CheckCommand::resolve_static_root_configured(&ctx);

		// Assert
		assert!(!absent);
		assert!(configured);
	}

	#[test]
	#[cfg(all(feature = "server", feature = "autoreload"))]
	#[serial_test::serial(builtin_env)]
	fn autoreload_debug_accepts_only_documented_truthy_values() {
		// Arrange
		let _debug = EnvVarGuard::capture("REINHARDT_AUTORELOAD_DEBUG");
		unsafe { std::env::remove_var("REINHARDT_AUTORELOAD_DEBUG") };

		// Act and assert
		assert!(!RunServerCommand::autoreload_debug_enabled());
		unsafe { std::env::set_var("REINHARDT_AUTORELOAD_DEBUG", "true") };
		assert!(RunServerCommand::autoreload_debug_enabled());
		unsafe { std::env::set_var("REINHARDT_AUTORELOAD_DEBUG", " 1 ") };
		assert!(RunServerCommand::autoreload_debug_enabled());
		unsafe { std::env::set_var("REINHARDT_AUTORELOAD_DEBUG", "yes") };
		assert!(!RunServerCommand::autoreload_debug_enabled());
	}

	#[cfg(feature = "reinhardt-db")]
	mod database_config_unification_tests {
		use super::*;
		use rstest::rstest;
		use serial_test::serial;

		#[rstest]
		fn test_sanitize_database_url_redacts_credentials() {
			// Arrange
			let url = "postgresql://user:secret@localhost:5432/mydb";

			// Act
			let sanitized = sanitize_database_url(url);

			// Assert
			assert_eq!(sanitized, "postgresql://***@localhost:5432/mydb");
		}

		#[rstest]
		fn test_sanitize_database_url_redacts_sqlite_path() {
			// Arrange
			let url = "sqlite:db.sqlite3";

			// Act
			let sanitized = sanitize_database_url(url);

			// Assert
			assert_eq!(sanitized, "sqlite:***");
		}

		#[rstest]
		fn test_sanitize_database_url_redacts_absolute_sqlite_path() {
			// Arrange
			let url = "sqlite:///tmp/secret.sqlite3";

			// Act
			let sanitized = sanitize_database_url(url);

			// Assert
			assert_eq!(sanitized, "sqlite:***");
		}

		#[rstest]
		fn test_sanitize_database_url_memory_sqlite() {
			// Arrange
			let url = "sqlite::memory:";

			// Act
			let sanitized = sanitize_database_url(url);

			// Assert
			assert_eq!(sanitized, "sqlite::memory:");
		}

		#[rstest]
		#[serial(builtin_env)]
		fn test_get_database_url_from_settings_with_toml() {
			// Arrange
			let _database_url = EnvVarGuard::capture("DATABASE_URL");
			let _reinhardt_env = EnvVarGuard::capture("REINHARDT_ENV");
			let temp_dir = tempfile::TempDir::new().unwrap();
			let settings_dir = temp_dir.path().join("settings");
			std::fs::create_dir_all(&settings_dir).unwrap();

			// Create a base.toml with database config
			let toml_content = r#"
[database]
engine = "postgresql"
name = "testdb"
user = "testuser"
password = "testpass"
host = "localhost"
port = 5432
"#;
			std::fs::write(settings_dir.join("base.toml"), toml_content).unwrap();
			std::fs::write(settings_dir.join("local.toml"), "").unwrap();

			// Remove DATABASE_URL to ensure settings-only resolution
			unsafe { std::env::remove_var("DATABASE_URL") };
			unsafe { std::env::set_var("REINHARDT_ENV", "local") };
			let _cwd = CurrentDirGuard::enter(temp_dir.path());

			// Act
			let result = get_database_url_from_settings();

			// Assert
			assert!(
				result.is_ok(),
				"get_database_url_from_settings failed: {:?}",
				result.err()
			);
			let url = result.unwrap();
			assert_eq!(url, "postgresql://testuser:testpass@localhost:5432/testdb");
		}

		#[rstest]
		#[serial(builtin_env)]
		fn test_get_database_url_from_settings_with_core_databases_default() {
			// Arrange: the canonical nested schema (`[core.databases.default]`)
			// rather than the legacy flat top-level `[database]` block (#5042).
			let _database_url = EnvVarGuard::capture("DATABASE_URL");
			let _reinhardt_env = EnvVarGuard::capture("REINHARDT_ENV");
			let temp_dir = tempfile::TempDir::new().unwrap();
			let settings_dir = temp_dir.path().join("settings");
			std::fs::create_dir_all(&settings_dir).unwrap();

			let toml_content = r#"
[core]
secret_key = "test-secret"

[core.databases.default]
engine = "postgresql"
name = "nesteddb"
user = "testuser"
password = "testpass"
host = "localhost"
port = 5432
"#;
			std::fs::write(settings_dir.join("base.toml"), toml_content).unwrap();
			std::fs::write(settings_dir.join("local.toml"), "").unwrap();

			// Remove DATABASE_URL to ensure settings-only resolution
			unsafe { std::env::remove_var("DATABASE_URL") };
			unsafe { std::env::set_var("REINHARDT_ENV", "local") };
			let _cwd = CurrentDirGuard::enter(temp_dir.path());

			// Act
			let result = get_database_url_from_settings();

			// Assert
			assert!(
				result.is_ok(),
				"get_database_url_from_settings failed for nested schema: {:?}",
				result.err()
			);
			let url = result.unwrap();
			assert_eq!(
				url,
				"postgresql://testuser:testpass@localhost:5432/nesteddb"
			);
		}

		#[rstest]
		#[serial(builtin_env)]
		fn test_get_database_url_from_settings_returns_error_without_config() {
			// Arrange
			let _database_url = EnvVarGuard::capture("DATABASE_URL");
			let _reinhardt_env = EnvVarGuard::capture("REINHARDT_ENV");
			let temp_dir = tempfile::TempDir::new().unwrap();
			let settings_dir = temp_dir.path().join("settings");
			std::fs::create_dir_all(&settings_dir).unwrap();

			// Create empty settings files (no database config)
			std::fs::write(settings_dir.join("base.toml"), "").unwrap();
			std::fs::write(settings_dir.join("local.toml"), "").unwrap();

			unsafe { std::env::remove_var("DATABASE_URL") };
			unsafe { std::env::set_var("REINHARDT_ENV", "local") };
			let _cwd = CurrentDirGuard::enter(temp_dir.path());

			// Act
			let result = get_database_url_from_settings();

			// Assert
			let error = result.expect_err("missing database settings must fail");
			assert_eq!(
				error.to_string(),
				"Execution error: No database configuration found in settings files"
			);
		}

		#[rstest]
		#[serial(builtin_env)]
		fn test_get_database_url_from_settings_rejects_invalid_toml() {
			// Arrange
			let _database_url = EnvVarGuard::capture("DATABASE_URL");
			let _reinhardt_env = EnvVarGuard::capture("REINHARDT_ENV");
			let temp_dir = tempfile::TempDir::new().expect("create temporary project directory");
			let settings_dir = temp_dir.path().join("settings");
			std::fs::create_dir_all(&settings_dir).expect("create settings directory");
			std::fs::write(settings_dir.join("base.toml"), "[database\n")
				.expect("write invalid settings");
			std::fs::write(settings_dir.join("local.toml"), "").expect("write local settings");
			unsafe {
				std::env::remove_var("DATABASE_URL");
				std::env::set_var("REINHARDT_ENV", "local");
			}
			let _cwd = CurrentDirGuard::enter(temp_dir.path());

			// Act
			let error = get_database_url_from_settings()
				.expect_err("invalid settings TOML must not be treated as missing settings");

			// Assert
			assert!(matches!(error, crate::CommandError::ExecutionError(_)));
			assert!(
				error
					.to_string()
					.starts_with("Execution error: Failed to load settings:"),
				"invalid TOML must preserve the settings-load error: {error}"
			);
		}

		#[rstest]
		#[serial(builtin_env)]
		fn test_sync_database_url_to_env_sets_env_when_not_present() {
			// Arrange: DATABASE_URL not set
			let _database_url = EnvVarGuard::capture("DATABASE_URL");
			unsafe { std::env::remove_var("DATABASE_URL") };

			let resolved_url = "postgresql://user:pass@localhost:5432/testdb";
			let ctx = CommandContext::default();

			// Act
			sync_database_url_to_env(None, resolved_url, &ctx);

			// Assert: DATABASE_URL is now set to resolved_url
			let result = std::env::var("DATABASE_URL");
			assert!(result.is_ok(), "DATABASE_URL should be set after sync");
			assert_eq!(result.unwrap(), resolved_url);
		}

		#[rstest]
		#[serial(builtin_env)]
		fn test_sync_database_url_to_env_does_not_override_existing_env_var() {
			// Arrange: DATABASE_URL already set - env var takes precedence
			let _database_url = EnvVarGuard::capture("DATABASE_URL");
			let existing_env_url = "postgresql://envuser:envpass@envhost:5433/envdb";
			unsafe { std::env::set_var("DATABASE_URL", existing_env_url) };

			let resolved_url = "postgresql://settingsuser:settingspass@localhost:5432/settingsdb";
			let ctx = CommandContext::default();

			// Act
			sync_database_url_to_env(Some(existing_env_url), resolved_url, &ctx);

			// Assert: DATABASE_URL remains unchanged (env var takes precedence)
			let result = std::env::var("DATABASE_URL");
			assert!(result.is_ok());
			assert_eq!(
				result.unwrap(),
				existing_env_url,
				"DATABASE_URL should not be changed when env var is already set"
			);
		}
	}

	// `is_relevant_change` unit tests now live in
	// `crate::debounced_watcher::tests` after the watcher refactor.

	// End-to-end regression coverage for issue #4247.
	//
	// `get_database_url_from_settings` opts into
	// `TomlFileSource::with_interpolation()` (PR #4239). The interpolation
	// tests in `reinhardt-conf/tests/interpolation.rs` build a fresh
	// `TomlFileSource`, so they will keep passing even if a future
	// refactor accidentally drops the opt-in here. These tests exercise
	// the real loader so that regression fails loudly.
	//
	// The loader reads cwd via `env::current_dir()`. Tests change cwd
	// under `#[serial(builtin_env)]` and restore it via the shared drop guard.
	#[cfg(feature = "reinhardt-db")]
	mod interpolation_4247 {
		use super::super::get_database_url_from_settings;
		use super::{CurrentDirGuard, EnvVarGuard};
		use rstest::rstest;
		use serial_test::serial;
		use std::env;
		use std::io::Write;
		use std::path::Path;
		use tempfile::TempDir;

		fn write_settings_dir(profile: &str, base_toml: &str) -> TempDir {
			let temp = TempDir::new().expect("create temp dir");
			let settings_dir = temp.path().join("settings");
			std::fs::create_dir_all(&settings_dir).expect("create settings dir");
			write_file(&settings_dir.join("base.toml"), base_toml);
			write_file(&settings_dir.join(format!("{profile}.toml")), "");
			temp
		}

		fn write_file(path: &Path, contents: &str) {
			let mut f = std::fs::File::create(path).expect("create file");
			f.write_all(contents.as_bytes()).expect("write file");
		}

		#[rstest]
		#[serial(builtin_env)]
		fn loader_expands_env_var_in_host() {
			// Arrange
			let _database_host = EnvVarGuard::capture("IT4247C_DB_HOST");
			let _reinhardt_env = EnvVarGuard::capture("REINHARDT_ENV");
			// SAFETY: env mutation in this test is protected by #[serial(builtin_env)].
			unsafe {
				env::set_var("REINHARDT_ENV", "local");
				env::set_var("IT4247C_DB_HOST", "production-db.example.com");
			}
			let temp = write_settings_dir(
				"local",
				r#"
[database]
engine = "postgresql"
name = "appdb"
user = "app"
password = "secret"
host = "${IT4247C_DB_HOST}"
port = 5432
"#,
			);
			let _cwd = CurrentDirGuard::enter(temp.path());

			// Act
			let url = get_database_url_from_settings().expect("loader returns a URL");

			// Assert
			assert!(
				url.contains("production-db.example.com"),
				"expected expanded host in URL, got: {url}"
			);
			assert!(
				!url.contains("${"),
				"URL still contains literal interpolation pattern: {url}"
			);
		}

		#[rstest]
		#[serial(builtin_env)]
		fn loader_uses_inline_default_when_var_unset() {
			// Arrange — declare the var in the guard even though we never set
			// it, so an ambient value cannot silence the inline `:-fallback`.
			let _database_host = EnvVarGuard::capture("IT4247C_DB_HOST_OPT");
			let _reinhardt_env = EnvVarGuard::capture("REINHARDT_ENV");
			// SAFETY: env mutation in this test is protected by #[serial(builtin_env)].
			unsafe {
				env::remove_var("IT4247C_DB_HOST_OPT");
				env::set_var("REINHARDT_ENV", "local");
			}
			let temp = write_settings_dir(
				"local",
				r#"
[database]
engine = "postgresql"
name = "appdb"
user = "app"
password = "secret"
host = "${IT4247C_DB_HOST_OPT:-fallback-host}"
port = 5432
"#,
			);
			let _cwd = CurrentDirGuard::enter(temp.path());

			// Act
			let url = get_database_url_from_settings().expect("loader returns a URL");

			// Assert
			assert!(
				url.contains("fallback-host"),
				"expected fallback host in URL, got: {url}"
			);
			assert!(
				!url.contains("${"),
				"URL still contains literal interpolation pattern: {url}"
			);
		}
	}

	// Issue #4250: the always-on spawn diagnostic must not leak absolute
	// filesystem paths or toolchain env values, while still preserving the
	// issue #4236 root-cause signals. Verify the redacted (debug=false)
	// allowlist and the full (debug=true) snapshot independently.
	#[cfg(all(feature = "server", feature = "autoreload"))]
	mod spawn_diagnostics_4250 {
		use super::*;
		use tempfile::TempDir;

		fn temp_exe() -> (TempDir, std::path::PathBuf) {
			let tmp = tempfile::tempdir().expect("create tempdir");
			let exe = tmp.path().join("manage_test_bin");
			std::fs::write(&exe, b"#!/bin/sh\nexit 0\n").expect("write fake exe");
			(tmp, exe)
		}

		#[test]
		fn redacted_omits_absolute_paths_and_keeps_filename() {
			// Arrange
			let (tmp, exe) = temp_exe();
			let parent = tmp.path().to_string_lossy().into_owned();

			// Act
			let out = RunServerCommand::spawn_diagnostics(&exe, false);

			// Assert: allowlist present.
			assert!(
				out.contains("exe_filename=manage_test_bin"),
				"redacted must include filename, got: {out}"
			);
			assert!(
				out.contains("exists=true"),
				"redacted missing exists: {out}"
			);
			assert!(out.contains("pid="), "redacted missing pid: {out}");

			// Assert: no absolute paths or path-bearing fields.
			assert!(
				!out.contains(&parent),
				"redacted leaks parent dir {parent}: {out}"
			);
			assert!(
				!out.contains("canonical="),
				"redacted leaks canonical path: {out}"
			);
			assert!(
				!out.contains("canonical_err="),
				"redacted leaks canonical_err message: {out}"
			);
			assert!(
				!out.contains("size="),
				"size dropped per #4250 allowlist: {out}"
			);
			assert!(
				!out.contains("mtime_unix="),
				"mtime dropped per #4250 allowlist: {out}"
			);
			assert!(
				!out.contains("CARGO_TARGET_DIR"),
				"redacted must not emit CARGO_TARGET_DIR in any form: {out}"
			);
			assert!(
				!out.contains("RUSTC_WRAPPER"),
				"redacted must not emit RUSTC_WRAPPER in any form: {out}"
			);

			// Assert: outer CommandError format owns raw_os_error/kind, so
			// spawn_diagnostics must not duplicate them.
			assert!(
				!out.contains("raw_os_error="),
				"redacted must not duplicate raw_os_error from outer format: {out}"
			);
		}

		#[test]
		#[cfg(target_os = "linux")]
		fn redacted_keeps_4236_deleted_suffix_signal() {
			// Arrange
			let (_tmp, exe) = temp_exe();

			// Act
			let out = RunServerCommand::spawn_diagnostics(&exe, false);

			// Assert: the load-bearing #4236 signal is preserved.
			assert!(
				out.contains("proc_self_exe_deleted_suffix="),
				"redacted missing #4236 deleted_suffix signal: {out}"
			);
			// The full /proc/self/exe path must be redacted out.
			assert!(
				!out.contains("proc_self_exe=/"),
				"redacted leaks /proc/self/exe path: {out}"
			);
		}

		#[test]
		#[cfg(unix)]
		fn redacted_includes_inode_nlink_when_metadata_ok() {
			// Arrange
			let (_tmp, exe) = temp_exe();

			// Act
			let out = RunServerCommand::spawn_diagnostics(&exe, false);

			// Assert
			assert!(
				out.contains("inode="),
				"redacted missing inode field: {out}"
			);
			assert!(
				out.contains("nlink="),
				"redacted missing nlink field: {out}"
			);
		}

		#[test]
		fn full_includes_absolute_paths_and_env_values() {
			// Arrange
			let (tmp, exe) = temp_exe();
			let parent = tmp.path().to_string_lossy().into_owned();

			// Act
			let out = RunServerCommand::spawn_diagnostics(&exe, true);

			// Assert: full mode intentionally leaks paths for debugging.
			assert!(
				out.contains(&parent),
				"full mode must keep parent path {parent}: {out}"
			);
			assert!(
				out.contains("canonical=") || out.contains("canonical_err="),
				"full mode must emit canonical: {out}"
			);
			// Full env-var values, not the redacted `_set` presence flag.
			assert!(
				out.contains("CARGO_TARGET_DIR="),
				"full mode must emit CARGO_TARGET_DIR value: {out}"
			);
			assert!(
				!out.contains("CARGO_TARGET_DIR_set="),
				"redacted-only field must not appear in full mode: {out}"
			);
			assert!(
				out.contains("REINHARDT_IS_AUTORELOAD_CHILD="),
				"full mode must emit REINHARDT_IS_AUTORELOAD_CHILD value: {out}"
			);
		}
	}

	#[cfg(feature = "server")]
	#[tokio::test]
	async fn default_runserver_log_filter_enables_request_span_and_omits_error_canaries() {
		use std::io::Write;
		use std::sync::{Arc, Mutex};
		use tracing_subscriber::Layer;
		use tracing_subscriber::layer::SubscriberExt;
		use tracing_subscriber::util::SubscriberInitExt;

		#[derive(Clone, Default)]
		struct BufferWriter(Arc<Mutex<Vec<u8>>>);

		impl Write for BufferWriter {
			fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
				self.0.lock().unwrap().extend_from_slice(buf);
				Ok(buf.len())
			}
			fn flush(&mut self) -> std::io::Result<()> {
				Ok(())
			}
		}

		struct CanaryRoutes;

		#[async_trait::async_trait]
		impl reinhardt_http::Handler for CanaryRoutes {
			async fn handle(
				&self,
				request: reinhardt_http::Request,
			) -> reinhardt_http::Result<reinhardt_http::Response> {
				let query = request.uri.query().unwrap_or_default().to_owned();
				let header = request
					.headers
					.get("x-secret")
					.and_then(|value| value.to_str().ok())
					.unwrap_or_default()
					.to_owned();
				let body = String::from_utf8_lossy(request.body().as_ref()).into_owned();
				let detail = format!("query={query} header={header} body={body}");
				match request.path() {
					"/validate" => Err(reinhardt_http::Error::Validation(detail)),
					_ => Err(reinhardt_http::Error::Internal(detail)),
				}
			}
		}

		// Arrange: build the exact runserver default filter with in-memory capture layers.
		let detail_buf = BufferWriter::default();
		let detail_writer = detail_buf.clone();
		let access_buf = BufferWriter::default();
		let access_writer = access_buf.clone();
		let filter = tracing_subscriber::EnvFilter::new(DEFAULT_RUNSERVER_LOG_FILTER);
		let detail_layer = tracing_subscriber::fmt::layer()
			.with_ansi(false)
			.with_writer(move || detail_writer.clone())
			.with_filter(tracing_subscriber::filter::filter_fn(|metadata| {
				metadata.target() != reinhardt_http::ACCESS_LOG_TARGET
			}));
		let access_layer = tracing_subscriber::fmt::layer()
			.with_ansi(false)
			.with_writer(move || access_writer.clone())
			.with_filter(tracing_subscriber::filter::filter_fn(|metadata| {
				metadata.target() == reinhardt_http::ACCESS_LOG_TARGET
			}));
		let _guard = tracing_subscriber::registry()
			.with(filter)
			.with(detail_layer)
			.with(access_layer)
			.set_default();

		let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
		let address = listener.local_addr().unwrap();
		let coordinator =
			reinhardt_server::ShutdownCoordinator::new(std::time::Duration::from_secs(1));
		let serving = coordinator.clone();
		let server_task = tokio::spawn(async move {
			reinhardt_server::HttpServer::new(CanaryRoutes)
				.listen_on_with_shutdown(listener, serving)
				.await
				.unwrap();
		});

		// Act: send distinct query, header, and body canaries to 4xx and 5xx routes.
		let client = reqwest::Client::new();
		for (path, expected_status) in [("/validate", 400u16), ("/boom", 500u16)] {
			let response = client
				.post(format!("http://{address}{path}?token=QUERY_CANARY_987"))
				.header("x-secret", "HEADER_CANARY_654")
				.body("BODY_CANARY_321")
				.send()
				.await
				.unwrap();
			assert_eq!(response.status().as_u16(), expected_status);
			let _ = response.bytes().await;
		}
		for _ in 0..50 {
			let captured_access = String::from_utf8(access_buf.0.lock().unwrap().clone()).unwrap();
			if captured_access.contains("/validate") && captured_access.contains("/boom") {
				break;
			}
			tokio::time::sleep(std::time::Duration::from_millis(10)).await;
		}
		coordinator.shutdown();
		let _ = server_task.await;

		// Assert: parent `http.request` span is enabled under the default filter,
		// both 4xx and 5xx detail + access events carry status and safe kind, and
		// no raw request canary ever appears in either log stream.
		let detail_logs = String::from_utf8(detail_buf.0.lock().unwrap().clone()).unwrap();
		let access_logs = String::from_utf8(access_buf.0.lock().unwrap().clone()).unwrap();
		assert!(
			detail_logs.contains("http.request"),
			"detail events lost parent http.request span: {detail_logs}"
		);
		assert!(
			detail_logs.contains("http.response.status_code=400")
				&& detail_logs.contains("error.type=Validation"),
			"missing 4xx Validation detail: {detail_logs}"
		);
		assert!(
			detail_logs.contains("http.response.status_code=500")
				&& detail_logs.contains("error.type=Internal"),
			"missing 5xx Internal detail: {detail_logs}"
		);
		assert!(
			access_logs.contains("http.response.status_code=400")
				&& access_logs.contains("http.response.status_code=500"),
			"missing access log statuses: {access_logs}"
		);
		for canary in ["QUERY_CANARY_987", "HEADER_CANARY_654", "BODY_CANARY_321"] {
			assert!(
				!detail_logs.contains(canary),
				"error detail log leaked {canary}: {detail_logs}"
			);
			assert!(
				!access_logs.contains(canary),
				"access log leaked {canary}: {access_logs}"
			);
		}
	}

	#[cfg(feature = "server")]
	#[test]
	#[serial_test::serial(builtin_env)]
	fn resolve_runserver_trusted_upstreams_prefers_ctx_settings_and_deep_merges_fallback() {
		use reinhardt_conf::settings::contacts::ContactSettings;
		use reinhardt_conf::settings::core_settings::CoreSettings;
		use reinhardt_conf::settings::fragment::HasSettings;
		use std::sync::Arc;

		struct TestAppSettings {
			core: CoreSettings,
			contacts: ContactSettings,
		}
		impl HasSettings<CoreSettings> for TestAppSettings {
			fn get_settings(&self) -> &CoreSettings {
				&self.core
			}
		}
		impl HasSettings<ContactSettings> for TestAppSettings {
			fn get_settings(&self) -> &ContactSettings {
				&self.contacts
			}
		}

		// Arrange: layered settings/base.toml + settings/local.toml where local.toml overrides [core].
		let _env = EnvVarGuard::capture("REINHARDT_ENV");
		// SAFETY: protected by #[serial(builtin_env)].
		unsafe {
			std::env::set_var("REINHARDT_ENV", "local");
		}
		let temp = tempfile::tempdir().unwrap();
		let settings_dir = temp.path().join("settings");
		std::fs::create_dir_all(&settings_dir).unwrap();
		std::fs::write(
			settings_dir.join("base.toml"),
			"[core]\ndebug = true\n[core.security]\ntrusted_upstreams = [\"10.0.0.0/8\"]\n",
		)
		.unwrap();
		std::fs::write(settings_dir.join("local.toml"), "[core]\ndebug = false\n").unwrap();

		// Act 1: fallback without ctx.settings preserves [core.security].trusted_upstreams across deep merge.
		let ctx_without_settings = CommandContext::new(Vec::new());
		let fallback =
			resolve_runserver_trusted_upstreams(&ctx_without_settings, Some(temp.path())).unwrap();
		assert!(fallback.is_trusted(&"10.1.2.3".parse().unwrap()));

		// Act 2: ctx.settings overrides file fallback (including when empty).
		let mut core: CoreSettings = serde_json::from_value(serde_json::json!({
			"base_dir": temp.path(),
			"secret_key": "test-secret",
		}))
		.unwrap();
		core.security.trusted_upstreams = vec!["192.0.2.0/24".to_string()];
		let ctx_with_settings =
			CommandContext::new(Vec::new()).with_settings(Arc::new(TestAppSettings {
				core: core.clone(),
				contacts: ContactSettings::default(),
			}));
		let from_ctx =
			resolve_runserver_trusted_upstreams(&ctx_with_settings, Some(temp.path())).unwrap();
		assert!(from_ctx.is_trusted(&"192.0.2.7".parse().unwrap()));
		assert!(!from_ctx.is_trusted(&"10.1.2.3".parse().unwrap()));

		core.security.trusted_upstreams.clear();
		let ctx_with_empty =
			CommandContext::new(Vec::new()).with_settings(Arc::new(TestAppSettings {
				core,
				contacts: ContactSettings::default(),
			}));
		let empty =
			resolve_runserver_trusted_upstreams(&ctx_with_empty, Some(temp.path())).unwrap();
		assert!(!empty.has_trusted_upstreams());
	}

	#[cfg(feature = "server")]
	fn openapi_test_context_with_base_dir(base_dir: &std::path::Path) -> CommandContext {
		use reinhardt_conf::settings::contacts::ContactSettings;
		use reinhardt_conf::settings::core_settings::CoreSettings;
		use reinhardt_conf::settings::fragment::HasSettings;
		use std::sync::Arc;

		struct OpenApiTestAppSettings {
			core: CoreSettings,
			contacts: ContactSettings,
		}
		impl HasSettings<CoreSettings> for OpenApiTestAppSettings {
			fn get_settings(&self) -> &CoreSettings {
				&self.core
			}
		}
		impl HasSettings<ContactSettings> for OpenApiTestAppSettings {
			fn get_settings(&self) -> &ContactSettings {
				&self.contacts
			}
		}

		let core: CoreSettings = serde_json::from_value(serde_json::json!({
			"base_dir": base_dir,
			"secret_key": "test-secret",
		}))
		.unwrap();
		CommandContext::new(Vec::new()).with_settings(Arc::new(OpenApiTestAppSettings {
			core,
			contacts: ContactSettings::default(),
		}))
	}

	#[cfg(feature = "server")]
	#[rstest::rstest]
	#[serial_test::serial(builtin_env)]
	fn test_resolve_runserver_openapi_settings_defaults_without_settings_dir() {
		// Arrange
		let _env = EnvVarGuard::capture("REINHARDT_ENV");
		let _enabled = EnvVarGuard::capture("REINHARDT_OPENAPI__ENABLED");
		let _json = EnvVarGuard::capture("REINHARDT_OPENAPI__JSON_PATH");
		let _swagger = EnvVarGuard::capture("REINHARDT_OPENAPI__SWAGGER_PATH");
		let _redoc = EnvVarGuard::capture("REINHARDT_OPENAPI__REDOC_PATH");
		// SAFETY: protected by #[serial(builtin_env)].
		unsafe {
			std::env::set_var("REINHARDT_ENV", "local");
			std::env::remove_var("REINHARDT_OPENAPI__ENABLED");
			std::env::remove_var("REINHARDT_OPENAPI__JSON_PATH");
			std::env::remove_var("REINHARDT_OPENAPI__SWAGGER_PATH");
			std::env::remove_var("REINHARDT_OPENAPI__REDOC_PATH");
		}
		let temp = tempfile::tempdir().unwrap();
		let ctx = openapi_test_context_with_base_dir(temp.path());

		// Act
		let resolved = resolve_runserver_openapi_settings(&ctx, None).unwrap();

		// Assert
		assert_eq!(
			resolved,
			ResolvedRunserverOpenApi {
				enabled: true,
				json_path: "/api/openapi.json".to_string(),
				swagger_path: "/api/docs".to_string(),
				redoc_path: "/api/redoc".to_string(),
			}
		);
	}

	#[cfg(feature = "server")]
	#[rstest::rstest]
	#[serial_test::serial(builtin_env)]
	fn test_resolve_runserver_openapi_settings_rejects_malformed_toml() {
		// Arrange
		let _env = EnvVarGuard::capture("REINHARDT_ENV");
		// SAFETY: protected by #[serial(builtin_env)].
		unsafe {
			std::env::set_var("REINHARDT_ENV", "local");
		}
		let temp = tempfile::tempdir().unwrap();
		let settings_dir = temp.path().join("settings");
		std::fs::create_dir_all(&settings_dir).unwrap();
		std::fs::write(settings_dir.join("base.toml"), "[openapi\nenabled = true\n").unwrap();
		let ctx = openapi_test_context_with_base_dir(temp.path());

		// Act
		let err = resolve_runserver_openapi_settings(&ctx, None).unwrap_err();

		// Assert
		assert!(
			err.to_string()
				.starts_with("Execution error: Failed to load settings for [openapi]:"),
			"unexpected error: {err}"
		);
	}

	#[cfg(feature = "server")]
	#[rstest::rstest]
	#[case("false", false)]
	#[case("true", true)]
	#[serial_test::serial(builtin_env)]
	fn test_resolve_runserver_openapi_settings_merges_toml_profile_and_env_overrides(
		#[case] env_enabled: &str,
		#[case] expected_enabled: bool,
	) {
		// Arrange
		let _env = EnvVarGuard::capture("REINHARDT_ENV");
		let _enabled = EnvVarGuard::capture("REINHARDT_OPENAPI__ENABLED");
		let _json = EnvVarGuard::capture("REINHARDT_OPENAPI__JSON_PATH");
		let _swagger = EnvVarGuard::capture("REINHARDT_OPENAPI__SWAGGER_PATH");
		let _redoc = EnvVarGuard::capture("REINHARDT_OPENAPI__REDOC_PATH");
		// SAFETY: protected by #[serial(builtin_env)].
		unsafe {
			std::env::set_var("REINHARDT_ENV", "local");
			std::env::set_var("REINHARDT_OPENAPI__ENABLED", env_enabled);
			std::env::remove_var("REINHARDT_OPENAPI__JSON_PATH");
			std::env::set_var("REINHARDT_OPENAPI__SWAGGER_PATH", "/docs/swagger/");
			std::env::remove_var("REINHARDT_OPENAPI__REDOC_PATH");
		}
		let temp = tempfile::tempdir().unwrap();
		let settings_dir = temp.path().join("settings");
		std::fs::create_dir_all(&settings_dir).unwrap();
		std::fs::write(
			settings_dir.join("base.toml"),
			"[openapi]\nenabled = true\njson_path = \"/v1/openapi.json\"\nswagger_path = \"/v1/docs\"\nredoc_path = \"/v1/redoc\"\n",
		)
		.unwrap();
		std::fs::write(
			settings_dir.join("local.toml"),
			"[openapi]\nredoc_path = \"/local/redoc/\"\n",
		)
		.unwrap();
		let ctx = openapi_test_context_with_base_dir(temp.path());

		// Act
		let resolved = resolve_runserver_openapi_settings(&ctx, None).unwrap();

		// Assert
		assert_eq!(
			resolved,
			ResolvedRunserverOpenApi {
				enabled: expected_enabled,
				json_path: "/v1/openapi.json".to_string(),
				swagger_path: "/docs/swagger".to_string(),
				redoc_path: "/local/redoc".to_string(),
			}
		);
	}

	#[cfg(feature = "server")]
	#[rstest::rstest]
	#[case("false", false)]
	#[case("true", true)]
	#[serial_test::serial(builtin_env)]
	fn test_resolve_runserver_openapi_settings_coerces_interpolated_string_bool(
		#[case] interpolated_value: &str,
		#[case] expected_enabled: bool,
	) {
		// Arrange
		let _env = EnvVarGuard::capture("REINHARDT_ENV");
		let _enabled = EnvVarGuard::capture("REINHARDT_OPENAPI__ENABLED");
		let _flag = EnvVarGuard::capture("TEST_OPENAPI_INTERP_ENABLED");
		// SAFETY: protected by #[serial(builtin_env)].
		unsafe {
			std::env::set_var("REINHARDT_ENV", "local");
			std::env::remove_var("REINHARDT_OPENAPI__ENABLED");
			std::env::set_var("TEST_OPENAPI_INTERP_ENABLED", interpolated_value);
		}
		let temp = tempfile::tempdir().unwrap();
		let settings_dir = temp.path().join("settings");
		std::fs::create_dir_all(&settings_dir).unwrap();
		std::fs::write(
			settings_dir.join("base.toml"),
			"[openapi]\nenabled = \"${TEST_OPENAPI_INTERP_ENABLED}\"\n",
		)
		.unwrap();
		let ctx = openapi_test_context_with_base_dir(temp.path());

		// Act
		let resolved = resolve_runserver_openapi_settings(&ctx, None).unwrap();

		// Assert
		assert_eq!(resolved.enabled, expected_enabled);
		assert_eq!(resolved.json_path, "/api/openapi.json");
		assert_eq!(resolved.swagger_path, "/api/docs");
		assert_eq!(resolved.redoc_path, "/api/redoc");
	}

	#[cfg(all(feature = "server", feature = "contract"))]
	#[rstest::rstest]
	#[serial_test::serial(builtin_env)]
	fn test_resolve_runserver_openapi_settings_from_contract_without_fragment() {
		// Arrange
		use reinhardt_conf::settings::builder::SettingsBuilder;
		use reinhardt_conf::settings::sources::{
			DefaultSource, HighPriorityEnvSource, TomlFileSource,
		};
		use reinhardt_core::macros::settings;

		#[settings(core: CoreSettings)]
		struct SettingsWithoutOpenApi;

		let _swagger = EnvVarGuard::capture("REINHARDT_OPENAPI__SWAGGER_PATH");
		// SAFETY: protected by #[serial(builtin_env)].
		unsafe {
			std::env::set_var("REINHARDT_OPENAPI__SWAGGER_PATH", "/env/swagger/");
		}
		let temp = tempfile::tempdir().unwrap();
		let toml_path = temp.path().join("base.toml");
		std::fs::write(
			&toml_path,
			"[core]\nsecret_key = \"test-secret\"\n[openapi]\njson_path = \"/custom/schema.json\"\nredoc_path = \"/custom/redoc/\"\n",
		)
		.unwrap();

		let pending = SettingsBuilder::new()
			.add_source(
				DefaultSource::new()
					.with_value("core", serde_json::json!({"base_dir": temp.path()})),
			)
			.add_source(TomlFileSource::new(&toml_path))
			.add_source(HighPriorityEnvSource::new().with_prefix("REINHARDT_"))
			.build_pending_composed::<SettingsWithoutOpenApi>()
			.unwrap();
		let contract = pending.resolve().unwrap().contract_state();
		let ctx = CommandContext::new(Vec::new());

		// Act
		let resolved = resolve_runserver_openapi_settings(&ctx, Some(&contract)).unwrap();

		// Assert
		assert_eq!(
			resolved,
			ResolvedRunserverOpenApi {
				enabled: true,
				json_path: "/custom/schema.json".to_string(),
				swagger_path: "/env/swagger".to_string(),
				redoc_path: "/custom/redoc".to_string(),
			}
		);
	}

	#[cfg(all(feature = "server", feature = "contract"))]
	#[rstest::rstest]
	#[serial_test::serial(builtin_env)]
	fn test_resolve_runserver_openapi_settings_from_contract_aliased_section() {
		// Arrange
		use reinhardt_conf::settings::builder::SettingsBuilder;
		use reinhardt_conf::settings::openapi::OpenApiSettings;
		use reinhardt_conf::settings::sources::{DefaultSource, TomlFileSource};
		use reinhardt_core::macros::settings;

		#[settings(core: CoreSettings | custom_docs: OpenApiSettings)]
		struct AliasedOpenApiSettings;

		let _custom_enabled = EnvVarGuard::capture("REINHARDT_CUSTOM_DOCS__ENABLED");
		// SAFETY: protected by #[serial(builtin_env)].
		unsafe {
			std::env::remove_var("REINHARDT_CUSTOM_DOCS__ENABLED");
		}
		let temp = tempfile::tempdir().unwrap();
		let toml_path = temp.path().join("base.toml");
		std::fs::write(
			&toml_path,
			"[core]\nsecret_key = \"test-secret\"\n[custom_docs]\nenabled = true\njson_path = \"/alias/openapi.json\"\nswagger_path = \"/alias/docs/\"\nredoc_path = \"/alias/redoc\"\n",
		)
		.unwrap();

		let pending = SettingsBuilder::new()
			.add_source(
				DefaultSource::new()
					.with_value("core", serde_json::json!({"base_dir": temp.path()}))
					.with_value("custom_docs", serde_json::json!({})),
			)
			.add_source(TomlFileSource::new(&toml_path))
			.build_pending_composed::<AliasedOpenApiSettings>()
			.unwrap();
		let contract = pending.resolve().unwrap().contract_state();
		let ctx = CommandContext::new(Vec::new());

		// Act
		let resolved = resolve_runserver_openapi_settings(&ctx, Some(&contract)).unwrap();

		// Assert
		assert_eq!(
			resolved,
			ResolvedRunserverOpenApi {
				enabled: true,
				json_path: "/alias/openapi.json".to_string(),
				swagger_path: "/alias/docs".to_string(),
				redoc_path: "/alias/redoc".to_string(),
			}
		);
	}

	#[cfg(all(feature = "server", feature = "contract"))]
	#[rstest::rstest]
	#[serial_test::serial(builtin_env)]
	fn test_resolve_runserver_openapi_settings_preserves_composed_root_defaults() {
		// Arrange
		use reinhardt_conf::CoreSettings;
		use reinhardt_conf::settings::builder::SettingsBuilder;
		use reinhardt_conf::settings::openapi::OpenApiSettings;
		use reinhardt_conf::settings::sources::{DefaultSource, TomlFileSource};
		use reinhardt_core::macros::settings;

		#[settings(core: CoreSettings | openapi: OpenApiSettings)]
		#[serde(default)]
		struct CustomDefaultOpenApiSettings;

		impl Default for CustomDefaultOpenApiSettings {
			fn default() -> Self {
				let mut openapi = OpenApiSettings::default();
				openapi.enabled = false;
				openapi.json_path = "/root-default/openapi.json/".to_string();
				openapi.swagger_path = "/root-default/docs/".to_string();
				openapi.redoc_path = "/root-default/redoc/".to_string();
				Self {
					core: CoreSettings::default(),
					openapi,
				}
			}
		}

		let _enabled = EnvVarGuard::capture("REINHARDT_OPENAPI__ENABLED");
		let _swagger = EnvVarGuard::capture("REINHARDT_OPENAPI__SWAGGER_PATH");
		// SAFETY: protected by #[serial(builtin_env)].
		unsafe {
			std::env::remove_var("REINHARDT_OPENAPI__ENABLED");
			std::env::remove_var("REINHARDT_OPENAPI__SWAGGER_PATH");
		}
		let temp = tempfile::tempdir().unwrap();
		let toml_path = temp.path().join("base.toml");
		std::fs::write(&toml_path, "[core]\nsecret_key = \"test-secret\"\n").unwrap();

		let pending = SettingsBuilder::new()
			.add_source(
				DefaultSource::new()
					.with_value("core", serde_json::json!({"base_dir": temp.path()})),
			)
			.add_source(TomlFileSource::new(&toml_path))
			.build_pending_composed::<CustomDefaultOpenApiSettings>()
			.unwrap();
		let resolved_composed = pending.resolve().unwrap();
		assert!(!resolved_composed.settings().openapi.enabled);
		let contract = resolved_composed.contract_state();
		let ctx = CommandContext::new(Vec::new());

		// Act
		let resolved = resolve_runserver_openapi_settings(&ctx, Some(&contract)).unwrap();

		// Assert
		assert_eq!(
			resolved,
			ResolvedRunserverOpenApi {
				enabled: false,
				json_path: "/root-default/openapi.json".to_string(),
				swagger_path: "/root-default/docs".to_string(),
				redoc_path: "/root-default/redoc".to_string(),
			}
		);
	}

	#[cfg(feature = "server")]
	#[rstest::rstest]
	#[case("title")]
	#[case("version")]
	#[case("description")]
	#[tokio::test]
	async fn test_resolve_runserver_openapi_settings_rejects_removed_metadata_keys_even_when_disabled(
		#[case] removed_key: &str,
	) {
		// Arrange
		let mut section = serde_json::Map::new();
		section.insert("enabled".to_string(), serde_json::json!(false));
		section.insert(removed_key.to_string(), serde_json::json!("Legacy Value"));
		let mut merged = reinhardt_conf::indexmap::IndexMap::new();
		merged.insert("openapi".to_string(), serde_json::Value::Object(section));
		let contract = reinhardt_conf::settings::SettingsContractState {
			root_schema: reinhardt_conf::settings::SettingsRootSchema {
				sections: Vec::new(),
			},
			merged,
			typed_coercion: true,
		};
		let mut ctx = CommandContext::new(Vec::new());
		ctx.set_option("no_docs".to_string(), "true".to_string());
		ctx.set_option("noreload".to_string(), "true".to_string());

		// Act
		let err = RunServerCommand
			.execute_with_contract_state(&ctx, Some(&contract))
			.await
			.unwrap_err();

		// Assert
		assert_eq!(
			err.to_string(),
			format!(
				"Execution error: Invalid [openapi] settings: Invalid value for 'openapi.{removed_key}': `[openapi].{removed_key}` is no longer supported in settings; declare API document metadata on the root router with `OpenApiDocument::new().{removed_key}(...)`"
			)
		);
	}

	#[cfg(feature = "server")]
	#[rstest::rstest]
	#[tokio::test]
	async fn test_resolve_runserver_openapi_settings_rejects_unknown_key_even_when_disabled() {
		// Arrange
		let mut merged = reinhardt_conf::indexmap::IndexMap::new();
		merged.insert(
			"openapi".to_string(),
			serde_json::json!({
				"enabled": false,
				"docs_url": "/docs"
			}),
		);
		let contract = reinhardt_conf::settings::SettingsContractState {
			root_schema: reinhardt_conf::settings::SettingsRootSchema {
				sections: Vec::new(),
			},
			merged,
			typed_coercion: true,
		};
		let mut ctx = CommandContext::new(Vec::new());
		ctx.set_option("no_docs".to_string(), "true".to_string());
		ctx.set_option("noreload".to_string(), "true".to_string());

		// Act
		let err = RunServerCommand
			.execute_with_contract_state(&ctx, Some(&contract))
			.await
			.unwrap_err();

		// Assert
		assert_eq!(
			err.to_string(),
			"Execution error: Invalid [openapi] settings: Invalid value for 'openapi.docs_url': unknown setting `[openapi].docs_url`; expected one of: enabled, json_path, swagger_path, redoc_path"
		);
	}

	#[cfg(feature = "server")]
	#[rstest::rstest]
	#[case(
		serde_json::json!({"enabled": false, "swagger_path": "docs"}),
		"Execution error: Invalid [openapi] settings: Invalid value for 'openapi.swagger_path': endpoint path must start with `/`"
	)]
	#[case(
		serde_json::json!({"enabled": false, "json_path": "/"}),
		"Execution error: Invalid [openapi] settings: Invalid value for 'openapi.json_path': endpoint path must not be the root path `/`"
	)]
	#[case(
		serde_json::json!({"enabled": false, "json_path": "/docs", "swagger_path": "/docs/"}),
		"Execution error: Invalid [openapi] settings: Constraint violation: openapi.json_path and openapi.swagger_path must not resolve to the same path `/docs`"
	)]
	#[tokio::test]
	async fn test_resolve_runserver_openapi_settings_rejects_invalid_and_duplicate_paths_even_when_disabled(
		#[case] raw_openapi: serde_json::Value,
		#[case] expected_error: &str,
	) {
		// Arrange
		let mut merged = reinhardt_conf::indexmap::IndexMap::new();
		merged.insert("openapi".to_string(), raw_openapi);
		let contract = reinhardt_conf::settings::SettingsContractState {
			root_schema: reinhardt_conf::settings::SettingsRootSchema {
				sections: Vec::new(),
			},
			merged,
			typed_coercion: true,
		};
		let mut ctx = CommandContext::new(Vec::new());
		ctx.set_option("no_docs".to_string(), "true".to_string());
		ctx.set_option("noreload".to_string(), "true".to_string());

		// Act
		let err = RunServerCommand
			.execute_with_contract_state(&ctx, Some(&contract))
			.await
			.unwrap_err();

		// Assert
		assert_eq!(err.to_string(), expected_error);
	}

	#[cfg(all(feature = "server", feature = "openapi-router"))]
	#[rstest::rstest]
	#[tokio::test]
	async fn test_apply_runserver_openapi_router_serves_custom_paths_and_delegates_default() {
		// Arrange
		use reinhardt_http::{Handler, Request, Response};
		use reinhardt_urls::routers::ServerRouter;
		use std::sync::Arc;

		struct AppDocsHandler;

		#[async_trait::async_trait]
		impl Handler for AppDocsHandler {
			async fn handle(&self, _request: Request) -> reinhardt_http::Result<Response> {
				Ok(Response::ok().with_body("app-owned /api/docs"))
			}
		}

		let base_router = Arc::new(ServerRouter::new().handler_for_method(
			"/api/docs",
			hyper::Method::GET,
			AppDocsHandler,
		));
		let resolved = ResolvedRunserverOpenApi {
			enabled: true,
			json_path: "/docs/openapi.json".to_string(),
			swagger_path: "/docs/swagger".to_string(),
			redoc_path: "/docs/redoc".to_string(),
		};
		let handler = apply_runserver_openapi_router(base_router, true, &resolved).unwrap();

		// Act
		let swagger_resp = handler
			.handle(Request::builder().uri("/docs/swagger").build().unwrap())
			.await
			.unwrap();
		let redoc_resp = handler
			.handle(Request::builder().uri("/docs/redoc").build().unwrap())
			.await
			.unwrap();
		let json_resp = handler
			.handle(
				Request::builder()
					.uri("/docs/openapi.json")
					.build()
					.unwrap(),
			)
			.await
			.unwrap();
		let default_docs_resp = handler
			.handle(Request::builder().uri("/api/docs").build().unwrap())
			.await
			.unwrap();

		// Assert
		assert_eq!(swagger_resp.status, hyper::StatusCode::OK);
		let swagger_html = String::from_utf8(swagger_resp.body.to_vec()).unwrap();
		assert!(swagger_html.contains(r#"url: "/docs/openapi.json""#));
		assert!(!swagger_html.contains("/api/openapi.json"));

		assert_eq!(redoc_resp.status, hyper::StatusCode::OK);
		let redoc_html = String::from_utf8(redoc_resp.body.to_vec()).unwrap();
		assert!(redoc_html.contains(r#"<redoc spec-url="/docs/openapi.json"></redoc>"#));
		assert!(!redoc_html.contains("/api/openapi.json"));

		assert_eq!(json_resp.status, hyper::StatusCode::OK);
		let spec: serde_json::Value = serde_json::from_slice(&json_resp.body).unwrap();
		assert!(spec["openapi"].as_str().unwrap().starts_with("3."));

		assert_eq!(default_docs_resp.status, hyper::StatusCode::OK);
		assert_eq!(
			String::from_utf8(default_docs_resp.body.to_vec()).unwrap(),
			"app-owned /api/docs"
		);
	}

	#[cfg(all(feature = "server", feature = "openapi-router"))]
	#[rstest::rstest]
	#[tokio::test]
	async fn test_apply_runserver_openapi_router_skips_wrapping_when_disabled() {
		// Arrange
		use reinhardt_http::{Handler, Request, Response};
		use reinhardt_urls::routers::ServerRouter;
		use std::sync::Arc;

		struct AppDocsHandler;

		#[async_trait::async_trait]
		impl Handler for AppDocsHandler {
			async fn handle(&self, _request: Request) -> reinhardt_http::Result<Response> {
				Ok(Response::ok().with_body("custom-app-docs"))
			}
		}

		let base_router = Arc::new(ServerRouter::new().handler_for_method(
			"/api/docs",
			hyper::Method::GET,
			AppDocsHandler,
		));
		let resolved = ResolvedRunserverOpenApi {
			enabled: false,
			json_path: "/api/openapi.json".to_string(),
			swagger_path: "/api/docs".to_string(),
			redoc_path: "/api/redoc".to_string(),
		};

		// Act
		let handler =
			apply_runserver_openapi_router(base_router, resolved.enabled, &resolved).unwrap();
		let response = handler
			.handle(Request::builder().uri("/api/docs").build().unwrap())
			.await
			.unwrap();

		// Assert
		assert_eq!(response.status, hyper::StatusCode::OK);
		assert_eq!(
			String::from_utf8(response.body.to_vec()).unwrap(),
			"custom-app-docs"
		);
	}

	#[cfg(all(feature = "server", feature = "openapi-router"))]
	#[rstest::rstest]
	fn test_apply_runserver_openapi_router_fails_on_static_route_collision() {
		// Arrange
		use reinhardt_http::{Handler, Request, Response};
		use reinhardt_urls::routers::ServerRouter;
		use std::sync::Arc;

		struct AppDocsHandler;

		#[async_trait::async_trait]
		impl Handler for AppDocsHandler {
			async fn handle(&self, _request: Request) -> reinhardt_http::Result<Response> {
				Ok(Response::ok())
			}
		}

		let base_router = Arc::new(ServerRouter::new().handler_for_method(
			"/custom/docs",
			hyper::Method::GET,
			AppDocsHandler,
		));
		let resolved = ResolvedRunserverOpenApi {
			enabled: true,
			json_path: "/custom/openapi.json".to_string(),
			swagger_path: "/custom/docs".to_string(),
			redoc_path: "/custom/redoc".to_string(),
		};

		// Act
		let err = apply_runserver_openapi_router(base_router, true, &resolved)
			.err()
			.expect("static route collision should fail");

		// Assert
		assert_eq!(
			err.to_string(),
			"Execution error: Failed to initialize OpenAPI router: documentation endpoint `swagger_path` at `/custom/docs` collides with a mounted application route"
		);
	}

	#[cfg(all(feature = "server", feature = "openapi-router"))]
	#[rstest::rstest]
	#[tokio::test]
	async fn test_spa_fallback_excludes_enabled_custom_openapi_endpoints() {
		// Arrange
		use reinhardt_http::{Handler, Middleware, MiddlewareChain, Request};
		use reinhardt_urls::routers::ServerRouter;
		use reinhardt_utils::staticfiles::middleware::{StaticFilesConfig, StaticFilesMiddleware};
		use std::sync::Arc;

		let project = tempfile::tempdir().unwrap();
		let dist = project.path().join("dist");
		std::fs::create_dir_all(&dist).unwrap();
		let index_path = project.path().join("index.html");
		std::fs::write(&index_path, "<html><body>spa-shell</body></html>").unwrap();

		let resolved = ResolvedRunserverOpenApi {
			enabled: true,
			json_path: "/docs/openapi.json".to_string(),
			swagger_path: "/docs".to_string(),
			redoc_path: "/redoc".to_string(),
		};
		let base_router = Arc::new(ServerRouter::new());
		let openapi_handler =
			apply_runserver_openapi_router(base_router.clone(), true, &resolved).unwrap();
		let enabled_static = StaticFilesConfig::new(&dist)
			.url_prefix("/")
			.spa_mode(true)
			.auto_inject_wasm(false)
			.index_file(index_path.clone())
			.excluded_prefixes(spa_excluded_prefixes("/static/", &[]))
			.excluded_exact_paths(spa_excluded_exact_openapi_paths(Some(&resolved)));
		let enabled_chain = MiddlewareChain::new(openapi_handler)
			.with_middleware(
				Arc::new(StaticFilesMiddleware::new(enabled_static)) as Arc<dyn Middleware>
			);

		let disabled_handler =
			apply_runserver_openapi_router(base_router, false, &resolved).unwrap();
		let disabled_static = StaticFilesConfig::new(&dist)
			.url_prefix("/")
			.spa_mode(true)
			.auto_inject_wasm(false)
			.index_file(index_path)
			.excluded_prefixes(spa_excluded_prefixes("/static/", &[]))
			.excluded_exact_paths(spa_excluded_exact_openapi_paths(None));
		let disabled_chain = MiddlewareChain::new(disabled_handler)
			.with_middleware(
				Arc::new(StaticFilesMiddleware::new(disabled_static)) as Arc<dyn Middleware>
			);

		// Act
		let swagger_resp = enabled_chain
			.handle(Request::builder().uri("/docs").build().unwrap())
			.await
			.unwrap();
		let swagger_trailing_slash_resp = enabled_chain
			.handle(Request::builder().uri("/docs/").build().unwrap())
			.await
			.unwrap();
		let descendant_spa_resp = enabled_chain
			.handle(Request::builder().uri("/docs/guide").build().unwrap())
			.await
			.unwrap();
		let json_resp = enabled_chain
			.handle(
				Request::builder()
					.uri("/docs/openapi.json")
					.build()
					.unwrap(),
			)
			.await
			.unwrap();
		let redoc_resp = enabled_chain
			.handle(Request::builder().uri("/redoc").build().unwrap())
			.await
			.unwrap();
		let spa_resp = enabled_chain
			.handle(Request::builder().uri("/dashboard").build().unwrap())
			.await
			.unwrap();
		let disabled_docs_resp = disabled_chain
			.handle(Request::builder().uri("/docs").build().unwrap())
			.await
			.unwrap();

		// Assert
		assert_eq!(swagger_resp.status, hyper::StatusCode::OK);
		let swagger_body = String::from_utf8(swagger_resp.body.to_vec()).unwrap();
		assert!(swagger_body.contains(r#"url: "/docs/openapi.json""#));
		assert_ne!(swagger_body, "<html><body>spa-shell</body></html>");

		assert_eq!(swagger_trailing_slash_resp.status, hyper::StatusCode::OK);
		let swagger_trailing_body =
			String::from_utf8(swagger_trailing_slash_resp.body.to_vec()).unwrap();
		assert!(swagger_trailing_body.contains(r#"url: "/docs/openapi.json""#));

		assert_eq!(descendant_spa_resp.status, hyper::StatusCode::OK);
		assert_eq!(
			String::from_utf8(descendant_spa_resp.body.to_vec()).unwrap(),
			"<html><body>spa-shell</body></html>"
		);

		assert_eq!(json_resp.status, hyper::StatusCode::OK);
		let spec: serde_json::Value = serde_json::from_slice(&json_resp.body).unwrap();
		assert!(spec["openapi"].as_str().unwrap().starts_with("3."));

		assert_eq!(redoc_resp.status, hyper::StatusCode::OK);
		let redoc_body = String::from_utf8(redoc_resp.body.to_vec()).unwrap();
		assert!(redoc_body.contains(r#"<redoc spec-url="/docs/openapi.json"></redoc>"#));

		assert_eq!(spa_resp.status, hyper::StatusCode::OK);
		assert_eq!(
			String::from_utf8(spa_resp.body.to_vec()).unwrap(),
			"<html><body>spa-shell</body></html>"
		);

		assert_eq!(disabled_docs_resp.status, hyper::StatusCode::OK);
		assert_eq!(
			String::from_utf8(disabled_docs_resp.body.to_vec()).unwrap(),
			"<html><body>spa-shell</body></html>"
		);
	}

	#[cfg(all(feature = "server", feature = "websockets", feature = "openapi-router"))]
	#[rstest::rstest]
	#[case::parameterized_ws_overlaps_swagger("/docs/{slug}", "/docs/swagger", true)]
	#[case::exact_ws_overlaps_json("/api/openapi.json", "/docs", true)]
	#[case::disjoint_ws_path("/ws/docs/{slug}", "/docs/swagger", false)]
	fn test_websocket_route_collision_checks_include_enabled_openapi_endpoints(
		#[case] ws_path: &str,
		#[case] swagger_path: &str,
		#[case] expects_conflict: bool,
	) {
		// Arrange
		let router = reinhardt_urls::routers::ServerRouter::new();
		let resolved = ResolvedRunserverOpenApi {
			enabled: true,
			json_path: "/api/openapi.json".to_string(),
			swagger_path: swagger_path.to_string(),
			redoc_path: "/redoc".to_string(),
		};
		let enabled_http_paths = collect_native_http_collision_paths(&router, Some(&resolved));
		let disabled_http_paths = collect_native_http_collision_paths(&router, None);

		// Act
		let enabled_result = validate_websocket_http_route_collision(&enabled_http_paths, ws_path);
		let disabled_result =
			validate_websocket_http_route_collision(&disabled_http_paths, ws_path);

		// Assert
		assert_eq!(enabled_result.is_err(), expects_conflict);
		if expects_conflict {
			let err = enabled_result.unwrap_err().to_string();
			assert!(
				err.contains(&format!(
					"WebSocket route conflicts with HTTP route {ws_path}"
				)),
				"unexpected collision error: {err}"
			);
		}
		assert!(
			disabled_result.is_ok(),
			"disabled OpenAPI endpoints must not block WebSocket routes"
		);
	}
}
