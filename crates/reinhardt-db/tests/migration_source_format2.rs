#![cfg(feature = "migrations")]

use reinhardt_db::migrations::ast_parser::extract_migration_metadata_strict;
use reinhardt_db::migrations::prelude::*;
use reinhardt_db::migrations::{
	CURRENT_SOURCE_FORMAT_VERSION, FilesystemRepository, FilesystemSource, MigrationError,
	MigrationRenderOptions, MigrationSource, SqlAssetContext, upgrade_source,
};
use rstest::rstest;
use std::fmt::Write as _;
use std::fs;
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::util::SubscriberInitExt as _;

// Included both as a standalone trybuild binary (`fn main`) and as a helper module here.
#[allow(dead_code, unreachable_pub)]
#[path = "ui/migration_source_format2/base_corpus.rs"]
mod compiled_base_corpus;

// Included both as a standalone trybuild binary (`fn main`) and as a helper module here.
#[allow(dead_code, unreachable_pub)]
#[cfg(feature = "pgvector")]
#[path = "ui/migration_source_format2/pgvector_corpus.rs"]
mod compiled_pgvector_corpus;

fn assert_migrations_equal(actual: &Migration, expected: &Migration) {
	assert_eq!(actual.name, expected.name);
	assert_eq!(actual.app_label, expected.app_label);
	assert_eq!(actual.operations, expected.operations);
	assert_eq!(actual.dependencies, expected.dependencies);
	assert_eq!(actual.replaces, expected.replaces);
	assert_eq!(actual.atomic, expected.atomic);
	assert_eq!(actual.initial, expected.initial);
	assert_eq!(actual.state_only, expected.state_only);
	assert_eq!(actual.database_only, expected.database_only);
	assert_eq!(
		actual.swappable_dependencies,
		expected.swappable_dependencies
	);
	assert_eq!(actual.optional_dependencies, expected.optional_dependencies);
}

#[test]
fn frozen_format2_corpus_compiles_with_trybuild() {
	let tests = trybuild::TestCases::new();
	tests.pass("tests/ui/migration_source_format2/base_corpus.rs");
	#[cfg(feature = "pgvector")]
	tests.pass("tests/ui/migration_source_format2/pgvector_corpus.rs");
}

#[test]
fn upgraded_migrations_module_glob_with_field_domain_compiles_with_trybuild() {
	// Arrange
	let source = r#"use reinhardt_db::migrations::*;

pub fn migration() -> Migration {
	Migration::new("0001_domain", "app").add_operation(Operation::CreateTable {
		name: "items".to_string(),
		columns: vec![ColumnDefinition {
			name: "status".to_string(),
			type_definition: FieldType::Text,
			not_null: false,
			unique: false,
			primary_key: false,
			auto_increment: false,
			default: None,
			generated: None,
			domain: Some(reinhardt_db::field_domain::FieldDomain::Enum {
				repr: reinhardt_db::field_domain::ModelEnumRepr::String,
				values: vec![reinhardt_db::field_domain::ModelEnumValue::String(
					"open".to_string(),
				)],
			}),
		}],
		constraints: vec![Constraint::EnumDomain {
			name: "items_status_dom".to_string(),
			column: "status".to_string(),
			domain: reinhardt_db::field_domain::FieldDomain::Enum {
				repr: reinhardt_db::field_domain::ModelEnumRepr::String,
				values: vec![reinhardt_db::field_domain::ModelEnumValue::String(
					"open".to_string(),
				)],
			},
		}],
		without_rowid: None,
		interleave_in_parent: None,
		partition: None,
	})
}

fn main() {
	let built = migration();
	assert_eq!(built.operations.len(), 1);
}
"#;

	// Act
	let upgraded = upgrade_source(source).expect("module glob upgrade must succeed");

	// Assert
	assert!(upgraded.changed);
	assert!(
		upgraded
			.source
			.contains("use reinhardt_db::migrations::prelude::*;"),
		"missing prelude glob in:\n{}",
		upgraded.source
	);
	let temp_dir = TempDir::new().unwrap();
	let upgraded_file = temp_dir.path().join("upgraded_module_glob_domain.rs");
	fs::write(&upgraded_file, &upgraded.source).unwrap();
	let tests = trybuild::TestCases::new();
	tests.pass(&upgraded_file);
}

#[tokio::test]
async fn frozen_format2_base_corpus_parses_identically_to_compiled_migration() {
	// Arrange
	let source = include_str!("ui/migration_source_format2/base_corpus.rs");
	let expected = compiled_base_corpus::migration();
	let ast = syn::parse_file(source).expect("base corpus must parse as valid Rust");

	// Act
	let from_strict = extract_migration_metadata_strict(&ast, "corpus", "0001_frozen_format2_base")
		.expect("base corpus must parse via extract_migration_metadata_strict");

	let temp_dir = TempDir::new().unwrap();
	let app_dir = temp_dir.path().join("corpus");
	fs::create_dir_all(&app_dir).unwrap();
	fs::write(app_dir.join("0001_frozen_format2_base.rs"), source).unwrap();
	let loaded = FilesystemSource::new(temp_dir.path())
		.all_migrations()
		.await
		.expect("base corpus must load via FilesystemSource format-2 strict parser");

	// Assert
	assert_eq!(loaded.len(), 1);
	assert_migrations_equal(&from_strict, &expected);
	assert_migrations_equal(&loaded[0], &expected);
}

