// reinhardt-migration-source: 2
use reinhardt::db::migrations::FieldType;
use reinhardt::db::migrations::prelude::*;
pub(super) fn migration() -> Migration {
	Migration::new("0001_initial", "snippets")
		.add_operation(Operation::create_table("snippets").with_columns(vec![
				ColumnDefinition::new("code", FieldType::varchar(10000u32)).with_not_null(true),
				ColumnDefinition::new("created_at", FieldType::TimestampTz).with_not_null(true),
				ColumnDefinition::new("id", FieldType::BigInteger)
					.with_not_null(true)
					.with_primary_key(true)
					.with_auto_increment(true),
				ColumnDefinition::new("language", FieldType::varchar(50u32)).with_not_null(true),
				ColumnDefinition::new("title", FieldType::varchar(100u32)).with_not_null(true),
			]))
		.with_initial(true)
}
