#[cfg(feature = "migrations")]
#[test]
fn migration_operation_source_compat() {
	let tests = trybuild::TestCases::new();
	tests.compile_fail("tests/ui/drop_constraint_legacy.rs");
	tests.compile_fail("tests/ui/create_index_legacy.rs");
}

#[cfg(feature = "migrations")]
#[tokio::test]
async fn migration_renderer_round_trips_nested_exclude_constraints() {
	use reinhardt_db::migrations::{
		ColumnDefinition, Constraint, FieldType, FilesystemRepository, FilesystemSource, Migration,
		MigrationRenderOptions, MigrationSource, Operation,
	};
	use tempfile::TempDir;

	let exclude = || {
		Constraint::from(
			Constraint::exclude(
				"accounts_active_excl".to_string(),
				vec![("active".to_string(), "=".to_string())],
			)
			.with_using("gist".to_string())
			.with_where_clause("active".to_string()),
		)
	};
	let cases = [
		Operation::from(
			Operation::create_table("accounts".to_string())
				.with_columns(vec![ColumnDefinition::new("active", FieldType::Boolean)])
				.with_constraints(vec![exclude()]),
		),
		Operation::from(Operation::add_constraint_definition(
			"accounts".to_string(),
			exclude(),
		)),
		Operation::from(Operation::drop_constraint_definition(
			"accounts".to_string(),
			exclude(),
		)),
	];

	for (index, operation) in cases.into_iter().enumerate() {
		let temp_dir = TempDir::new().unwrap();
		let repository = FilesystemRepository::new(temp_dir.path());
		let name = format!("000{}_exclude", index + 1);
		let mut migration = Migration::new(&name, "accounts");
		migration.operations.push(operation.clone());
		let rendered = repository
			.render(
				&migration,
				MigrationRenderOptions {
					include_header: false,
				},
			)
			.unwrap();
		assert!(rendered.contains("Constraint::exclude"), "{rendered}");
		repository
			.create_new_source("accounts", &name, &rendered)
			.unwrap();
		let loaded = FilesystemSource::new(temp_dir.path())
			.all_migrations()
			.await
			.unwrap();
		assert_eq!(loaded[0].operations, vec![operation]);
	}
}