#[cfg(feature = "pgvector")]
#[tokio::test]
async fn frozen_format2_pgvector_corpus_parses_identically_to_compiled_migration() {
	// Arrange
	let source = include_str!("ui/migration_source_format2/pgvector_corpus.rs");
	let expected = compiled_pgvector_corpus::migration();
	let ast = syn::parse_file(source).expect("pgvector corpus must parse as valid Rust");

	// Act
	let from_strict =
		extract_migration_metadata_strict(&ast, "embeddings", "0001_frozen_format2_pgvector")
			.expect("pgvector corpus must parse via extract_migration_metadata_strict");

	let temp_dir = TempDir::new().unwrap();
	let app_dir = temp_dir.path().join("embeddings");
	fs::create_dir_all(&app_dir).unwrap();
	fs::write(app_dir.join("0001_frozen_format2_pgvector.rs"), source).unwrap();
	let loaded = FilesystemSource::new(temp_dir.path())
		.all_migrations()
		.await
		.expect("pgvector corpus must load via FilesystemSource format-2 strict parser");

	// Assert
	assert_eq!(loaded.len(), 1);
	assert_migrations_equal(&from_strict, &expected);
	assert_migrations_equal(&loaded[0], &expected);
}

fn assert_format2_invariants(rendered: &str) {
	use syn::visit::Visit;

	assert!(
		rendered.starts_with(&format!(
			"// reinhardt-migration-source: {CURRENT_SOURCE_FORMAT_VERSION}\n"
		)),
		"missing format-2 marker:\n{rendered}"
	);

	struct OptionPathChecker(Option<String>);
	impl<'ast> Visit<'ast> for OptionPathChecker {
		fn visit_path(&mut self, path: &'ast syn::Path) {
			let segments: Vec<_> = path
				.segments
				.iter()
				.map(|segment| segment.ident.to_string())
				.collect();
			let is_option_wrapper = match segments.as_slice() {
				[single] => matches!(single.as_str(), "Some" | "None" | "Option"),
				[.., prev, last] => {
					(prev == "Option" && matches!(last.as_str(), "Some" | "None"))
						|| last == "Option"
				}
				_ => false,
			};
			if is_option_wrapper && self.0.is_none() {
				self.0 = Some(segments.join("::"));
			}
			syn::visit::visit_path(self, path);
		}
	}
	let ast = syn::parse_file(rendered).expect("rendered Format-2 source must parse as valid Rust");
	let mut checker = OptionPathChecker(None);
	checker.visit_file(&ast);
	assert!(
		checker.0.is_none(),
		"Format-2 output must not contain Option wrappers (found {:?}):\n{rendered}",
		checker.0
	);
	for forbidden_literal in [
		"Operation::CreateTable {",
		"Operation::DropTable {",
		"Operation::AddColumn {",
		"Operation::DropColumn {",
		"Operation::AlterColumn {",
		"Operation::RenameTable {",
		"Operation::RenameColumn {",
		"Operation::AddConstraint {",
		"Operation::AddConstraintDefinition {",
		"Operation::AddConstraintRepair {",
		"Operation::RestoreConstraintOnRollback {",
		"Operation::DropConstraint {",
		"Operation::DropConstraintDefinition {",
		"Operation::CreateIndex {",
		"Operation::CreateNamedIndex {",
		"Operation::CreateIndexRepair {",
		"Operation::RestoreIndexOnRollback {",
		"Operation::DropIndex {",
		"Operation::DropNamedIndex {",
		"Operation::RunSQL {",
		"Operation::AlterTableComment {",
		"Operation::AlterUniqueTogether {",
		"Operation::AlterModelOptions {",
		"Operation::CreateInheritedTable {",
		"Operation::AddDiscriminatorColumn {",
		"Operation::MoveModel {",
		"Operation::CreateSchema {",
		"Operation::DropSchema {",
		"Operation::CreateExtension {",
		"Operation::DropExtension {",
		"Operation::BulkLoad {",
		"Operation::SetAutoIncrementValue {",
		"Operation::CreateCompositePrimaryKey {",
		"Operation::RowSecurity {",
		"Operation::Sequence {",
		"Operation::Identity {",
		"Operation::Privilege {",
		"Constraint::PrimaryKey {",
		"Constraint::ForeignKey {",
		"Constraint::Unique {",
		"Constraint::Check {",
		"Constraint::EnumDomain {",
		"Constraint::OneToOne {",
		"Constraint::ManyToMany {",
		"Constraint::Exclude {",
		"FieldType::Char(",
		"FieldType::VarChar(",
		"FieldType::Decimal {",
		"FieldType::Array(",
		"FieldType::Vector {",
		"FieldType::Enum {",
		"FieldType::Set {",
		"FieldType::ForeignKey {",
		"FieldType::OneToOne {",
		"FieldType::ManyToMany {",
		"FieldType::Custom(",
		"IndexType::Hnsw {",
		"IndexType::Ivfflat {",
		"FieldDomain::Enum {",
		"SequenceOperation::Create {",
		"SequenceOperation::Alter {",
		"SequenceOperation::Drop {",
		"SequenceOperation::Rename {",
		"SequenceOperation::Ownership {",
		"SequenceOperation::RenameDeclaration {",
		"SequenceOperation::Restart {",
		"RowSecurityOperation::CreatePolicy {",
		"RowSecurityOperation::AlterPolicy {",
		"RowSecurityOperation::DropPolicy {",
		"RowSecurityOperation::SetTableRowSecurity {",
		"PrivilegeOperation::Grant {",
		"PrivilegeOperation::Revoke {",
		"PrivilegeOperation::GrantDefault {",
		"PrivilegeOperation::RevokeDefault {",
		"BulkLoadSource::File(",
		"BulkLoadSource::Program(",
		"SequenceBound::Value(",
		"PartitionValues::LessThan(",
		"PartitionValues::In(",
		"PartitionValues::ModuloCount(",
		"DependencyCondition::AppInstalled(",
		"DependencyCondition::SettingEnabled(",
		"DependencyCondition::FeatureEnabled(",
	] {
		assert!(
			!rendered.contains(forbidden_literal),
			"Format-2 output must not contain enum-variant literal `{forbidden_literal}`:\n{rendered}"
		);
	}
}

