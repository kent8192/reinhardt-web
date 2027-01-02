// External crates cannot construct `#[non_exhaustive]` struct variants directly.
use reinhardt_db::field_domain::{FieldDomain, ModelEnumRepr, ModelEnumValue};
use reinhardt_db::migrations::{
	Constraint, ObjectPrivileges, Operation, PrivilegeGrantee, PrivilegeKind, PrivilegeOperation,
	PrivilegeTarget, QualifiedName, RowSecurityOperation, SchemaBinOper, SchemaExpr,
	SequenceDefinition, SequenceKey, SequenceOperation,
};

fn main() {
	let _ = Operation::DropTable {
		name: "legacy".to_string(),
	};
	let _ = Constraint::Unique {
		name: "uq_email".to_string(),
		columns: vec!["email".to_string()],
	};
	let _ = SequenceOperation::Create {
		definition: SequenceDefinition::new(
			SequenceKey::new("app", "seq"),
			QualifiedName::new("seq"),
		),
	};
	let _ = RowSecurityOperation::SetTableRowSecurity {
		table: "docs".to_string(),
		enabled: Some(true),
		forced: None,
	};
	let _ = PrivilegeOperation::Grant {
		definition: ObjectPrivileges::new(
			PrivilegeTarget::table("docs"),
			[PrivilegeKind::Select],
			[PrivilegeGrantee::role("app")],
		),
	};
	let _ = FieldDomain::Enum {
		repr: ModelEnumRepr::String,
		values: vec![ModelEnumValue::string("open")],
	};
	let _ = SchemaExpr::Binary {
		left: Box::new(SchemaExpr::col("a")),
		op: SchemaBinOper::Add,
		right: Box::new(SchemaExpr::col("b")),
	};
}
