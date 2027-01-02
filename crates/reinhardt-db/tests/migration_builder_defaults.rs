#![cfg(feature = "migrations")]
//! Exhaustive frozen-defaults, builder-equivalence, and Serde-alignment tests
//! for Reinhardt's migration API (#7025 / #7027 / #7029).
//!
//! Because fielded migration enum variants are `#[non_exhaustive]` outside
//! `reinhardt-db` (and `reinhardt-query` for `SchemaExpr`), every builder and
//! constructor output is verified both against Serde JSON round-tripping and
//! via non-exhaustive `..` pattern destructuring of every field.

use std::collections::HashMap;

use reinhardt_db::field_domain::{FieldDomain, ModelEnumRepr, ModelEnumValue};
use reinhardt_db::migrations::dependency::{
	DependencyCondition, OptionalDependency, SwappableDependency,
};
use reinhardt_db::migrations::operations::{
	AddColumnBuilder, AddConstraintBuilder, AddConstraintDefinitionBuilder,
	AddConstraintRepairBuilder, AddDiscriminatorColumnBuilder, AlterColumnBuilder,
	AlterModelOptionsBuilder, AlterPolicyBuilder, AlterSequenceBuilder, AlterTableCommentBuilder,
	AlterUniqueTogetherBuilder, ArrayFieldTypeBuilder, BulkLoadBuilder, CharFieldTypeBuilder,
	CheckConstraintBuilder, CreateCompositePrimaryKeyBuilder, CreateExtensionBuilder,
	CreateIndexBuilder, CreateIndexRepairBuilder, CreateInheritedTableBuilder,
	CreateNamedIndexBuilder, CreatePolicyBuilder, CreateSchemaBuilder, CreateSequenceBuilder,
	CreateTableBuilder, CustomFieldTypeBuilder, DecimalFieldTypeBuilder, DropColumnBuilder,
	DropConstraintBuilder, DropConstraintDefinitionBuilder, DropExtensionBuilder, DropIndexBuilder,
	DropNamedIndexBuilder, DropPolicyBuilder, DropSchemaBuilder, DropSequenceBuilder,
	DropTableBuilder, EnumDomainConstraintBuilder, EnumFieldDomainBuilder, EnumFieldTypeBuilder,
	ExcludeConstraintBuilder, ForeignKeyConstraintBuilder, ForeignKeyFieldTypeBuilder,
	GrantDefaultPrivilegeBuilder, GrantPrivilegeBuilder, IdentityBuilder,
	ManyToManyConstraintBuilder, ManyToManyFieldTypeBuilder, MoveModelBuilder,
	OneToOneConstraintBuilder, OneToOneFieldTypeBuilder, PrimaryKeyConstraintBuilder,
	PrivilegeBuilder, RenameColumnBuilder, RenameSequenceBuilder, RenameSequenceDeclarationBuilder,
	RenameTableBuilder, RestartSequenceBuilder, RestoreConstraintOnRollbackBuilder,
	RestoreIndexOnRollbackBuilder, RevokeDefaultPrivilegeBuilder, RevokePrivilegeBuilder,
	RowSecurityBuilder, RunSQLBuilder, SequenceBuilder, SequenceOwnershipBuilder,
	SetAutoIncrementValueBuilder, SetFieldTypeBuilder, SetTableRowSecurityBuilder,
	UniqueConstraintBuilder, VarCharFieldTypeBuilder,
};
#[cfg(feature = "pgvector")]
use reinhardt_db::migrations::operations::{
	HnswIndexTypeBuilder, IvfflatIndexTypeBuilder, VectorFieldTypeBuilder,
};
use reinhardt_db::migrations::{
	AlterTableOptions, BulkLoadFormat, BulkLoadOptions, BulkLoadSource, ColumnDefinition,
	ColumnType, Constraint, DefaultPrivilegeTarget, DefaultPrivileges, DeferrableOption, FieldType,
	ForeignKeyAction, GeneratedColumnDefinition, GeneratedStorage, IdentityDefinition,
	IdentityGeneration, IdentityOperation, IndexType, InterleaveSpec, Migration, MySqlAlgorithm,
	MySqlLock, ObjectPrivileges, Operation, PartitionDef, PartitionOptions, PartitionType,
	PartitionValues, PolicyCommand, PolicyKind, PolicyRole, PrivilegeEntry, PrivilegeGrantee,
	PrivilegeKind, PrivilegeOperation, PrivilegeTarget, QualifiedName, RowSecurityOperation,
	RowSecurityPolicy, SchemaBinOper, SchemaExpr, SchemaFunc, SequenceBound, SequenceDataType,
	SequenceDefault, SequenceDefinition, SequenceKey, SequenceOperation, SequenceOptions,
	SequenceOwner,
};
use reinhardt_query::value::Value;
use rstest::rstest;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value as JsonValue, json};

fn from_json<T: DeserializeOwned>(value: JsonValue) -> T {
	serde_json::from_value(value).expect("minimal JSON must deserialize using frozen defaults")
}

fn to_json<T: Serialize>(value: &T) -> JsonValue {
	serde_json::to_value(value).expect("migration type must serialize to JSON")
}

fn sample_column() -> ColumnDefinition {
	ColumnDefinition::new("id", FieldType::BigInteger)
}

fn sample_sequence_def() -> SequenceDefinition {
	SequenceDefinition::new(
		SequenceKey::new("billing", "invoice_seq"),
		QualifiedName::new("invoice_numbers"),
	)
}

fn sample_policy() -> RowSecurityPolicy {
	RowSecurityPolicy::new(
		"documents",
		"tenant_isolation",
		PolicyKind::Permissive,
		PolicyCommand::All,
		[PolicyRole::role("app_user")],
	)
	.with_using("tenant_id = 1")
}

fn sample_object_privileges() -> ObjectPrivileges {
	ObjectPrivileges::new(
		PrivilegeTarget::table("documents"),
		[PrivilegeKind::Select],
		[PrivilegeGrantee::role("app_user")],
	)
}

fn sample_default_privileges() -> DefaultPrivileges {
	DefaultPrivileges::new(
		["app_owner"],
		DefaultPrivilegeTarget::Tables,
		[PrivilegeKind::Select],
		[PrivilegeGrantee::role("app_reader")],
	)
}

// ============================================================================
// Flat export verification (operations::* and migrations::*)
// ============================================================================

#[rstest]
fn all_tier1_builders_are_reexported_at_migrations_root() {
	fn assert_same_type<A, B>()
	where
		A: Into<B>,
	{
	}

	assert_same_type::<reinhardt_db::migrations::CreateTableBuilder, Operation>();
	assert_same_type::<reinhardt_db::migrations::DropTableBuilder, Operation>();
	assert_same_type::<reinhardt_db::migrations::AddColumnBuilder, Operation>();
	assert_same_type::<reinhardt_db::migrations::DropColumnBuilder, Operation>();
	assert_same_type::<reinhardt_db::migrations::AlterColumnBuilder, Operation>();
	assert_same_type::<reinhardt_db::migrations::RenameTableBuilder, Operation>();
	assert_same_type::<reinhardt_db::migrations::RenameColumnBuilder, Operation>();
	assert_same_type::<reinhardt_db::migrations::AddConstraintBuilder, Operation>();
	assert_same_type::<reinhardt_db::migrations::AddConstraintDefinitionBuilder, Operation>();
	assert_same_type::<reinhardt_db::migrations::AddConstraintRepairBuilder, Operation>();
	assert_same_type::<reinhardt_db::migrations::RestoreConstraintOnRollbackBuilder, Operation>();
	assert_same_type::<reinhardt_db::migrations::DropConstraintBuilder, Operation>();
	assert_same_type::<reinhardt_db::migrations::DropConstraintDefinitionBuilder, Operation>();
	assert_same_type::<reinhardt_db::migrations::CreateIndexBuilder, Operation>();
	assert_same_type::<reinhardt_db::migrations::CreateNamedIndexBuilder, Operation>();
	assert_same_type::<reinhardt_db::migrations::CreateIndexRepairBuilder, Operation>();
	assert_same_type::<reinhardt_db::migrations::RestoreIndexOnRollbackBuilder, Operation>();
	assert_same_type::<reinhardt_db::migrations::DropIndexBuilder, Operation>();
	assert_same_type::<reinhardt_db::migrations::DropNamedIndexBuilder, Operation>();
	assert_same_type::<reinhardt_db::migrations::RunSQLBuilder, Operation>();
	assert_same_type::<reinhardt_db::migrations::AlterTableCommentBuilder, Operation>();
	assert_same_type::<reinhardt_db::migrations::AlterUniqueTogetherBuilder, Operation>();
	assert_same_type::<reinhardt_db::migrations::AlterModelOptionsBuilder, Operation>();
	assert_same_type::<reinhardt_db::migrations::CreateInheritedTableBuilder, Operation>();
	assert_same_type::<reinhardt_db::migrations::AddDiscriminatorColumnBuilder, Operation>();
	assert_same_type::<reinhardt_db::migrations::MoveModelBuilder, Operation>();
	assert_same_type::<reinhardt_db::migrations::CreateSchemaBuilder, Operation>();
	assert_same_type::<reinhardt_db::migrations::DropSchemaBuilder, Operation>();
	assert_same_type::<reinhardt_db::migrations::CreateExtensionBuilder, Operation>();
	assert_same_type::<reinhardt_db::migrations::DropExtensionBuilder, Operation>();
	assert_same_type::<reinhardt_db::migrations::BulkLoadBuilder, Operation>();
	assert_same_type::<reinhardt_db::migrations::SetAutoIncrementValueBuilder, Operation>();
	assert_same_type::<reinhardt_db::migrations::CreateCompositePrimaryKeyBuilder, Operation>();
	assert_same_type::<reinhardt_db::migrations::RowSecurityBuilder, Operation>();
	assert_same_type::<reinhardt_db::migrations::SequenceBuilder, Operation>();
	assert_same_type::<reinhardt_db::migrations::IdentityBuilder, Operation>();
	assert_same_type::<reinhardt_db::migrations::PrivilegeBuilder, Operation>();

	assert_same_type::<reinhardt_db::migrations::PrimaryKeyConstraintBuilder, Constraint>();
	assert_same_type::<reinhardt_db::migrations::ForeignKeyConstraintBuilder, Constraint>();
	assert_same_type::<reinhardt_db::migrations::UniqueConstraintBuilder, Constraint>();
	assert_same_type::<reinhardt_db::migrations::CheckConstraintBuilder, Constraint>();
	assert_same_type::<reinhardt_db::migrations::EnumDomainConstraintBuilder, Constraint>();
	assert_same_type::<reinhardt_db::migrations::OneToOneConstraintBuilder, Constraint>();
	assert_same_type::<reinhardt_db::migrations::ManyToManyConstraintBuilder, Constraint>();
	assert_same_type::<reinhardt_db::migrations::ExcludeConstraintBuilder, Constraint>();

	assert_same_type::<reinhardt_db::migrations::CharFieldTypeBuilder, FieldType>();
	assert_same_type::<reinhardt_db::migrations::VarCharFieldTypeBuilder, FieldType>();
	assert_same_type::<reinhardt_db::migrations::DecimalFieldTypeBuilder, FieldType>();
	assert_same_type::<reinhardt_db::migrations::ArrayFieldTypeBuilder, FieldType>();
	assert_same_type::<reinhardt_db::migrations::EnumFieldTypeBuilder, FieldType>();
	assert_same_type::<reinhardt_db::migrations::SetFieldTypeBuilder, FieldType>();
	assert_same_type::<reinhardt_db::migrations::ForeignKeyFieldTypeBuilder, FieldType>();
	assert_same_type::<reinhardt_db::migrations::OneToOneFieldTypeBuilder, FieldType>();
	assert_same_type::<reinhardt_db::migrations::ManyToManyFieldTypeBuilder, FieldType>();
	assert_same_type::<reinhardt_db::migrations::CustomFieldTypeBuilder, FieldType>();

	assert_same_type::<reinhardt_db::migrations::EnumFieldDomainBuilder, FieldDomain>();

	assert_same_type::<reinhardt_db::migrations::CreateSequenceBuilder, SequenceOperation>();
	assert_same_type::<reinhardt_db::migrations::AlterSequenceBuilder, SequenceOperation>();
	assert_same_type::<reinhardt_db::migrations::DropSequenceBuilder, SequenceOperation>();
	assert_same_type::<reinhardt_db::migrations::RenameSequenceBuilder, SequenceOperation>();
	assert_same_type::<reinhardt_db::migrations::SequenceOwnershipBuilder, SequenceOperation>();
	assert_same_type::<reinhardt_db::migrations::RenameSequenceDeclarationBuilder, SequenceOperation>(
	);
	assert_same_type::<reinhardt_db::migrations::RestartSequenceBuilder, SequenceOperation>();

	assert_same_type::<reinhardt_db::migrations::CreatePolicyBuilder, RowSecurityOperation>();
	assert_same_type::<reinhardt_db::migrations::AlterPolicyBuilder, RowSecurityOperation>();
	assert_same_type::<reinhardt_db::migrations::DropPolicyBuilder, RowSecurityOperation>();
	assert_same_type::<reinhardt_db::migrations::SetTableRowSecurityBuilder, RowSecurityOperation>(
	);

	assert_same_type::<reinhardt_db::migrations::GrantPrivilegeBuilder, PrivilegeOperation>();
	assert_same_type::<reinhardt_db::migrations::RevokePrivilegeBuilder, PrivilegeOperation>();
	assert_same_type::<reinhardt_db::migrations::GrantDefaultPrivilegeBuilder, PrivilegeOperation>(
	);
	assert_same_type::<reinhardt_db::migrations::RevokeDefaultPrivilegeBuilder, PrivilegeOperation>(
	);

	#[cfg(feature = "pgvector")]
	{
		assert_same_type::<reinhardt_db::migrations::VectorFieldTypeBuilder, FieldType>();
		assert_same_type::<reinhardt_db::migrations::HnswIndexTypeBuilder, IndexType>();
		assert_same_type::<reinhardt_db::migrations::IvfflatIndexTypeBuilder, IndexType>();
	}
}