#[tokio::test]
async fn emit_then_parse_round_trip_omits_defaults_and_preserves_non_defaults() {
	// 1. Default-only migration across every operation variant with defaults
	let default_only = Migration::new("0001_defaults", "roundtrip")
		.add_operation(
			Operation::create_table("items")
				.with_columns(vec![ColumnDefinition::new("id", FieldType::Integer)]),
		)
		.add_operation(Operation::drop_table("old_items"))
		.add_operation(Operation::add_column(
			"items",
			ColumnDefinition::new("label", FieldType::Text),
		))
		.add_operation(Operation::drop_column("items", "obsolete"))
		.add_operation(Operation::alter_column(
			"items",
			"label",
			ColumnDefinition::new("label", FieldType::varchar(120)),
		))
		.add_operation(Operation::rename_table("a", "b"))
		.add_operation(Operation::rename_column("b", "x", "y"))
		.add_operation(Operation::add_constraint("b", "CHECK (y > 0)"))
		.add_operation(Operation::add_constraint_definition(
			"b",
			Constraint::unique("b_y_uq", vec!["y"]),
		))
		.add_operation(Operation::add_constraint_repair("b", "CHECK (y >= 0)"))
		.add_operation(Operation::restore_constraint_on_rollback(
			"b",
			"CHECK (y >= 0)",
		))
		.add_operation(Operation::drop_constraint("b", "b_y_uq"))
		.add_operation(Operation::drop_constraint_definition(
			"b",
			Constraint::check("b_chk", "y > 0"),
		))
		.add_operation(Operation::create_index("b").with_columns(vec!["y"]))
		.add_operation(Operation::create_named_index("b", "b_y_idx").with_columns(vec!["y"]))
		.add_operation(Operation::create_index_repair("b").with_columns(vec!["y"]))
		.add_operation(Operation::restore_index_on_rollback("b").with_columns(vec!["y"]))
		.add_operation(Operation::drop_index("b", vec!["y"]))
		.add_operation(Operation::drop_named_index("b", "b_y_idx").with_columns(vec!["y"]))
		.add_operation(Operation::run_sql("SELECT 1"))
		.add_operation(Operation::alter_table_comment("b"))
		.add_operation(Operation::alter_unique_together("b"))
		.add_operation(Operation::alter_model_options("b"))
		.add_operation(Operation::create_inherited_table("c", "b", "b_id"))
		.add_operation(Operation::add_discriminator_column("b", "kind", "base"))
		.add_operation(Operation::move_model("B", "old_app", "roundtrip"))
		.add_operation(Operation::create_schema("reporting"))
		.add_operation(Operation::drop_schema("reporting"))
		.add_operation(Operation::create_extension("pgcrypto"))
		.add_operation(Operation::drop_extension("pgcrypto"))
		.add_operation(Operation::bulk_load("b", BulkLoadSource::Stdin))
		.add_operation(Operation::set_auto_increment_value("b", "id", 1))
		.add_operation(Operation::create_composite_primary_key(
			"b",
			vec!["id", "y"],
		))
		.add_operation(Operation::row_security(
			RowSecurityOperation::set_table_row_security("b").with_enabled(true),
		))
		.add_operation(Operation::sequence(SequenceOperation::create(
			SequenceDefinition::new(SequenceKey::new("roundtrip", "s"), QualifiedName::new("s")),
		)))
		.add_operation(Operation::sequence(SequenceOperation::ownership(
			SequenceKey::new("roundtrip", "s"),
			QualifiedName::new("s"),
		)))
		.add_operation(Operation::sequence(SequenceOperation::restart(
			QualifiedName::new("s"),
			10,
		)))
		.add_operation(Operation::identity(
			IdentityOperation::new(QualifiedName::new("b"), "id", FieldType::BigInteger)
				.with_new(IdentityDefinition::new(IdentityGeneration::Always)),
		))
		.add_operation(Operation::privilege(PrivilegeOperation::revoke(
			ObjectPrivileges::new(
				PrivilegeTarget::table("b"),
				vec![PrivilegeEntry::new(PrivilegeKind::Select)],
				vec![PrivilegeGrantee::role("reader")],
			),
		)));

	let temp_dir = TempDir::new().unwrap();
	let repo = FilesystemRepository::new(temp_dir.path());
	let rendered_default = repo
		.render(
			&default_only,
			MigrationRenderOptions {
				include_header: false,
			},
		)
		.expect("default-only migration must render");
	assert_format2_invariants(&rendered_default);

	// Verify frozen default setters are omitted
	assert!(
		!rendered_default.contains(".with_forced("),
		"default SetTableRowSecurity.forced must be omitted:\n{rendered_default}"
	);
	for forbidden_default_setter in [
		".with_atomic(true)",
		".with_state_only(false)",
		".with_database_only(false)",
		".with_not_null(false)",
		".with_unique(false)",
		".with_primary_key(false)",
		".with_auto_increment(false)",
		".with_concurrently(false)",
		".with_rename_table(false)",
		".with_if_not_exists(false)",
		".with_if_not_exists(true)",
		".with_if_exists(true)",
		".with_cascade(false)",
		".with_format(BulkLoadFormat::Text)",
		".with_options(BulkLoadOptions::new())",
		".with_options(SequenceOptions::new())",
		".with_grant_option(false)",
		".with_option_only(false)",
		".with_header(false)",
		".with_local(false)",
	] {
		assert!(
			!rendered_default.contains(forbidden_default_setter),
			"default setter `{forbidden_default_setter}` must be omitted:\n{rendered_default}"
		);
	}

	repo.create_new_source("roundtrip", "0001_defaults", &rendered_default)
		.unwrap();
	let loaded_default = FilesystemSource::new(temp_dir.path())
		.all_migrations()
		.await
		.unwrap();
	assert_eq!(loaded_default.len(), 1);
	assert_migrations_equal(&loaded_default[0], &default_only);

	// 2. Non-default full corpus migration
	let full = compiled_base_corpus::migration();
	let temp_dir_full = TempDir::new().unwrap();
	let repo_full = FilesystemRepository::new(temp_dir_full.path());
	let rendered_full = repo_full
		.render(
			&full,
			MigrationRenderOptions {
				include_header: false,
			},
		)
		.expect("full non-default migration must render");
	assert_format2_invariants(&rendered_full);
	assert!(
		rendered_full.contains(".with_if_not_exists(false)"),
		"non-default CreateExtension.if_not_exists(false) must be emitted"
	);
	assert!(
		rendered_full.contains(".with_if_exists(false)"),
		"non-default DropExtension/DropSchema.if_exists(false) must be emitted"
	);
	assert!(
		rendered_full.contains("Vec::<Constraint>::from(["),
		"heterogeneous constraints must emit typed Vec::<Constraint>::from([...])"
	);

	repo_full
		.create_new_source("corpus", "0001_frozen_format2_base", &rendered_full)
		.unwrap();
	let loaded_full = FilesystemSource::new(temp_dir_full.path())
		.all_migrations()
		.await
		.unwrap();
	assert_eq!(loaded_full.len(), 1);
	assert_migrations_equal(&loaded_full[0], &full);

	#[cfg(feature = "pgvector")]
	{
		let pgvec = compiled_pgvector_corpus::migration();
		let temp_pgvec = TempDir::new().unwrap();
		let repo_pgvec = FilesystemRepository::new(temp_pgvec.path());
		let rendered_pgvec = repo_pgvec
			.render(
				&pgvec,
				MigrationRenderOptions {
					include_header: false,
				},
			)
			.expect("pgvector migration must render");
		assert_format2_invariants(&rendered_pgvec);
		assert!(rendered_pgvec.contains("FieldType::vector(1536"));
		assert!(rendered_pgvec.contains("IndexType::hnsw()"));
		assert!(rendered_pgvec.contains("IndexType::ivfflat()"));
		assert!(rendered_pgvec.contains("ColumnType::vector(3"));
		repo_pgvec
			.create_new_source(
				"embeddings",
				"0001_frozen_format2_pgvector",
				&rendered_pgvec,
			)
			.unwrap();
		let loaded_pgvec = FilesystemSource::new(temp_pgvec.path())
			.all_migrations()
			.await
			.unwrap();
		assert_eq!(loaded_pgvec.len(), 1);
		assert_migrations_equal(&loaded_pgvec[0], &pgvec);
	}
}

