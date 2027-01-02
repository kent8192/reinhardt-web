//! Create test tables for validator tests
//!
//! Creates test_users, test_products, and test_orders tables.

use reinhardt_db::migrations::{
	ColumnDefinition, Constraint, FieldType, ForeignKeyAction, Migration, Operation,
};

/// Create test tables migration
///
/// Creates the following tables:
/// - test_users: User data with username and email
/// - test_products: Product data with code, price, and stock
/// - test_orders: Order data with references to users and products
pub(super) fn migration() -> Migration {
	Migration::new("0001_create_test_tables", "tests")
		// test_users table
		.add_operation(Operation::from(Operation::create_table("test_users".to_string()).with_columns(vec![
				ColumnDefinition::new(
					"id",
					FieldType::from(FieldType::custom("SERIAL PRIMARY KEY".to_string())),
				),
				ColumnDefinition::new("username", FieldType::from(FieldType::varchar(100))),
				ColumnDefinition::new("email", FieldType::from(FieldType::varchar(255))),
				ColumnDefinition::new(
					"created_at",
					FieldType::from(FieldType::custom("TIMESTAMP DEFAULT CURRENT_TIMESTAMP".to_string())),
				),
			]).with_constraints(vec![
				Constraint::from(Constraint::unique("test_users_username_unique".to_string(), vec!["username".to_string()])),
				Constraint::from(Constraint::unique("test_users_email_unique".to_string(), vec!["email".to_string()])),
			])))
		// test_products table
		.add_operation(Operation::from(Operation::create_table("test_products".to_string()).with_columns(vec![
				ColumnDefinition::new(
					"id",
					FieldType::from(FieldType::custom("SERIAL PRIMARY KEY".to_string())),
				),
				ColumnDefinition::new("name", FieldType::from(FieldType::varchar(200))),
				ColumnDefinition::new("code", FieldType::from(FieldType::varchar(50))),
				ColumnDefinition::new("price", FieldType::from(FieldType::decimal(10, 2))),
				ColumnDefinition::new("stock", FieldType::Integer),
				ColumnDefinition::new(
					"created_at",
					FieldType::from(FieldType::custom("TIMESTAMP DEFAULT CURRENT_TIMESTAMP".to_string())),
				),
			]).with_constraints(vec![
				Constraint::from(Constraint::unique("test_products_code_unique".to_string(), vec!["code".to_string()])),
				Constraint::from(Constraint::check("test_products_price_check".to_string(), "price >= 0".to_string())),
				Constraint::from(Constraint::check("test_products_stock_check".to_string(), "stock >= 0".to_string())),
			])))
		// test_orders table
		.add_operation(Operation::from(Operation::create_table("test_orders".to_string()).with_columns(vec![
				ColumnDefinition::new(
					"id",
					FieldType::from(FieldType::custom("SERIAL PRIMARY KEY".to_string())),
				),
				ColumnDefinition::new("user_id", FieldType::Integer),
				ColumnDefinition::new("product_id", FieldType::Integer),
				ColumnDefinition::new("quantity", FieldType::Integer),
				ColumnDefinition::new(
					"order_date",
					FieldType::from(FieldType::custom("TIMESTAMP DEFAULT CURRENT_TIMESTAMP".to_string())),
				),
			]).with_constraints(vec![
				Constraint::from(Constraint::foreign_key("test_orders_user_id_fkey".to_string(), vec!["user_id".to_string()], "test_users".to_string(), vec!["id".to_string()], ForeignKeyAction::NoAction, ForeignKeyAction::NoAction)),
				Constraint::from(Constraint::foreign_key("test_orders_product_id_fkey".to_string(), vec!["product_id".to_string()], "test_products".to_string(), vec!["id".to_string()], ForeignKeyAction::NoAction, ForeignKeyAction::NoAction)),
				Constraint::from(Constraint::unique("test_orders_user_product_unique".to_string(), vec!["user_id".to_string(), "product_id".to_string()])),
				Constraint::from(Constraint::check("test_orders_quantity_check".to_string(), "quantity > 0".to_string())),
			])))
}