// ============================================================================
// Tier 1: Operation (37 variants) — frozen defaults, Serde parity, full setters
// ============================================================================

#[rstest]
fn operation_builders_defaults_match_frozen_fields_and_minimal_serde_json() {
	let col = sample_column();
	let check: Constraint = Constraint::check("c_pos", "id > 0").into();
	let seq_op: SequenceOperation = SequenceOperation::create(sample_sequence_def()).into();
	let rls_op: RowSecurityOperation = RowSecurityOperation::create_policy(sample_policy()).into();
	let id_op = IdentityOperation::new("users", "id", FieldType::BigInteger);
	let priv_op: PrivilegeOperation = PrivilegeOperation::grant(sample_object_privileges()).into();

	let cases: Vec<(&str, Operation, JsonValue)> = vec![
		(
			"CreateTable",
			{
				let b: CreateTableBuilder = Operation::create_table("users");
				b.into()
			},
			json!({"type": "CreateTable", "name": "users"}),
		),
		(
			"DropTable",
			{
				let b: DropTableBuilder = Operation::drop_table("users");
				b.into()
			},
			json!({"type": "DropTable", "name": "users"}),
		),
		(
			"AddColumn",
			{
				let b: AddColumnBuilder = Operation::add_column("users", col.clone());
				b.into()
			},
			json!({"type": "AddColumn", "table": "users", "column": col}),
		),
		(
			"DropColumn",
			{
				let b: DropColumnBuilder = Operation::drop_column("users", "legacy");
				b.into()
			},
			json!({"type": "DropColumn", "table": "users", "column": "legacy"}),
		),
		(
			"AlterColumn",
			{
				let b: AlterColumnBuilder = Operation::alter_column("users", "id", col.clone());
				b.into()
			},
			json!({"type": "AlterColumn", "table": "users", "column": "id", "new_definition": col}),
		),
		(
			"RenameTable",
			{
				let b: RenameTableBuilder = Operation::rename_table("old_t", "new_t");
				b.into()
			},
			json!({"type": "RenameTable", "old_name": "old_t", "new_name": "new_t"}),
		),
		(
			"RenameColumn",
			{
				let b: RenameColumnBuilder = Operation::rename_column("users", "old_c", "new_c");
				b.into()
			},
			json!({"type": "RenameColumn", "table": "users", "old_name": "old_c", "new_name": "new_c"}),
		),
		(
			"AddConstraint",
			{
				let b: AddConstraintBuilder = Operation::add_constraint("users", "CHECK (id > 0)");
				b.into()
			},
			json!({"type": "AddConstraint", "table": "users", "constraint_sql": "CHECK (id > 0)"}),
		),
		(
			"AddConstraintDefinition",
			{
				let b: AddConstraintDefinitionBuilder = Operation::add_constraint_definition(
					"users",
					Constraint::check("c_pos", "id > 0"),
				);
				b.into()
			},
			json!({"type": "AddConstraintDefinition", "table": "users", "constraint": check}),
		),
		(
			"AddConstraintRepair",
			{
				let b: AddConstraintRepairBuilder =
					Operation::add_constraint_repair("users", "CHECK (id > 0)");
				b.into()
			},
			json!({"type": "AddConstraintRepair", "table": "users", "constraint_sql": "CHECK (id > 0)"}),
		),
		(
			"RestoreConstraintOnRollback",
			{
				let b: RestoreConstraintOnRollbackBuilder =
					Operation::restore_constraint_on_rollback("users", "CHECK (id > 0)");
				b.into()
			},
			json!({"type": "RestoreConstraintOnRollback", "table": "users", "constraint_sql": "CHECK (id > 0)"}),
		),
		(
			"DropConstraint",
			{
				let b: DropConstraintBuilder = Operation::drop_constraint("users", "c_pos");
				b.into()
			},
			json!({"type": "DropConstraint", "table": "users", "constraint_name": "c_pos"}),
		),
		(
			"DropConstraintDefinition",
			{
				let b: DropConstraintDefinitionBuilder = Operation::drop_constraint_definition(
					"users",
					Constraint::check("c_pos", "id > 0"),
				);
				b.into()
			},
			json!({"type": "DropConstraintDefinition", "table": "users", "constraint": check}),
		),
		(
			"CreateIndex",
			{
				let b: CreateIndexBuilder = Operation::create_index("users");
				b.into()
			},
			json!({"type": "CreateIndex", "table": "users"}),
		),
		(
			"CreateNamedIndex",
			{
				let b: CreateNamedIndexBuilder =
					Operation::create_named_index("users", "users_email_idx");
				b.into()
			},
			json!({"type": "CreateNamedIndex", "table": "users", "name": "users_email_idx"}),
		),
		(
			"CreateIndexRepair",
			{
				let b: CreateIndexRepairBuilder = Operation::create_index_repair("users");
				b.into()
			},
			json!({"type": "CreateIndexRepair", "table": "users"}),
		),
		(
			"RestoreIndexOnRollback",
			{
				let b: RestoreIndexOnRollbackBuilder =
					Operation::restore_index_on_rollback("users");
				b.into()
			},
			json!({"type": "RestoreIndexOnRollback", "table": "users"}),
		),
		(
			"DropIndex",
			{
				let b: DropIndexBuilder = Operation::drop_index("users", ["email"]);
				b.into()
			},
			json!({"type": "DropIndex", "table": "users", "columns": ["email"]}),
		),
		(
			"DropNamedIndex",
			{
				let b: DropNamedIndexBuilder =
					Operation::drop_named_index("users", "users_email_idx");
				b.into()
			},
			json!({"type": "DropNamedIndex", "table": "users", "name": "users_email_idx"}),
		),
		(
			"RunSQL",
			{
				let b: RunSQLBuilder = Operation::run_sql("SELECT 1");
				b.into()
			},
			json!({"type": "RunSQL", "sql": "SELECT 1"}),
		),
		(
			"AlterTableComment",
			{
				let b: AlterTableCommentBuilder = Operation::alter_table_comment("users");
				b.into()
			},
			json!({"type": "AlterTableComment", "table": "users"}),
		),
		(
			"AlterUniqueTogether",
			{
				let b: AlterUniqueTogetherBuilder = Operation::alter_unique_together("users");
				b.into()
			},
			json!({"type": "AlterUniqueTogether", "table": "users"}),
		),
		(
			"AlterModelOptions",
			{
				let b: AlterModelOptionsBuilder = Operation::alter_model_options("users");
				b.into()
			},
			json!({"type": "AlterModelOptions", "table": "users"}),
		),
		(
			"CreateInheritedTable",
			{
				let b: CreateInheritedTableBuilder =
					Operation::create_inherited_table("admins", "users", "user_id");
				b.into()
			},
			json!({"type": "CreateInheritedTable", "name": "admins", "base_table": "users", "join_column": "user_id"}),
		),
		(
			"AddDiscriminatorColumn",
			{
				let b: AddDiscriminatorColumnBuilder =
					Operation::add_discriminator_column("users", "kind", "standard");
				b.into()
			},
			json!({"type": "AddDiscriminatorColumn", "table": "users", "column_name": "kind", "default_value": "standard"}),
		),
		(
			"MoveModel",
			{
				let b: MoveModelBuilder = Operation::move_model("User", "legacy", "accounts");
				b.into()
			},
			json!({"type": "MoveModel", "model_name": "User", "from_app": "legacy", "to_app": "accounts"}),
		),
		(
			"CreateSchema",
			{
				let b: CreateSchemaBuilder = Operation::create_schema("analytics");
				b.into()
			},
			json!({"type": "CreateSchema", "name": "analytics"}),
		),
		(
			"DropSchema",
			{
				let b: DropSchemaBuilder = Operation::drop_schema("analytics");
				b.into()
			},
			json!({"type": "DropSchema", "name": "analytics"}),
		),
		(
			"CreateExtension",
			{
				let b: CreateExtensionBuilder = Operation::create_extension("vector");
				b.into()
			},
			json!({"type": "CreateExtension", "name": "vector"}),
		),
		(
			"DropExtension",
			{
				let b: DropExtensionBuilder = Operation::drop_extension("vector");
				b.into()
			},
			json!({"type": "DropExtension", "name": "vector"}),
		),
		(
			"BulkLoad",
			{
				let b: BulkLoadBuilder = Operation::bulk_load("events", BulkLoadSource::Stdin);
				b.into()
			},
			json!({"type": "BulkLoad", "table": "events", "source": {"type": "Stdin"}}),
		),
		(
			"SetAutoIncrementValue",
			{
				let b: SetAutoIncrementValueBuilder =
					Operation::set_auto_increment_value("users", "id", 100);
				b.into()
			},
			json!({"type": "SetAutoIncrementValue", "table": "users", "column": "id", "value": 100}),
		),
		(
			"CreateCompositePrimaryKey",
			{
				let b: CreateCompositePrimaryKeyBuilder =
					Operation::create_composite_primary_key("memberships", ["org_id", "user_id"]);
				b.into()
			},
			json!({"type": "CreateCompositePrimaryKey", "table": "memberships", "columns": ["org_id", "user_id"]}),
		),
		(
			"RowSecurity",
			{
				let b: RowSecurityBuilder =
					Operation::row_security(RowSecurityOperation::create_policy(sample_policy()));
				b.into()
			},
			json!({"type": "RowSecurity", "operation": rls_op}),
		),
		(
			"Sequence",
			{
				let b: SequenceBuilder =
					Operation::sequence(SequenceOperation::create(sample_sequence_def()));
				b.into()
			},
			json!({"type": "Sequence", "operation": seq_op}),
		),
		(
			"Identity",
			{
				let b: IdentityBuilder = Operation::identity(id_op.clone());
				b.into()
			},
			json!({"type": "Identity", "operation": id_op}),
		),
		(
			"Privilege",
			{
				let b: PrivilegeBuilder =
					Operation::privilege(PrivilegeOperation::grant(sample_object_privileges()));
				b.into()
			},
			json!({"type": "Privilege", "operation": priv_op}),
		),
	];

	assert_eq!(cases.len(), 37);
	for (label, built, minimal_json) in cases {
		let deserialized: Operation = from_json(minimal_json);
		assert_eq!(
			deserialized, built,
			"{label}: Serde minimal JSON default mismatch"
		);

		// Verify every field's exact frozen default via non-exhaustive `..` destructuring.
		match (label, &built) {
			(
				"CreateTable",
				Operation::CreateTable {
					name,
					columns,
					constraints,
					without_rowid,
					interleave_in_parent,
					partition,
					..
				},
			) => {
				assert_eq!(name, "users");
				assert!(columns.is_empty());
				assert!(constraints.is_empty());
				assert_eq!(*without_rowid, None);
				assert_eq!(*interleave_in_parent, None);
				assert_eq!(*partition, None);
			}
			("DropTable", Operation::DropTable { name, .. }) => assert_eq!(name, "users"),
			(
				"AddColumn",
				Operation::AddColumn {
					table,
					column,
					mysql_options,
					..
				},
			) => {
				assert_eq!(table, "users");
				assert_eq!(column, &col);
				assert_eq!(*mysql_options, None);
			}
			(
				"DropColumn",
				Operation::DropColumn {
					table,
					column,
					old_definition,
					..
				},
			) => {
				assert_eq!(table, "users");
				assert_eq!(column, "legacy");
				assert_eq!(*old_definition, None);
			}
			(
				"AlterColumn",
				Operation::AlterColumn {
					table,
					column,
					old_definition,
					new_definition,
					mysql_options,
					..
				},
			) => {
				assert_eq!(table, "users");
				assert_eq!(column, "id");
				assert_eq!(*old_definition, None);
				assert_eq!(new_definition, &col);
				assert_eq!(*mysql_options, None);
			}
			(
				"RenameTable",
				Operation::RenameTable {
					old_name, new_name, ..
				},
			) => {
				assert_eq!(old_name, "old_t");
				assert_eq!(new_name, "new_t");
			}
			(
				"RenameColumn",
				Operation::RenameColumn {
					table,
					old_name,
					new_name,
					..
				},
			) => {
				assert_eq!(table, "users");
				assert_eq!(old_name, "old_c");
				assert_eq!(new_name, "new_c");
			}
			(
				"AddConstraint",
				Operation::AddConstraint {
					table,
					constraint_sql,
					..
				},
			) => {
				assert_eq!(table, "users");
				assert_eq!(constraint_sql, "CHECK (id > 0)");
			}
			(
				"AddConstraintDefinition",
				Operation::AddConstraintDefinition {
					table, constraint, ..
				},
			) => {
				assert_eq!(table, "users");
				assert_eq!(constraint, &check);
			}
			(
				"AddConstraintRepair",
				Operation::AddConstraintRepair {
					table,
					constraint_sql,
					..
				},
			) => {
				assert_eq!(table, "users");
				assert_eq!(constraint_sql, "CHECK (id > 0)");
			}
			(
				"RestoreConstraintOnRollback",
				Operation::RestoreConstraintOnRollback {
					table,
					constraint_sql,
					..
				},
			) => {
				assert_eq!(table, "users");
				assert_eq!(constraint_sql, "CHECK (id > 0)");
			}
			(
				"DropConstraint",
				Operation::DropConstraint {
					table,
					constraint_name,
					..
				},
			) => {
				assert_eq!(table, "users");
				assert_eq!(constraint_name, "c_pos");
			}
			(
				"DropConstraintDefinition",
				Operation::DropConstraintDefinition {
					table, constraint, ..
				},
			) => {
				assert_eq!(table, "users");
				assert_eq!(constraint, &check);
			}
			(
				"CreateIndex",
				Operation::CreateIndex {
					table,
					columns,
					unique,
					index_type,
					where_clause,
					concurrently,
					expressions,
					mysql_options,
					operator_class,
					..
				},
			) => {
				assert_eq!(table, "users");
				assert!(columns.is_empty());
				assert!(!*unique);
				assert_eq!(*index_type, None);
				assert_eq!(*where_clause, None);
				assert!(!*concurrently);
				assert_eq!(*expressions, None);
				assert_eq!(*mysql_options, None);
				assert_eq!(*operator_class, None);
			}
			(
				"CreateNamedIndex",
				Operation::CreateNamedIndex {
					table,
					name,
					columns,
					unique,
					index_type,
					where_clause,
					concurrently,
					expressions,
					mysql_options,
					operator_class,
					..
				},
			) => {
				assert_eq!(table, "users");
				assert_eq!(name, "users_email_idx");
				assert!(columns.is_empty());
				assert!(!*unique);
				assert_eq!(*index_type, None);
				assert_eq!(*where_clause, None);
				assert!(!*concurrently);
				assert_eq!(*expressions, None);
				assert_eq!(*mysql_options, None);
				assert_eq!(*operator_class, None);
			}
			(
				"CreateIndexRepair",
				Operation::CreateIndexRepair {
					table,
					name,
					columns,
					unique,
					index_type,
					where_clause,
					concurrently,
					expressions,
					mysql_options,
					operator_class,
					..
				},
			) => {
				assert_eq!(table, "users");
				assert_eq!(*name, None);
				assert!(columns.is_empty());
				assert!(!*unique);
				assert_eq!(*index_type, None);
				assert_eq!(*where_clause, None);
				assert!(!*concurrently);
				assert_eq!(*expressions, None);
				assert_eq!(*mysql_options, None);
				assert_eq!(*operator_class, None);
			}
			(
				"RestoreIndexOnRollback",
				Operation::RestoreIndexOnRollback {
					table,
					name,
					columns,
					unique,
					index_type,
					where_clause,
					concurrently,
					expressions,
					mysql_options,
					operator_class,
					..
				},
			) => {
				assert_eq!(table, "users");
				assert_eq!(*name, None);
				assert!(columns.is_empty());
				assert!(!*unique);
				assert_eq!(*index_type, None);
				assert_eq!(*where_clause, None);
				assert!(!*concurrently);
				assert_eq!(*expressions, None);
				assert_eq!(*mysql_options, None);
				assert_eq!(*operator_class, None);
			}
			("DropIndex", Operation::DropIndex { table, columns, .. }) => {
				assert_eq!(table, "users");
				assert_eq!(columns, &vec!["email".to_string()]);
			}
			(
				"DropNamedIndex",
				Operation::DropNamedIndex {
					table,
					name,
					columns,
					unique,
					index_type,
					where_clause,
					concurrently,
					expressions,
					mysql_options,
					operator_class,
					..
				},
			) => {
				assert_eq!(table, "users");
				assert_eq!(name, "users_email_idx");
				assert!(columns.is_empty());
				assert!(!*unique);
				assert_eq!(*index_type, None);
				assert_eq!(*where_clause, None);
				assert!(!*concurrently);
				assert_eq!(*expressions, None);
				assert_eq!(*mysql_options, None);
				assert_eq!(*operator_class, None);
			}
			(
				"RunSQL",
				Operation::RunSQL {
					sql, reverse_sql, ..
				},
			) => {
				assert_eq!(sql, "SELECT 1");
				assert_eq!(*reverse_sql, None);
			}
			("AlterTableComment", Operation::AlterTableComment { table, comment, .. }) => {
				assert_eq!(table, "users");
				assert_eq!(*comment, None);
			}
			(
				"AlterUniqueTogether",
				Operation::AlterUniqueTogether {
					table,
					unique_together,
					..
				},
			) => {
				assert_eq!(table, "users");
				assert!(unique_together.is_empty());
			}
			("AlterModelOptions", Operation::AlterModelOptions { table, options, .. }) => {
				assert_eq!(table, "users");
				assert!(options.is_empty());
			}
			(
				"CreateInheritedTable",
				Operation::CreateInheritedTable {
					name,
					columns,
					base_table,
					join_column,
					..
				},
			) => {
				assert_eq!(name, "admins");
				assert!(columns.is_empty());
				assert_eq!(base_table, "users");
				assert_eq!(join_column, "user_id");
			}
			(
				"AddDiscriminatorColumn",
				Operation::AddDiscriminatorColumn {
					table,
					column_name,
					default_value,
					..
				},
			) => {
				assert_eq!(table, "users");
				assert_eq!(column_name, "kind");
				assert_eq!(default_value, "standard");
			}
			(
				"MoveModel",
				Operation::MoveModel {
					model_name,
					from_app,
					to_app,
					rename_table,
					old_table_name,
					new_table_name,
					..
				},
			) => {
				assert_eq!(model_name, "User");
				assert_eq!(from_app, "legacy");
				assert_eq!(to_app, "accounts");
				assert!(!*rename_table);
				assert_eq!(*old_table_name, None);
				assert_eq!(*new_table_name, None);
			}
			(
				"CreateSchema",
				Operation::CreateSchema {
					name,
					if_not_exists,
					..
				},
			) => {
				assert_eq!(name, "analytics");
				assert!(!*if_not_exists);
			}
			(
				"DropSchema",
				Operation::DropSchema {
					name,
					cascade,
					if_exists,
					..
				},
			) => {
				assert_eq!(name, "analytics");
				assert!(!*cascade);
				assert!(*if_exists);
			}
			(
				"CreateExtension",
				Operation::CreateExtension {
					name,
					if_not_exists,
					schema,
					..
				},
			) => {
				assert_eq!(name, "vector");
				assert!(*if_not_exists);
				assert_eq!(*schema, None);
			}
			(
				"DropExtension",
				Operation::DropExtension {
					name,
					if_exists,
					cascade,
					..
				},
			) => {
				assert_eq!(name, "vector");
				assert!(*if_exists);
				assert!(!*cascade);
			}
			(
				"BulkLoad",
				Operation::BulkLoad {
					table,
					source,
					format,
					options,
					..
				},
			) => {
				assert_eq!(table, "events");
				assert_eq!(*source, BulkLoadSource::Stdin);
				assert_eq!(*format, BulkLoadFormat::Text);
				assert_eq!(*options, BulkLoadOptions::default());
			}
			(
				"SetAutoIncrementValue",
				Operation::SetAutoIncrementValue {
					table,
					column,
					value,
					..
				},
			) => {
				assert_eq!(table, "users");
				assert_eq!(column, "id");
				assert_eq!(*value, 100);
			}
			(
				"CreateCompositePrimaryKey",
				Operation::CreateCompositePrimaryKey {
					table,
					columns,
					constraint_name,
					..
				},
			) => {
				assert_eq!(table, "memberships");
				assert_eq!(columns, &vec!["org_id".to_string(), "user_id".to_string()]);
				assert_eq!(*constraint_name, None);
			}
			("RowSecurity", Operation::RowSecurity { operation, .. }) => {
				assert_eq!(operation, &rls_op);
			}
			("Sequence", Operation::Sequence { operation, .. }) => {
				assert_eq!(operation, &seq_op);
			}
			("Identity", Operation::Identity { operation, .. }) => {
				assert_eq!(operation, &id_op);
			}
			("Privilege", Operation::Privilege { operation, .. }) => {
				assert_eq!(operation, &priv_op);
			}
			(label, other) => panic!("unexpected variant for {label}: {other:?}"),
		}
	}
}

