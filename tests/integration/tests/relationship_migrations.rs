//! The target spelling must not become part of a project's migration history.

#[path = "relationships/project.rs"]
mod support;

use clap::Parser;
use reinhardt::model;
use reinhardt_commands::cli::{Cli, run_command};
use reinhardt_db::{
	associations::ForeignKeyField,
	migrations::{
		FilesystemSource, ForeignKeyAction, MigrationSource, ModelState, global_registry,
	},
};
use rstest::rstest;
use serial_test::serial;
use support::{ModelRegistryGuard, ProjectDirGuard, project};
use tempfile::TempDir;

#[model(app_label = "execution", table_name = "stored_files", constraints = [
	unique(fields = ["tenant", "code"], name = "files_by_tenant")
])]
struct CoreObjects {
	#[field(primary_key = true)]
	id: i64,
	#[field(db_column = "scope")]
	tenant: i64,
	#[field(db_column = "external_code", max_length = 64)]
	code: String,
}

#[model(app_label = "execution", table_name = "remote_grants", constraints = [
	unique(fields = ["tenant", "id"], name = "grant_by_tenant")
])]
struct RemoteGrant {
	#[field(primary_key = true, db_column = "grant_pk")]
	id: i64,
	#[field(db_column = "scope")]
	tenant: i64,
}

macro_rules! references {
	($app:literal, $object:tt, $grant:tt) => {
		#[model(app_label = $app, table_name = "chat_attachments")]
		struct ChannelAttachment {
			#[field(primary_key = true)]
			id: i64,
			#[field(db_column = "workspace")]
			tenant: i64,
			#[rel(foreign_key, null = true, shared_fields = ["tenant"], to_field = "code",
						db_constraint = "original_fk", db_index = false, db_column = "original",
						on_delete = Cascade, on_update = Restrict)]
			object: ForeignKeyField<$object, String>,
			#[rel(foreign_key, null = true, shared_fields = ["tenant"], to_field = "code",
						db_constraint = "audio_fk", db_index = false, db_column = "audio",
						on_delete = Cascade, on_update = Restrict)]
			wav_object: ForeignKeyField<$object, String>,
		}

		#[model(app_label = $app, table_name = "remote_calls")]
		struct RemoteConnectionCall {
			#[field(primary_key = true)]
			id: i64,
			#[field(db_column = "workspace")]
			tenant: i64,
			#[rel(foreign_key, shared_fields = ["tenant"], db_constraint = "grant_fk",
						db_index = false, db_column = "permission", on_delete = Cascade, on_update = Restrict)]
			grant: ForeignKeyField<$grant, i64>,
		}
	};
}

mod typed {
	use super::*;
	references!("chat", CoreObjects, RemoteGrant);
}

mod named {
	use super::*;
	references!("named", "execution.CoreObjects", "execution.RemoteGrant");
}

fn install(registry: &ModelRegistryGuard, app: &str) -> [ModelState; 2] {
	let models = global_registry();
	models.clear();
	for model in &registry.previous {
		if model.app_label == "execution" {
			models.register_model(model.clone());
		} else if model.app_label == app {
			// Both declarations run in one process. Give the selected one the same project identity.
			let mut source = model.clone();
			source.app_label = "chat".into();
			models.register_model(source);
		}
	}
	models.validate_relationships().unwrap();
	["ChannelAttachment", "RemoteConnectionCall"]
		.map(|name| models.get_model("chat", name).unwrap().to_model_state())
}

#[rstest]
#[serial(global_registry)]
#[tokio::test]
async fn changing_only_target_spelling_keeps_the_cli_diff_empty(project: TempDir) {
	// Arrange
	let registry = ModelRegistryGuard::clear();
	let _cwd = ProjectDirGuard::enter(project.path());
	let dir = project.path().join("migrations");
	let generate =
		Cli::try_parse_from(["manage", "makemigrations", "--force-empty-state"]).unwrap();
	let check = Cli::try_parse_from(["manage", "makemigrations", "--check", "--dry-run"]).unwrap();
	let typed = install(&registry, "chat");
	run_command(generate.command, generate.verbosity)
		.await
		.unwrap();
	let history = FilesystemSource::new(dir);
	assert_eq!(history.all_migrations().await.unwrap().len(), 2);

	// Act
	run_command(check.command.clone(), check.verbosity)
		.await
		.unwrap();
	let named = install(&registry, "named");
	run_command(check.command.clone(), check.verbosity)
		.await
		.unwrap();

	// Assert
	assert_eq!(typed, named);
	for (index, column, table, target, constraint, nullable) in [
		(
			0,
			"original",
			"stored_files",
			"external_code",
			"original_fk",
			true,
		),
		(
			0,
			"audio",
			"stored_files",
			"external_code",
			"audio_fk",
			true,
		),
		(
			1,
			"permission",
			"remote_grants",
			"grant_pk",
			"grant_fk",
			false,
		),
	] {
		let model = &named[index];
		assert!(model.indexes.is_empty());
		let field = &model.fields[column];
		assert_eq!(field.nullable, nullable);
		assert_eq!(field.params["db_index"], "false");
		let fk = field.foreign_key.as_ref().unwrap();
		assert_eq!(fk.referenced_table, table);
		assert_eq!(fk.referenced_column, target);
		assert_eq!(fk.shared_columns, [("workspace".into(), "scope".into())]);
		assert_eq!(fk.constraint_name.as_deref(), Some(constraint));
		assert_eq!(fk.on_delete, ForeignKeyAction::Cascade);
		assert_eq!(fk.on_update, ForeignKeyAction::Restrict);
	}
	let models = global_registry();
	let mut changed = models.get_model("chat", "ChannelAttachment").unwrap();
	changed.add_field(
		"duration".into(),
		reinhardt_db::migrations::model_registry::FieldMetadata::new(
			reinhardt_db::migrations::FieldType::Integer,
		),
	);
	models.remove_model("chat", "ChannelAttachment");
	models.register_model(changed);
	let error = run_command(check.command.clone(), check.verbosity)
		.await
		.unwrap_err();
	assert_eq!(
		error.to_string(),
		"Execution error: 1 migration(s) would be created"
	);
	assert_eq!(history.all_migrations().await.unwrap().len(), 2);
}