#[cfg(feature = "migrations")]
#[test]
fn rendered_data_bearing_source_compiles_with_its_own_imports() {
	use reinhardt_db::migrations::{
		AlterTableOptions, ColumnDefinition, Constraint, DeferrableOption, FieldType,
		FilesystemRepository, ForeignKeyAction, GeneratedColumnDefinition, GeneratedStorage,
		IdentityDefinition, IdentityGeneration, IdentityOperation, IndexType, InterleaveSpec,
		Migration, MigrationRenderOptions, MySqlAlgorithm, MySqlLock, Operation, PartitionDef,
		PartitionOptions, PartitionType, PartitionValues, PolicyCommand, PolicyKind, PolicyRole,
		QualifiedName, RowSecurityOperation, RowSecurityPolicy, SchemaExpr, SequenceBound,
		SequenceDataType, SequenceDefault, SequenceDefinition, SequenceKey, SequenceOperation,
		SequenceOptions, SequenceOwner,
	};
	use reinhardt_db::migrations::{
		DefaultPrivilegeTarget, DefaultPrivileges, ObjectPrivileges, PrivilegeEntry,
		PrivilegeGrantee, PrivilegeKind, PrivilegeOperation, PrivilegeTarget,
	};
	use std::{fs, process::Command};
	use tempfile::TempDir;

	let mut generated_column = ColumnDefinition::new("normalized_id", FieldType::Integer);
	generated_column.generated = Some(GeneratedColumnDefinition::typed(
		SchemaExpr::val(1_i32).cast(reinhardt_db::migrations::ColumnType::Integer),
		GeneratedStorage::Virtual,
	));
	let mut migration = Migration::new("0001_compile", "accounts");
	migration.operations = vec![
		Operation::from(
			Operation::create_table("accounts".to_string())
				.with_columns(vec![
					ColumnDefinition::new("id", FieldType::Integer),
					generated_column,
					ColumnDefinition::new("number", FieldType::BigInteger)
						.with_not_null(true)
						.with_identity(
							IdentityDefinition::new(IdentityGeneration::Always)
								.with_sequence_name(QualifiedName::new("identity_numbers")),
						),
					ColumnDefinition::new("sequence_value", FieldType::SmallInteger)
						.with_sequence_default(SequenceDefault::new(
							SequenceKey::new("accounts", "numbers"),
							QualifiedName::new("account_numbers"),
						)),
				])
				.with_constraints(vec![Constraint::from(
					Constraint::foreign_key(
						"accounts_owner_fk".to_string(),
						vec!["owner_id".to_string()],
						"users".to_string(),
						vec!["id".to_string()],
						ForeignKeyAction::Cascade,
						ForeignKeyAction::Restrict,
					)
					.with_deferrable(DeferrableOption::Deferred),
				)])
				.with_interleave_in_parent(InterleaveSpec::new(
					"accounts_parent".to_string(),
					vec!["id".to_string()],
				))
				.with_partition(PartitionOptions::new(
					PartitionType::Range,
					"id",
					vec![PartitionDef::new(
						"before_2026",
						PartitionValues::less_than("2026-01-01".to_string()),
					)],
				)),
		),
		Operation::from(
			Operation::create_index("accounts".to_string())
				.with_columns(vec!["normalized_id".to_string()])
				.with_index_type(IndexType::BTree)
				.with_mysql_options(
					AlterTableOptions::new()
						.with_algorithm(MySqlAlgorithm::Inplace)
						.with_lock(MySqlLock::Shared),
				),
		),
		Operation::from(Operation::sequence(SequenceOperation::from(
			SequenceOperation::create(
				SequenceDefinition::new(
					SequenceKey::new("accounts", "numbers"),
					QualifiedName::new("account_numbers"),
				)
				.with_options(
					SequenceOptions::new()
						.with_data_type(SequenceDataType::SmallInteger)
						.with_increment(-2)
						.with_start(-10)
						.with_max_value(SequenceBound::Default)
						.with_min_value(SequenceBound::value(-100))
						.with_cache(5)
						.with_cycle(false),
				)
				.with_owned_by(SequenceOwner::new(
					QualifiedName::new("accounts"),
					"sequence_value",
				)),
			),
		))),
		Operation::from(Operation::identity(
			IdentityOperation::new(
				QualifiedName::new("accounts"),
				"number",
				FieldType::BigInteger,
			)
			.with_old(IdentityDefinition::new(IdentityGeneration::Always))
			.with_new(IdentityDefinition::new(IdentityGeneration::ByDefault)),
		)),
		Operation::from(Operation::privilege(PrivilegeOperation::from(
			PrivilegeOperation::revoke(ObjectPrivileges::new(
				PrivilegeTarget::table("accounts"),
				vec![
					PrivilegeEntry::new(PrivilegeKind::Select),
					PrivilegeEntry::new(PrivilegeKind::Update).with_columns(vec!["number"]),
				],
				vec![
					PrivilegeGrantee::role("app_server"),
					PrivilegeGrantee::Public,
				],
			)),
		))),
		Operation::from(Operation::privilege(PrivilegeOperation::from(
			PrivilegeOperation::grant_default(
				DefaultPrivileges::new(
					vec!["app_owner"],
					DefaultPrivilegeTarget::Tables,
					vec![PrivilegeKind::Select],
					vec![PrivilegeGrantee::role("app_reader")],
				)
				.with_schemas(vec!["public"])
				.with_grant_option(true),
			),
		))),
		Operation::from(Operation::row_security(RowSecurityOperation::from(
			RowSecurityOperation::create_policy(
				RowSecurityPolicy::new(
					"accounts",
					"own_rows",
					PolicyKind::Restrictive,
					PolicyCommand::Update,
					vec![
						PolicyRole::role("app_server"),
						PolicyRole::role("app_worker"),
					],
				)
				.with_using("owner = current_user")
				.with_check("owner = current_user"),
			),
		))),
		Operation::from(Operation::row_security(RowSecurityOperation::from(
			RowSecurityOperation::set_table_row_security("accounts".to_string()).with_enabled(true),
		))),
	];
	let source = FilesystemRepository::new("/unused")
		.render(
			&migration,
			MigrationRenderOptions {
				include_header: false,
			},
		)
		.unwrap();
	let crate_dir = TempDir::new().unwrap();
	fs::create_dir(crate_dir.path().join("src")).unwrap();
	let workspace_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
		.parent()
		.and_then(std::path::Path::parent)
		.unwrap();
	fs::write(
		crate_dir.path().join("Cargo.toml"),
		format!(
			"[package]\nname = \"rendered-migration-check\"\nversion = \"0.0.0\"\nedition = \
			 \"2024\"\n\n[dependencies]\nreinhardt = {{ package = \"reinhardt-web\", path = \
			 {:?}, default-features = false, features = [\"database\"] }}\n",
			workspace_root
		),
	)
	.unwrap();
	fs::write(crate_dir.path().join("src/migration.rs"), source).unwrap();
	fs::write(
		crate_dir.path().join("src/main.rs"),
		"mod migration;\nfn main() { let _ = migration::migration(); }\n",
	)
	.unwrap();

	let output = Command::new(env!("CARGO"))
		.args(["check", "--quiet"])
		.current_dir(crate_dir.path())
		.output()
		.unwrap();

	assert!(
		output.status.success(),
		"rendered migration did not compile:\n{}",
		String::from_utf8_lossy(&output.stderr)
	);
}