#[rstest]
#[case::syntax_error(
	"// reinhardt-migration-source: 2\npub fn migration() -> Migration { Migration::new(\"0001\", \"app\" "
)]
#[case::format1_operation_struct_literal(
	"// reinhardt-migration-source: 2\npub fn migration() -> Migration {\n    Migration::new(\"0001\", \"app\").add_operation(Operation::RunSQL { sql: \"SELECT 1\".to_string(), reverse_sql: None })\n}\n"
)]
#[case::format1_field_type_tuple_literal(
	"// reinhardt-migration-source: 2\npub fn migration() -> Migration {\n    Migration::new(\"0001\", \"app\").add_operation(Operation::add_column(\"t\", ColumnDefinition::new(\"c\", FieldType::VarChar(64))))\n}\n"
)]
#[case::duplicate_with_atomic(
	"// reinhardt-migration-source: 2\npub fn migration() -> Migration {\n    Migration::new(\"0001\", \"app\").with_atomic(false).with_atomic(true)\n}\n"
)]
#[case::duplicate_with_initial(
	"// reinhardt-migration-source: 2\npub fn migration() -> Migration {\n    Migration::new(\"0001\", \"app\").with_initial(true).with_initial(false)\n}\n"
)]
#[case::duplicate_with_state_only(
	"// reinhardt-migration-source: 2\npub fn migration() -> Migration {\n    Migration::new(\"0001\", \"app\").with_state_only(true).with_state_only(false)\n}\n"
)]
#[case::duplicate_with_database_only(
	"// reinhardt-migration-source: 2\npub fn migration() -> Migration {\n    Migration::new(\"0001\", \"app\").with_database_only(true).with_database_only(false)\n}\n"
)]
#[case::duplicate_nested_setter_column(
	"// reinhardt-migration-source: 2\npub fn migration() -> Migration {\n    Migration::new(\"0001\", \"app\").add_operation(Operation::add_column(\"t\", ColumnDefinition::new(\"c\", FieldType::Text).with_not_null(true).with_not_null(false)))\n}\n"
)]
#[case::duplicate_nested_setter_create_table(
	"// reinhardt-migration-source: 2\npub fn migration() -> Migration {\n    Migration::new(\"0001\", \"app\").add_operation(Operation::create_table(\"t\").with_without_rowid(true).with_without_rowid(false))\n}\n"
)]
#[case::duplicate_nested_setter_run_sql(
	"// reinhardt-migration-source: 2\npub fn migration() -> Migration {\n    Migration::new(\"0001\", \"app\").add_operation(Operation::run_sql(\"SELECT 1\").with_reverse_sql(\"SELECT 0\").with_reverse_sql(\"SELECT 2\"))\n}\n"
)]
#[case::duplicate_nested_setter_sequence_options(
	"// reinhardt-migration-source: 2\npub fn migration() -> Migration {\n    Migration::new(\"0001\", \"app\").add_operation(Operation::sequence(SequenceOperation::create(SequenceDefinition::new(SequenceKey::new(\"app\", \"s\"), QualifiedName::new(\"s\")).with_options(SequenceOptions::new().with_cache(1).with_cache(2)))))\n}\n"
)]
#[case::turbofish_into_rejected(
	"// reinhardt-migration-source: 2\npub fn migration() -> Migration {\n    Migration::new(\"0001\", \"app\").add_operation(Operation::drop_table(\"t\").into::<Operation>())\n}\n"
)]
#[case::include_str_outside_sql_slot_rejected(
	"// reinhardt-migration-source: 2\npub fn migration() -> Migration {\n    Migration::new(\"0001\", \"app\").add_operation(Operation::drop_table(include_str!(\"table.txt\")))\n}\n"
)]
#[case::attributed_vec_column_element_rejected(
	"// reinhardt-migration-source: 2\npub fn migration() -> Migration {\n    Migration::new(\"0001\", \"app\").add_operation(Operation::create_table(\"items\").with_columns(vec![#[cfg(any())] ColumnDefinition::new(\"disabled\", FieldType::Integer), ColumnDefinition::new(\"id\", FieldType::Integer)]))\n}\n"
)]
#[case::attributed_array_column_element_rejected(
	"// reinhardt-migration-source: 2\npub fn migration() -> Migration {\n    Migration::new(\"0001\", \"app\").add_operation(Operation::create_table(\"items\").with_columns([#[cfg(any())] ColumnDefinition::new(\"disabled\", FieldType::Integer), ColumnDefinition::new(\"id\", FieldType::Integer)]))\n}\n"
)]
#[case::attributed_vec_from_element_rejected(
	"// reinhardt-migration-source: 2\npub fn migration() -> Migration {\n    Migration::new(\"0001\", \"app\").add_operation(Operation::create_table(\"items\").with_columns(Vec::from([#[cfg(any())] ColumnDefinition::new(\"disabled\", FieldType::Integer)])))\n}\n"
)]
#[case::attributed_operation_argument_rejected(
	"// reinhardt-migration-source: 2\npub fn migration() -> Migration {\n    Migration::new(\"0001\", \"app\").add_operation(#[cfg(any())] Operation::drop_table(\"disabled\"))\n}\n"
)]
#[tokio::test]
async fn format2_strict_parser_fails_closed_on_invalid_input(#[case] source: &str) {
	let temp_dir = TempDir::new().unwrap();
	let app_dir = temp_dir.path().join("app");
	fs::create_dir_all(&app_dir).unwrap();
	fs::write(app_dir.join("table.txt"), "users").unwrap();
	fs::write(app_dir.join("0001_invalid.rs"), source).unwrap();

	let error = FilesystemSource::new(temp_dir.path())
		.all_migrations()
		.await
		.expect_err("invalid Format-2 source must fail closed");
	assert!(
		matches!(error, MigrationError::InvalidMigration(_)),
		"expected InvalidMigration, got {error}"
	);
}

