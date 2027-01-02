//! Create async query test tables
//!
//! Creates test_models table for async query integration tests.

use reinhardt_db::migrations::{ColumnDefinition, FieldType, Migration, Operation};

/// Create async query test tables migration
///
/// Creates the following table:
/// - test_models: Simple model table for async query tests
pub(super) fn migration() -> Migration {
	Migration::new("0003_create_async_query_test_tables", "tests").add_operation(Operation::from(
		Operation::create_table("test_models".to_string()).with_columns(vec![
			ColumnDefinition::new(
				"id",
				FieldType::from(FieldType::custom("SERIAL PRIMARY KEY".to_string())),
			),
			ColumnDefinition::new("name", FieldType::Text),
		]),
	))
}
