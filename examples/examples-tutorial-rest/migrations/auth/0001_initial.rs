// reinhardt-migration-source: 2
use reinhardt::db::migrations::FieldType;
use reinhardt::db::migrations::prelude::*;
pub(super) fn migration() -> Migration {
	Migration::new("0001_initial", "auth")
		.add_operation(
			Operation::create_table("auth_permission").with_columns(vec![
				ColumnDefinition::new("app_label", FieldType::varchar(100u32)).with_not_null(true),
				ColumnDefinition::new("codename", FieldType::varchar(100u32)).with_not_null(true),
				ColumnDefinition::new("id", FieldType::Uuid)
					.with_not_null(true)
					.with_primary_key(true),
				ColumnDefinition::new("name", FieldType::varchar(255u32)).with_not_null(true),
			]),
		)
		.add_operation(
			Operation::create_table("auth_group")
				.with_columns(vec![
					ColumnDefinition::new("description", FieldType::varchar(500u32)),
					ColumnDefinition::new("id", FieldType::Uuid)
						.with_not_null(true)
						.with_primary_key(true),
					ColumnDefinition::new("name", FieldType::varchar(150u32))
						.with_not_null(true)
						.with_unique(true),
				])
				.with_constraints(vec![Constraint::unique(
					"auth_group_name_uniq",
					vec!["name"],
				)]),
		)
		.with_initial(true)
}