#[cfg(feature = "migrations")]
#[test]
fn migration_renderer_rejects_unsupported_generated_values_on_every_column_path() {
	use reinhardt_db::migrations::{
		ColumnDefinition, FieldType, FilesystemRepository, GeneratedColumnDefinition,
		GeneratedStorage, Migration, MigrationError, MigrationRenderOptions, Operation, SchemaExpr,
	};
	use reinhardt_query::Value;

	let generated_column = || {
		let mut column = ColumnDefinition::new("payload", FieldType::Binary);
		column.generated = Some(GeneratedColumnDefinition::typed(
			SchemaExpr::val(Value::Bytes(Some(Box::new(vec![1, 2, 3])))),
			GeneratedStorage::Stored,
		));
		column
	};
	let cases = [
		(
			"operations[0].CreateTable.GeneratedColumnDefinition.SchemaExpr.Value::Bytes",
			Operation::from(
				Operation::create_table("documents".to_string())
					.with_columns(vec![generated_column()]),
			),
		),
		(
			"operations[0].AddColumn.GeneratedColumnDefinition.SchemaExpr.Value::Bytes",
			Operation::from(Operation::add_column(
				"documents".to_string(),
				generated_column(),
			)),
		),
		(
			"operations[0].AlterColumn.GeneratedColumnDefinition.SchemaExpr.Value::Bytes",
			Operation::from(Operation::alter_column(
				"documents".to_string(),
				"payload".to_string(),
				generated_column(),
			)),
		),
	];

	for (expected, operation) in cases {
		let mut migration = Migration::new("0001_bytes", "documents");
		migration.operations.push(operation);
		let rendered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
			FilesystemRepository::new("/unused").render(
				&migration,
				MigrationRenderOptions {
					include_header: false,
				},
			)
		}));
		assert!(matches!(
			rendered,
			Ok(Err(MigrationError::UnsupportedMigrationRendering { operation }))
				if operation == expected
		));
	}
}

#[cfg(feature = "migrations")]
#[test]
fn migration_renderer_attributes_nested_failure_to_the_later_operation() {
	use reinhardt_db::migrations::{
		ColumnDefinition, FieldType, FilesystemRepository, GeneratedColumnDefinition,
		GeneratedStorage, Migration, MigrationError, MigrationRenderOptions, Operation, SchemaExpr,
	};
	use reinhardt_query::Value;

	let mut column = ColumnDefinition::new("payload", FieldType::Binary);
	column.generated = Some(GeneratedColumnDefinition::typed(
		SchemaExpr::val(Value::Bytes(Some(Box::new(vec![4, 5, 6])))),
		GeneratedStorage::Stored,
	));
	let mut migration = Migration::new("0002_bad_second", "documents");
	migration.operations = vec![
		Operation::from(Operation::drop_table("old_documents".to_string())),
		Operation::from(
			Operation::create_table("documents".to_string()).with_columns(vec![column]),
		),
	];

	let rendered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
		FilesystemRepository::new("/unused").render(
			&migration,
			MigrationRenderOptions {
				include_header: false,
			},
		)
	}));

	assert!(matches!(
		rendered,
		Ok(Err(MigrationError::UnsupportedMigrationRendering { operation }))
			if operation
				== "operations[1].CreateTable.GeneratedColumnDefinition.SchemaExpr.Value::Bytes"
	));
}