#[rstest]
fn operation_builders_with_all_setters_populate_every_field() {
	let col = sample_column();
	let old_col = ColumnDefinition::new("id", FieldType::Integer);
	let mysql_opts = AlterTableOptions::new()
		.with_algorithm(MySqlAlgorithm::Inplace)
		.with_lock(MySqlLock::None);
	let interleave = InterleaveSpec::new("parents", ["parent_id"]);
	let partition = PartitionOptions::range("id", [PartitionDef::less_than("p0", "100")]);
	let constraint: Constraint = Constraint::unique("u_email", ["email"]).into();

	match Operation::from(
		Operation::create_table("users")
			.with_columns([col.clone()])
			.with_constraints([Constraint::unique("u_email", ["email"])])
			.with_without_rowid(true)
			.with_interleave_in_parent(interleave.clone())
			.with_partition(partition.clone()),
	) {
		Operation::CreateTable {
			name,
			columns,
			constraints,
			without_rowid,
			interleave_in_parent,
			partition: part,
			..
		} => {
			assert_eq!(name, "users");
			assert_eq!(columns, vec![col.clone()]);
			assert_eq!(constraints, vec![constraint]);
			assert_eq!(without_rowid, Some(true));
			assert_eq!(interleave_in_parent, Some(interleave));
			assert_eq!(part, Some(partition));
		}
		other => panic!("expected CreateTable, got {other:?}"),
	}

	match Operation::from(
		Operation::add_column("users", col.clone()).with_mysql_options(mysql_opts),
	) {
		Operation::AddColumn {
			table,
			column,
			mysql_options,
			..
		} => {
			assert_eq!(table, "users");
			assert_eq!(column, col);
			assert_eq!(mysql_options, Some(mysql_opts));
		}
		other => panic!("expected AddColumn, got {other:?}"),
	}

	match Operation::from(
		Operation::drop_column("users", "id").with_old_definition(old_col.clone()),
	) {
		Operation::DropColumn {
			table,
			column,
			old_definition,
			..
		} => {
			assert_eq!(table, "users");
			assert_eq!(column, "id");
			assert_eq!(old_definition, Some(old_col.clone()));
		}
		other => panic!("expected DropColumn, got {other:?}"),
	}

	match Operation::from(
		Operation::alter_column("users", "id", col.clone())
			.with_old_definition(old_col.clone())
			.with_mysql_options(mysql_opts),
	) {
		Operation::AlterColumn {
			table,
			column,
			old_definition,
			new_definition,
			mysql_options,
			..
		} => {
			assert_eq!(table, "users");
			assert_eq!(column, "id");
			assert_eq!(old_definition, Some(old_col));
			assert_eq!(new_definition, col);
			assert_eq!(mysql_options, Some(mysql_opts));
		}
		other => panic!("expected AlterColumn, got {other:?}"),
	}

	match Operation::from(
		Operation::create_index("users")
			.with_columns(["email"])
			.with_unique(true)
			.with_index_type(IndexType::Gin)
			.with_where_clause("active")
			.with_concurrently(true)
			.with_expressions(["lower(email)"])
			.with_mysql_options(mysql_opts)
			.with_operator_class("gin_trgm_ops"),
	) {
		Operation::CreateIndex {
			table,
			columns,
			unique,
			index_type,
			where_clause,
			concurrently,
			expressions,
			mysql_options,
			operator_class,
			..
		} => {
			assert_eq!(table, "users");
			assert_eq!(columns, vec!["email".to_string()]);
			assert!(unique);
			assert_eq!(index_type, Some(IndexType::Gin));
			assert_eq!(where_clause.as_deref(), Some("active"));
			assert!(concurrently);
			assert_eq!(expressions, Some(vec!["lower(email)".to_string()]));
			assert_eq!(mysql_options, Some(mysql_opts));
			assert_eq!(operator_class.as_deref(), Some("gin_trgm_ops"));
		}
		other => panic!("expected CreateIndex, got {other:?}"),
	}

	match Operation::from(
		Operation::create_named_index("users", "idx_users_email")
			.with_columns(["email"])
			.with_unique(true)
			.with_index_type(IndexType::Hash)
			.with_where_clause("active")
			.with_concurrently(true)
			.with_expressions(["lower(email)"])
			.with_mysql_options(mysql_opts)
			.with_operator_class("varchar_pattern_ops"),
	) {
		Operation::CreateNamedIndex {
			table,
			name,
			columns,
			unique,
			index_type,
			where_clause,
			concurrently,
			expressions,
			mysql_options,
			operator_class,
			..
		} => {
			assert_eq!(table, "users");
			assert_eq!(name, "idx_users_email");
			assert_eq!(columns, vec!["email".to_string()]);
			assert!(unique);
			assert_eq!(index_type, Some(IndexType::Hash));
			assert_eq!(where_clause.as_deref(), Some("active"));
			assert!(concurrently);
			assert_eq!(expressions, Some(vec!["lower(email)".to_string()]));
			assert_eq!(mysql_options, Some(mysql_opts));
			assert_eq!(operator_class.as_deref(), Some("varchar_pattern_ops"));
		}
		other => panic!("expected CreateNamedIndex, got {other:?}"),
	}

	match Operation::from(
		Operation::create_index_repair("users")
			.with_name("idx_repair")
			.with_columns(["email"])
			.with_unique(true)
			.with_index_type(IndexType::BTree)
			.with_where_clause("active")
			.with_concurrently(true)
			.with_expressions(["lower(email)"])
			.with_mysql_options(mysql_opts)
			.with_operator_class("text_pattern_ops"),
	) {
		Operation::CreateIndexRepair {
			table,
			name,
			columns,
			unique,
			index_type,
			where_clause,
			concurrently,
			expressions,
			mysql_options,
			operator_class,
			..
		} => {
			assert_eq!(table, "users");
			assert_eq!(name.as_deref(), Some("idx_repair"));
			assert_eq!(columns, vec!["email".to_string()]);
			assert!(unique);
			assert_eq!(index_type, Some(IndexType::BTree));
			assert_eq!(where_clause.as_deref(), Some("active"));
			assert!(concurrently);
			assert_eq!(expressions, Some(vec!["lower(email)".to_string()]));
			assert_eq!(mysql_options, Some(mysql_opts));
			assert_eq!(operator_class.as_deref(), Some("text_pattern_ops"));
		}
		other => panic!("expected CreateIndexRepair, got {other:?}"),
	}

	match Operation::from(
		Operation::restore_index_on_rollback("users")
			.with_name("idx_restore")
			.with_columns(["email"])
			.with_unique(true)
			.with_index_type(IndexType::Gist)
			.with_where_clause("active")
			.with_concurrently(true)
			.with_expressions(["lower(email)"])
			.with_mysql_options(mysql_opts)
			.with_operator_class("gist_trgm_ops"),
	) {
		Operation::RestoreIndexOnRollback {
			table,
			name,
			columns,
			unique,
			index_type,
			where_clause,
			concurrently,
			expressions,
			mysql_options,
			operator_class,
			..
		} => {
			assert_eq!(table, "users");
			assert_eq!(name.as_deref(), Some("idx_restore"));
			assert_eq!(columns, vec!["email".to_string()]);
			assert!(unique);
			assert_eq!(index_type, Some(IndexType::Gist));
			assert_eq!(where_clause.as_deref(), Some("active"));
			assert!(concurrently);
			assert_eq!(expressions, Some(vec!["lower(email)".to_string()]));
			assert_eq!(mysql_options, Some(mysql_opts));
			assert_eq!(operator_class.as_deref(), Some("gist_trgm_ops"));
		}
		other => panic!("expected RestoreIndexOnRollback, got {other:?}"),
	}

	match Operation::from(
		Operation::drop_named_index("users", "idx_users_email")
			.with_columns(["email"])
			.with_unique(true)
			.with_index_type(IndexType::Brin)
			.with_where_clause("active")
			.with_concurrently(true)
			.with_expressions(["lower(email)"])
			.with_mysql_options(mysql_opts)
			.with_operator_class("minmax_ops"),
	) {
		Operation::DropNamedIndex {
			table,
			name,
			columns,
			unique,
			index_type,
			where_clause,
			concurrently,
			expressions,
			mysql_options,
			operator_class,
			..
		} => {
			assert_eq!(table, "users");
			assert_eq!(name, "idx_users_email");
			assert_eq!(columns, vec!["email".to_string()]);
			assert!(unique);
			assert_eq!(index_type, Some(IndexType::Brin));
			assert_eq!(where_clause.as_deref(), Some("active"));
			assert!(concurrently);
			assert_eq!(expressions, Some(vec!["lower(email)".to_string()]));
			assert_eq!(mysql_options, Some(mysql_opts));
			assert_eq!(operator_class.as_deref(), Some("minmax_ops"));
		}
		other => panic!("expected DropNamedIndex, got {other:?}"),
	}

	assert!(matches!(
		Operation::from(Operation::run_sql("SELECT 1").with_reverse_sql("SELECT 0")),
		Operation::RunSQL {
			ref sql,
			ref reverse_sql,
			..
		} if sql == "SELECT 1" && reverse_sql.as_deref() == Some("SELECT 0")
	));
	assert!(matches!(
		Operation::from(Operation::alter_table_comment("users").with_comment("User table")),
		Operation::AlterTableComment {
			ref table,
			ref comment,
			..
		} if table == "users" && comment.as_deref() == Some("User table")
	));
	assert!(matches!(
		Operation::from(
			Operation::alter_unique_together("users").with_unique_together([["org_id", "email"]]),
		),
		Operation::AlterUniqueTogether {
			ref table,
			ref unique_together,
			..
		} if table == "users"
			&& unique_together == &vec![vec!["org_id".to_string(), "email".to_string()]]
	));
	assert!(matches!(
		Operation::from(Operation::alter_model_options("users").with_options([("ordering", "id")])),
		Operation::AlterModelOptions {
			ref table,
			ref options,
			..
		} if table == "users"
			&& options == &HashMap::from([("ordering".to_string(), "id".to_string())])
	));
	assert!(matches!(
		Operation::from(
			Operation::create_inherited_table("admins", "users", "user_id")
				.with_columns([col.clone()]),
		),
		Operation::CreateInheritedTable {
			ref name,
			ref columns,
			ref base_table,
			ref join_column,
			..
		} if name == "admins"
			&& columns == &vec![col]
			&& base_table == "users"
			&& join_column == "user_id"
	));
	assert!(matches!(
		Operation::from(
			Operation::move_model("User", "legacy", "accounts")
				.with_rename_table(true)
				.with_old_table_name("legacy_user")
				.with_new_table_name("accounts_user"),
		),
		Operation::MoveModel {
			ref model_name,
			ref from_app,
			ref to_app,
			rename_table: true,
			ref old_table_name,
			ref new_table_name,
			..
		} if model_name == "User"
			&& from_app == "legacy"
			&& to_app == "accounts"
			&& old_table_name.as_deref() == Some("legacy_user")
			&& new_table_name.as_deref() == Some("accounts_user")
	));
	assert!(matches!(
		Operation::from(Operation::create_schema("analytics").with_if_not_exists(true)),
		Operation::CreateSchema {
			ref name,
			if_not_exists: true,
			..
		} if name == "analytics"
	));
	assert!(matches!(
		Operation::from(
			Operation::drop_schema("analytics")
				.with_cascade(true)
				.with_if_exists(false),
		),
		Operation::DropSchema {
			ref name,
			cascade: true,
			if_exists: false,
			..
		} if name == "analytics"
	));
	assert!(matches!(
		Operation::from(
			Operation::create_extension("vector")
				.with_if_not_exists(false)
				.with_schema("extensions"),
		),
		Operation::CreateExtension {
			ref name,
			if_not_exists: false,
			ref schema,
			..
		} if name == "vector" && schema.as_deref() == Some("extensions")
	));
	assert!(matches!(
		Operation::from(
			Operation::drop_extension("vector")
				.with_if_exists(false)
				.with_cascade(true),
		),
		Operation::DropExtension {
			ref name,
			if_exists: false,
			cascade: true,
			..
		} if name == "vector"
	));
	let bulk_opts = BulkLoadOptions::new().with_header(true).with_delimiter(',');
	assert!(matches!(
		Operation::from(
			Operation::bulk_load("events", BulkLoadSource::file("/tmp/events.csv"))
				.with_format(BulkLoadFormat::Csv)
				.with_options(bulk_opts.clone()),
		),
		Operation::BulkLoad {
			ref table,
			source: BulkLoadSource::File { 0: ref path, .. },
			format: BulkLoadFormat::Csv,
			ref options,
			..
		} if table == "events" && path == "/tmp/events.csv" && options == &bulk_opts
	));
	assert!(matches!(
		Operation::from(
			Operation::create_composite_primary_key("memberships", ["org_id", "user_id"])
				.with_constraint_name("pk_memberships"),
		),
		Operation::CreateCompositePrimaryKey {
			ref table,
			ref columns,
			ref constraint_name,
			..
		} if table == "memberships"
			&& columns == &vec!["org_id".to_string(), "user_id".to_string()]
			&& constraint_name.as_deref() == Some("pk_memberships")
	));
}

