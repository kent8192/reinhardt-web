// reinhardt-migration-source: 2
use reinhardt::db::migrations::FieldType;
use reinhardt::db::migrations::prelude::*;
pub(super) fn migration() -> Migration {
	Migration::new("0001_initial", "polls")
		.add_operation(Operation::create_table("choices").with_columns(vec![
				ColumnDefinition::new("choice_text", FieldType::varchar(200u32))
					.with_not_null(true),
				ColumnDefinition::new("id", FieldType::BigInteger)
					.with_not_null(true)
					.with_primary_key(true)
					.with_auto_increment(true),
				ColumnDefinition::new("question_id", FieldType::BigInteger).with_not_null(true),
				ColumnDefinition::new("votes", FieldType::Integer)
					.with_not_null(true)
					.with_default("0"),
			]))
		.add_operation(Operation::create_table("questions").with_columns(vec![
				ColumnDefinition::new("id", FieldType::BigInteger)
					.with_not_null(true)
					.with_primary_key(true)
					.with_auto_increment(true),
				ColumnDefinition::new("pub_date", FieldType::TimestampTz).with_not_null(true),
				ColumnDefinition::new("question_text", FieldType::varchar(200u32))
					.with_not_null(true),
			]))
		.with_initial(true)
}