#[cfg(feature = "migrations")]
#[test]
fn migration_renderer_round_trips_supported_operation_source() {
	use reinhardt_db::migrations::{
		FilesystemRepository, Migration, MigrationRenderOptions, Operation,
	};

	let operations = vec![
		Operation::from(
			Operation::create_extension("pg_trgm".to_string()).with_schema("public".to_string()),
		),
		Operation::from(Operation::rename_table(
			"account".to_string(),
			"accounts".to_string(),
		)),
		Operation::from(
			Operation::run_sql("UPDATE accounts SET active = TRUE".to_string())
				.with_reverse_sql("UPDATE accounts SET active = FALSE".to_string()),
		),
	];
	let mut migration = Migration::new("0002_supported", "accounts");
	migration.operations = operations.clone();
	let repository = FilesystemRepository::new("/unused");

	let source = repository
		.render(
			&migration,
			MigrationRenderOptions {
				include_header: false,
			},
		)
		.unwrap();
	let syntax = syn::parse_file(&source).unwrap();

	assert!(!syntax.items.is_empty());
	assert!(source.contains("Operation::create_extension"));
	assert!(source.contains("Operation::rename_table"));
	assert!(source.contains("Operation::run_sql"));
}

#[cfg(feature = "migrations")]
#[tokio::test]
async fn migration_renderer_compatibility_matrix_covers_every_operation_variant() {
	use reinhardt_db::migrations::{
		BulkLoadFormat, BulkLoadSource, ColumnDefinition, Constraint, FieldType,
		FilesystemRepository, IdentityDefinition, IdentityGeneration, IdentityOperation, Migration,
		MigrationError, MigrationRenderOptions, MigrationSource, ObjectPrivileges, Operation,
		PolicyCommand, PolicyKind, PolicyRole, PrivilegeEntry, PrivilegeGrantee, PrivilegeKind,
		PrivilegeOperation, PrivilegeTarget, QualifiedName, RowSecurityOperation,
		RowSecurityPolicy, SequenceDefinition, SequenceKey, SequenceOperation,
	};
	use std::collections::HashMap;
	use tempfile::TempDir;

	let column = || ColumnDefinition::new("value", FieldType::Integer);
	let constraint = || {
		Constraint::from(Constraint::check(
			"value_positive".to_string(),
			"value > 0".to_string(),
		))
	};
	let mut operations = vec![
		Operation::from(
			Operation::create_table("accounts".to_string())
				.with_columns(vec![column()])
				.with_constraints(vec![constraint()]),
		),
		Operation::from(Operation::drop_table("legacy".to_string())),
		Operation::from(Operation::add_column("accounts".to_string(), column())),
		Operation::from(
			Operation::drop_column("accounts".to_string(), "legacy".to_string())
				.with_old_definition(column()),
		),
		Operation::from(
			Operation::alter_column("accounts".to_string(), "value".to_string(), column())
				.with_old_definition(column()),
		),
		Operation::from(Operation::rename_table(
			"account".to_string(),
			"accounts".to_string(),
		)),
		Operation::from(Operation::rename_column(
			"accounts".to_string(),
			"old".to_string(),
			"new".to_string(),
		)),
		Operation::from(Operation::add_constraint(
			"accounts".to_string(),
			"CHECK (value > 0)".to_string(),
		)),
		Operation::from(Operation::add_constraint_definition(
			"accounts".to_string(),
			constraint(),
		)),
		Operation::from(Operation::add_constraint_repair(
			"accounts".to_string(),
			"CHECK (value > 0)".to_string(),
		)),
		Operation::from(Operation::restore_constraint_on_rollback(
			"accounts".to_string(),
			"CHECK (value > 0)".to_string(),
		)),
		Operation::from(Operation::drop_constraint(
			"accounts".to_string(),
			"value_positive".to_string(),
		)),
		Operation::from(Operation::drop_constraint_definition(
			"accounts".to_string(),
			constraint(),
		)),
	];
	operations.push(Operation::from(
		Operation::create_index("accounts").with_columns(vec!["value"]),
	));
	operations.push(Operation::from(
		Operation::create_named_index("accounts".to_string(), "accounts_value_idx".to_string())
			.with_columns(vec!["value".to_string()]),
	));
	operations.extend([
		Operation::from(
			Operation::create_index_repair("accounts".to_string())
				.with_name("accounts_value_idx".to_string())
				.with_columns(vec!["value".to_string()]),
		),
		Operation::from(
			Operation::restore_index_on_rollback("accounts".to_string())
				.with_name("accounts_value_idx".to_string())
				.with_columns(vec!["value".to_string()]),
		),
		Operation::from(Operation::drop_index(
			"accounts".to_string(),
			vec!["value".to_string()],
		)),
		Operation::from(
			Operation::drop_named_index("accounts".to_string(), "accounts_value_idx".to_string())
				.with_columns(vec!["value".to_string()]),
		),
	]);
	operations.extend([
		Operation::from(Operation::run_sql("SELECT 1".to_string())),
		Operation::from(
			Operation::alter_table_comment("accounts".to_string())
				.with_comment("Accounts".to_string()),
		),
		Operation::from(
			Operation::alter_unique_together("accounts".to_string())
				.with_unique_together(vec![vec!["value".to_string()]]),
		),
		Operation::from(
			Operation::alter_model_options("accounts".to_string()).with_options(HashMap::from([(
				"ordering".to_string(),
				"value".to_string(),
			)])),
		),
		Operation::from(
			Operation::create_inherited_table(
				"staff_accounts".to_string(),
				"accounts".to_string(),
				"account_id".to_string(),
			)
			.with_columns(vec![column()]),
		),
		Operation::from(Operation::add_discriminator_column(
			"accounts".to_string(),
			"kind".to_string(),
			"account".to_string(),
		)),
		Operation::from(
			Operation::move_model(
				"Account".to_string(),
				"legacy".to_string(),
				"accounts".to_string(),
			)
			.with_rename_table(true)
			.with_old_table_name("legacy_account".to_string())
			.with_new_table_name("accounts_account".to_string()),
		),
		Operation::from(Operation::create_schema("tenant".to_string()).with_if_not_exists(true)),
		Operation::from(Operation::drop_schema("tenant".to_string())),
		Operation::from(Operation::create_extension("pg_trgm".to_string())),
		Operation::from(Operation::drop_extension("pg_trgm")),
		Operation::from(
			Operation::bulk_load("accounts".to_string(), BulkLoadSource::Stdin)
				.with_format(BulkLoadFormat::Csv),
		),
		Operation::from(Operation::set_auto_increment_value(
			"accounts".to_string(),
			"id".to_string(),
			42,
		)),
		Operation::from(
			Operation::create_composite_primary_key(
				"accounts".to_string(),
				vec!["tenant_id".to_string(), "id".to_string()],
			)
			.with_constraint_name("accounts_pkey".to_string()),
		),
		Operation::from(Operation::sequence(SequenceOperation::from(
			SequenceOperation::create(SequenceDefinition::new(
				SequenceKey::new("accounts", "numbers"),
				QualifiedName::new("account_numbers"),
			)),
		))),
		Operation::from(Operation::identity(
			IdentityOperation::new(QualifiedName::new("accounts"), "value", FieldType::Integer)
				.with_new(IdentityDefinition::new(IdentityGeneration::Always)),
		)),
		Operation::from(Operation::privilege(PrivilegeOperation::from(
			PrivilegeOperation::grant(ObjectPrivileges::new(
				PrivilegeTarget::table("accounts"),
				vec![PrivilegeEntry::new(PrivilegeKind::Select)],
				vec![PrivilegeGrantee::role("app_server")],
			)),
		))),
		Operation::from(Operation::row_security(RowSecurityOperation::from(
			RowSecurityOperation::create_policy(
				RowSecurityPolicy::new(
					"accounts",
					"own_rows",
					PolicyKind::Permissive,
					PolicyCommand::Select,
					vec![PolicyRole::Public],
				)
				.with_using("owner = current_user"),
			),
		))),
	]);
	let expected_variants = operations.len();
	assert_eq!(expected_variants, 37);
	for (index, operation) in operations.into_iter().enumerate() {
		let (kind, supported) = match &operation {
			Operation::CreateTable { .. } => ("CreateTable", true),
			Operation::DropTable { .. } => ("DropTable", true),
			Operation::AddColumn { .. } => ("AddColumn", true),
			Operation::DropColumn { .. } => ("DropColumn", true),
			Operation::AlterColumn { .. } => ("AlterColumn", true),
			Operation::RenameTable { .. } => ("RenameTable", true),
			Operation::RenameColumn { .. } => ("RenameColumn", true),
			Operation::AddConstraint { .. } => ("AddConstraint", true),
			Operation::AddConstraintDefinition { .. } => ("AddConstraintDefinition", true),
			Operation::AddConstraintRepair { .. } => ("AddConstraintRepair", true),
			Operation::RestoreConstraintOnRollback { .. } => ("RestoreConstraintOnRollback", true),
			Operation::DropConstraint { .. } => ("DropConstraint", true),
			Operation::DropConstraintDefinition { .. } => ("DropConstraintDefinition", true),
			Operation::CreateIndex { .. } => ("CreateIndex", true),
			Operation::CreateNamedIndex { .. } => ("CreateNamedIndex", true),
			Operation::CreateIndexRepair { .. } => ("CreateIndexRepair", true),
			Operation::RestoreIndexOnRollback { .. } => ("RestoreIndexOnRollback", true),
			Operation::DropIndex { .. } => ("DropIndex", true),
			Operation::DropNamedIndex { .. } => ("DropNamedIndex", true),
			Operation::RunSQL { .. } => ("RunSQL", true),
			Operation::AlterTableComment { .. } => ("AlterTableComment", true),
			Operation::AlterUniqueTogether { .. } => ("AlterUniqueTogether", true),
			Operation::AlterModelOptions { .. } => ("AlterModelOptions", true),
			Operation::CreateInheritedTable { .. } => ("CreateInheritedTable", true),
			Operation::AddDiscriminatorColumn { .. } => ("AddDiscriminatorColumn", true),
			Operation::MoveModel { .. } => ("MoveModel", true),
			Operation::CreateSchema { .. } => ("CreateSchema", true),
			Operation::DropSchema { .. } => ("DropSchema", true),
			Operation::CreateExtension { .. } => ("CreateExtension", true),
			Operation::DropExtension { .. } => ("DropExtension", true),
			Operation::BulkLoad { .. } => ("BulkLoad", true),
			Operation::SetAutoIncrementValue { .. } => ("SetAutoIncrementValue", true),
			Operation::CreateCompositePrimaryKey { .. } => ("CreateCompositePrimaryKey", true),
			Operation::Sequence { .. } => ("Sequence", true),
			Operation::Identity { .. } => ("Identity", true),
			Operation::Privilege { .. } => ("Privilege", true),
			Operation::RowSecurity { .. } => ("RowSecurity", true),
			// `Operation` is non-exhaustive outside reinhardt-db. A new variant
			// must be added to the matrix above instead of being skipped here.
			other => panic!("operation variant missing from the source matrix: {other:?}"),
		};
		let temp_dir = TempDir::new().unwrap();
		let repository = FilesystemRepository::new(temp_dir.path());
		let migration_name = format!("0001_matrix_{index}");
		let mut migration = Migration::new(&migration_name, "accounts");
		migration.operations.push(operation.clone());
		let rendered = repository.render(
			&migration,
			MigrationRenderOptions {
				include_header: false,
			},
		);
		if !supported {
			assert!(matches!(
				rendered,
				Err(MigrationError::UnsupportedMigrationRendering { operation })
					if operation == format!("operations[0].{kind}")
			));
			continue;
		}
		let source = rendered.unwrap_or_else(|error| panic!("{kind}: {error}"));
		repository
			.create_new_source("accounts", &migration_name, &source)
			.unwrap();
		let loaded = reinhardt_db::migrations::FilesystemSource::new(temp_dir.path())
			.all_migrations()
			.await
			.unwrap();
		assert_eq!(loaded[0].operations, vec![operation], "{kind}");
	}
}

#[cfg(feature = "migrations")]
mod persisted_operations {
	use reinhardt_db::migrations::Operation;
	use rstest::rstest;

	#[rstest]
	fn known_operation_keeps_its_json_tag() {
		// Arrange
		let operation = Operation::from(Operation::rename_table(
			"accounts".to_string(),
			"users".to_string(),
		));

		// Act
		let json = serde_json::to_value(&operation).expect("operation should serialize");
		let decoded: Operation =
			serde_json::from_value(json.clone()).expect("operation should deserialize");

		// Assert
		assert_eq!(
			json,
			serde_json::json!({
				"type": "RenameTable",
				"old_name": "accounts",
				"new_name": "users",
			})
		);
		assert_eq!(decoded, operation);
	}

	#[rstest]
	fn unknown_operation_type_fails_explicitly() {
		// Arrange
		let persisted = r#"{"type": "FutureOperation", "table": "accounts"}"#;

		// Act
		let error = serde_json::from_str::<Operation>(persisted)
			.expect_err("an unknown operation type must not deserialize");

		// Assert
		let message = error.to_string();
		assert!(
			message.starts_with("unknown variant `FutureOperation`, expected one of"),
			"{message}"
		);
	}
}