#[rstest]
fn sub_operation_builders_convert_directly_into_operation_and_migration() {
	let seq_def = sample_sequence_def();
	let key = SequenceKey::new("billing", "invoice_seq");
	let key2 = SequenceKey::new("billing", "invoice_seq_v2");
	let qname = QualifiedName::new("invoice_numbers");
	let qname2 = QualifiedName::new("invoice_numbers_v2");
	let policy = sample_policy();
	let obj_priv = sample_object_privileges();
	let def_priv = sample_default_privileges();
	let id_op = IdentityOperation::new("users", "id", FieldType::BigInteger);

	let rls_enum: RowSecurityOperation = RowSecurityOperation::set_table_row_security("documents")
		.with_enabled(false)
		.into();
	let seq_enum: SequenceOperation = SequenceOperation::restart(qname2.clone(), 1).into();
	let priv_enum: PrivilegeOperation =
		PrivilegeOperation::revoke(sample_object_privileges()).into();

	let migration = Migration::new("0001_sub_ops", "billing")
		.add_operation(RowSecurityOperation::create_policy(policy.clone()))
		.add_operation(RowSecurityOperation::alter_policy(
			policy.clone(),
			policy.clone(),
		))
		.add_operation(RowSecurityOperation::drop_policy(policy.clone()))
		.add_operation(RowSecurityOperation::set_table_row_security("documents").with_enabled(true))
		.add_operation(SequenceOperation::create(seq_def.clone()))
		.add_operation(SequenceOperation::alter(seq_def.clone(), seq_def.clone()))
		.add_operation(SequenceOperation::drop(seq_def))
		.add_operation(SequenceOperation::rename(
			key.clone(),
			qname.clone(),
			qname2.clone(),
		))
		.add_operation(SequenceOperation::ownership(key.clone(), qname.clone()))
		.add_operation(SequenceOperation::rename_declaration(key, key2))
		.add_operation(SequenceOperation::restart(qname, 42))
		.add_operation(id_op)
		.add_operation(PrivilegeOperation::grant(obj_priv.clone()))
		.add_operation(PrivilegeOperation::revoke(obj_priv))
		.add_operation(PrivilegeOperation::grant_default(def_priv.clone()))
		.add_operation(PrivilegeOperation::revoke_default(def_priv))
		.add_operation(rls_enum)
		.add_operation(seq_enum)
		.add_operation(priv_enum);

	assert_eq!(migration.operations.len(), 19);
}

