#![cfg(feature = "migrations")]
//! Exhaustive frozen-defaults, builder-equivalence, and Serde-alignment tests
//! for Reinhardt's migration API (#7025 / #7027).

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
use serde::de::DeserializeOwned;
use serde_json::{Value as JsonValue, json};

fn from_json<T: DeserializeOwned>(value: JsonValue) -> T {
	serde_json::from_value(value).expect("minimal JSON must deserialize using frozen defaults")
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
	// Verify every builder name is reachable from `reinhardt_db::migrations::*`
	// as well as `reinhardt_db::migrations::operations::*`.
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
fn operation_builders_defaults_match_literals_and_minimal_serde_json() {
	let col = sample_column();
	let check: Constraint = Constraint::check("c_pos", "id > 0").into();
	let seq_op: SequenceOperation = SequenceOperation::create(sample_sequence_def()).into();
	let rls_op: RowSecurityOperation = RowSecurityOperation::create_policy(sample_policy()).into();
	let id_op = IdentityOperation::new("users", "id", FieldType::BigInteger);
	let priv_op: PrivilegeOperation = PrivilegeOperation::grant(sample_object_privileges()).into();

	let cases: Vec<(&str, Operation, Operation, JsonValue)> = vec![
		(
			"CreateTable",
			{
				let b: CreateTableBuilder = Operation::create_table("users");
				b.into()
			},
			Operation::CreateTable {
				name: "users".into(),
				columns: vec![],
				constraints: vec![],
				without_rowid: None,
				interleave_in_parent: None,
				partition: None,
			},
			json!({"type": "CreateTable", "name": "users"}),
		),
		(
			"DropTable",
			{
				let b: DropTableBuilder = Operation::drop_table("users");
				b.into()
			},
			Operation::DropTable {
				name: "users".into(),
			},
			json!({"type": "DropTable", "name": "users"}),
		),
		(
			"AddColumn",
			{
				let b: AddColumnBuilder = Operation::add_column("users", col.clone());
				b.into()
			},
			Operation::AddColumn {
				table: "users".into(),
				column: col.clone(),
				mysql_options: None,
			},
			json!({"type": "AddColumn", "table": "users", "column": col}),
		),
		(
			"DropColumn",
			{
				let b: DropColumnBuilder = Operation::drop_column("users", "legacy");
				b.into()
			},
			Operation::DropColumn {
				table: "users".into(),
				column: "legacy".into(),
				old_definition: None,
			},
			json!({"type": "DropColumn", "table": "users", "column": "legacy"}),
		),
		(
			"AlterColumn",
			{
				let b: AlterColumnBuilder = Operation::alter_column("users", "id", col.clone());
				b.into()
			},
			Operation::AlterColumn {
				table: "users".into(),
				column: "id".into(),
				old_definition: None,
				new_definition: col.clone(),
				mysql_options: None,
			},
			json!({"type": "AlterColumn", "table": "users", "column": "id", "new_definition": col}),
		),
		(
			"RenameTable",
			{
				let b: RenameTableBuilder = Operation::rename_table("old_t", "new_t");
				b.into()
			},
			Operation::RenameTable {
				old_name: "old_t".into(),
				new_name: "new_t".into(),
			},
			json!({"type": "RenameTable", "old_name": "old_t", "new_name": "new_t"}),
		),
		(
			"RenameColumn",
			{
				let b: RenameColumnBuilder = Operation::rename_column("users", "old_c", "new_c");
				b.into()
			},
			Operation::RenameColumn {
				table: "users".into(),
				old_name: "old_c".into(),
				new_name: "new_c".into(),
			},
			json!({"type": "RenameColumn", "table": "users", "old_name": "old_c", "new_name": "new_c"}),
		),
		(
			"AddConstraint",
			{
				let b: AddConstraintBuilder = Operation::add_constraint("users", "CHECK (id > 0)");
				b.into()
			},
			Operation::AddConstraint {
				table: "users".into(),
				constraint_sql: "CHECK (id > 0)".into(),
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
			Operation::AddConstraintDefinition {
				table: "users".into(),
				constraint: check.clone(),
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
			Operation::AddConstraintRepair {
				table: "users".into(),
				constraint_sql: "CHECK (id > 0)".into(),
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
			Operation::RestoreConstraintOnRollback {
				table: "users".into(),
				constraint_sql: "CHECK (id > 0)".into(),
			},
			json!({"type": "RestoreConstraintOnRollback", "table": "users", "constraint_sql": "CHECK (id > 0)"}),
		),
		(
			"DropConstraint",
			{
				let b: DropConstraintBuilder = Operation::drop_constraint("users", "c_pos");
				b.into()
			},
			Operation::DropConstraint {
				table: "users".into(),
				constraint_name: "c_pos".into(),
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
			Operation::DropConstraintDefinition {
				table: "users".into(),
				constraint: check.clone(),
			},
			json!({"type": "DropConstraintDefinition", "table": "users", "constraint": check}),
		),
		(
			"CreateIndex",
			{
				let b: CreateIndexBuilder = Operation::create_index("users");
				b.into()
			},
			Operation::CreateIndex {
				table: "users".into(),
				columns: vec![],
				unique: false,
				index_type: None,
				where_clause: None,
				concurrently: false,
				expressions: None,
				mysql_options: None,
				operator_class: None,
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
			Operation::CreateNamedIndex {
				table: "users".into(),
				name: "users_email_idx".into(),
				columns: vec![],
				unique: false,
				index_type: None,
				where_clause: None,
				concurrently: false,
				expressions: None,
				mysql_options: None,
				operator_class: None,
			},
			json!({"type": "CreateNamedIndex", "table": "users", "name": "users_email_idx"}),
		),
		(
			"CreateIndexRepair",
			{
				let b: CreateIndexRepairBuilder = Operation::create_index_repair("users");
				b.into()
			},
			Operation::CreateIndexRepair {
				table: "users".into(),
				name: None,
				columns: vec![],
				unique: false,
				index_type: None,
				where_clause: None,
				concurrently: false,
				expressions: None,
				mysql_options: None,
				operator_class: None,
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
			Operation::RestoreIndexOnRollback {
				table: "users".into(),
				name: None,
				columns: vec![],
				unique: false,
				index_type: None,
				where_clause: None,
				concurrently: false,
				expressions: None,
				mysql_options: None,
				operator_class: None,
			},
			json!({"type": "RestoreIndexOnRollback", "table": "users"}),
		),
		(
			"DropIndex",
			{
				let b: DropIndexBuilder = Operation::drop_index("users", ["email"]);
				b.into()
			},
			Operation::DropIndex {
				table: "users".into(),
				columns: vec!["email".into()],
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
			Operation::DropNamedIndex {
				table: "users".into(),
				name: "users_email_idx".into(),
				columns: vec![],
				unique: false,
				index_type: None,
				where_clause: None,
				concurrently: false,
				expressions: None,
				mysql_options: None,
				operator_class: None,
			},
			json!({"type": "DropNamedIndex", "table": "users", "name": "users_email_idx"}),
		),
		(
			"RunSQL",
			{
				let b: RunSQLBuilder = Operation::run_sql("SELECT 1");
				b.into()
			},
			Operation::RunSQL {
				sql: "SELECT 1".into(),
				reverse_sql: None,
			},
			json!({"type": "RunSQL", "sql": "SELECT 1"}),
		),
		(
			"AlterTableComment",
			{
				let b: AlterTableCommentBuilder = Operation::alter_table_comment("users");
				b.into()
			},
			Operation::AlterTableComment {
				table: "users".into(),
				comment: None,
			},
			json!({"type": "AlterTableComment", "table": "users"}),
		),
		(
			"AlterUniqueTogether",
			{
				let b: AlterUniqueTogetherBuilder = Operation::alter_unique_together("users");
				b.into()
			},
			Operation::AlterUniqueTogether {
				table: "users".into(),
				unique_together: vec![],
			},
			json!({"type": "AlterUniqueTogether", "table": "users"}),
		),
		(
			"AlterModelOptions",
			{
				let b: AlterModelOptionsBuilder = Operation::alter_model_options("users");
				b.into()
			},
			Operation::AlterModelOptions {
				table: "users".into(),
				options: HashMap::new(),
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
			Operation::CreateInheritedTable {
				name: "admins".into(),
				columns: vec![],
				base_table: "users".into(),
				join_column: "user_id".into(),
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
			Operation::AddDiscriminatorColumn {
				table: "users".into(),
				column_name: "kind".into(),
				default_value: "standard".into(),
			},
			json!({"type": "AddDiscriminatorColumn", "table": "users", "column_name": "kind", "default_value": "standard"}),
		),
		(
			"MoveModel",
			{
				let b: MoveModelBuilder = Operation::move_model("User", "legacy", "accounts");
				b.into()
			},
			Operation::MoveModel {
				model_name: "User".into(),
				from_app: "legacy".into(),
				to_app: "accounts".into(),
				rename_table: false,
				old_table_name: None,
				new_table_name: None,
			},
			json!({"type": "MoveModel", "model_name": "User", "from_app": "legacy", "to_app": "accounts"}),
		),
		(
			"CreateSchema",
			{
				let b: CreateSchemaBuilder = Operation::create_schema("analytics");
				b.into()
			},
			Operation::CreateSchema {
				name: "analytics".into(),
				if_not_exists: false,
			},
			json!({"type": "CreateSchema", "name": "analytics"}),
		),
		(
			"DropSchema",
			{
				let b: DropSchemaBuilder = Operation::drop_schema("analytics");
				b.into()
			},
			Operation::DropSchema {
				name: "analytics".into(),
				cascade: false,
				if_exists: true,
			},
			json!({"type": "DropSchema", "name": "analytics"}),
		),
		(
			"CreateExtension",
			{
				let b: CreateExtensionBuilder = Operation::create_extension("vector");
				b.into()
			},
			Operation::CreateExtension {
				name: "vector".into(),
				if_not_exists: true,
				schema: None,
			},
			json!({"type": "CreateExtension", "name": "vector"}),
		),
		(
			"DropExtension",
			{
				let b: DropExtensionBuilder = Operation::drop_extension("vector");
				b.into()
			},
			Operation::DropExtension {
				name: "vector".into(),
				if_exists: true,
				cascade: false,
			},
			json!({"type": "DropExtension", "name": "vector"}),
		),
		(
			"BulkLoad",
			{
				let b: BulkLoadBuilder = Operation::bulk_load("events", BulkLoadSource::Stdin);
				b.into()
			},
			Operation::BulkLoad {
				table: "events".into(),
				source: BulkLoadSource::Stdin,
				format: BulkLoadFormat::Text,
				options: BulkLoadOptions::default(),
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
			Operation::SetAutoIncrementValue {
				table: "users".into(),
				column: "id".into(),
				value: 100,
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
			Operation::CreateCompositePrimaryKey {
				table: "memberships".into(),
				columns: vec!["org_id".into(), "user_id".into()],
				constraint_name: None,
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
			Operation::RowSecurity {
				operation: rls_op.clone(),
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
			Operation::Sequence {
				operation: seq_op.clone(),
			},
			json!({"type": "Sequence", "operation": seq_op}),
		),
		(
			"Identity",
			{
				let b: IdentityBuilder = Operation::identity(id_op.clone());
				b.into()
			},
			Operation::Identity {
				operation: id_op.clone(),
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
			Operation::Privilege {
				operation: priv_op.clone(),
			},
			json!({"type": "Privilege", "operation": priv_op}),
		),
	];

	assert_eq!(cases.len(), 37);
	for (label, built, expected_literal, minimal_json) in cases {
		assert_eq!(built, expected_literal, "{label}: builder default mismatch");
		let deserialized: Operation = from_json(minimal_json);
		assert_eq!(
			deserialized, built,
			"{label}: Serde minimal JSON default mismatch"
		);
	}
}

#[rstest]
fn operation_builders_with_all_setters_match_variant_literals() {
	let col = sample_column();
	let old_col = ColumnDefinition::new("id", FieldType::Integer);
	let mysql_opts = AlterTableOptions::new()
		.with_algorithm(MySqlAlgorithm::Inplace)
		.with_lock(MySqlLock::None);
	let interleave = InterleaveSpec::new("parents", ["parent_id"]);
	let partition = PartitionOptions::range("id", [PartitionDef::less_than("p0", "100")]);
	let constraint: Constraint = Constraint::unique("u_email", ["email"]).into();

	assert_eq!(
		Operation::from(
			Operation::create_table("users")
				.with_columns([col.clone()])
				.with_constraints([Constraint::unique("u_email", ["email"])])
				.with_without_rowid(true)
				.with_interleave_in_parent(interleave.clone())
				.with_partition(partition.clone()),
		),
		Operation::CreateTable {
			name: "users".into(),
			columns: vec![col.clone()],
			constraints: vec![constraint],
			without_rowid: Some(true),
			interleave_in_parent: Some(interleave),
			partition: Some(partition),
		}
	);
	assert_eq!(
		Operation::from(Operation::add_column("users", col.clone()).with_mysql_options(mysql_opts),),
		Operation::AddColumn {
			table: "users".into(),
			column: col.clone(),
			mysql_options: Some(mysql_opts),
		}
	);
	assert_eq!(
		Operation::from(Operation::drop_column("users", "id").with_old_definition(old_col.clone()),),
		Operation::DropColumn {
			table: "users".into(),
			column: "id".into(),
			old_definition: Some(old_col.clone()),
		}
	);
	assert_eq!(
		Operation::from(
			Operation::alter_column("users", "id", col.clone())
				.with_old_definition(old_col.clone())
				.with_mysql_options(mysql_opts),
		),
		Operation::AlterColumn {
			table: "users".into(),
			column: "id".into(),
			old_definition: Some(old_col),
			new_definition: col.clone(),
			mysql_options: Some(mysql_opts),
		}
	);
	assert_eq!(
		Operation::from(
			Operation::create_index("users")
				.with_columns(["email"])
				.with_unique(true)
				.with_index_type(IndexType::Gin)
				.with_where_clause("active")
				.with_concurrently(true)
				.with_expressions(["lower(email)"])
				.with_mysql_options(mysql_opts)
				.with_operator_class("gin_trgm_ops"),
		),
		Operation::CreateIndex {
			table: "users".into(),
			columns: vec!["email".into()],
			unique: true,
			index_type: Some(IndexType::Gin),
			where_clause: Some("active".into()),
			concurrently: true,
			expressions: Some(vec!["lower(email)".into()]),
			mysql_options: Some(mysql_opts),
			operator_class: Some("gin_trgm_ops".into()),
		}
	);
	assert_eq!(
		Operation::from(
			Operation::create_named_index("users", "idx_users_email")
				.with_columns(["email"])
				.with_unique(true)
				.with_index_type(IndexType::Hash)
				.with_where_clause("active")
				.with_concurrently(true)
				.with_expressions(["lower(email)"])
				.with_mysql_options(mysql_opts)
				.with_operator_class("varchar_pattern_ops"),
		),
		Operation::CreateNamedIndex {
			table: "users".into(),
			name: "idx_users_email".into(),
			columns: vec!["email".into()],
			unique: true,
			index_type: Some(IndexType::Hash),
			where_clause: Some("active".into()),
			concurrently: true,
			expressions: Some(vec!["lower(email)".into()]),
			mysql_options: Some(mysql_opts),
			operator_class: Some("varchar_pattern_ops".into()),
		}
	);
	assert_eq!(
		Operation::from(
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
		),
		Operation::CreateIndexRepair {
			table: "users".into(),
			name: Some("idx_repair".into()),
			columns: vec!["email".into()],
			unique: true,
			index_type: Some(IndexType::BTree),
			where_clause: Some("active".into()),
			concurrently: true,
			expressions: Some(vec!["lower(email)".into()]),
			mysql_options: Some(mysql_opts),
			operator_class: Some("text_pattern_ops".into()),
		}
	);
	assert_eq!(
		Operation::from(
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
		),
		Operation::RestoreIndexOnRollback {
			table: "users".into(),
			name: Some("idx_restore".into()),
			columns: vec!["email".into()],
			unique: true,
			index_type: Some(IndexType::Gist),
			where_clause: Some("active".into()),
			concurrently: true,
			expressions: Some(vec!["lower(email)".into()]),
			mysql_options: Some(mysql_opts),
			operator_class: Some("gist_trgm_ops".into()),
		}
	);
	assert_eq!(
		Operation::from(
			Operation::drop_named_index("users", "idx_users_email")
				.with_columns(["email"])
				.with_unique(true)
				.with_index_type(IndexType::Brin)
				.with_where_clause("active")
				.with_concurrently(true)
				.with_expressions(["lower(email)"])
				.with_mysql_options(mysql_opts)
				.with_operator_class("minmax_ops"),
		),
		Operation::DropNamedIndex {
			table: "users".into(),
			name: "idx_users_email".into(),
			columns: vec!["email".into()],
			unique: true,
			index_type: Some(IndexType::Brin),
			where_clause: Some("active".into()),
			concurrently: true,
			expressions: Some(vec!["lower(email)".into()]),
			mysql_options: Some(mysql_opts),
			operator_class: Some("minmax_ops".into()),
		}
	);
	assert_eq!(
		Operation::from(Operation::run_sql("SELECT 1").with_reverse_sql("SELECT 0")),
		Operation::RunSQL {
			sql: "SELECT 1".into(),
			reverse_sql: Some("SELECT 0".into()),
		}
	);
	assert_eq!(
		Operation::from(Operation::alter_table_comment("users").with_comment("User table")),
		Operation::AlterTableComment {
			table: "users".into(),
			comment: Some("User table".into()),
		}
	);
	assert_eq!(
		Operation::from(
			Operation::alter_unique_together("users").with_unique_together([["org_id", "email"]]),
		),
		Operation::AlterUniqueTogether {
			table: "users".into(),
			unique_together: vec![vec!["org_id".into(), "email".into()]],
		}
	);
	assert_eq!(
		Operation::from(Operation::alter_model_options("users").with_options([("ordering", "id")]),),
		Operation::AlterModelOptions {
			table: "users".into(),
			options: HashMap::from([("ordering".into(), "id".into())]),
		}
	);
	assert_eq!(
		Operation::from(
			Operation::create_inherited_table("admins", "users", "user_id")
				.with_columns([col.clone()]),
		),
		Operation::CreateInheritedTable {
			name: "admins".into(),
			columns: vec![col],
			base_table: "users".into(),
			join_column: "user_id".into(),
		}
	);
	assert_eq!(
		Operation::from(
			Operation::move_model("User", "legacy", "accounts")
				.with_rename_table(true)
				.with_old_table_name("legacy_user")
				.with_new_table_name("accounts_user"),
		),
		Operation::MoveModel {
			model_name: "User".into(),
			from_app: "legacy".into(),
			to_app: "accounts".into(),
			rename_table: true,
			old_table_name: Some("legacy_user".into()),
			new_table_name: Some("accounts_user".into()),
		}
	);
	assert_eq!(
		Operation::from(Operation::create_schema("analytics").with_if_not_exists(true)),
		Operation::CreateSchema {
			name: "analytics".into(),
			if_not_exists: true,
		}
	);
	assert_eq!(
		Operation::from(
			Operation::drop_schema("analytics")
				.with_cascade(true)
				.with_if_exists(false),
		),
		Operation::DropSchema {
			name: "analytics".into(),
			cascade: true,
			if_exists: false,
		}
	);
	assert_eq!(
		Operation::from(
			Operation::create_extension("vector")
				.with_if_not_exists(false)
				.with_schema("extensions"),
		),
		Operation::CreateExtension {
			name: "vector".into(),
			if_not_exists: false,
			schema: Some("extensions".into()),
		}
	);
	assert_eq!(
		Operation::from(
			Operation::drop_extension("vector")
				.with_if_exists(false)
				.with_cascade(true),
		),
		Operation::DropExtension {
			name: "vector".into(),
			if_exists: false,
			cascade: true,
		}
	);
	let bulk_opts = BulkLoadOptions::new().with_header(true).with_delimiter(',');
	assert_eq!(
		Operation::from(
			Operation::bulk_load("events", BulkLoadSource::file("/tmp/events.csv"))
				.with_format(BulkLoadFormat::Csv)
				.with_options(bulk_opts.clone()),
		),
		Operation::BulkLoad {
			table: "events".into(),
			source: BulkLoadSource::File("/tmp/events.csv".into()),
			format: BulkLoadFormat::Csv,
			options: bulk_opts,
		}
	);
	assert_eq!(
		Operation::from(
			Operation::create_composite_primary_key("memberships", ["org_id", "user_id"])
				.with_constraint_name("pk_memberships"),
		),
		Operation::CreateCompositePrimaryKey {
			table: "memberships".into(),
			columns: vec!["org_id".into(), "user_id".into()],
			constraint_name: Some("pk_memberships".into()),
		}
	);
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
		.add_operation(RowSecurityOperation::SetTableRowSecurity {
			table: "documents".into(),
			enabled: Some(false),
			forced: None,
		})
		.add_operation(SequenceOperation::Restart {
			name: qname2,
			value: 1,
			reverse_value: None,
		})
		.add_operation(PrivilegeOperation::Revoke {
			definition: sample_object_privileges(),
			cascade: false,
		});

	assert_eq!(migration.operations.len(), 19);
}

// ============================================================================
// Tier 1: Constraint (8 variants)
// ============================================================================

#[rstest]
fn constraint_builders_defaults_setters_and_serde_parity() {
	let domain: FieldDomain =
		FieldDomain::enum_domain(ModelEnumRepr::String, [ModelEnumValue::string("open")]).into();

	let cases: Vec<(&str, Constraint, Constraint, JsonValue)> = vec![
		(
			"PrimaryKey",
			{
				let b: PrimaryKeyConstraintBuilder =
					Constraint::primary_key("pk_items", ["org_id", "id"]);
				b.into()
			},
			Constraint::PrimaryKey {
				name: "pk_items".into(),
				columns: vec!["org_id".into(), "id".into()],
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
			Constraint::ForeignKey {
				name: "fk_owner".into(),
				columns: vec!["owner_id".into()],
				referenced_table: "users".into(),
				referenced_columns: vec!["id".into()],
				on_delete: ForeignKeyAction::Cascade,
				on_update: ForeignKeyAction::Restrict,
				deferrable: None,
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
			Constraint::Unique {
				name: "uq_email".into(),
				columns: vec!["email".into()],
			},
			json!({"type": "Unique", "name": "uq_email", "columns": ["email"]}),
		),
		(
			"Check",
			{
				let b: CheckConstraintBuilder = Constraint::check("ck_age", "age >= 0");
				b.into()
			},
			Constraint::Check {
				name: "ck_age".into(),
				expression: "age >= 0".into(),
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
			Constraint::EnumDomain {
				name: "ck_status".into(),
				column: "status".into(),
				domain: domain.clone(),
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
			Constraint::OneToOne {
				name: "o2o_profile".into(),
				column: "user_id".into(),
				referenced_table: "users".into(),
				referenced_column: "id".into(),
				on_delete: ForeignKeyAction::Cascade,
				on_update: ForeignKeyAction::NoAction,
				deferrable: None,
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
			Constraint::ManyToMany {
				name: "m2m_tags".into(),
				through_table: "post_tags".into(),
				source_column: "post_id".into(),
				target_column: "tag_id".into(),
				target_table: "tags".into(),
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
			Constraint::Exclude {
				name: "ex_room".into(),
				elements: vec![("room".into(), "=".into()), ("during".into(), "&&".into())],
				using: None,
				where_clause: None,
			},
			json!({"type": "Exclude", "name": "ex_room", "elements": [["room", "="], ["during", "&&"]]}),
		),
	];

	assert_eq!(cases.len(), 8);
	for (label, built, expected_literal, minimal_json) in cases {
		assert_eq!(built, expected_literal, "{label}");
		let deserialized: Constraint = from_json(minimal_json);
		assert_eq!(deserialized, built, "{label}: Serde mismatch");
	}

	assert_eq!(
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
			name: "fk_owner".into(),
			columns: vec!["owner_id".into()],
			referenced_table: "users".into(),
			referenced_columns: vec!["id".into()],
			on_delete: ForeignKeyAction::Cascade,
			on_update: ForeignKeyAction::Restrict,
			deferrable: Some(DeferrableOption::Deferred),
		}
	);
	assert_eq!(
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
			name: "o2o_profile".into(),
			column: "user_id".into(),
			referenced_table: "users".into(),
			referenced_column: "id".into(),
			on_delete: ForeignKeyAction::Cascade,
			on_update: ForeignKeyAction::NoAction,
			deferrable: Some(DeferrableOption::Immediate),
		}
	);
	assert_eq!(
		Constraint::from(
			Constraint::exclude("ex_room", [("room", "=")])
				.with_using("gist")
				.with_where_clause("active"),
		),
		Constraint::Exclude {
			name: "ex_room".into(),
			elements: vec![("room".into(), "=".into())],
			using: Some("gist".into()),
			where_clause: Some("active".into()),
		}
	);
}

// ============================================================================
// Tier 1: FieldType, IndexType, FieldDomain
// ============================================================================

#[rstest]
fn field_type_builders_defaults_setters_and_serde_parity() {
	let cases: Vec<(&str, FieldType, FieldType, JsonValue)> = vec![
		(
			"Char",
			{
				let b: CharFieldTypeBuilder = FieldType::char(8);
				b.into()
			},
			FieldType::Char(8),
			json!({"Char": 8}),
		),
		(
			"VarChar",
			{
				let b: VarCharFieldTypeBuilder = FieldType::varchar(255);
				b.into()
			},
			FieldType::VarChar(255),
			json!({"VarChar": 255}),
		),
		(
			"Decimal",
			{
				let b: DecimalFieldTypeBuilder = FieldType::decimal(10, 2);
				b.into()
			},
			FieldType::Decimal {
				precision: 10,
				scale: 2,
			},
			json!({"Decimal": {"precision": 10, "scale": 2}}),
		),
		(
			"Array",
			{
				let b: ArrayFieldTypeBuilder = FieldType::array(FieldType::varchar(32));
				b.into()
			},
			FieldType::Array(Box::new(FieldType::VarChar(32))),
			json!({"Array": {"VarChar": 32}}),
		),
		(
			"Enum",
			{
				let b: EnumFieldTypeBuilder = FieldType::enum_values(["draft", "live"]);
				b.into()
			},
			FieldType::Enum {
				values: vec!["draft".into(), "live".into()],
			},
			json!({"Enum": {"values": ["draft", "live"]}}),
		),
		(
			"Set",
			{
				let b: SetFieldTypeBuilder = FieldType::set(["read", "write"]);
				b.into()
			},
			FieldType::Set {
				values: vec!["read".into(), "write".into()],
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
			FieldType::ForeignKey {
				to_table: "users".into(),
				to_field: "id".into(),
				on_delete: ForeignKeyAction::Cascade,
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
			FieldType::OneToOne {
				to: "auth.User".into(),
				on_delete: ForeignKeyAction::Cascade,
				on_update: ForeignKeyAction::Restrict,
			},
			json!({"OneToOne": {"to": "auth.User", "on_delete": "Cascade", "on_update": "Restrict"}}),
		),
		(
			"ManyToMany",
			{
				let b: ManyToManyFieldTypeBuilder = FieldType::many_to_many("auth.Group");
				b.into()
			},
			FieldType::ManyToMany {
				to: "auth.Group".into(),
				through: None,
			},
			json!({"ManyToMany": {"to": "auth.Group"}}),
		),
		(
			"Custom",
			{
				let b: CustomFieldTypeBuilder = FieldType::custom("CITEXT");
				b.into()
			},
			FieldType::Custom("CITEXT".into()),
			json!({"Custom": "CITEXT"}),
		),
	];

	assert_eq!(cases.len(), 10);
	for (label, built, expected_literal, minimal_json) in cases {
		assert_eq!(built, expected_literal, "{label}");
		let deserialized: FieldType = from_json(minimal_json);
		assert_eq!(deserialized, built, "{label}: Serde mismatch");
	}

	assert_eq!(
		FieldType::from(FieldType::many_to_many("auth.Group").with_through("user_groups")),
		FieldType::ManyToMany {
			to: "auth.Group".into(),
			through: Some("user_groups".into()),
		}
	);
}

#[cfg(feature = "pgvector")]
#[rstest]
fn pgvector_builders_defaults_setters_and_serde_parity() {
	let vec_builder: VectorFieldTypeBuilder = FieldType::vector(1536);
	let vec_ft: FieldType = vec_builder.into();
	assert_eq!(vec_ft, FieldType::Vector { dimensions: 1536 });
	assert_eq!(
		from_json::<FieldType>(json!({"Vector": {"dimensions": 1536}})),
		vec_ft
	);

	let hnsw_builder: HnswIndexTypeBuilder = IndexType::hnsw();
	let hnsw_default: IndexType = hnsw_builder.into();
	assert_eq!(
		hnsw_default,
		IndexType::Hnsw {
			m: None,
			ef_construction: None,
		}
	);
	assert_eq!(from_json::<IndexType>(json!({"hnsw": {}})), hnsw_default);
	assert_eq!(
		IndexType::from(IndexType::hnsw().with_m(16).with_ef_construction(64)),
		IndexType::Hnsw {
			m: Some(16),
			ef_construction: Some(64),
		}
	);

	let ivf_builder: IvfflatIndexTypeBuilder = IndexType::ivfflat();
	let ivf_default: IndexType = ivf_builder.into();
	assert_eq!(ivf_default, IndexType::Ivfflat { lists: None });
	assert_eq!(from_json::<IndexType>(json!({"ivfflat": {}})), ivf_default);
	assert_eq!(
		IndexType::from(IndexType::ivfflat().with_lists(100)),
		IndexType::Ivfflat { lists: Some(100) }
	);
}

#[rstest]
fn field_domain_builder_and_serde_parity() {
	let b: EnumFieldDomainBuilder = FieldDomain::enum_domain(
		ModelEnumRepr::I32,
		[ModelEnumValue::i32(1), ModelEnumValue::i32(2)],
	);
	let built: FieldDomain = b.into();
	assert_eq!(
		built,
		FieldDomain::Enum {
			repr: ModelEnumRepr::I32,
			values: vec![ModelEnumValue::I32(1), ModelEnumValue::I32(2)],
		}
	);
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

	let cases: Vec<(&str, SequenceOperation, SequenceOperation, JsonValue)> = vec![
		(
			"Create",
			{
				let b: CreateSequenceBuilder = SequenceOperation::create(def.clone());
				b.into()
			},
			SequenceOperation::Create {
				definition: def.clone(),
			},
			json!({"kind": "Create", "definition": def}),
		),
		(
			"Alter",
			{
				let b: AlterSequenceBuilder = SequenceOperation::alter(def.clone(), def.clone());
				b.into()
			},
			SequenceOperation::Alter {
				old: def.clone(),
				new: def.clone(),
			},
			json!({"kind": "Alter", "old": def, "new": def}),
		),
		(
			"Drop",
			{
				let b: DropSequenceBuilder = SequenceOperation::drop(def.clone());
				b.into()
			},
			SequenceOperation::Drop {
				definition: def.clone(),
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
			SequenceOperation::Rename {
				key: key.clone(),
				old: q1.clone(),
				new: q2.clone(),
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
			SequenceOperation::Ownership {
				key: key.clone(),
				name: q1.clone(),
				old: None,
				new: None,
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
			SequenceOperation::RenameDeclaration {
				old: key.clone(),
				new: key2.clone(),
			},
			json!({"kind": "RenameDeclaration", "old": key, "new": key2}),
		),
		(
			"Restart",
			{
				let b: RestartSequenceBuilder = SequenceOperation::restart(q1.clone(), 50);
				b.into()
			},
			SequenceOperation::Restart {
				name: q1.clone(),
				value: 50,
				reverse_value: None,
			},
			json!({"kind": "Restart", "name": q1, "value": 50}),
		),
	];

	assert_eq!(cases.len(), 7);
	for (label, built, expected_literal, minimal_json) in cases {
		assert_eq!(built, expected_literal, "{label}");
		assert_eq!(
			from_json::<SequenceOperation>(minimal_json),
			built,
			"{label}"
		);
	}

	assert_eq!(
		SequenceOperation::from(
			SequenceOperation::ownership(key.clone(), q1.clone())
				.with_old(owner1.clone())
				.with_new(owner2.clone()),
		),
		SequenceOperation::Ownership {
			key,
			name: q1.clone(),
			old: Some(owner1),
			new: Some(owner2),
		}
	);
	assert_eq!(
		SequenceOperation::from(SequenceOperation::restart(q1.clone(), 50).with_reverse_value(10)),
		SequenceOperation::Restart {
			name: q1,
			value: 50,
			reverse_value: Some(10),
		}
	);
}

#[rstest]
fn row_security_operation_builders_defaults_setters_and_serde_parity() {
	let policy = sample_policy();
	let cases: Vec<(&str, RowSecurityOperation, RowSecurityOperation, JsonValue)> = vec![
		(
			"CreatePolicy",
			{
				let b: CreatePolicyBuilder = RowSecurityOperation::create_policy(policy.clone());
				b.into()
			},
			RowSecurityOperation::CreatePolicy {
				definition: policy.clone(),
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
			RowSecurityOperation::AlterPolicy {
				old: policy.clone(),
				new: policy.clone(),
			},
			json!({"kind": "AlterPolicy", "old": policy, "new": policy}),
		),
		(
			"DropPolicy",
			{
				let b: DropPolicyBuilder = RowSecurityOperation::drop_policy(policy.clone());
				b.into()
			},
			RowSecurityOperation::DropPolicy {
				definition: policy.clone(),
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
			RowSecurityOperation::SetTableRowSecurity {
				table: "documents".into(),
				enabled: None,
				forced: None,
			},
			json!({"kind": "SetTableRowSecurity", "table": "documents"}),
		),
	];

	assert_eq!(cases.len(), 4);
	for (label, built, expected_literal, minimal_json) in cases {
		assert_eq!(built, expected_literal, "{label}");
		assert_eq!(
			from_json::<RowSecurityOperation>(minimal_json),
			built,
			"{label}"
		);
	}

	assert_eq!(
		RowSecurityOperation::from(
			RowSecurityOperation::set_table_row_security("documents")
				.with_enabled(true)
				.with_forced(false),
		),
		RowSecurityOperation::SetTableRowSecurity {
			table: "documents".into(),
			enabled: Some(true),
			forced: Some(false),
		}
	);
}

#[rstest]
fn privilege_operation_builders_defaults_setters_and_serde_parity() {
	let obj = sample_object_privileges();
	let def = sample_default_privileges();

	let cases: Vec<(&str, PrivilegeOperation, PrivilegeOperation, JsonValue)> = vec![
		(
			"Grant",
			{
				let b: GrantPrivilegeBuilder = PrivilegeOperation::grant(obj.clone());
				b.into()
			},
			PrivilegeOperation::Grant {
				definition: obj.clone(),
			},
			json!({"kind": "Grant", "definition": obj}),
		),
		(
			"Revoke",
			{
				let b: RevokePrivilegeBuilder = PrivilegeOperation::revoke(obj.clone());
				b.into()
			},
			PrivilegeOperation::Revoke {
				definition: obj.clone(),
				cascade: false,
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
			PrivilegeOperation::GrantDefault {
				definition: def.clone(),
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
			PrivilegeOperation::RevokeDefault {
				definition: def.clone(),
			},
			json!({"kind": "RevokeDefault", "definition": def}),
		),
	];

	assert_eq!(cases.len(), 4);
	for (label, built, expected_literal, minimal_json) in cases {
		assert_eq!(built, expected_literal, "{label}");
		assert_eq!(
			from_json::<PrivilegeOperation>(minimal_json),
			built,
			"{label}"
		);
	}

	assert_eq!(
		PrivilegeOperation::from(PrivilegeOperation::revoke(obj.clone()).with_cascade(true)),
		PrivilegeOperation::Revoke {
			definition: obj,
			cascade: true,
		}
	);
}

// ============================================================================
// Tier 2 & Tier 3 constructors
// ============================================================================

#[rstest]
fn tier2_and_tier3_constructors_match_variant_literals() {
	assert_eq!(
		PrivilegeTarget::table("users"),
		PrivilegeTarget::Table {
			name: "users".into()
		}
	);
	assert_eq!(
		PrivilegeTarget::sequence("users_id_seq"),
		PrivilegeTarget::Sequence {
			name: "users_id_seq".into()
		}
	);
	assert_eq!(
		PrivilegeTarget::schema("public"),
		PrivilegeTarget::Schema {
			name: "public".into()
		}
	);
	assert_eq!(
		PrivilegeGrantee::role("app"),
		PrivilegeGrantee::Role { name: "app".into() }
	);
	assert_eq!(
		PolicyRole::role("app"),
		PolicyRole::Role { name: "app".into() }
	);
	assert_eq!(SequenceBound::value(42), SequenceBound::Value(42));
	assert_eq!(
		BulkLoadSource::file("/tmp/data.csv"),
		BulkLoadSource::File("/tmp/data.csv".into())
	);
	assert_eq!(
		BulkLoadSource::program("gzip -dc data.gz"),
		BulkLoadSource::Program("gzip -dc data.gz".into())
	);
	assert_eq!(
		PartitionValues::less_than("2026"),
		PartitionValues::LessThan("2026".into())
	);
	assert_eq!(
		PartitionValues::list_in(["eu", "us"]),
		PartitionValues::In(vec!["eu".into(), "us".into()])
	);
	assert_eq!(
		PartitionValues::modulo_count(4),
		PartitionValues::ModuloCount(4)
	);
	assert_eq!(
		ModelEnumValue::string("active"),
		ModelEnumValue::String("active".into())
	);
	assert_eq!(ModelEnumValue::i32(7), ModelEnumValue::I32(7));
	assert_eq!(
		DependencyCondition::app_installed("gis"),
		DependencyCondition::AppInstalled("gis".into())
	);
	assert_eq!(
		DependencyCondition::setting_enabled("AUDIT"),
		DependencyCondition::SettingEnabled("AUDIT".into())
	);
	assert_eq!(
		DependencyCondition::feature_enabled("search"),
		DependencyCondition::FeatureEnabled("search".into())
	);

	// SchemaExpr constructors and typed nulls
	assert_eq!(
		SchemaExpr::function(
			SchemaFunc::Concat,
			[SchemaExpr::col("a"), SchemaExpr::val("b")]
		),
		SchemaExpr::concat([SchemaExpr::col("a"), SchemaExpr::val("b")])
	);
	assert_eq!(
		SchemaExpr::null_bool(),
		SchemaExpr::Value(Value::Bool(None))
	);
	assert_eq!(
		SchemaExpr::null_i8(),
		SchemaExpr::Value(Value::TinyInt(None))
	);
	assert_eq!(
		SchemaExpr::null_i16(),
		SchemaExpr::Value(Value::SmallInt(None))
	);
	assert_eq!(SchemaExpr::null_i32(), SchemaExpr::Value(Value::Int(None)));
	assert_eq!(
		SchemaExpr::null_i64(),
		SchemaExpr::Value(Value::BigInt(None))
	);
	assert_eq!(
		SchemaExpr::null_u8(),
		SchemaExpr::Value(Value::TinyUnsigned(None))
	);
	assert_eq!(
		SchemaExpr::null_u16(),
		SchemaExpr::Value(Value::SmallUnsigned(None))
	);
	assert_eq!(
		SchemaExpr::null_u32(),
		SchemaExpr::Value(Value::Unsigned(None))
	);
	assert_eq!(
		SchemaExpr::null_u64(),
		SchemaExpr::Value(Value::BigUnsigned(None))
	);
	assert_eq!(
		SchemaExpr::null_f32(),
		SchemaExpr::Value(Value::Float(None))
	);
	assert_eq!(
		SchemaExpr::null_f64(),
		SchemaExpr::Value(Value::Double(None))
	);
	assert_eq!(
		SchemaExpr::null_char(),
		SchemaExpr::Value(Value::Char(None))
	);
	assert_eq!(
		SchemaExpr::null_string(),
		SchemaExpr::Value(Value::String(None))
	);

	// ColumnType Option-free helpers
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
	assert_eq!(
		configured_col.domain,
		Some(FieldDomain::Enum {
			repr: ModelEnumRepr::String,
			values: vec![
				ModelEnumValue::String("a".into()),
				ModelEnumValue::String("z".into()),
			],
		})
	);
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
	assert_eq!(populated_seq_opts.min_value, Some(SequenceBound::Value(1)));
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