#[tokio::test]
async fn format2_strict_parser_applies_builder_normalizations_and_exact_bounds() {
	// Arrange: unsorted duplicate enum domain + asymmetric identity sequence_name + exact integer/float/char bounds + trailing .into()
	let source = r#"// reinhardt-migration-source: 2
use reinhardt_db::migrations::prelude::*;

pub fn migration() -> Migration {
	Migration::new("0001_invariants", "app")
		.add_operation(
			Operation::create_table("bounds")
				.with_columns(vec![
					ColumnDefinition::new("status", FieldType::Text).with_domain(
						FieldDomain::enum_domain(
							ModelEnumRepr::String,
							vec![
								ModelEnumValue::string("zebra"),
								ModelEnumValue::string("alpha"),
								ModelEnumValue::string("alpha"),
							],
						),
					),
					ColumnDefinition::new("min_i8", FieldType::TinyInt).with_generated(
						GeneratedColumnDefinition::typed(
							SchemaExpr::val(-128_i8),
							GeneratedStorage::Stored,
						),
					),
					ColumnDefinition::new("min_i16", FieldType::SmallInteger).with_generated(
						GeneratedColumnDefinition::typed(
							SchemaExpr::val(-32768_i16),
							GeneratedStorage::Stored,
						),
					),
					ColumnDefinition::new("min_i32", FieldType::Integer).with_generated(
						GeneratedColumnDefinition::typed(
							SchemaExpr::val(-2147483648_i32),
							GeneratedStorage::Stored,
						),
					),
					ColumnDefinition::new("min_i64", FieldType::BigInteger).with_generated(
						GeneratedColumnDefinition::typed(
							SchemaExpr::val(-9223372036854775808_i64),
							GeneratedStorage::Stored,
						),
					),
					ColumnDefinition::new("max_u64", FieldType::BigInteger).with_generated(
						GeneratedColumnDefinition::typed(
							SchemaExpr::val(18446744073709551615_u64),
							GeneratedStorage::Stored,
						),
					),
					ColumnDefinition::new("flt", FieldType::Float).with_generated(
						GeneratedColumnDefinition::typed(
							SchemaExpr::val(-1.5_f32),
							GeneratedStorage::Virtual,
						),
					),
					ColumnDefinition::new("dbl", FieldType::Double).with_generated(
						GeneratedColumnDefinition::typed(
							SchemaExpr::val(2.25_f64),
							GeneratedStorage::Virtual,
						),
					),
					ColumnDefinition::new("ch", FieldType::char(1)).with_generated(
						GeneratedColumnDefinition::typed(
							SchemaExpr::val('Z'),
							GeneratedStorage::Virtual,
						),
					),
				])
				.into(),
		)
		.add_operation(Operation::identity(
			IdentityOperation::new("bounds", "id", FieldType::BigInteger)
				.with_old(
					IdentityDefinition::new(IdentityGeneration::Always)
						.with_sequence_name(QualifiedName::new("bounds_id_seq")),
				)
				.with_new(IdentityDefinition::new(IdentityGeneration::ByDefault)),
		))
		.add_operation(Operation::identity(
			IdentityOperation::new("bounds", "id2", FieldType::BigInteger)
				.with_new(IdentityDefinition::new(IdentityGeneration::ByDefault))
				.with_old(
					IdentityDefinition::new(IdentityGeneration::Always)
						.with_sequence_name(QualifiedName::new("bounds_id2_seq")),
				),
		))
}
"#;
	let temp_dir = TempDir::new().unwrap();
	let app_dir = temp_dir.path().join("app");
	fs::create_dir_all(&app_dir).unwrap();
	fs::write(app_dir.join("0001_invariants.rs"), source).unwrap();

	let expected = Migration::new("0001_invariants", "app")
		.add_operation(Operation::create_table("bounds").with_columns(vec![
			ColumnDefinition::new("status", FieldType::Text).with_domain(FieldDomain::enum_domain(
				ModelEnumRepr::String,
				vec![
					ModelEnumValue::string("zebra"),
					ModelEnumValue::string("alpha"),
					ModelEnumValue::string("alpha"),
				],
			)),
			ColumnDefinition::new("min_i8", FieldType::TinyInt).with_generated(
				GeneratedColumnDefinition::typed(
					SchemaExpr::val(i8::MIN),
					GeneratedStorage::Stored,
				),
			),
			ColumnDefinition::new("min_i16", FieldType::SmallInteger).with_generated(
				GeneratedColumnDefinition::typed(
					SchemaExpr::val(i16::MIN),
					GeneratedStorage::Stored,
				),
			),
			ColumnDefinition::new("min_i32", FieldType::Integer).with_generated(
				GeneratedColumnDefinition::typed(
					SchemaExpr::val(i32::MIN),
					GeneratedStorage::Stored,
				),
			),
			ColumnDefinition::new("min_i64", FieldType::BigInteger).with_generated(
				GeneratedColumnDefinition::typed(
					SchemaExpr::val(i64::MIN),
					GeneratedStorage::Stored,
				),
			),
			ColumnDefinition::new("max_u64", FieldType::BigInteger).with_generated(
				GeneratedColumnDefinition::typed(
					SchemaExpr::val(u64::MAX),
					GeneratedStorage::Stored,
				),
			),
			ColumnDefinition::new("flt", FieldType::Float).with_generated(
				GeneratedColumnDefinition::typed(
					SchemaExpr::val(-1.5_f32),
					GeneratedStorage::Virtual,
				),
			),
			ColumnDefinition::new("dbl", FieldType::Double).with_generated(
				GeneratedColumnDefinition::typed(
					SchemaExpr::val(2.25_f64),
					GeneratedStorage::Virtual,
				),
			),
			ColumnDefinition::new("ch", FieldType::char(1)).with_generated(
				GeneratedColumnDefinition::typed(SchemaExpr::val('Z'), GeneratedStorage::Virtual),
			),
		]))
		.add_operation(Operation::identity(
			IdentityOperation::new("bounds", "id", FieldType::BigInteger)
				.with_old(
					IdentityDefinition::new(IdentityGeneration::Always)
						.with_sequence_name(QualifiedName::new("bounds_id_seq")),
				)
				.with_new(IdentityDefinition::new(IdentityGeneration::ByDefault)),
		))
		.add_operation(Operation::identity(
			IdentityOperation::new("bounds", "id2", FieldType::BigInteger)
				.with_new(IdentityDefinition::new(IdentityGeneration::ByDefault))
				.with_old(
					IdentityDefinition::new(IdentityGeneration::Always)
						.with_sequence_name(QualifiedName::new("bounds_id2_seq")),
				),
		));

	// Act
	let loaded = FilesystemSource::new(temp_dir.path())
		.all_migrations()
		.await
		.unwrap();

	// Assert
	assert_eq!(loaded.len(), 1);
	assert_migrations_equal(&loaded[0], &expected);
}