// ============================================================================
// Tier 1: Constraint (8 variants)
// ============================================================================

#[rstest]
fn constraint_builders_defaults_setters_and_serde_parity() {
	let domain: FieldDomain =
		FieldDomain::enum_domain(ModelEnumRepr::String, [ModelEnumValue::string("open")]).into();

	let cases: Vec<(&str, Constraint, JsonValue)> = vec![
		(
			"PrimaryKey",
			{
				let b: PrimaryKeyConstraintBuilder =
					Constraint::primary_key("pk_items", ["org_id", "id"]);
				b.into()
			},
			json!({"type": "PrimaryKey", "name": "pk_items", "columns": ["org_id", "id"]}),
		),
		(
			"ForeignKey",
			{
				let b: ForeignKeyConstraintBuilder = Constraint::foreign_key(
					"fk_owner",
					["owner_id"],
					"users",
					["id"],
					ForeignKeyAction::Cascade,
					ForeignKeyAction::Restrict,
				);
				b.into()
			},
			json!({
				"type": "ForeignKey",
				"name": "fk_owner",
				"columns": ["owner_id"],
				"referenced_table": "users",
				"referenced_columns": ["id"],
				"on_delete": "Cascade",
				"on_update": "Restrict"
			}),
		),
		(
			"Unique",
			{
				let b: UniqueConstraintBuilder = Constraint::unique("uq_email", ["email"]);
				b.into()
			},
			json!({"type": "Unique", "name": "uq_email", "columns": ["email"]}),
		),
		(
			"Check",
			{
				let b: CheckConstraintBuilder = Constraint::check("ck_age", "age >= 0");
				b.into()
			},
			json!({"type": "Check", "name": "ck_age", "expression": "age >= 0"}),
		),
		(
			"EnumDomain",
			{
				let b: EnumDomainConstraintBuilder = Constraint::enum_domain(
					"ck_status",
					"status",
					FieldDomain::enum_domain(
						ModelEnumRepr::String,
						[ModelEnumValue::string("open")],
					),
				);
				b.into()
			},
			json!({"type": "EnumDomain", "name": "ck_status", "column": "status", "domain": domain}),
		),
		(
			"OneToOne",
			{
				let b: OneToOneConstraintBuilder = Constraint::one_to_one(
					"o2o_profile",
					"user_id",
					"users",
					"id",
					ForeignKeyAction::Cascade,
					ForeignKeyAction::NoAction,
				);
				b.into()
			},
			json!({
				"type": "OneToOne",
				"name": "o2o_profile",
				"column": "user_id",
				"referenced_table": "users",
				"referenced_column": "id",
				"on_delete": "Cascade",
				"on_update": "NoAction"
			}),
		),
		(
			"ManyToMany",
			{
				let b: ManyToManyConstraintBuilder =
					Constraint::many_to_many("m2m_tags", "post_tags", "post_id", "tag_id", "tags");
				b.into()
			},
			json!({
				"type": "ManyToMany",
				"name": "m2m_tags",
				"through_table": "post_tags",
				"source_column": "post_id",
				"target_column": "tag_id",
				"target_table": "tags"
			}),
		),
		(
			"Exclude",
			{
				let b: ExcludeConstraintBuilder =
					Constraint::exclude("ex_room", [("room", "="), ("during", "&&")]);
				b.into()
			},
			json!({"type": "Exclude", "name": "ex_room", "elements": [["room", "="], ["during", "&&"]]}),
		),
	];

	assert_eq!(cases.len(), 8);
	for (label, built, minimal_json) in cases {
		let deserialized: Constraint = from_json(minimal_json.clone());
		assert_eq!(deserialized, built, "{label}: Serde mismatch");
		assert_eq!(
			to_json(&built),
			minimal_json,
			"{label}: serialized JSON mismatch"
		);
	}

	assert!(matches!(
		Constraint::from(
			Constraint::foreign_key(
				"fk_owner",
				["owner_id"],
				"users",
				["id"],
				ForeignKeyAction::Cascade,
				ForeignKeyAction::Restrict,
			)
			.with_deferrable(DeferrableOption::Deferred),
		),
		Constraint::ForeignKey {
			ref name,
			ref columns,
			ref referenced_table,
			ref referenced_columns,
			on_delete: ForeignKeyAction::Cascade,
			on_update: ForeignKeyAction::Restrict,
			deferrable: Some(DeferrableOption::Deferred),
			..
		} if name == "fk_owner"
			&& columns == &vec!["owner_id".to_string()]
			&& referenced_table == "users"
			&& referenced_columns == &vec!["id".to_string()]
	));
	assert!(matches!(
		Constraint::from(
			Constraint::one_to_one(
				"o2o_profile",
				"user_id",
				"users",
				"id",
				ForeignKeyAction::Cascade,
				ForeignKeyAction::NoAction,
			)
			.with_deferrable(DeferrableOption::Immediate),
		),
		Constraint::OneToOne {
			ref name,
			ref column,
			ref referenced_table,
			ref referenced_column,
			on_delete: ForeignKeyAction::Cascade,
			on_update: ForeignKeyAction::NoAction,
			deferrable: Some(DeferrableOption::Immediate),
			..
		} if name == "o2o_profile"
			&& column == "user_id"
			&& referenced_table == "users"
			&& referenced_column == "id"
	));
	assert!(matches!(
		Constraint::from(
			Constraint::exclude("ex_room", [("room", "=")])
				.with_using("gist")
				.with_where_clause("active"),
		),
		Constraint::Exclude {
			ref name,
			ref elements,
			ref using,
			ref where_clause,
			..
		} if name == "ex_room"
			&& elements == &vec![("room".to_string(), "=".to_string())]
			&& using.as_deref() == Some("gist")
			&& where_clause.as_deref() == Some("active")
	));
}

// ============================================================================
// Tier 1: FieldType, IndexType, FieldDomain
// ============================================================================

