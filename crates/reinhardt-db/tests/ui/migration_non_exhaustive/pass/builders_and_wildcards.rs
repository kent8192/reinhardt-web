// Supported external usage of the non-exhaustive migration types: builders
// and constructors populate state, introspection, registry metadata, and
// migration enums; fielded struct and tuple variants destructure with `..`;
// enum matches carry a wildcard arm that fails explicitly.
use reinhardt_db::field_domain::{FieldDomain, ModelEnumRepr, ModelEnumValue};
use reinhardt_db::migrations::introspection::{ColumnInfo, DatabaseSchema, TableInfo};
use reinhardt_db::migrations::operations::OperationStatement;
use reinhardt_db::migrations::{
	BulkLoadSource, Constraint, DependencyCondition, FieldMetadata, FieldState, FieldType,
	IndexType, ModelMetadata, ModelState, Operation, PartitionValues, PolicyRole,
	PrivilegeGrantee, PrivilegeTarget, ProjectState, SchemaExpr, SequenceBound,
};

fn describe_operation(operation: &Operation) -> Result<String, String> {
	match operation {
		Operation::CreateTable { name, .. } => Ok(format!("create {name}")),
		Operation::DropTable { name, .. } => Ok(format!("drop {name}")),
		other => Err(format!("unsupported migration operation: {other:?}")),
	}
}

fn describe_field_type(field_type: &FieldType) -> Result<String, String> {
	match field_type {
		FieldType::BigInteger => Ok("bigint".to_string()),
		FieldType::Text => Ok("text".to_string()),
		FieldType::VarChar { 0: len, .. } => Ok(format!("varchar({len})")),
		FieldType::Decimal {
			precision, scale, ..
		} => Ok(format!("decimal({precision},{scale})")),
		other => Err(format!("unsupported field type: {other:?}")),
	}
}

fn describe_constraint(constraint: &Constraint) -> Result<&'static str, String> {
	match constraint {
		Constraint::Unique { .. } => Ok("unique"),
		Constraint::Check { .. } => Ok("check"),
		other => Err(format!("unsupported constraint: {other:?}")),
	}
}

fn describe_index_type(index_type: IndexType) -> Result<&'static str, String> {
	match index_type {
		IndexType::BTree => Ok("btree"),
		IndexType::Hash => Ok("hash"),
		other => Err(format!("unsupported index method: {other:?}")),
	}
}

fn describe_statement(statement: &OperationStatement) -> Result<&'static str, String> {
	match statement {
		OperationStatement::RawSql(_) => Ok("raw sql"),
		_ => Err("unsupported operation statement".to_string()),
	}
}

fn main() {
	// Introspection metadata
	let mut column = ColumnInfo::new("id", FieldType::BigInteger, false)
		.with_auto_increment(true)
		.with_default(None);
	column.nullable = false;
	let table = TableInfo::new("accounts")
		.with_column(column)
		.with_primary_key(vec!["id".to_string()]);
	let schema = DatabaseSchema::new()
		.with_table(table)
		.with_default_schema(Some("public".to_string()));
	let TableInfo {
		name, primary_key, ..
	} = &schema.tables["accounts"];
	assert_eq!(name, "accounts");
	assert_eq!(primary_key, &vec!["id".to_string()]);

	// Migration state
	let field = FieldState::new("id", FieldType::BigInteger, false)
		.with_param("primary_key", "true")
		.with_generated(None);
	let model = ModelState::new("accounts", "Account")
		.with_table_name("accounts")
		.with_field(field);
	let state = ProjectState::new().with_model(model);
	assert_eq!(
		state
			.get_model("accounts", "Account")
			.map(|model| model.table_name.as_str()),
		Some("accounts")
	);

	// Registry metadata
	let mut metadata = ModelMetadata::new("accounts", "Account", "accounts");
	metadata.add_field(
		"id".to_string(),
		FieldMetadata::new(FieldType::BigInteger).with_param("primary_key", "true"),
	);
	assert_eq!(metadata.to_model_state().table_name, "accounts");

	// Tier-1 enums: construct via builders/From, match struct and tuple variants with `..`.
	let drop: Operation = Operation::drop_table("legacy").into();
	assert_eq!(describe_operation(&drop).as_deref(), Ok("drop legacy"));
	assert_eq!(describe_field_type(&FieldType::Text).as_deref(), Ok("text"));
	let varchar: FieldType = FieldType::varchar(64).into();
	assert_eq!(
		describe_field_type(&varchar).as_deref(),
		Ok("varchar(64)")
	);
	let decimal: FieldType = FieldType::decimal(10, 2).into();
	assert_eq!(
		describe_field_type(&decimal).as_deref(),
		Ok("decimal(10,2)")
	);
	assert!(describe_field_type(&FieldType::Uuid).is_err());

	let unique: Constraint = Constraint::unique("accounts_email_key", ["email"]).into();
	assert_eq!(describe_constraint(&unique), Ok("unique"));
	assert_eq!(describe_index_type(IndexType::Hash), Ok("hash"));
	assert!(describe_index_type(IndexType::Gin).is_err());

	// FieldDomain & Tier-2 enums: construct via constructors, destructure with `..` + wildcard arm.
	let domain: FieldDomain = FieldDomain::enum_domain(
		ModelEnumRepr::String,
		[ModelEnumValue::string("active")],
	)
	.into();
	match domain {
		FieldDomain::Enum { repr, values, .. } => {
			assert_eq!(repr, ModelEnumRepr::String);
			match &values[0] {
				ModelEnumValue::String { 0: value, .. } => assert_eq!(value, "active"),
				_ => panic!("unexpected enum value"),
			}
		}
		_ => panic!("unexpected field domain"),
	}

	match BulkLoadSource::file("/tmp/data.csv") {
		BulkLoadSource::File { 0: path, .. } => assert_eq!(path, "/tmp/data.csv"),
		BulkLoadSource::Stdin => panic!("unexpected stdin"),
		_ => panic!("unexpected source"),
	}
	match PartitionValues::modulo_count(4) {
		PartitionValues::ModuloCount { 0: count, .. } => assert_eq!(count, 4),
		_ => panic!("unexpected partition values"),
	}
	match DependencyCondition::app_installed("gis") {
		DependencyCondition::AppInstalled { 0: app, .. } => assert_eq!(app, "gis"),
		_ => panic!("unexpected dependency condition"),
	}
	match SequenceBound::value(10) {
		SequenceBound::Value { 0: v, .. } => assert_eq!(v, 10),
		SequenceBound::Default => panic!("unexpected default"),
		_ => panic!("unexpected bound"),
	}
	match PrivilegeTarget::table("accounts") {
		PrivilegeTarget::Table { name, .. } => assert_eq!(name, "accounts"),
		_ => panic!("unexpected target"),
	}
	match PrivilegeGrantee::role("app") {
		PrivilegeGrantee::Role { name, .. } => assert_eq!(name, "app"),
		PrivilegeGrantee::Public => panic!("unexpected public"),
		_ => panic!("unexpected grantee"),
	}
	match PolicyRole::role("app") {
		PolicyRole::Role { name, .. } => assert_eq!(name, "app"),
		PolicyRole::Public => panic!("unexpected public"),
		_ => panic!("unexpected role"),
	}
	match SchemaExpr::col("email") {
		SchemaExpr::Column { 0: col, .. } => assert_eq!(col.to_string(), "email"),
		_ => panic!("unexpected schema expr"),
	}

	let statement = OperationStatement::RawSql("SELECT 1".to_string());
	assert_eq!(describe_statement(&statement), Ok("raw sql"));
}