#[tokio::test]
async fn format2_resolves_include_str_in_all_four_sql_payload_slots() {
	let temp_dir = TempDir::new().unwrap();
	let app_dir = temp_dir.path().join("app");
	fs::create_dir_all(app_dir.join("sql")).unwrap();
	fs::write(app_dir.join("sql/up.sql"), "SELECT 'up';").unwrap();
	fs::write(app_dir.join("sql/down.sql"), "SELECT 'down';").unwrap();
	fs::write(app_dir.join("sql/using.sql"), "owner_id = 1").unwrap();
	fs::write(app_dir.join("sql/check.sql"), "owner_id > 0").unwrap();
	fs::write(
		app_dir.join("0001_sql_slots.rs"),
		r#"// reinhardt-migration-source: 2
use reinhardt_db::migrations::prelude::*;

pub fn migration() -> Migration {
	Migration::new("0001_sql_slots", "app")
		.add_operation(
			Operation::run_sql(include_str!("sql/up.sql"))
				.with_reverse_sql(include_str!("sql/down.sql")),
		)
		.add_operation(Operation::row_security(
			RowSecurityOperation::create_policy(
				RowSecurityPolicy::new(
					"docs",
					"owner_only",
					PolicyKind::Permissive,
					PolicyCommand::All,
					vec![PolicyRole::Public],
				)
				.with_using(include_str!("sql/using.sql"))
				.with_check(include_str!("sql/check.sql")),
			),
		))
}
"#,
	)
	.unwrap();

	let loaded = FilesystemSource::new(temp_dir.path())
		.all_migrations()
		.await
		.unwrap();
	assert_eq!(loaded.len(), 1);
	assert_eq!(
		loaded[0].operations,
		vec![
			Operation::run_sql("SELECT 'up';")
				.with_reverse_sql("SELECT 'down';")
				.into(),
			Operation::row_security(RowSecurityOperation::create_policy(
				RowSecurityPolicy::new(
					"docs",
					"owner_only",
					PolicyKind::Permissive,
					PolicyCommand::All,
					vec![PolicyRole::Public],
				)
				.with_using("owner_id = 1")
				.with_check("owner_id > 0"),
			))
			.into(),
		]
	);
}