#[rstest]
fn field_type_builders_defaults_setters_and_serde_parity() {
	let cases: Vec<(&str, FieldType, JsonValue)> = vec![
		(
			"Char",
			{
				let b: CharFieldTypeBuilder = FieldType::char(8);
				b.into()
			},
			json!({"Char": 8}),
		),
		(
			"VarChar",
			{
				let b: VarCharFieldTypeBuilder = FieldType::varchar(255);
				b.into()
			},
			json!({"VarChar": 255}),
		),
		(
			"Decimal",
			{
				let b: DecimalFieldTypeBuilder = FieldType::decimal(10, 2);
				b.into()
			},
			json!({"Decimal": {"precision": 10, "scale": 2}}),
		),
		(
			"Array",
			{
				let b: ArrayFieldTypeBuilder = FieldType::array(FieldType::varchar(32));
				b.into()
			},
			json!({"Array": {"VarChar": 32}}),
		),
		(
			"Enum",
			{
				let b: EnumFieldTypeBuilder = FieldType::enum_values(["draft", "live"]);
				b.into()
			},
			json!({"Enum": {"values": ["draft", "live"]}}),
		),
		(
			"Set",
			{
				let b: SetFieldTypeBuilder = FieldType::set(["read", "write"]);
				b.into()
			},
			json!({"Set": {"values": ["read", "write"]}}),
		),
		(
			"ForeignKey",
			{
				let b: ForeignKeyFieldTypeBuilder =
					FieldType::foreign_key("users", "id", ForeignKeyAction::Cascade);
				b.into()
			},
			json!({"ForeignKey": {"to_table": "users", "to_field": "id", "on_delete": "Cascade"}}),
		),
		(
			"OneToOne",
			{
				let b: OneToOneFieldTypeBuilder = FieldType::one_to_one(
					"auth.User",
					ForeignKeyAction::Cascade,
					ForeignKeyAction::Restrict,
				);
				b.into()
			},
			json!({"OneToOne": {"to": "auth.User", "on_delete": "Cascade", "on_update": "Restrict"}}),
		),
		(
			"ManyToMany",
			{
				let b: ManyToManyFieldTypeBuilder = FieldType::many_to_many("auth.Group");
				b.into()
			},
			json!({"ManyToMany": {"to": "auth.Group"}}),
		),
		(
			"Custom",
			{
				let b: CustomFieldTypeBuilder = FieldType::custom("CITEXT");
				b.into()
			},
			json!({"Custom": "CITEXT"}),
		),
	];

	assert_eq!(cases.len(), 10);
	for (label, built, minimal_json) in cases {
		let deserialized: FieldType = from_json(minimal_json);
		assert_eq!(deserialized, built, "{label}: Serde mismatch");
		match (label, &built) {
			("Char", FieldType::Char { 0: 8, .. }) => {}
			("VarChar", FieldType::VarChar { 0: 255, .. }) => {}
			(
				"Decimal",
				FieldType::Decimal {
					precision: 10,
					scale: 2,
					..
				},
			) => {}
			("Array", FieldType::Array { 0: inner, .. }) => {
				assert!(matches!(inner.as_ref(), FieldType::VarChar { 0: 32, .. }));
			}
			("Enum", FieldType::Enum { values, .. }) => {
				assert_eq!(values, &vec!["draft".to_string(), "live".to_string()]);
			}
			("Set", FieldType::Set { values, .. }) => {
				assert_eq!(values, &vec!["read".to_string(), "write".to_string()]);
			}
			(
				"ForeignKey",
				FieldType::ForeignKey {
					to_table,
					to_field,
					on_delete: ForeignKeyAction::Cascade,
					..
				},
			) => {
				assert_eq!(to_table, "users");
				assert_eq!(to_field, "id");
			}
			(
				"OneToOne",
				FieldType::OneToOne {
					to,
					on_delete: ForeignKeyAction::Cascade,
					on_update: ForeignKeyAction::Restrict,
					..
				},
			) => {
				assert_eq!(to, "auth.User");
			}
			(
				"ManyToMany",
				FieldType::ManyToMany {
					to, through: None, ..
				},
			) => {
				assert_eq!(to, "auth.Group");
			}
			("Custom", FieldType::Custom { 0: sql, .. }) => assert_eq!(sql, "CITEXT"),
			(label, other) => panic!("unexpected FieldType for {label}: {other:?}"),
		}
	}

	assert!(matches!(
		FieldType::from(FieldType::many_to_many("auth.Group").with_through("user_groups")),
		FieldType::ManyToMany {
			ref to,
			ref through,
			..
		} if to == "auth.Group" && through.as_deref() == Some("user_groups")
	));
}

#[cfg(feature = "pgvector")]
#[rstest]
fn pgvector_builders_defaults_setters_and_serde_parity() {
	let vec_builder: VectorFieldTypeBuilder = FieldType::vector(1536);
	let vec_ft: FieldType = vec_builder.into();
	assert!(matches!(
		vec_ft,
		FieldType::Vector {
			dimensions: 1536,
			..
		}
	));
	assert_eq!(
		from_json::<FieldType>(json!({"Vector": {"dimensions": 1536}})),
		vec_ft
	);

	let hnsw_builder: HnswIndexTypeBuilder = IndexType::hnsw();
	let hnsw_default: IndexType = hnsw_builder.into();
	assert!(matches!(
		hnsw_default,
		IndexType::Hnsw {
			m: None,
			ef_construction: None,
			..
		}
	));
	assert_eq!(from_json::<IndexType>(json!({"hnsw": {}})), hnsw_default);
	assert!(matches!(
		IndexType::from(IndexType::hnsw().with_m(16).with_ef_construction(64)),
		IndexType::Hnsw {
			m: Some(16),
			ef_construction: Some(64),
			..
		}
	));

	let ivf_builder: IvfflatIndexTypeBuilder = IndexType::ivfflat();
	let ivf_default: IndexType = ivf_builder.into();
	assert!(matches!(
		ivf_default,
		IndexType::Ivfflat { lists: None, .. }
	));
	assert_eq!(from_json::<IndexType>(json!({"ivfflat": {}})), ivf_default);
	assert!(matches!(
		IndexType::from(IndexType::ivfflat().with_lists(100)),
		IndexType::Ivfflat {
			lists: Some(100),
			..
		}
	));
}

#[rstest]
fn field_domain_builder_and_serde_parity() {
	let b: EnumFieldDomainBuilder = FieldDomain::enum_domain(
		ModelEnumRepr::I32,
		[ModelEnumValue::i32(1), ModelEnumValue::i32(2)],
	);
	let built: FieldDomain = b.into();
	assert!(matches!(
		&built,
		FieldDomain::Enum {
			repr: ModelEnumRepr::I32,
			values,
			..
		} if values == &vec![ModelEnumValue::i32(1), ModelEnumValue::i32(2)]
	));
	assert_eq!(
		from_json::<FieldDomain>(
			json!({"Enum": {"repr": "I32", "values": [{"I32": 1}, {"I32": 2}]}})
		),
		built
	);
}

// ============================================================================
// Tier 1: SequenceOperation (7), RowSecurityOperation (4), PrivilegeOperation (4)
// ============================================================================

#[rstest]
fn sequence_operation_builders_defaults_setters_and_serde_parity() {
	let def = sample_sequence_def();
	let key = SequenceKey::new("billing", "invoice_seq");
	let key2 = SequenceKey::new("billing", "invoice_seq_v2");
	let q1 = QualifiedName::new("seq_a");
	let q2 = QualifiedName::new("seq_b");
	let owner1 = SequenceOwner::new(QualifiedName::new("orders"), "seq");
	let owner2 = SequenceOwner::new(QualifiedName::new("invoices"), "seq");

	let cases: Vec<(&str, SequenceOperation, JsonValue)> = vec![
		(
			"Create",
			{
				let b: CreateSequenceBuilder = SequenceOperation::create(def.clone());
				b.into()
			},
			json!({"kind": "Create", "definition": def}),
		),
		(
			"Alter",
			{
				let b: AlterSequenceBuilder = SequenceOperation::alter(def.clone(), def.clone());
				b.into()
			},
			json!({"kind": "Alter", "old": def, "new": def}),
		),
		(
			"Drop",
			{
				let b: DropSequenceBuilder = SequenceOperation::drop(def.clone());
				b.into()
			},
			json!({"kind": "Drop", "definition": def}),
		),
		(
			"Rename",
			{
				let b: RenameSequenceBuilder =
					SequenceOperation::rename(key.clone(), q1.clone(), q2.clone());
				b.into()
			},
			json!({"kind": "Rename", "key": key, "old": q1, "new": q2}),
		),
		(
			"Ownership",
			{
				let b: SequenceOwnershipBuilder =
					SequenceOperation::ownership(key.clone(), q1.clone());
				b.into()
			},
			json!({"kind": "Ownership", "key": key, "name": q1}),
		),
		(
			"RenameDeclaration",
			{
				let b: RenameSequenceDeclarationBuilder =
					SequenceOperation::rename_declaration(key.clone(), key2.clone());
				b.into()
			},
			json!({"kind": "RenameDeclaration", "old": key, "new": key2}),
		),
		(
			"Restart",
			{
				let b: RestartSequenceBuilder = SequenceOperation::restart(q1.clone(), 50);
				b.into()
			},
			json!({"kind": "Restart", "name": q1, "value": 50}),
		),
	];

	assert_eq!(cases.len(), 7);
	for (label, built, minimal_json) in cases {
		assert_eq!(
			from_json::<SequenceOperation>(minimal_json),
			built,
			"{label}"
		);
		match (label, &built) {
			("Create", SequenceOperation::Create { definition, .. }) => {
				assert_eq!(definition, &def)
			}
			("Alter", SequenceOperation::Alter { old, new, .. }) => {
				assert_eq!(old, &def);
				assert_eq!(new, &def);
			}
			("Drop", SequenceOperation::Drop { definition, .. }) => assert_eq!(definition, &def),
			(
				"Rename",
				SequenceOperation::Rename {
					key: k, old, new, ..
				},
			) => {
				assert_eq!(k, &key);
				assert_eq!(old, &q1);
				assert_eq!(new, &q2);
			}
			(
				"Ownership",
				SequenceOperation::Ownership {
					key: k,
					name,
					old: None,
					new: None,
					..
				},
			) => {
				assert_eq!(k, &key);
				assert_eq!(name, &q1);
			}
			("RenameDeclaration", SequenceOperation::RenameDeclaration { old, new, .. }) => {
				assert_eq!(old, &key);
				assert_eq!(new, &key2);
			}
			(
				"Restart",
				SequenceOperation::Restart {
					name,
					value: 50,
					reverse_value: None,
					..
				},
			) => {
				assert_eq!(name, &q1);
			}
			(label, other) => panic!("unexpected SequenceOperation for {label}: {other:?}"),
		}
	}

	assert!(matches!(
		SequenceOperation::from(
			SequenceOperation::ownership(key.clone(), q1.clone())
				.with_old(owner1.clone())
				.with_new(owner2.clone()),
		),
		SequenceOperation::Ownership {
			key: ref k,
			ref name,
			ref old,
			ref new,
			..
		} if k == &key && name == &q1 && old.as_ref() == Some(&owner1) && new.as_ref() == Some(&owner2)
	));
	assert!(matches!(
		SequenceOperation::from(SequenceOperation::restart(q1.clone(), 50).with_reverse_value(10)),
		SequenceOperation::Restart {
			ref name,
			value: 50,
			reverse_value: Some(10),
			..
		} if name == &q1
	));
}

