// reinhardt-migration-source: 2
use reinhardt::db::migrations::FieldType;
use reinhardt::db::migrations::prelude::*;
pub(super) fn migration() -> Migration {
	Migration::new("0001_initial", "users")
		.add_operation(
			Operation::create_table("users")
				.with_columns(vec![
					ColumnDefinition::new("created_at", FieldType::TimestampTz).with_not_null(true),
					ColumnDefinition::new("id", FieldType::BigInteger)
						.with_not_null(true)
						.with_primary_key(true)
						.with_auto_increment(true),
					ColumnDefinition::new("is_active", FieldType::Boolean)
						.with_not_null(true)
						.with_default("true"),
					ColumnDefinition::new("is_superuser", FieldType::Boolean)
						.with_not_null(true)
						.with_default("false"),
					ColumnDefinition::new("last_login", FieldType::TimestampTz),
					ColumnDefinition::new("password_hash", FieldType::varchar(255u32)),
					ColumnDefinition::new("username", FieldType::varchar(150u32))
						.with_not_null(true)
						.with_unique(true),
				])
				.with_constraints(vec![Constraint::unique(
					"users_user_username_uniq",
					vec!["username"],
				)]),
		)
		.with_initial(true)
}