#[tokio::test]
async fn format2_recognizes_leftover_run_rust_with_dedicated_remedy() {
	let temp_dir = TempDir::new().unwrap();
	let app_dir = temp_dir.path().join("legacy");
	fs::create_dir_all(&app_dir).unwrap();
	fs::write(
		app_dir.join("0001_seed.rs"),
		r#"// reinhardt-migration-source: 2
pub fn migration() -> Migration {
	Migration::new("0001_seed", "legacy").add_operation(Operation::RunRust {
		code: "seed()".to_string(),
		reverse_code: None,
	})
}
"#,
	)
	.unwrap();

	let error = FilesystemSource::new(temp_dir.path())
		.all_migrations()
		.await
		.expect_err("leftover RunRust in format-2 file must be rejected");
	let message = error.to_string();
	assert!(message.contains("legacy.0001_seed"), "{message}");
	assert!(message.contains("Operation::RunRust"), "{message}");
	assert!(message.contains("Operation::RunSQL"), "{message}");
}

#[rstest]
#[case(320)]
#[case(512)]
fn format2_long_operation_chain_parses_within_2mib_thread_stack(#[case] operation_count: usize) {
	// Arrange
	let temp_dir = TempDir::new().unwrap();
	let app_dir = temp_dir.path().join("bulk");
	fs::create_dir_all(&app_dir).unwrap();
	let mut source = String::from(
		"// reinhardt-migration-source: 2\n\
		 use reinhardt_db::migrations::prelude::*;\n\
		 pub fn migration() -> Migration {\n\
		     Migration::new(\"0001_bulk\", \"bulk\")\n",
	);
	for index in 0..operation_count {
		writeln!(
			source,
			"        .add_operation(Operation::run_sql(\"SELECT {index}\").with_reverse_sql(\"SELECT -{index}\"))"
		)
		.unwrap();
	}
	source.push_str("        .with_atomic(false)\n}\n");
	fs::write(app_dir.join("0001_bulk.rs"), source).unwrap();

	// Act: load inside a strict 2 MiB thread stack
	let root = temp_dir.path().to_path_buf();
	let loaded = std::thread::Builder::new()
		.name("format2-stack-depth".to_string())
		.stack_size(2 * 1024 * 1024)
		.spawn(move || {
			let runtime = tokio::runtime::Builder::new_current_thread()
				.enable_all()
				.build()
				.unwrap();
			runtime.block_on(FilesystemSource::new(root).all_migrations())
		})
		.unwrap()
		.join()
		.expect("2 MiB thread must not overflow stack")
		.expect("format-2 long chain must parse");

	// Assert
	assert_eq!(loaded.len(), 1);
	assert!(!loaded[0].atomic);
	assert_eq!(loaded[0].operations.len(), operation_count);
	assert_eq!(
		loaded[0].operations[operation_count - 1],
		Operation::run_sql(format!("SELECT {}", operation_count - 1))
			.with_reverse_sql(format!("SELECT -{}", operation_count - 1))
			.into()
	);
}

#[derive(Clone)]
struct WarningCapture {
	warnings: Arc<Mutex<Vec<String>>>,
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for WarningCapture {
	fn on_event(
		&self,
		event: &tracing::Event<'_>,
		_ctx: tracing_subscriber::layer::Context<'_, S>,
	) {
		if *event.metadata().level() != tracing::Level::WARN {
			return;
		}
		struct MessageVisitor(String);
		impl tracing::field::Visit for MessageVisitor {
			fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
				if field.name() == "message" {
					self.0 = format!("{value:?}");
				}
			}
		}
		let mut visitor = MessageVisitor(String::new());
		event.record(&mut visitor);
		self.warnings.lock().unwrap().push(visitor.0);
	}
}