#[rstest]
fn row_security_operation_builders_defaults_setters_and_serde_parity() {
	let policy = sample_policy();
	let cases: Vec<(&str, RowSecurityOperation, JsonValue)> = vec![
		(
			"CreatePolicy",
			{
				let b: CreatePolicyBuilder = RowSecurityOperation::create_policy(policy.clone());
				b.into()
			},
			json!({"kind": "CreatePolicy", "definition": policy}),
		),
		(
			"AlterPolicy",
			{
				let b: AlterPolicyBuilder =
					RowSecurityOperation::alter_policy(policy.clone(), policy.clone());
				b.into()
			},
			json!({"kind": "AlterPolicy", "old": policy, "new": policy}),
		),
		(
			"DropPolicy",
			{
				let b: DropPolicyBuilder = RowSecurityOperation::drop_policy(policy.clone());
				b.into()
			},
			json!({"kind": "DropPolicy", "definition": policy}),
		),
		(
			"SetTableRowSecurity",
			{
				let b: SetTableRowSecurityBuilder =
					RowSecurityOperation::set_table_row_security("documents");
				b.into()
			},
			json!({"kind": "SetTableRowSecurity", "table": "documents"}),
		),
	];

	assert_eq!(cases.len(), 4);
	for (label, built, minimal_json) in cases {
		assert_eq!(
			from_json::<RowSecurityOperation>(minimal_json),
			built,
			"{label}"
		);
		match (label, &built) {
			("CreatePolicy", RowSecurityOperation::CreatePolicy { definition, .. }) => {
				assert_eq!(definition, &policy);
			}
			("AlterPolicy", RowSecurityOperation::AlterPolicy { old, new, .. }) => {
				assert_eq!(old, &policy);
				assert_eq!(new, &policy);
			}
			("DropPolicy", RowSecurityOperation::DropPolicy { definition, .. }) => {
				assert_eq!(definition, &policy);
			}
			(
				"SetTableRowSecurity",
				RowSecurityOperation::SetTableRowSecurity {
					table,
					enabled: None,
					forced: None,
					..
				},
			) => {
				assert_eq!(table, "documents");
			}
			(label, other) => panic!("unexpected RowSecurityOperation for {label}: {other:?}"),
		}
	}

	assert!(matches!(
		RowSecurityOperation::from(
			RowSecurityOperation::set_table_row_security("documents")
				.with_enabled(true)
				.with_forced(false),
		),
		RowSecurityOperation::SetTableRowSecurity {
			ref table,
			enabled: Some(true),
			forced: Some(false),
			..
		} if table == "documents"
	));
}

#[rstest]
fn privilege_operation_builders_defaults_setters_and_serde_parity() {
	let obj = sample_object_privileges();
	let def = sample_default_privileges();

	let cases: Vec<(&str, PrivilegeOperation, JsonValue)> = vec![
		(
			"Grant",
			{
				let b: GrantPrivilegeBuilder = PrivilegeOperation::grant(obj.clone());
				b.into()
			},
			json!({"kind": "Grant", "definition": obj}),
		),
		(
			"Revoke",
			{
				let b: RevokePrivilegeBuilder = PrivilegeOperation::revoke(obj.clone());
				b.into()
			},
			json!({"kind": "Revoke", "definition": obj}),
		),
		(
			"GrantDefault",
			{
				let b: GrantDefaultPrivilegeBuilder =
					PrivilegeOperation::grant_default(def.clone());
				b.into()
			},
			json!({"kind": "GrantDefault", "definition": def}),
		),
		(
			"RevokeDefault",
			{
				let b: RevokeDefaultPrivilegeBuilder =
					PrivilegeOperation::revoke_default(def.clone());
				b.into()
			},
			json!({"kind": "RevokeDefault", "definition": def}),
		),
	];

	assert_eq!(cases.len(), 4);
	for (label, built, minimal_json) in cases {
		assert_eq!(
			from_json::<PrivilegeOperation>(minimal_json),
			built,
			"{label}"
		);
		match (label, &built) {
			("Grant", PrivilegeOperation::Grant { definition, .. }) => assert_eq!(definition, &obj),
			(
				"Revoke",
				PrivilegeOperation::Revoke {
					definition,
					cascade: false,
					..
				},
			) => assert_eq!(definition, &obj),
			("GrantDefault", PrivilegeOperation::GrantDefault { definition, .. }) => {
				assert_eq!(definition, &def);
			}
			("RevokeDefault", PrivilegeOperation::RevokeDefault { definition, .. }) => {
				assert_eq!(definition, &def);
			}
			(label, other) => panic!("unexpected PrivilegeOperation for {label}: {other:?}"),
		}
	}

	assert!(matches!(
		PrivilegeOperation::from(PrivilegeOperation::revoke(obj.clone()).with_cascade(true)),
		PrivilegeOperation::Revoke {
			ref definition,
			cascade: true,
			..
		} if definition == &obj
	));
}

// ============================================================================
// Tier 2 & Tier 3 constructors
// ============================================================================

#[rstest]
fn tier2_and_tier3_constructors_populate_expected_variants() {
	assert!(matches!(
		PrivilegeTarget::table("users"),
		PrivilegeTarget::Table { ref name, .. } if name == "users"
	));
	assert!(matches!(
		PrivilegeTarget::sequence("users_id_seq"),
		PrivilegeTarget::Sequence { ref name, .. } if name == "users_id_seq"
	));
	assert!(matches!(
		PrivilegeTarget::schema("public"),
		PrivilegeTarget::Schema { ref name, .. } if name == "public"
	));
	assert!(matches!(
		PrivilegeGrantee::role("app"),
		PrivilegeGrantee::Role { ref name, .. } if name == "app"
	));
	assert!(matches!(
		PolicyRole::role("app"),
		PolicyRole::Role { ref name, .. } if name == "app"
	));
	assert!(matches!(
		SequenceBound::value(42),
		SequenceBound::Value { 0: 42, .. }
	));
	assert!(matches!(
		BulkLoadSource::file("/tmp/data.csv"),
		BulkLoadSource::File { 0: ref p, .. } if p == "/tmp/data.csv"
	));
	assert!(matches!(
		BulkLoadSource::program("gzip -dc data.gz"),
		BulkLoadSource::Program { 0: ref c, .. } if c == "gzip -dc data.gz"
	));
	assert!(matches!(
		PartitionValues::less_than("2026"),
		PartitionValues::LessThan { 0: ref v, .. } if v == "2026"
	));
	assert!(matches!(
		PartitionValues::list_in(["eu", "us"]),
		PartitionValues::In { 0: ref vals, .. } if vals == &vec!["eu".to_string(), "us".to_string()]
	));
	assert!(matches!(
		PartitionValues::modulo_count(4),
		PartitionValues::ModuloCount { 0: 4, .. }
	));
	assert!(matches!(
		ModelEnumValue::string("active"),
		ModelEnumValue::String { 0: ref s, .. } if s == "active"
	));
	assert!(matches!(
		ModelEnumValue::i32(7),
		ModelEnumValue::I32 { 0: 7, .. }
	));
	assert!(matches!(
		DependencyCondition::app_installed("gis"),
		DependencyCondition::AppInstalled { 0: ref a, .. } if a == "gis"
	));
	assert!(matches!(
		DependencyCondition::setting_enabled("AUDIT"),
		DependencyCondition::SettingEnabled { 0: ref k, .. } if k == "AUDIT"
	));
	assert!(matches!(
		DependencyCondition::feature_enabled("search"),
		DependencyCondition::FeatureEnabled { 0: ref f, .. } if f == "search"
	));

	// SchemaExpr constructors and typed nulls
	assert_eq!(
		SchemaExpr::function(
			SchemaFunc::Concat,
			[SchemaExpr::col("a"), SchemaExpr::val("b")]
		),
		SchemaExpr::concat([SchemaExpr::col("a"), SchemaExpr::val("b")])
	);
	assert!(matches!(
		SchemaExpr::null_bool(),
		SchemaExpr::Value {
			0: Value::Bool(None),
			..
		}
	));
	assert!(matches!(
		SchemaExpr::null_i8(),
		SchemaExpr::Value {
			0: Value::TinyInt(None),
			..
		}
	));
	assert!(matches!(
		SchemaExpr::null_i16(),
		SchemaExpr::Value {
			0: Value::SmallInt(None),
			..
		}
	));
	assert!(matches!(
		SchemaExpr::null_i32(),
		SchemaExpr::Value {
			0: Value::Int(None),
			..
		}
	));
	assert!(matches!(
		SchemaExpr::null_i64(),
		SchemaExpr::Value {
			0: Value::BigInt(None),
			..
		}
	));
	assert!(matches!(
		SchemaExpr::null_u8(),
		SchemaExpr::Value {
			0: Value::TinyUnsigned(None),
			..
		}
	));
	assert!(matches!(
		SchemaExpr::null_u16(),
		SchemaExpr::Value {
			0: Value::SmallUnsigned(None),
			..
		}
	));
	assert!(matches!(
		SchemaExpr::null_u32(),
		SchemaExpr::Value {
			0: Value::Unsigned(None),
			..
		}
	));
	assert!(matches!(
		SchemaExpr::null_u64(),
		SchemaExpr::Value {
			0: Value::BigUnsigned(None),
			..
		}
	));
	assert!(matches!(
		SchemaExpr::null_f32(),
		SchemaExpr::Value {
			0: Value::Float(None),
			..
		}
	));
	assert!(matches!(
		SchemaExpr::null_f64(),
		SchemaExpr::Value {
			0: Value::Double(None),
			..
		}
	));
	assert!(matches!(
		SchemaExpr::null_char(),
		SchemaExpr::Value {
			0: Value::Char(None),
			..
		}
	));
	assert!(matches!(
		SchemaExpr::null_string(),
		SchemaExpr::Value {
			0: Value::String(None),
			..
		}
	));

	// ColumnType Option-free helpers (Tier 3 stays literal-constructible)
	assert_eq!(ColumnType::char_len(8), ColumnType::Char(Some(8)));
	assert_eq!(ColumnType::char_unbounded(), ColumnType::Char(None));
	assert_eq!(ColumnType::string_len(64), ColumnType::String(Some(64)));
	assert_eq!(ColumnType::string_unbounded(), ColumnType::String(None));
	assert_eq!(
		ColumnType::decimal_len(10, 2),
		ColumnType::Decimal(Some((10, 2)))
	);
	assert_eq!(ColumnType::decimal_unbounded(), ColumnType::Decimal(None));
	assert_eq!(ColumnType::binary_len(16), ColumnType::Binary(Some(16)));
	assert_eq!(ColumnType::binary_unbounded(), ColumnType::Binary(None));
	assert_eq!(ColumnType::var_binary(32), ColumnType::VarBinary(32));
	assert_eq!(
		ColumnType::array(ColumnType::Text),
		ColumnType::Array(Box::new(ColumnType::Text))
	);
	assert_eq!(
		ColumnType::custom("citext"),
		ColumnType::Custom("citext".into())
	);
	#[cfg(feature = "pgvector")]
	assert_eq!(ColumnType::vector(3), ColumnType::Vector(3));
}

// ============================================================================
// Format-1 Normalized Structs — frozen defaults, setters, Serde parity
// ============================================================================

