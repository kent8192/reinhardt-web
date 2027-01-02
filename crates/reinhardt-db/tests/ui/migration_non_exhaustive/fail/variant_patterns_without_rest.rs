// External crates cannot destructure `#[non_exhaustive]` struct or tuple
// variants without `..` (and brace syntax for tuple variants).
use reinhardt_db::migrations::{Constraint, FieldType, Operation, SchemaExpr};

fn inspect_operation(op: &Operation) -> Option<&str> {
	match op {
		Operation::DropTable { name } => Some(name.as_str()),
		_ => None,
	}
}

fn inspect_constraint(c: &Constraint) -> Option<&str> {
	match c {
		Constraint::Check { name, expression } => Some(if expression.is_empty() { name } else { expression }),
		_ => None,
	}
}

fn inspect_field_type(ft: &FieldType) -> Option<u32> {
	match ft {
		FieldType::VarChar(len) => Some(*len),
		_ => None,
	}
}

fn inspect_schema_expr(expr: &SchemaExpr) -> bool {
	match expr {
		SchemaExpr::Column(name) => !name.to_string().is_empty(),
		SchemaExpr::Binary { left, op: _, right } => {
			inspect_schema_expr(left) && inspect_schema_expr(right)
		}
		_ => false,
	}
}

fn main() {
	let op: Operation = Operation::drop_table("legacy").into();
	let _ = inspect_operation(&op);
	let c: Constraint = Constraint::check("c", "id > 0").into();
	let _ = inspect_constraint(&c);
	let ft: FieldType = FieldType::varchar(64).into();
	let _ = inspect_field_type(&ft);
	let expr = SchemaExpr::col("a");
	let _ = inspect_schema_expr(&expr);
}