#[tokio::test]
async fn filesystem_source_emits_single_aggregated_warning_for_older_formats() {
	// 1. Mixed root: 2 Format-1 + 1 unversioned + 1 Format-2 -> exactly 1 warning reporting 3 files
	let mixed_dir = TempDir::new().unwrap();
	let app_dir = mixed_dir.path().join("blog");
	fs::create_dir_all(&app_dir).unwrap();
	fs::write(
		app_dir.join("0001_unversioned.rs"),
		r#"pub fn migration() -> Migration {
	Migration {
		app_label: "blog".to_string(),
		name: "0001_unversioned".to_string(),
		operations: vec![],
		dependencies: vec![],
		replaces: vec![],
		atomic: true,
		initial: None,
		state_only: false,
		database_only: false,
		swappable_dependencies: vec![],
		optional_dependencies: vec![],
	}
}
"#,
	)
	.unwrap();
	fs::write(
		app_dir.join("0002_format1_a.rs"),
		"// reinhardt-migration-source: 1\npub fn migration() -> Migration { Migration::new(\"0002_format1_a\", \"blog\") }\n",
	)
	.unwrap();
	fs::write(
		app_dir.join("0003_format1_b.rs"),
		"// reinhardt-migration-source: 1\npub fn migration() -> Migration { Migration::new(\"0003_format1_b\", \"blog\") }\n",
	)
	.unwrap();
	fs::write(
		app_dir.join("0004_format2.rs"),
		"// reinhardt-migration-source: 2\npub fn migration() -> Migration { Migration::new(\"0004_format2\", \"blog\") }\n",
	)
	.unwrap();

	let warnings = Arc::new(Mutex::new(Vec::new()));
	let _guard = tracing_subscriber::registry()
		.with(WarningCapture {
			warnings: warnings.clone(),
		})
		.set_default();

	let loaded = FilesystemSource::new(mixed_dir.path())
		.all_migrations()
		.await
		.unwrap();
	assert_eq!(loaded.len(), 4);

	let older_warnings: Vec<_> = warnings
		.lock()
		.unwrap()
		.iter()
		.filter(|msg| msg.contains("upgrade-source"))
		.cloned()
		.collect();
	assert_eq!(
		older_warnings.len(),
		1,
		"expected exactly 1 aggregated warning, got {older_warnings:?}"
	);
	assert!(
		older_warnings[0].contains("3 migration file(s)"),
		"{older_warnings:?}"
	);
	assert!(
		older_warnings[0].contains(&format!(
			"reinhardt-admin migrations upgrade-source {}",
			mixed_dir.path().display()
		)),
		"{older_warnings:?}"
	);

	// 2. Format-2-only root -> 0 warnings
	warnings.lock().unwrap().clear();
	let format2_dir = TempDir::new().unwrap();
	let f2_app = format2_dir.path().join("blog");
	fs::create_dir_all(&f2_app).unwrap();
	fs::write(
		f2_app.join("0001_initial.rs"),
		"// reinhardt-migration-source: 2\npub fn migration() -> Migration { Migration::new(\"0001_initial\", \"blog\") }\n",
	)
	.unwrap();
	let f2_loaded = FilesystemSource::new(format2_dir.path())
		.all_migrations()
		.await
		.unwrap();
	assert_eq!(f2_loaded.len(), 1);
	assert!(
		warnings.lock().unwrap().is_empty(),
		"Format-2-only root must emit 0 warnings, got {:?}",
		warnings.lock().unwrap()
	);

	// 3. Running upgrade_source / SqlAssetContext::upgrade_source emits 0 older-format warnings
	let f1_path = app_dir.join("0002_format1_a.rs");
	let f1_text = fs::read_to_string(&f1_path).unwrap();
	let _ = upgrade_source(&f1_text).unwrap();
	let mut context = SqlAssetContext::new(mixed_dir.path()).unwrap();
	let _ = context.upgrade_source(&f1_text, &f1_path).unwrap();
	assert!(
		warnings.lock().unwrap().is_empty(),
		"upgrade_source must emit 0 older-format warnings, got {:?}",
		warnings.lock().unwrap()
	);
}

#[cfg(feature = "pgvector")]
#[rstest]
#[case::format_1("// reinhardt-migration-source: 1\n")]
#[case::unversioned("")]
fn upgrade_source_upgrades_pgvector_migrations(#[case] prefix: &str) {
	let source = format!(
		r#"{prefix}use reinhardt::db::migrations::prelude::*;

pub(super) fn migration() -> Migration {{
	Migration::new("0001_vectors", "embeddings")
		.add_operation(Operation::CreateTable {{
			name: "docs".to_string(),
			columns: vec![ColumnDefinition::new("emb", FieldType::Vector {{ dimensions: 768 }})],
			constraints: vec![],
			without_rowid: None,
			interleave_in_parent: None,
			partition: None,
		}})
		.add_operation(Operation::CreateIndex {{
			table: "docs".to_string(),
			columns: vec!["emb".to_string()],
			unique: false,
			index_type: Some(IndexType::Hnsw {{ m: Some(12), ef_construction: Some(48) }}),
			where_clause: None,
			concurrently: false,
			expressions: None,
			mysql_options: None,
			operator_class: None,
		}})
		.add_operation(Operation::CreateIndex {{
			table: "docs".to_string(),
			columns: vec!["emb".to_string()],
			unique: false,
			index_type: Some(IndexType::Ivfflat {{ lists: Some(64) }}),
			where_clause: None,
			concurrently: false,
			expressions: None,
			mysql_options: None,
			operator_class: None,
		}})
}}
"#
	);

	let upgraded = upgrade_source(&source).expect("pgvector upgrade must succeed");
	assert!(upgraded.changed);
	assert_eq!(upgraded.to_version, 2);
	assert!(upgraded.source.contains("FieldType::vector(768"));
	assert!(upgraded.source.contains("IndexType::hnsw()"));
	assert!(upgraded.source.contains(".with_m(12"));
	assert!(upgraded.source.contains(".with_ef_construction(48"));
	assert!(upgraded.source.contains("IndexType::ivfflat()"));
	assert!(upgraded.source.contains(".with_lists(64"));

	let repeated = upgrade_source(&upgraded.source).expect("repeat upgrade must succeed");
	assert!(!repeated.changed);
	assert_eq!(repeated.source, upgraded.source);
}
