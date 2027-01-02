// reinhardt-migration-source: 2
use reinhardt::db::migrations::FieldType;
use reinhardt::db::migrations::prelude::*;

pub(super) fn migration() -> Migration {
	Migration::new("0002_question_author", "polls")
		.add_operation(Operation::add_column(
			"questions",
			ColumnDefinition::new("author_id", FieldType::BigInteger).with_not_null(true),
		))
		.add_dependency("polls", "0001_initial")
}
