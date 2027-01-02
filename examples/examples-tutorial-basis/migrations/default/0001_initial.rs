// reinhardt-migration-source: 2
use reinhardt::db::migrations::FieldType;
use reinhardt::db::migrations::prelude::*;
pub(super) fn migration() -> Migration {
	Migration::new("0001_initial", "default")
		.add_operation(Operation::create_table("sessions").with_columns(vec![
				ColumnDefinition::new("created_at", FieldType::BigInteger).with_not_null(true),
				ColumnDefinition::new("expire_date", FieldType::BigInteger).with_not_null(true),
				ColumnDefinition::new("last_accessed", FieldType::BigInteger),
				ColumnDefinition::new("session_data", FieldType::varchar(65535u32))
					.with_not_null(true),
				ColumnDefinition::new("session_key", FieldType::varchar(255u32))
					.with_not_null(true)
					.with_primary_key(true),
			]))
		.with_initial(true)
}