#[rstest]
fn format1_structs_frozen_defaults_and_serde_parity() {
	// Migration
	let default_migration = Migration::new("0001_initial", "myapp");
	assert!(default_migration.operations.is_empty());
	assert!(default_migration.dependencies.is_empty());
	assert!(default_migration.replaces.is_empty());
	assert!(default_migration.atomic);
	assert_eq!(default_migration.initial, None);
	assert!(!default_migration.state_only);
	assert!(!default_migration.database_only);
	assert!(default_migration.swappable_dependencies.is_empty());
	assert!(default_migration.optional_dependencies.is_empty());

	let serde_migration: Migration =
		from_json(json!({"name": "0001_initial", "app_label": "myapp"}));
	assert_eq!(serde_migration.name, default_migration.name);
	assert_eq!(serde_migration.app_label, default_migration.app_label);
	assert_eq!(serde_migration.operations, default_migration.operations);
	assert_eq!(serde_migration.dependencies, default_migration.dependencies);
	assert_eq!(serde_migration.replaces, default_migration.replaces);
	assert_eq!(serde_migration.atomic, default_migration.atomic);
	assert_eq!(serde_migration.initial, default_migration.initial);
	assert_eq!(serde_migration.state_only, default_migration.state_only);
	assert_eq!(
		serde_migration.database_only,
		default_migration.database_only
	);
	assert_eq!(
		serde_migration.swappable_dependencies,
		default_migration.swappable_dependencies
	);
	assert_eq!(
		serde_migration.optional_dependencies,
		default_migration.optional_dependencies
	);

	let configured_migration = Migration::new("0002_custom", "myapp")
		.add_operation(Operation::drop_table("legacy"))
		.add_dependency("myapp", "0001_initial")
		.add_replacement("myapp", "0000_old")
		.add_swappable_dependency(SwappableDependency::new(
			"AUTH_USER_MODEL",
			"auth",
			"User",
			"0001_initial",
		))
		.add_optional_dependency(OptionalDependency::new(
			"gis",
			"0001_initial",
			DependencyCondition::app_installed("gis"),
		))
		.with_atomic(false)
		.with_initial(false)
		.with_state_only(true)
		.with_database_only(true);
	assert!(!configured_migration.atomic);
	assert_eq!(configured_migration.initial, Some(false));
	assert!(configured_migration.state_only);
	assert!(configured_migration.database_only);
	assert_eq!(configured_migration.operations.len(), 1);

	// ColumnDefinition
	let default_col = ColumnDefinition::new("email", FieldType::varchar(255));
	assert!(!default_col.not_null);
	assert!(!default_col.unique);
	assert!(!default_col.primary_key);
	assert!(!default_col.auto_increment);
	assert_eq!(default_col.default, None);
	assert_eq!(default_col.generated, None);
	assert_eq!(default_col.domain, None);
	assert_eq!(default_col.identity, None);
	assert_eq!(default_col.sequence_default, None);
	assert_eq!(
		from_json::<ColumnDefinition>(
			json!({"name": "email", "type_definition": {"VarChar": 255}})
		),
		default_col
	);

	let generated = GeneratedColumnDefinition::typed(
		SchemaExpr::col("first_name").binary(SchemaBinOper::Add, SchemaExpr::col("last_name")),
		GeneratedStorage::Stored,
	);
	let identity = IdentityDefinition::new(IdentityGeneration::Always);
	let seq_default = SequenceDefault::new(
		SequenceKey::new("myapp", "seq"),
		QualifiedName::new("myapp_seq"),
	);
	let configured_col = ColumnDefinition::new("status", FieldType::varchar(32))
		.with_not_null(true)
		.with_unique(true)
		.with_primary_key(true)
		.with_auto_increment(true)
		.with_default("'open'")
		.with_generated(generated.clone())
		.with_domain(FieldDomain::enum_domain(
			ModelEnumRepr::String,
			[
				ModelEnumValue::string("z"),
				ModelEnumValue::string("a"),
				ModelEnumValue::string("z"),
			],
		))
		.with_identity(identity.clone())
		.with_sequence_default(seq_default.clone());
	assert!(configured_col.not_null);
	assert!(configured_col.unique);
	assert!(configured_col.primary_key);
	assert!(configured_col.auto_increment);
	assert_eq!(configured_col.default.as_deref(), Some("'open'"));
	assert_eq!(configured_col.generated, Some(generated));
	assert!(matches!(
		&configured_col.domain,
		Some(FieldDomain::Enum {
			repr: ModelEnumRepr::String,
			values,
			..
		}) if values == &vec![ModelEnumValue::string("a"), ModelEnumValue::string("z")]
	));
	assert_eq!(configured_col.identity, Some(identity));
	assert_eq!(configured_col.sequence_default, Some(seq_default));

	// AlterTableOptions
	let default_alter_opts = AlterTableOptions::new();
	assert_eq!(default_alter_opts.algorithm, None);
	assert_eq!(default_alter_opts.lock, None);
	assert_eq!(
		from_json::<AlterTableOptions>(json!({})),
		default_alter_opts
	);

	// BulkLoadOptions
	let default_bulk_opts = BulkLoadOptions::new();
	assert_eq!(default_bulk_opts.delimiter, None);
	assert_eq!(default_bulk_opts.null_string, None);
	assert!(!default_bulk_opts.header);
	assert_eq!(default_bulk_opts.columns, None);
	assert!(!default_bulk_opts.local);
	assert_eq!(default_bulk_opts.quote, None);
	assert_eq!(default_bulk_opts.escape, None);
	assert_eq!(default_bulk_opts.line_terminator, None);
	assert_eq!(default_bulk_opts.encoding, None);
	assert_eq!(from_json::<BulkLoadOptions>(json!({})), default_bulk_opts);
	let configured_bulk_opts = BulkLoadOptions::new()
		.with_delimiter(',')
		.with_null_string("NULL")
		.with_header(true)
		.with_columns(["id", "name"])
		.with_local(true)
		.with_quote('"')
		.with_escape('\\')
		.with_line_terminator("\n")
		.with_encoding("UTF8");
	assert_eq!(
		configured_bulk_opts.columns,
		Some(vec!["id".into(), "name".into()])
	);

	// PartitionOptions, PartitionDef, InterleaveSpec
	let p_list = PartitionDef::list_in("p_region", ["eu", "us"]);
	assert_eq!(
		p_list,
		PartitionDef::new("p_region", PartitionValues::list_in(["eu", "us"]))
	);
	let p_opts = PartitionOptions::list("region", [p_list]);
	assert_eq!(p_opts.partition_type, PartitionType::List);
	let interleave = InterleaveSpec::new("parents", ["tenant_id", "id"]);
	assert_eq!(
		interleave.parent_columns,
		vec!["tenant_id".to_string(), "id".to_string()]
	);

	// QualifiedName
	let default_qname = QualifiedName::new("events");
	assert_eq!(default_qname.schema, None);
	assert_eq!(
		from_json::<QualifiedName>(json!({"name": "events"})),
		default_qname
	);
	assert_eq!(QualifiedName::from("events"), default_qname);
	assert_eq!(QualifiedName::from("events".to_string()), default_qname);

	// SequenceOptions
	let default_seq_opts = SequenceOptions::new();
	assert_eq!(default_seq_opts.data_type, None);
	assert_eq!(default_seq_opts.increment, None);
	assert_eq!(default_seq_opts.min_value, None);
	assert_eq!(default_seq_opts.max_value, None);
	assert_eq!(default_seq_opts.start, None);
	assert_eq!(default_seq_opts.cache, None);
	assert_eq!(default_seq_opts.cycle, None);
	assert_eq!(from_json::<SequenceOptions>(json!({})), default_seq_opts);
	let populated_seq_opts = SequenceOptions::new()
		.with_data_type(SequenceDataType::BigInteger)
		.with_increment(2)
		.with_min_value(SequenceBound::value(1))
		.with_max_value(SequenceBound::Default)
		.with_start(10)
		.with_cache(5)
		.with_cycle(true);
	assert_eq!(
		populated_seq_opts.data_type,
		Some(SequenceDataType::BigInteger)
	);
	assert_eq!(populated_seq_opts.increment, Some(2));
	assert_eq!(populated_seq_opts.min_value, Some(SequenceBound::value(1)));
	assert_eq!(populated_seq_opts.max_value, Some(SequenceBound::Default));
	assert_eq!(populated_seq_opts.start, Some(10));
	assert_eq!(populated_seq_opts.cache, Some(5));
	assert_eq!(populated_seq_opts.cycle, Some(true));

	// SequenceDefinition
	let default_seq_def = sample_sequence_def();
	assert_eq!(default_seq_def.options, SequenceOptions::new());
	assert_eq!(default_seq_def.owned_by, None);
	assert_eq!(
		from_json::<SequenceDefinition>(json!({
			"key": {"app_label": "billing", "logical_name": "invoice_seq"},
			"name": {"name": "invoice_numbers"}
		})),
		default_seq_def
	);

	// IdentityDefinition
	let default_id_def = IdentityDefinition::new(IdentityGeneration::Always);
	assert_eq!(default_id_def.sequence_name, None);
	assert_eq!(default_id_def.options, SequenceOptions::new());
	assert_eq!(
		from_json::<IdentityDefinition>(json!({"generation": "Always"})),
		default_id_def
	);

	// IdentityOperation (3-arg new + symmetric with_old/with_new sequence_name preservation)
	let default_id_op = IdentityOperation::new("events", "id", FieldType::BigInteger);
	assert_eq!(default_id_op.old, None);
	assert_eq!(default_id_op.new, None);
	assert_eq!(default_id_op.old_field_type, None);
	assert_eq!(
		from_json::<IdentityOperation>(json!({
			"table": {"name": "events"},
			"column": "id",
			"field_type": "BigInteger"
		})),
		default_id_op
	);
	let old_id = IdentityDefinition::new(IdentityGeneration::Always)
		.with_sequence_name(QualifiedName::new("events_id_seq"));
	let new_id = IdentityDefinition::new(IdentityGeneration::ByDefault);
	let old_then_new = IdentityOperation::new("events", "id", FieldType::BigInteger)
		.with_old(old_id.clone())
		.with_new(new_id.clone())
		.with_old_field_type(FieldType::Integer);
	let new_then_old = IdentityOperation::new("events", "id", FieldType::BigInteger)
		.with_new(new_id)
		.with_old(old_id.clone())
		.with_old_field_type(FieldType::Integer);
	assert_eq!(old_then_new, new_then_old);
	assert_eq!(
		old_then_new.new.as_ref().unwrap().sequence_name,
		old_id.sequence_name
	);

	// RowSecurityPolicy
	let default_policy = RowSecurityPolicy::new(
		"documents",
		"p",
		PolicyKind::Permissive,
		PolicyCommand::All,
		[PolicyRole::Public],
	);
	assert_eq!(default_policy.using, None);
	assert_eq!(default_policy.check, None);
	assert_eq!(
		from_json::<RowSecurityPolicy>(json!({
			"table": "documents",
			"name": "p",
			"kind": "Permissive",
			"command": "All",
			"roles": [{"kind": "Public"}]
		})),
		default_policy
	);

	// PrivilegeEntry, ObjectPrivileges, DefaultPrivileges
	let default_entry = PrivilegeEntry::new(PrivilegeKind::Select);
	assert_eq!(default_entry.columns, None);
	assert_eq!(
		from_json::<PrivilegeEntry>(json!({"privilege": "Select"})),
		default_entry
	);
	let default_obj_priv = sample_object_privileges();
	assert!(!default_obj_priv.grant_option);
	assert!(!default_obj_priv.option_only);
	assert_eq!(
		from_json::<ObjectPrivileges>(json!({
			"target": {"kind": "Table", "name": "documents"},
			"privileges": [{"privilege": "Select"}],
			"grantees": [{"kind": "Role", "name": "app_user"}]
		})),
		default_obj_priv
	);
	let default_def_priv = sample_default_privileges();
	assert!(default_def_priv.schemas.is_empty());
	assert!(!default_def_priv.grant_option);
	assert!(!default_def_priv.option_only);
	assert_eq!(
		from_json::<DefaultPrivileges>(json!({
			"target_roles": ["app_owner"],
			"object": "Tables",
			"privileges": ["Select"],
			"grantees": [{"kind": "Role", "name": "app_reader"}]
		})),
		default_def_priv
	);
}
