//! Create constraint test tables
//!
//! Creates test_posts and test_comments tables for testing
//! composite UNIQUE constraints and CASCADE DELETE behavior.

use reinhardt_db::migrations::{
	ColumnDefinition, Constraint, FieldType, ForeignKeyAction, Migration, Operation,
};

/// Create constraint test tables migration
///
/// Creates the following tables:
/// - test_posts: Posts with composite UNIQUE constraint on (user_id, title)
/// - test_comments: Comments with CASCADE DELETE on post_id
pub(super) fn migration() -> Migration {
	Migration::new("0002_create_constraint_test_tables", "tests")
		// Must depend on 0001 because test_posts references test_users
		.add_dependency("tests", "0001_create_test_tables")
		// test_posts table
		.add_operation(Operation::from(Operation::create_table("test_posts".to_string()).with_columns(vec![
				ColumnDefinition::new(
					"id",
					FieldType::from(FieldType::custom("SERIAL PRIMARY KEY".to_string())),
				),
				ColumnDefinition::new("user_id", FieldType::Integer),
				ColumnDefinition::new("title", FieldType::from(FieldType::varchar(200))),
				ColumnDefinition::new("content", FieldType::Text),
				ColumnDefinition::new(
					"created_at",
					FieldType::from(FieldType::custom("TIMESTAMP DEFAULT CURRENT_TIMESTAMP".to_string())),
				),
			]).with_constraints(vec![
				Constraint::from(Constraint::foreign_key("test_posts_user_id_fkey".to_string(), vec!["user_id".to_string()], "test_users".to_string(), vec!["id".to_string()], ForeignKeyAction::NoAction, ForeignKeyAction::NoAction)),
				Constraint::from(Constraint::unique("test_posts_user_title_unique".to_string(), vec!["user_id".to_string(), "title".to_string()])),
			])))
		// test_comments table
		.add_operation(Operation::from(Operation::create_table("test_comments".to_string()).with_columns(vec![
				ColumnDefinition::new(
					"id",
					FieldType::from(FieldType::custom("SERIAL PRIMARY KEY".to_string())),
				),
				ColumnDefinition::new("post_id", FieldType::Integer),
				ColumnDefinition::new("user_id", FieldType::Integer),
				ColumnDefinition::new("content", FieldType::Text),
				ColumnDefinition::new(
					"created_at",
					FieldType::from(FieldType::custom("TIMESTAMP DEFAULT CURRENT_TIMESTAMP".to_string())),
				),
			]).with_constraints(vec![
				Constraint::from(Constraint::foreign_key("test_comments_post_id_fkey".to_string(), vec!["post_id".to_string()], "test_posts".to_string(), vec!["id".to_string()], ForeignKeyAction::Cascade, ForeignKeyAction::NoAction)),
				Constraint::from(Constraint::foreign_key("test_comments_user_id_fkey".to_string(), vec!["user_id".to_string()], "test_users".to_string(), vec!["id".to_string()], ForeignKeyAction::NoAction, ForeignKeyAction::NoAction)),
			])))
}
