// External crates cannot construct `#[non_exhaustive]` tuple variants directly.
use reinhardt_db::field_domain::ModelEnumValue;
use reinhardt_db::migrations::{
	BulkLoadSource, DependencyCondition, FieldType, PartitionValues, SchemaExpr, SequenceBound,
};

fn main() {
	let _ = FieldType::VarChar(255);
	let _ = ModelEnumValue::I32(1);
	let _ = BulkLoadSource::File("/tmp/data.csv".to_string());
	let _ = SequenceBound::Value(10);
	let _ = PartitionValues::ModuloCount(4);
	let _ = DependencyCondition::AppInstalled("gis".to_string());
	let _ = SchemaExpr::Value(reinhardt_query::value::Value::Int(Some(1)));
}
