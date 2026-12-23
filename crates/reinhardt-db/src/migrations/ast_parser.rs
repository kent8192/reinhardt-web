//! AST parser utilities for migration files
//!
//! Provides helper functions to extract migration metadata and operations
//! from parsed Rust ASTs. Cross-app `MoveModel` literals retain app labels,
//! the table-rename flag, and optional table names through filesystem round trips.

use super::{Migration, Result};
use syn::{Expr, File, Item, ItemFn, Stmt};

/// Extract migration metadata from parsed AST
pub fn extract_migration_metadata(ast: &File, app_label: &str, name: &str) -> Result<Migration> {
	let dependencies = extract_dependencies(ast)?;
	let atomic = extract_atomic(ast).unwrap_or(true);
	let replaces = extract_replaces(ast).unwrap_or_default();
	let operations = extract_operations(ast).unwrap_or_default();
	let initial = extract_initial(ast);
	let swappable_dependencies =
		extract_dependency_metadata(ast, "swappable_dependencies", parse_swappable_dependency)?;
	let optional_dependencies =
		extract_dependency_metadata(ast, "optional_dependencies", parse_optional_dependency)?;

	Ok(Migration {
		app_label: app_label.to_string(),
		name: name.to_string(),
		operations,
		dependencies,
		atomic,
		replaces,
		initial,
		state_only: false,
		database_only: false,
		swappable_dependencies,
		optional_dependencies,
	})
}

/// Keep conditional dependency literals instead of silently discarding them.
fn extract_dependency_metadata<T>(
	ast: &File,
	field_name: &str,
	parse: fn(&Expr) -> Option<T>,
) -> Result<Vec<T>> {
	let expression = ast.items.iter().find_map(|item| {
		if let Item::Fn(func) = item
			&& func.sig.ident == "migration"
			&& let Some(Stmt::Expr(expr, _)) = func.block.stmts.last()
		{
			extract_field_from_migration_struct(expr, field_name)
		} else {
			None
		}
	});
	let Some(expression) = expression else {
		return Ok(Vec::new());
	};
	let invalid = || {
		super::MigrationError::InvalidMigration(format!(
			"Unsupported {field_name} metadata; use literal dependency values"
		))
	};
	let expressions = match expression {
		Expr::Array(array) => array.elems,
		Expr::Macro(mac) if mac.mac.path.is_ident("vec") => {
			let tokens = mac.mac.tokens;
			syn::parse2::<syn::ExprArray>(quote::quote! { [#tokens] })
				.map_err(|_| invalid())?
				.elems
		}
		Expr::Call(call) if dependency_constructor(&call, "Vec") && call.args.is_empty() => {
			return Ok(Vec::new());
		}
		_ => return Err(invalid()),
	};
	expressions
		.iter()
		.map(|expression| parse(expression).ok_or_else(invalid))
		.collect()
}

fn dependency_constructor(call: &syn::ExprCall, type_name: &str) -> bool {
	let Expr::Path(path) = call.func.as_ref() else {
		return false;
	};
	let mut segments = path.path.segments.iter().rev();
	segments
		.next()
		.is_some_and(|segment| segment.ident == "new")
		&& segments
			.next()
			.is_some_and(|segment| segment.ident == type_name)
}

fn parse_swappable_dependency(expr: &Expr) -> Option<super::dependency::SwappableDependency> {
	use super::dependency::SwappableDependency;
	match expr {
		Expr::Call(call)
			if dependency_constructor(call, "SwappableDependency") && call.args.len() == 4 =>
		{
			Some(SwappableDependency::new(
				extract_string_literal(&call.args[0])?,
				extract_string_literal(&call.args[1])?,
				extract_string_literal(&call.args[2])?,
				extract_string_literal(&call.args[3])?,
			))
		}
		Expr::Struct(value) if value.path.segments.last()?.ident == "SwappableDependency" => {
			Some(SwappableDependency {
				setting_key: extract_string_field(&value.fields, "setting_key")?,
				default_app: extract_string_field(&value.fields, "default_app")?,
				default_model: extract_string_field(&value.fields, "default_model")?,
				migration_name: extract_string_field(&value.fields, "migration_name")?,
			})
		}
		_ => None,
	}
}

fn parse_optional_dependency(expr: &Expr) -> Option<super::dependency::OptionalDependency> {
	use super::dependency::OptionalDependency;
	match expr {
		Expr::Call(call)
			if dependency_constructor(call, "OptionalDependency") && call.args.len() == 3 =>
		{
			Some(OptionalDependency::new(
				extract_string_literal(&call.args[0])?,
				extract_string_literal(&call.args[1])?,
				parse_dependency_condition(&call.args[2])?,
			))
		}
		Expr::Struct(value) if value.path.segments.last()?.ident == "OptionalDependency" => {
			let condition = value.fields.iter().find_map(|field| {
				if matches!(&field.member, syn::Member::Named(name) if name == "condition") {
					parse_dependency_condition(&field.expr)
				} else {
					None
				}
			})?;
			Some(OptionalDependency::new(
				extract_string_field(&value.fields, "app_label")?,
				extract_string_field(&value.fields, "migration_name")?,
				condition,
			))
		}
		_ => None,
	}
}

fn parse_dependency_condition(expr: &Expr) -> Option<super::dependency::DependencyCondition> {
	use super::dependency::DependencyCondition;
	let Expr::Call(call) = expr else { return None };
	let Expr::Path(path) = call.func.as_ref() else {
		return None;
	};
	if call.args.len() != 1 {
		return None;
	}
	let value = extract_string_literal(&call.args[0])?;
	match path.path.segments.last()?.ident.to_string().as_str() {
		"AppInstalled" => Some(DependencyCondition::AppInstalled(value)),
		"SettingEnabled" => Some(DependencyCondition::SettingEnabled(value)),
		"FeatureEnabled" => Some(DependencyCondition::FeatureEnabled(value)),
		_ => None,
	}
}

/// Extract dependencies from `migration()` function
fn extract_dependencies(ast: &File) -> Result<Vec<(String, String)>> {
	// Find the migration() function
	for item in &ast.items {
		if let Item::Fn(func) = item
			&& func.sig.ident == "migration"
		{
			// Look for the Migration struct literal in the return value
			if let Some(Stmt::Expr(expr, _)) = func.block.stmts.last()
				&& let Some(dependencies) =
					extract_field_from_migration_struct(expr, "dependencies")
			{
				return parse_tuple_vec_expr(&dependencies);
			}
		}
	}
	Ok(vec![])
}

/// Extract atomic flag from `atomic()` function
fn extract_atomic(ast: &File) -> Option<bool> {
	for item in &ast.items {
		if let Item::Fn(func) = item
			&& func.sig.ident == "atomic"
		{
			return parse_bool_return(func);
		}
	}
	None
}

/// Extract replaces from `migration()` function
fn extract_replaces(ast: &File) -> Option<Vec<(String, String)>> {
	// Find the migration() function
	for item in &ast.items {
		if let Item::Fn(func) = item
			&& func.sig.ident == "migration"
		{
			// Look for the Migration struct literal in the return value
			if let Some(Stmt::Expr(expr, _)) = func.block.stmts.last()
				&& let Some(replaces) = extract_field_from_migration_struct(expr, "replaces")
			{
				return parse_tuple_vec_expr(&replaces).ok();
			}
		}
	}
	None
}

/// Extract initial flag from `migration()` function
fn extract_initial(ast: &File) -> Option<bool> {
	for item in &ast.items {
		if let Item::Fn(func) = item
			&& func.sig.ident == "migration"
			&& let Some(Stmt::Expr(expr, _)) = func.block.stmts.last()
			&& let Some(initial_expr) = extract_field_from_migration_struct(expr, "initial")
		{
			return parse_option_bool_expr(&initial_expr);
		}
	}
	None
}

/// Parse an `Option<bool>` expression (`Some(true)`, `Some(false)`, or `None`)
fn parse_option_bool_expr(expr: &Expr) -> Option<bool> {
	match expr {
		Expr::Call(call) => {
			// Some(true) or Some(false)
			if let Expr::Path(path) = &*call.func
				&& path.path.is_ident("Some")
				&& call.args.len() == 1
				&& let Expr::Lit(lit) = &call.args[0]
				&& let syn::Lit::Bool(b) = &lit.lit
			{
				return Some(b.value);
			}
			None
		}
		Expr::Path(path) if path.path.is_ident("None") => None,
		_ => None,
	}
}

/// Extract operations from `migration()` function
fn extract_operations(ast: &File) -> Result<Vec<super::Operation>> {
	let mut operations = Vec::new();

	// Find the migration() function
	for item in &ast.items {
		if let Item::Fn(func) = item
			&& func.sig.ident == "migration"
		{
			// Look for the Migration struct literal in the return value
			if let Some(Stmt::Expr(expr, _)) = func.block.stmts.last()
				&& let Some(ops_expr) = extract_field_from_migration_struct(expr, "operations")
			{
				operations = parse_operations_vec(&ops_expr);
			}
		}
	}

	Ok(operations)
}

/// Parse operations from vec![...] expression
fn parse_operations_vec(expr: &Expr) -> Vec<super::Operation> {
	let mut operations = Vec::new();

	match expr {
		// Handle vec![...] macro
		Expr::Macro(expr_macro) if expr_macro.mac.path.is_ident("vec") => {
			let tokens = &expr_macro.mac.tokens;
			// The tokens contain the operation expressions separated by commas
			// We need to parse them as expressions
			if let Ok(parsed) = syn::parse2::<syn::ExprArray>(quote::quote! { [#tokens] }) {
				for elem in &parsed.elems {
					if let Some(op) = parse_single_operation(elem) {
						operations.push(op);
					}
				}
			}
		}
		// Handle array literal [...]
		Expr::Array(expr_array) => {
			for elem in &expr_array.elems {
				if let Some(op) = parse_single_operation(elem) {
					operations.push(op);
				}
			}
		}
		_ => {}
	}

	operations
}

/// Parse a single Operation from an expression
fn parse_single_operation(expr: &Expr) -> Option<super::Operation> {
	// Handle Operation::CreateTable { ... }
	if let Expr::Struct(expr_struct) = expr {
		// Extract the variant name
		let variant_name = expr_struct.path.segments.last()?.ident.to_string();

		match variant_name.as_str() {
			"CreateTable" => {
				let name = extract_string_field(&expr_struct.fields, "name")?;
				let columns = extract_columns_field(&expr_struct.fields)?;
				let constraints = extract_constraints_field(&expr_struct.fields);

				return Some(super::Operation::CreateTable {
					name,
					columns,
					constraints,
					without_rowid: None,
					interleave_in_parent: None,
					partition: None,
				});
			}
			"DropTable" => {
				let name = extract_string_field(&expr_struct.fields, "name")?;
				return Some(super::Operation::DropTable { name });
			}
			"AddColumn" => {
				let table = extract_string_field(&expr_struct.fields, "table")?;
				let column = extract_column_definition_field(&expr_struct.fields, "column")?;
				return Some(super::Operation::AddColumn {
					table,
					column,
					mysql_options: None,
				});
			}
			"DropColumn" => {
				let table = extract_string_field(&expr_struct.fields, "table")?;
				let column = extract_string_field(&expr_struct.fields, "column")?;
				return Some(super::Operation::DropColumn { table, column });
			}
			"AlterColumn" => {
				let table = extract_string_field(&expr_struct.fields, "table")?;
				let column = extract_string_field(&expr_struct.fields, "column")?;
				let new_definition =
					extract_column_definition_field(&expr_struct.fields, "new_definition")?;
				let old_definition =
					extract_optional_column_definition_field(&expr_struct.fields, "old_definition");
				return Some(super::Operation::AlterColumn {
					table,
					column,
					new_definition,
					old_definition,
					mysql_options: None,
				});
			}
			"RenameTable" => {
				let old_name = extract_string_field(&expr_struct.fields, "old_name")?;
				let new_name = extract_string_field(&expr_struct.fields, "new_name")?;
				return Some(super::Operation::RenameTable { old_name, new_name });
			}
			"MoveModel" => {
				return Some(super::Operation::MoveModel {
					model_name: extract_string_field(&expr_struct.fields, "model_name")?,
					from_app: extract_string_field(&expr_struct.fields, "from_app")?,
					to_app: extract_string_field(&expr_struct.fields, "to_app")?,
					rename_table: extract_bool_field(&expr_struct.fields, "rename_table")?,
					old_table_name: extract_optional_str_field(
						&expr_struct.fields,
						"old_table_name",
					),
					new_table_name: extract_optional_str_field(
						&expr_struct.fields,
						"new_table_name",
					),
				});
			}
			"RenameColumn" => {
				let table = extract_string_field(&expr_struct.fields, "table")?;
				let old_name = extract_string_field(&expr_struct.fields, "old_name")?;
				let new_name = extract_string_field(&expr_struct.fields, "new_name")?;
				return Some(super::Operation::RenameColumn {
					table,
					old_name,
					new_name,
				});
			}
			"CreateIndex" => {
				let table = extract_string_field(&expr_struct.fields, "table")?;
				let columns = extract_string_vec_field(&expr_struct.fields, "columns");
				let unique = extract_bool_field(&expr_struct.fields, "unique").unwrap_or(false);
				let index_type = extract_index_type_field(&expr_struct.fields, "index_type");
				let where_clause = extract_optional_str_field(&expr_struct.fields, "where_clause");
				let concurrently =
					extract_bool_field(&expr_struct.fields, "concurrently").unwrap_or(false);

				return Some(super::Operation::CreateIndex {
					table,
					columns,
					unique,
					index_type,
					where_clause,
					concurrently,
					expressions: None,
					mysql_options: extract_mysql_options_field(
						&expr_struct.fields,
						"mysql_options",
					),
					operator_class: None,
				});
			}
			"CreateIndexRepair" => {
				let table = extract_string_field(&expr_struct.fields, "table")?;
				let name = extract_optional_str_field(&expr_struct.fields, "name");
				let columns = extract_string_vec_field(&expr_struct.fields, "columns");
				let unique = extract_bool_field(&expr_struct.fields, "unique").unwrap_or(false);
				let index_type = extract_index_type_field(&expr_struct.fields, "index_type");
				let where_clause = extract_optional_str_field(&expr_struct.fields, "where_clause");
				let concurrently =
					extract_bool_field(&expr_struct.fields, "concurrently").unwrap_or(false);
				let expressions = {
					let values = extract_string_vec_field(&expr_struct.fields, "expressions");
					(!values.is_empty()).then_some(values)
				};

				return Some(super::Operation::CreateIndexRepair {
					table,
					name,
					columns,
					unique,
					index_type,
					where_clause,
					concurrently,
					expressions,
					mysql_options: extract_mysql_options_field(
						&expr_struct.fields,
						"mysql_options",
					),
					operator_class: extract_optional_str_field(
						&expr_struct.fields,
						"operator_class",
					),
				});
			}
			"DropIndex" => {
				let table = extract_string_field(&expr_struct.fields, "table")?;
				let columns = extract_string_vec_field(&expr_struct.fields, "columns");
				return Some(super::Operation::DropIndex { table, columns });
			}
			"DropNamedIndex" => {
				let table = extract_string_field(&expr_struct.fields, "table")?;
				let name = extract_string_field(&expr_struct.fields, "name")?;
				let columns = extract_string_vec_field(&expr_struct.fields, "columns");
				let unique = extract_bool_field(&expr_struct.fields, "unique").unwrap_or(false);
				let index_type = extract_index_type_field(&expr_struct.fields, "index_type");
				let where_clause = extract_optional_str_field(&expr_struct.fields, "where_clause");
				let concurrently =
					extract_bool_field(&expr_struct.fields, "concurrently").unwrap_or(false);
				let expressions = {
					let values = extract_string_vec_field(&expr_struct.fields, "expressions");
					(!values.is_empty()).then_some(values)
				};

				return Some(super::Operation::DropNamedIndex {
					table,
					name,
					columns,
					unique,
					index_type,
					where_clause,
					concurrently,
					expressions,
					mysql_options: extract_mysql_options_field(
						&expr_struct.fields,
						"mysql_options",
					),
					operator_class: extract_optional_str_field(
						&expr_struct.fields,
						"operator_class",
					),
				});
			}
			"AddConstraint" => {
				let table = extract_string_field(&expr_struct.fields, "table")?;
				let constraint_sql = extract_string_field(&expr_struct.fields, "constraint_sql")?;
				return Some(super::Operation::AddConstraint {
					table,
					constraint_sql,
				});
			}
			"DropConstraint" => {
				let table = extract_string_field(&expr_struct.fields, "table")?;
				let constraint_name = extract_string_field(&expr_struct.fields, "constraint_name")?;
				return Some(super::Operation::DropConstraint {
					table,
					constraint_name,
				});
			}
			"RunSQL" => {
				// Use extract_string_field to handle both literal and .to_string() patterns (#1336)
				let sql = extract_string_field(&expr_struct.fields, "sql")?;
				let reverse_sql = extract_optional_str_field(&expr_struct.fields, "reverse_sql");
				return Some(super::Operation::RunSQL { sql, reverse_sql });
			}
			"RunRust" => {
				// Kept rather than dropped so the executor can reject it: its code
				// is never compiled, so it can never run. Never drop it even when
				// `code` uses `.into()`, `.to_owned()`, or a non-literal expression.
				let code = extract_run_rust_string_field(&expr_struct.fields, "code")
					.unwrap_or_default();
				let reverse_code =
					extract_optional_run_rust_string_field(&expr_struct.fields, "reverse_code");
				#[allow(deprecated)] // Parsed so the executor can reject it.
				return Some(super::Operation::RunRust { code, reverse_code });
			}
			_ => {
				// Log unhandled operation types
				eprintln!(
					"Warning: Unhandled operation type in AST parser: {}",
					variant_name
				);
			}
		}
	}

	None
}

/// Extract a boolean field from struct fields
fn extract_bool_field(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
) -> Option<bool> {
	for field in fields {
		if let syn::Member::Named(ident) = &field.member
			&& ident == field_name
			&& let Expr::Lit(expr_lit) = &field.expr
			&& let syn::Lit::Bool(lit_bool) = &expr_lit.lit
		{
			return Some(lit_bool.value);
		}
	}
	None
}

/// Extract an optional string field (`Option<&'static str>`)
fn extract_optional_str_field(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
) -> Option<String> {
	for field in fields {
		if let syn::Member::Named(ident) = &field.member
			&& ident == field_name
		{
			// Check for None
			if let Expr::Path(expr_path) = &field.expr
				&& expr_path.path.is_ident("None")
			{
				return None;
			}
			// Check for Some(...)
			if let Expr::Call(expr_call) = &field.expr
				&& let Expr::Path(func_path) = &*expr_call.func
				&& func_path.path.is_ident("Some")
				&& !expr_call.args.is_empty()
			{
				// Handle Some("str".to_string()) pattern
				if let Expr::MethodCall(method_call) = &expr_call.args[0]
					&& method_call.method == "to_string"
				{
					return extract_string_literal(&method_call.receiver);
				}
				return extract_string_literal(&expr_call.args[0]);
			}
		}
	}
	None
}

/// Extract a `Vec<&'static str>` field
fn extract_string_vec_field(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
) -> Vec<String> {
	for field in fields {
		if let syn::Member::Named(ident) = &field.member
			&& ident == field_name
		{
			return extract_string_vec(&field.expr);
		}
	}
	Vec::new()
}

/// Extract `Vec<String>` from expression
fn extract_string_vec(expr: &Expr) -> Vec<String> {
	let mut result = Vec::new();

	match expr {
		Expr::Call(expr_call)
			if let Expr::Path(expr_path) = &*expr_call.func
				&& expr_path.path.is_ident("Some")
				&& expr_call.args.len() == 1 =>
		{
			return extract_string_vec(&expr_call.args[0]);
		}
		Expr::Macro(expr_macro) if expr_macro.mac.path.is_ident("vec") => {
			let tokens = &expr_macro.mac.tokens;
			if let Ok(parsed) = syn::parse2::<syn::ExprArray>(quote::quote! { [#tokens] }) {
				for elem in &parsed.elems {
					if let Some(s) = extract_string_literal(elem) {
						result.push(s);
					}
				}
			}
		}
		Expr::Array(expr_array) => {
			for elem in &expr_array.elems {
				if let Some(s) = extract_string_literal(elem) {
					result.push(s);
				}
			}
		}
		_ => {}
	}

	result
}

/// Extract columns (`Vec<ColumnDefinition>`) field from struct
fn extract_columns_field(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
) -> Option<Vec<super::ColumnDefinition>> {
	for field in fields {
		if let syn::Member::Named(ident) = &field.member
			&& ident == "columns"
		{
			return Some(parse_columns_vec(&field.expr));
		}
	}
	None
}

/// Extract a string expression for `RunRust` fields, accepting string literals,
/// `.to_string()`, `.to_owned()`, `.into()`, and `String::from(...)`.
fn extract_run_rust_string(expr: &Expr) -> Option<String> {
	if let Expr::Lit(expr_lit) = expr
		&& let syn::Lit::Str(lit_str) = &expr_lit.lit
	{
		return Some(lit_str.value());
	}
	if let Expr::MethodCall(method_call) = expr
		&& method_call.args.is_empty()
		&& matches!(
			method_call.method.to_string().as_str(),
			"to_string" | "to_owned" | "into"
		)
	{
		return extract_run_rust_string(&method_call.receiver);
	}
	if let Expr::Call(expr_call) = expr
		&& expr_call.args.len() == 1
		&& let Expr::Path(func_path) = &*expr_call.func
		&& func_path
			.path
			.segments
			.last()
			.is_some_and(|seg| seg.ident == "from")
	{
		return extract_run_rust_string(&expr_call.args[0]);
	}
	None
}

fn extract_run_rust_string_field(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
) -> Option<String> {
	for field in fields {
		if let syn::Member::Named(ident) = &field.member
			&& ident == field_name
		{
			return extract_run_rust_string(&field.expr);
		}
	}
	None
}

fn extract_optional_run_rust_string_field(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
) -> Option<String> {
	for field in fields {
		if let syn::Member::Named(ident) = &field.member
			&& ident == field_name
		{
			if let Expr::Path(expr_path) = &field.expr
				&& expr_path.path.is_ident("None")
			{
				return None;
			}
			if let Expr::Call(expr_call) = &field.expr
				&& let Expr::Path(func_path) = &*expr_call.func
				&& func_path.path.is_ident("Some")
				&& !expr_call.args.is_empty()
			{
				return extract_run_rust_string(&expr_call.args[0]);
			}
		}
	}
	None
}

/// Extract a string field that may use .to_string() pattern
fn extract_string_field(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
) -> Option<String> {
	for field in fields {
		if let syn::Member::Named(ident) = &field.member
			&& ident == field_name
		{
			// Handle "string".to_string() pattern
			if let Expr::MethodCall(method_call) = &field.expr
				&& method_call.method == "to_string"
			{
				return extract_string_literal(&method_call.receiver);
			}
			// Handle direct string literal
			return extract_string_literal(&field.expr);
		}
	}
	None
}

/// Extract ForeignKeyAction enum from struct field
fn extract_foreign_key_action_field(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
) -> Option<super::ForeignKeyAction> {
	use super::ForeignKeyAction;

	for field in fields {
		if let syn::Member::Named(ident) = &field.member
			&& ident == field_name
			&& let Expr::Path(expr_path) = &field.expr
			&& let Some(last_segment) = expr_path.path.segments.last()
		{
			let variant = last_segment.ident.to_string();
			return match variant.as_str() {
				"Restrict" => Some(ForeignKeyAction::Restrict),
				"Cascade" => Some(ForeignKeyAction::Cascade),
				"SetNull" => Some(ForeignKeyAction::SetNull),
				"NoAction" => Some(ForeignKeyAction::NoAction),
				"SetDefault" => Some(ForeignKeyAction::SetDefault),
				_ => None,
			};
		}
	}
	None
}

/// Extract IndexType enum from struct field (for CreateIndex operation)
fn extract_index_type_field(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
) -> Option<super::IndexType> {
	use super::IndexType;

	for field in fields {
		if let syn::Member::Named(ident) = &field.member
			&& ident == field_name
		{
			// Check for None
			if let Expr::Path(expr_path) = &field.expr
				&& expr_path.path.is_ident("None")
			{
				return None;
			}

			// Check for Some(IndexType::Variant)
			if let Expr::Call(expr_call) = &field.expr
				&& let Expr::Path(func_path) = &*expr_call.func
				&& func_path.path.is_ident("Some")
				&& !expr_call.args.is_empty()
				&& let Expr::Path(variant_path) = &expr_call.args[0]
				&& let Some(last_segment) = variant_path.path.segments.last()
			{
				let variant = last_segment.ident.to_string();
				return match variant.as_str() {
					"BTree" => Some(IndexType::BTree),
					"Hash" => Some(IndexType::Hash),
					"Gin" => Some(IndexType::Gin),
					"Gist" => Some(IndexType::Gist),
					"Brin" => Some(IndexType::Brin),
					"Fulltext" => Some(IndexType::Fulltext),
					"Spatial" => Some(IndexType::Spatial),
					_ => None,
				};
			}
		}
	}
	None
}

/// Extract serialized MySQL ALTER TABLE options from an optional struct field.
fn extract_mysql_options_field(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
) -> Option<super::operations::AlterTableOptions> {
	for field in fields {
		if let syn::Member::Named(ident) = &field.member
			&& ident == field_name
		{
			let Expr::Call(expr_call) = &field.expr else {
				continue;
			};
			if !matches!(&*expr_call.func, Expr::Path(path) if path.path.is_ident("Some"))
				|| expr_call.args.len() != 1
			{
				continue;
			}
			let Expr::Struct(options) = &expr_call.args[0] else {
				continue;
			};
			if options
				.path
				.segments
				.last()
				.is_none_or(|segment| segment.ident != "AlterTableOptions")
			{
				continue;
			}
			return Some(super::operations::AlterTableOptions {
				algorithm: extract_mysql_algorithm_field(&options.fields, "algorithm"),
				lock: extract_mysql_lock_field(&options.fields, "lock"),
			});
		}
	}
	None
}

fn extract_optional_enum_variant(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
) -> Option<String> {
	for field in fields {
		if let syn::Member::Named(ident) = &field.member
			&& ident == field_name
			&& let Expr::Call(expr_call) = &field.expr
			&& let Expr::Path(func_path) = &*expr_call.func
			&& func_path.path.is_ident("Some")
			&& expr_call.args.len() == 1
			&& let Expr::Path(variant_path) = &expr_call.args[0]
		{
			return variant_path
				.path
				.segments
				.last()
				.map(|segment| segment.ident.to_string());
		}
	}
	None
}

fn extract_mysql_algorithm_field(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
) -> Option<super::operations::MySqlAlgorithm> {
	match extract_optional_enum_variant(fields, field_name).as_deref() {
		Some("Instant") => Some(super::operations::MySqlAlgorithm::Instant),
		Some("Inplace") => Some(super::operations::MySqlAlgorithm::Inplace),
		Some("Copy") => Some(super::operations::MySqlAlgorithm::Copy),
		Some("Default") => Some(super::operations::MySqlAlgorithm::Default),
		_ => None,
	}
}

fn extract_mysql_lock_field(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
) -> Option<super::operations::MySqlLock> {
	match extract_optional_enum_variant(fields, field_name).as_deref() {
		Some("None") => Some(super::operations::MySqlLock::None),
		Some("Shared") => Some(super::operations::MySqlLock::Shared),
		Some("Exclusive") => Some(super::operations::MySqlLock::Exclusive),
		Some("Default") => Some(super::operations::MySqlLock::Default),
		_ => None,
	}
}

/// Extract `Vec<String>` from vec!["str".to_string(), ...] pattern
fn extract_string_vec_from_to_string(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
) -> Vec<String> {
	for field in fields {
		if let syn::Member::Named(ident) = &field.member
			&& ident == field_name
		{
			return parse_string_vec_with_to_string(&field.expr);
		}
	}
	Vec::new()
}

/// Parse `Vec<String>` from expression with .to_string() calls
fn parse_string_vec_with_to_string(expr: &Expr) -> Vec<String> {
	let mut result = Vec::new();

	match expr {
		Expr::Macro(expr_macro) if expr_macro.mac.path.is_ident("vec") => {
			let tokens = &expr_macro.mac.tokens;
			if let Ok(parsed) = syn::parse2::<syn::ExprArray>(quote::quote! { [#tokens] }) {
				for elem in &parsed.elems {
					// Handle "string".to_string() pattern
					if let Expr::MethodCall(method_call) = elem
						&& method_call.method == "to_string"
					{
						if let Some(s) = extract_string_literal(&method_call.receiver) {
							result.push(s);
						}
					}
					// Handle direct string literal
					else if let Some(s) = extract_string_literal(elem) {
						result.push(s);
					}
				}
			}
		}
		Expr::Array(expr_array) => {
			for elem in &expr_array.elems {
				if let Expr::MethodCall(method_call) = elem
					&& method_call.method == "to_string"
				{
					if let Some(s) = extract_string_literal(&method_call.receiver) {
						result.push(s);
					}
				} else if let Some(s) = extract_string_literal(elem) {
					result.push(s);
				}
			}
		}
		_ => {}
	}

	result
}

/// Parse a single Constraint from struct expression
fn parse_single_constraint(expr: &Expr) -> Option<super::Constraint> {
	if let Expr::Struct(expr_struct) = expr {
		let variant_name = expr_struct.path.segments.last()?.ident.to_string();

		match variant_name.as_str() {
			"ForeignKey" => {
				let name = extract_string_field(&expr_struct.fields, "name")?;
				let columns = extract_string_vec_from_to_string(&expr_struct.fields, "columns");
				let referenced_table =
					extract_string_field(&expr_struct.fields, "referenced_table")?;
				let referenced_columns =
					extract_string_vec_from_to_string(&expr_struct.fields, "referenced_columns");
				let on_delete = extract_foreign_key_action_field(&expr_struct.fields, "on_delete")
					.unwrap_or(super::ForeignKeyAction::Restrict);
				let on_update = extract_foreign_key_action_field(&expr_struct.fields, "on_update")
					.unwrap_or(super::ForeignKeyAction::Restrict);

				return Some(super::Constraint::ForeignKey {
					name,
					columns,
					referenced_table,
					referenced_columns,
					on_delete,
					on_update,
					deferrable: None,
				});
			}
			"Unique" => {
				let name = extract_string_field(&expr_struct.fields, "name")?;
				let columns = extract_string_vec_from_to_string(&expr_struct.fields, "columns");

				return Some(super::Constraint::Unique { name, columns });
			}
			"Check" => {
				let name = extract_string_field(&expr_struct.fields, "name")?;
				let expression = extract_string_field(&expr_struct.fields, "expression")?;

				return Some(super::Constraint::Check { name, expression });
			}
			"OneToOne" => {
				let name = extract_string_field(&expr_struct.fields, "name")?;
				let column = extract_string_field(&expr_struct.fields, "column")?;
				let referenced_table =
					extract_string_field(&expr_struct.fields, "referenced_table")?;
				let referenced_column =
					extract_string_field(&expr_struct.fields, "referenced_column")?;
				let on_delete = extract_foreign_key_action_field(&expr_struct.fields, "on_delete")
					.unwrap_or(super::ForeignKeyAction::Restrict);
				let on_update = extract_foreign_key_action_field(&expr_struct.fields, "on_update")
					.unwrap_or(super::ForeignKeyAction::NoAction);

				return Some(super::Constraint::OneToOne {
					name,
					column,
					referenced_table,
					referenced_column,
					on_delete,
					on_update,
					deferrable: None,
				});
			}
			"ManyToMany" => {
				let name = extract_string_field(&expr_struct.fields, "name")?;
				let through_table = extract_string_field(&expr_struct.fields, "through_table")?;
				let source_column = extract_string_field(&expr_struct.fields, "source_column")?;
				let target_column = extract_string_field(&expr_struct.fields, "target_column")?;
				let target_table = extract_string_field(&expr_struct.fields, "target_table")?;

				return Some(super::Constraint::ManyToMany {
					name,
					through_table,
					source_column,
					target_column,
					target_table,
				});
			}
			_ => {
				eprintln!(
					"Warning: Unhandled constraint type in AST parser: {}",
					variant_name
				);
			}
		}
	}

	None
}

/// Parse constraints from vec![...] or array expression
fn parse_constraints_vec(expr: &Expr) -> Vec<super::Constraint> {
	let mut constraints = Vec::new();

	match expr {
		// Handle vec![...] macro
		Expr::Macro(expr_macro) if expr_macro.mac.path.is_ident("vec") => {
			let tokens = &expr_macro.mac.tokens;
			if let Ok(parsed) = syn::parse2::<syn::ExprArray>(quote::quote! { [#tokens] }) {
				for elem in &parsed.elems {
					if let Some(constraint) = parse_single_constraint(elem) {
						constraints.push(constraint);
					}
				}
			}
		}
		// Handle array literal [...]
		Expr::Array(expr_array) => {
			for elem in &expr_array.elems {
				if let Some(constraint) = parse_single_constraint(elem) {
					constraints.push(constraint);
				}
			}
		}
		_ => {}
	}

	constraints
}

/// Extract constraints from struct
fn extract_constraints_field(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
) -> Vec<super::Constraint> {
	for field in fields {
		if let syn::Member::Named(ident) = &field.member
			&& ident == "constraints"
		{
			return parse_constraints_vec(&field.expr);
		}
	}
	Vec::new()
}

/// Extract a single ColumnDefinition field
fn extract_column_definition_field(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
) -> Option<super::ColumnDefinition> {
	for field in fields {
		if let syn::Member::Named(ident) = &field.member
			&& ident == field_name
		{
			return parse_column_definition(&field.expr);
		}
	}
	None
}

/// Extract a historical column definition wrapped in `Some(...)`.
fn extract_optional_column_definition_field(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
) -> Option<super::ColumnDefinition> {
	for field in fields {
		if let syn::Member::Named(ident) = &field.member
			&& ident == field_name
			&& let Expr::Call(call) = &field.expr
			&& matches!(&*call.func, Expr::Path(path) if path.path.is_ident("Some"))
			&& call.args.len() == 1
		{
			return parse_column_definition(&call.args[0]);
		}
	}
	None
}

/// Parse `Vec<ColumnDefinition>` from expression
fn parse_columns_vec(expr: &Expr) -> Vec<super::ColumnDefinition> {
	let mut columns = Vec::new();

	match expr {
		Expr::Macro(expr_macro) if expr_macro.mac.path.is_ident("vec") => {
			let tokens = &expr_macro.mac.tokens;
			if let Ok(parsed) = syn::parse2::<syn::ExprArray>(quote::quote! { [#tokens] }) {
				for elem in &parsed.elems {
					if let Some(col) = parse_column_definition(elem) {
						columns.push(col);
					}
				}
			}
		}
		Expr::Array(expr_array) => {
			for elem in &expr_array.elems {
				if let Some(col) = parse_column_definition(elem) {
					columns.push(col);
				}
			}
		}
		_ => {}
	}

	columns
}

/// Parse a single ColumnDefinition from struct expression
fn parse_column_definition(expr: &Expr) -> Option<super::ColumnDefinition> {
	if let Expr::Struct(expr_struct) = expr {
		// Verify it's a ColumnDefinition struct
		let struct_name = expr_struct.path.segments.last()?.ident.to_string();
		if struct_name != "ColumnDefinition" {
			return None;
		}

		let name = extract_string_field(&expr_struct.fields, "name")?;
		let type_definition = extract_field_type(&expr_struct.fields)
			.unwrap_or(super::FieldType::Custom("VARCHAR".to_string()));
		let not_null = extract_bool_field(&expr_struct.fields, "not_null").unwrap_or(false);
		let unique = extract_bool_field(&expr_struct.fields, "unique").unwrap_or(false);
		let primary_key = extract_bool_field(&expr_struct.fields, "primary_key").unwrap_or(false);
		let auto_increment =
			extract_bool_field(&expr_struct.fields, "auto_increment").unwrap_or(false);
		let default = extract_optional_str_field(&expr_struct.fields, "default");

		return Some(super::ColumnDefinition {
			name,
			type_definition,
			not_null,
			unique,
			primary_key,
			auto_increment,
			default,
		});
	}

	None
}

/// Extract a field value from Migration struct literal
fn extract_field_from_migration_struct(expr: &Expr, field_name: &str) -> Option<Expr> {
	if let Expr::Struct(expr_struct) = expr {
		// Check if this is a Migration struct
		if expr_struct.path.segments.last()?.ident == "Migration" {
			// Find the field we're looking for
			for field in &expr_struct.fields {
				if let syn::Member::Named(ident) = &field.member
					&& ident == field_name
				{
					return Some(field.expr.clone());
				}
			}
		}
	}
	None
}

/// Parse a vec![...] or array expression containing tuples of strings
fn parse_tuple_vec_expr(expr: &Expr) -> Result<Vec<(String, String)>> {
	let mut result = Vec::new();

	match expr {
		// Handle vec![...] macro
		Expr::Macro(expr_macro) if expr_macro.mac.path.is_ident("vec") => {
			let tokens = &expr_macro.mac.tokens;
			// Wrap tokens in array brackets so syn can parse comma-separated items
			if let Ok(parsed) = syn::parse2::<syn::ExprArray>(quote::quote! { [#tokens] }) {
				for item in &parsed.elems {
					if let Some(tuple) = extract_string_tuple(item) {
						result.push(tuple);
					}
				}
			}
		}
		// Handle array literal [...]
		Expr::Array(expr_array) => {
			for item in &expr_array.elems {
				if let Some(tuple) = extract_string_tuple(item) {
					result.push(tuple);
				}
			}
		}
		_ => {}
	}

	Ok(result)
}

/// Extract a tuple of two strings from an expression like ("app", "name")
fn extract_string_tuple(expr: &Expr) -> Option<(String, String)> {
	if let Expr::Tuple(expr_tuple) = expr
		&& expr_tuple.elems.len() == 2
	{
		let first = extract_string_literal(&expr_tuple.elems[0])?;
		let second = extract_string_literal(&expr_tuple.elems[1])?;
		return Some((first, second));
	}
	None
}

/// Extract string value from a literal expression or `.to_string()` method call
fn extract_string_literal(expr: &Expr) -> Option<String> {
	// Handle direct string literal: "foo"
	if let Expr::Lit(expr_lit) = expr
		&& let syn::Lit::Str(lit_str) = &expr_lit.lit
	{
		return Some(lit_str.value());
	}
	// Handle "foo".to_string() pattern
	if let Expr::MethodCall(method_call) = expr
		&& method_call.method == "to_string"
	{
		return extract_string_literal(&method_call.receiver);
	}
	None
}

/// Helper to parse `true` or `false` return
fn parse_bool_return(func: &ItemFn) -> Option<bool> {
	if let Some(Stmt::Expr(Expr::Lit(expr_lit), _)) = func.block.stmts.last()
		&& let syn::Lit::Bool(lit_bool) = &expr_lit.lit
	{
		return Some(lit_bool.value);
	}
	None
}

/// Extract FieldType from the type_definition field.
fn extract_field_type(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
) -> Option<super::FieldType> {
	fields.iter().find_map(|field| {
		if let syn::Member::Named(ident) = &field.member
			&& ident == "type_definition"
		{
			parse_field_type_expr(&field.expr)
		} else {
			None
		}
	})
}

/// Parse field types emitted by migration source generation, including nested arrays.
fn parse_field_type_expr(expr: &Expr) -> Option<super::FieldType> {
	use super::FieldType;

	match expr {
		Expr::Path(expr_path) => {
			let variant = &expr_path.path.segments.last()?.ident;
			Some(match variant.to_string().as_str() {
				"Integer" => FieldType::Integer,
				"BigInteger" => FieldType::BigInteger,
				"SmallInteger" => FieldType::SmallInteger,
				"TinyInt" => FieldType::TinyInt,
				"MediumInt" => FieldType::MediumInt,
				"Text" => FieldType::Text,
				"TinyText" => FieldType::TinyText,
				"MediumText" => FieldType::MediumText,
				"LongText" => FieldType::LongText,
				"Date" => FieldType::Date,
				"Time" => FieldType::Time,
				"DateTime" => FieldType::DateTime,
				"TimestampTz" => FieldType::TimestampTz,
				"Float" => FieldType::Float,
				"Double" => FieldType::Double,
				"Real" => FieldType::Real,
				"Boolean" => FieldType::Boolean,
				"Binary" => FieldType::Binary,
				"Blob" => FieldType::Blob,
				"TinyBlob" => FieldType::TinyBlob,
				"MediumBlob" => FieldType::MediumBlob,
				"LongBlob" => FieldType::LongBlob,
				"Bytea" => FieldType::Bytea,
				"Json" => FieldType::Json,
				"JsonBinary" => FieldType::JsonBinary,
				"HStore" => FieldType::HStore,
				"CIText" => FieldType::CIText,
				"Int4Range" => FieldType::Int4Range,
				"Int8Range" => FieldType::Int8Range,
				"NumRange" => FieldType::NumRange,
				"DateRange" => FieldType::DateRange,
				"TsRange" => FieldType::TsRange,
				"TsTzRange" => FieldType::TsTzRange,
				"TsVector" => FieldType::TsVector,
				"TsQuery" => FieldType::TsQuery,
				"Uuid" => FieldType::Uuid,
				"Year" => FieldType::Year,
				_ => FieldType::Custom(
					expr_path
						.path
						.segments
						.iter()
						.map(|segment| segment.ident.to_string())
						.collect::<Vec<_>>()
						.join("::"),
				),
			})
		}
		Expr::Call(expr_call) => {
			let Expr::Path(func_path) = &*expr_call.func else {
				return None;
			};
			let variant = &func_path.path.segments.last()?.ident;
			match variant.to_string().as_str() {
				"Char" | "VarChar" => {
					let Expr::Lit(expr_lit) = expr_call.args.first()? else {
						return None;
					};
					let syn::Lit::Int(lit_int) = &expr_lit.lit else {
						return None;
					};
					let size = lit_int.base10_parse::<u32>().ok()?;
					if variant == "Char" {
						Some(FieldType::Char(size))
					} else {
						Some(FieldType::VarChar(size))
					}
				}
				"Custom" => expr_call
					.args
					.first()
					.and_then(extract_string_literal)
					.map(FieldType::Custom),
				"Array" => {
					let Expr::Call(boxed) = expr_call.args.first()? else {
						return None;
					};
					let Expr::Path(constructor) = &*boxed.func else {
						return None;
					};
					let mut segments = constructor.path.segments.iter().rev();
					if segments.next()?.ident != "new" || segments.next()?.ident != "Box" {
						return None;
					}
					parse_field_type_expr(boxed.args.first()?)
						.map(|inner| FieldType::Array(Box::new(inner)))
				}
				_ => None,
			}
		}
		Expr::Struct(expr_struct) => {
			let variant = &expr_struct.path.segments.last()?.ident;
			let fields = &expr_struct.fields;
			match variant.to_string().as_str() {
				"Decimal" => {
					let mut precision = 10;
					let mut scale = 0;
					for field in fields {
						if let syn::Member::Named(ident) = &field.member
							&& let Expr::Lit(expr_lit) = &field.expr
							&& let syn::Lit::Int(lit_int) = &expr_lit.lit
							&& let Ok(value) = lit_int.base10_parse::<u32>()
						{
							if ident == "precision" {
								precision = value;
							} else if ident == "scale" {
								scale = value;
							}
						}
					}
					Some(FieldType::Decimal { precision, scale })
				}
				"Enum" => Some(FieldType::Enum {
					values: extract_string_vec_field(fields, "values"),
				}),
				"Set" => Some(FieldType::Set {
					values: extract_string_vec_field(fields, "values"),
				}),
				"ForeignKey" => Some(FieldType::ForeignKey {
					to_table: extract_string_field(fields, "to_table")?,
					to_field: extract_string_field(fields, "to_field")?,
					on_delete: extract_foreign_key_action_field(fields, "on_delete")
						.unwrap_or(super::ForeignKeyAction::Restrict),
				}),
				"OneToOne" => Some(FieldType::OneToOne {
					to: extract_string_field(fields, "to")?,
					on_delete: extract_foreign_key_action_field(fields, "on_delete")
						.unwrap_or(super::ForeignKeyAction::Restrict),
					on_update: extract_foreign_key_action_field(fields, "on_update")
						.unwrap_or(super::ForeignKeyAction::NoAction),
				}),
				"ManyToMany" => Some(FieldType::ManyToMany {
					to: extract_string_field(fields, "to")?,
					through: extract_optional_str_field(fields, "through"),
				}),
				_ => None,
			}
		}
		_ => None,
	}
}

#[cfg(test)]
mod tests {
	use super::super::{ColumnDefinition, FieldType, ForeignKeyAction, Operation};
	use super::*;
	use quote::ToTokens;

	#[rstest::rstest]
	#[case::big_integer(FieldType::BigInteger)]
	#[case::integer(FieldType::Integer)]
	#[case::small_integer(FieldType::SmallInteger)]
	#[case::tiny_int(FieldType::TinyInt)]
	#[case::medium_int(FieldType::MediumInt)]
	#[case::char(FieldType::Char(8))]
	#[case::varchar(FieldType::VarChar(255))]
	#[case::text(FieldType::Text)]
	#[case::tiny_text(FieldType::TinyText)]
	#[case::medium_text(FieldType::MediumText)]
	#[case::long_text(FieldType::LongText)]
	#[case::date(FieldType::Date)]
	#[case::time(FieldType::Time)]
	#[case::datetime(FieldType::DateTime)]
	#[case::timestamp_tz(FieldType::TimestampTz)]
	#[case::decimal(FieldType::Decimal { precision: 12, scale: 4 })]
	#[case::float(FieldType::Float)]
	#[case::double(FieldType::Double)]
	#[case::real(FieldType::Real)]
	#[case::boolean(FieldType::Boolean)]
	#[case::binary(FieldType::Binary)]
	#[case::blob(FieldType::Blob)]
	#[case::tiny_blob(FieldType::TinyBlob)]
	#[case::medium_blob(FieldType::MediumBlob)]
	#[case::long_blob(FieldType::LongBlob)]
	#[case::bytea(FieldType::Bytea)]
	#[case::json(FieldType::Json)]
	#[case::json_binary(FieldType::JsonBinary)]
	#[case::array(FieldType::Array(Box::new(FieldType::Integer)))]
	#[case::nested_array(FieldType::Array(Box::new(FieldType::Array(Box::new(
		FieldType::CIText
	)))))]
	#[case::decimal_array(FieldType::Array(Box::new(FieldType::Decimal { precision: 12, scale: 4 })))]
	#[case::custom_array(FieldType::Array(Box::new(FieldType::Custom("geography(Point,4326)".into()))))]
	#[case::hstore(FieldType::HStore)]
	#[case::citext(FieldType::CIText)]
	#[case::int4_range(FieldType::Int4Range)]
	#[case::int8_range(FieldType::Int8Range)]
	#[case::num_range(FieldType::NumRange)]
	#[case::date_range(FieldType::DateRange)]
	#[case::ts_range(FieldType::TsRange)]
	#[case::tstz_range(FieldType::TsTzRange)]
	#[case::tsvector(FieldType::TsVector)]
	#[case::tsquery(FieldType::TsQuery)]
	#[case::uuid(FieldType::Uuid)]
	#[case::year(FieldType::Year)]
	#[case::enum_values(FieldType::Enum { values: vec!["one".into(), "two's".into()] })]
	#[case::enum_empty(FieldType::Enum { values: vec![] })]
	#[case::set_values(FieldType::Set { values: vec!["one".into(), "two's".into()] })]
	#[case::set_empty(FieldType::Set { values: vec![] })]
	#[case::foreign_key(FieldType::ForeignKey {
		to_table: "accounts".into(),
		to_field: "custom_id".into(),
		on_delete: ForeignKeyAction::SetNull,
	})]
	#[case::one_to_one(FieldType::OneToOne {
		to: "accounts.User".into(),
		on_delete: ForeignKeyAction::Cascade,
		on_update: ForeignKeyAction::SetDefault,
	})]
	#[case::many_to_many(FieldType::ManyToMany {
		to: "accounts.User".into(),
		through: Some("user_groups".into()),
	})]
	#[case::many_to_many_auto(FieldType::ManyToMany {
		to: "accounts.User".into(),
		through: None,
	})]
	#[case::custom(FieldType::Custom("geography(Point,4326)".into()))]
	fn alter_column_source_round_trips_every_field_type(#[case] field_type: FieldType) {
		// Arrange
		let old_definition = ColumnDefinition {
			default: Some("NULL".into()),
			not_null: true,
			unique: true,
			..ColumnDefinition::new("value", field_type.clone())
		};
		let operation = Operation::AlterColumn {
			table: "example".into(),
			column: "value".into(),
			old_definition: Some(old_definition),
			new_definition: ColumnDefinition::new("value", field_type),
			mysql_options: None,
		};
		let tokens = operation.to_token_stream();
		let ast = syn::parse_file(&format!(
			"fn migration() -> Migration {{ Migration {{ operations: vec![{tokens}] }} }}"
		))
		.unwrap();

		// Act
		let migration = extract_migration_metadata(&ast, "probe", "0002_types").unwrap();

		// Assert
		assert_eq!(migration.operations, vec![operation]);
	}

	#[rstest::rstest]
	#[case::no_default(None)]
	#[case::literal_default(Some("42"))]
	#[case::sequence_default(Some("nextval('public.old_sequence'::regclass)"))]
	fn alter_column_source_preserves_historical_default(#[case] default: Option<&str>) {
		// Arrange
		let old_definition = super::super::ColumnDefinition {
			default: default.map(str::to_owned),
			..super::super::ColumnDefinition::new("id", super::super::FieldType::BigInteger)
		};
		let operation = super::super::Operation::AlterColumn {
			table: "example".into(),
			column: "id".into(),
			old_definition: Some(old_definition),
			new_definition: super::super::ColumnDefinition::new(
				"id",
				super::super::FieldType::Integer,
			),
			mysql_options: None,
		};
		let tokens = operation.to_token_stream();
		let ast = syn::parse_file(&format!(
			"fn migration() -> Migration {{ Migration {{ operations: vec![{tokens}] }} }}"
		))
		.unwrap();

		// Act
		let migration = extract_migration_metadata(&ast, "probe", "0002_default").unwrap();

		// Assert
		assert_eq!(migration.operations, vec![operation]);
	}

	#[rstest::rstest]
	#[case(r#"vec![SwappableDependency::new("AUTH_USER_MODEL", "auth", "User", "0001_initial")]"#,
		r#"vec![OptionalDependency::new("audit", "0002_tables", DependencyCondition::FeatureEnabled("audit".to_string()))]"#)]
	#[case(r#"[SwappableDependency { setting_key: "AUTH_USER_MODEL".to_string(), default_app: "auth".to_string(), default_model: "User".to_string(), migration_name: "0001_initial".to_string() }]"#,
		r#"[OptionalDependency { app_label: "audit".to_string(), migration_name: "0002_tables".to_string(), condition: DependencyCondition::FeatureEnabled("audit".to_string()) }]"#)]
	fn preserves_conditional_dependency_metadata(#[case] swappable: &str, #[case] optional: &str) {
		// Arrange
		let ast = syn::parse_file(&format!(
			r#"fn migration() -> Migration {{
			Migration {{ swappable_dependencies: {swappable}, optional_dependencies: {optional} }}
		}}"#
		))
		.unwrap();

		// Act
		let migration = extract_migration_metadata(&ast, "profiles", "0001_initial").unwrap();

		// Assert
		assert_eq!(
			migration.swappable_dependencies,
			[super::super::dependency::SwappableDependency::new(
				"AUTH_USER_MODEL",
				"auth",
				"User",
				"0001_initial",
			)]
		);
		assert_eq!(
			migration.optional_dependencies,
			[super::super::dependency::OptionalDependency::new(
				"audit",
				"0002_tables",
				super::super::dependency::DependencyCondition::FeatureEnabled("audit".to_string()),
			)]
		);
	}

	#[rstest::rstest]
	#[case("optional_dependencies", "dynamic_dependencies()")]
	#[case(
		"optional_dependencies",
		"vec![OptionalDependency::new(\"audit\", \"0001\", condition)]"
	)]
	#[case(
		"swappable_dependencies",
		"vec![SwappableDependency::new(key, \"auth\", \"User\", \"0001\")]"
	)]
	fn rejects_unsupported_conditional_dependencies(#[case] field: &str, #[case] value: &str) {
		// Arrange
		let ast = syn::parse_file(&format!(
			"fn migration() -> Migration {{ Migration {{ {field}: {value} }} }}"
		))
		.unwrap();

		// Act
		let error = extract_migration_metadata(&ast, "profiles", "0001_initial").unwrap_err();

		// Assert
		assert!(
			matches!(error, super::super::MigrationError::InvalidMigration(ref message) if message.contains(field)),
			"{error}"
		);
	}

	fn parse_expr(source: &str) -> Expr {
		syn::parse_str(source).expect("test expression must parse")
	}

	fn fields(source: &str) -> syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma> {
		syn::parse_str::<syn::ExprStruct>(&format!("Test {{ {source} }}"))
			.expect("test expression must be a struct literal")
			.fields
	}

	fn column(source: &str) -> super::super::ColumnDefinition {
		parse_column_definition(&parse_expr(source)).expect("test column must parse")
	}

	#[test]
	fn extracts_metadata_and_all_supported_operations() {
		let ast: syn::File = syn::parse_str(
			r#"
			fn migration() -> Migration {
				Migration {
					app_label: "blog".to_string(),
					name: "0001_initial".to_string(),
					operations: vec![
						Operation::CreateTable {
							name: "users".to_string(),
							columns: vec![ColumnDefinition {
								name: "id".to_string(),
								type_definition: FieldType::Integer,
								not_null: true,
								unique: true,
								primary_key: true,
								auto_increment: true,
								default: None,
							}],
							constraints: vec![
								Constraint::ForeignKey {
									name: "users_org_fk".to_string(),
									columns: vec!["org_id".to_string()],
									referenced_table: "orgs".to_string(),
									referenced_columns: vec!["id".to_string()],
									on_delete: ForeignKeyAction::Cascade,
									on_update: ForeignKeyAction::SetNull,
								},
								Constraint::Unique {
									name: "users_email_uq".to_string(),
									columns: ["email"],
								},
								Constraint::Check {
									name: "users_active_check".to_string(),
									expression: "active IN (0, 1)",
								},
								Constraint::OneToOne {
									name: "users_profile_fk".to_string(),
									column: "profile_id",
									referenced_table: "profiles",
									referenced_column: "id",
								},
								Constraint::ManyToMany {
									name: "users_groups".to_string(),
									through_table: "users_groups",
									source_column: "user_id",
									target_column: "group_id",
									target_table: "groups",
								},
							],
						},
						Operation::DropTable { name: "old_users" },
						Operation::AddColumn {
							table: "users",
							column: ColumnDefinition {
								name: "display_name",
								type_definition: FieldType::VarChar(64),
							},
						},
						Operation::DropColumn { table: "users", column: "legacy_name" },
						Operation::AlterColumn {
							table: "users",
							column: "balance",
							new_definition: ColumnDefinition {
								name: "balance",
								type_definition: FieldType::Decimal { precision: 12, scale: 2 },
							},
						},
						Operation::RenameTable { old_name: "users", new_name: "accounts" },
						Operation::RenameColumn {
							table: "accounts",
							old_name: "display_name",
							new_name: "name",
						},
						Operation::CreateIndex {
							table: "accounts",
							columns: vec!["name".to_string(), "email"],
							unique: true,
							index_type: Some(IndexType::Gin),
							where_clause: Some("active = true"),
							concurrently: true,
						},
						Operation::DropIndex { table: "accounts", columns: ["name"] },
						Operation::AddConstraint {
							table: "accounts",
							constraint_sql: "CONSTRAINT accounts_name_uq UNIQUE (name)",
						},
						Operation::DropConstraint {
							table: "accounts",
							constraint_name: "accounts_name_uq",
						},
						Operation::RunSQL {
							sql: "VACUUM".to_string(),
							reverse_sql: Some("ANALYZE".to_string()),
						},
						Ignored { value: 1 },
					],
					dependencies: vec![("auth", "0001"), ("accounts".to_string(), "0002".to_string())],
					atomic: false,
					replaces: [("legacy", "0000")],
					initial: Some(true),
				}
			}

			fn atomic() -> bool { false }
			"#,
		)
		.expect("test migration must parse");

		let migration = extract_migration_metadata(&ast, "blog", "0001_initial")
			.expect("metadata extraction must succeed");
		assert_eq!(migration.app_label, "blog");
		assert_eq!(migration.name, "0001_initial");
		assert_eq!(
			migration.dependencies,
			[
				("auth".into(), "0001".into()),
				("accounts".into(), "0002".into())
			]
		);
		assert_eq!(migration.replaces, [("legacy".into(), "0000".into())]);
		assert!(!migration.atomic);
		assert_eq!(migration.initial, Some(true));
		assert_eq!(migration.operations.len(), 12);
		assert!(
			matches!(migration.operations[0], super::super::Operation::CreateTable { ref name, ref columns, ref constraints, .. } if name == "users" && columns.len() == 1 && constraints.len() == 5)
		);
		assert!(
			matches!(migration.operations[2], super::super::Operation::AddColumn { ref table, ref column, .. } if table == "users" && column.type_definition == super::super::FieldType::VarChar(64))
		);
		assert!(
			matches!(migration.operations[7], super::super::Operation::CreateIndex { ref index_type, ref where_clause, unique: true, concurrently: true, .. } if index_type == &Some(super::super::IndexType::Gin) && where_clause.as_deref() == Some("active = true"))
		);
		assert!(
			matches!(migration.operations[11], super::super::Operation::RunSQL { ref sql, ref reverse_sql } if sql == "VACUUM" && reverse_sql.as_deref() == Some("ANALYZE"))
		);
	}

	#[test]
	// Parses the deprecated `RunRust` on purpose: it must reach the executor to be rejected.
	#[allow(deprecated)]
	fn parses_run_rust_instead_of_dropping_it() {
		let operations = parse_operations_vec(&parse_expr(
			r#"[
				Operation::RunRust { code: "seed()".to_string(), reverse_code: None },
				Operation::RunRust { code: "seed()", reverse_code: Some("unseed()".to_string()) },
				Operation::RunRust { code: "seed_admin(&conn).await?;".into(), reverse_code: None },
				Operation::RunRust { code: "seed()".to_owned(), reverse_code: Some("unseed()".into()) },
				Operation::RunRust { code: String::from("seed()"), reverse_code: None },
				Operation::RunRust { code: dynamic_code(), reverse_code: None },
			]"#,
		));

		assert_eq!(
			operations,
			vec![
				super::super::Operation::RunRust {
					code: "seed()".to_string(),
					reverse_code: None,
				},
				super::super::Operation::RunRust {
					code: "seed()".to_string(),
					reverse_code: Some("unseed()".to_string()),
				},
				super::super::Operation::RunRust {
					code: "seed_admin(&conn).await?;".to_string(),
					reverse_code: None,
				},
				super::super::Operation::RunRust {
					code: "seed()".to_string(),
					reverse_code: Some("unseed()".to_string()),
				},
				super::super::Operation::RunRust {
					code: "seed()".to_string(),
					reverse_code: None,
				},
				super::super::Operation::RunRust {
					code: String::new(),
					reverse_code: None,
				},
			]
		);
	}

	#[test]
	fn parses_array_forms_and_field_type_variants() {
		let operations =
			parse_operations_vec(&parse_expr("[Operation::DropTable { name: \"archive\" }]"));
		assert!(
			matches!(operations.as_slice(), [super::super::Operation::DropTable { name }] if name == "archive")
		);

		let constraints = parse_constraints_vec(&parse_expr(
			"[Constraint::Unique { name: \"uq\", columns: [\"email\"] }]",
		));
		assert!(
			matches!(constraints.as_slice(), [super::super::Constraint::Unique { name, columns }] if name == "uq" && columns == &["email"])
		);

		let columns = parse_columns_vec(&parse_expr(
			"[ColumnDefinition { name: \"code\", type_definition: FieldType::Text }]",
		));
		assert!(
			matches!(columns.as_slice(), [column] if column.type_definition == super::super::FieldType::Text)
		);

		let simple_types = [
			("Integer", super::super::FieldType::Integer),
			("BigInteger", super::super::FieldType::BigInteger),
			("SmallInteger", super::super::FieldType::SmallInteger),
			("TinyInt", super::super::FieldType::TinyInt),
			("MediumInt", super::super::FieldType::MediumInt),
			("Text", super::super::FieldType::Text),
			("TinyText", super::super::FieldType::TinyText),
			("MediumText", super::super::FieldType::MediumText),
			("LongText", super::super::FieldType::LongText),
			("Date", super::super::FieldType::Date),
			("Time", super::super::FieldType::Time),
			("DateTime", super::super::FieldType::DateTime),
			("TimestampTz", super::super::FieldType::TimestampTz),
			("Float", super::super::FieldType::Float),
			("Double", super::super::FieldType::Double),
			("Real", super::super::FieldType::Real),
			("Boolean", super::super::FieldType::Boolean),
			("Binary", super::super::FieldType::Binary),
			("Blob", super::super::FieldType::Blob),
			("TinyBlob", super::super::FieldType::TinyBlob),
			("MediumBlob", super::super::FieldType::MediumBlob),
			("LongBlob", super::super::FieldType::LongBlob),
			("Bytea", super::super::FieldType::Bytea),
			("Json", super::super::FieldType::Json),
			("JsonBinary", super::super::FieldType::JsonBinary),
			("Uuid", super::super::FieldType::Uuid),
			("Year", super::super::FieldType::Year),
		];
		for (variant, expected) in simple_types {
			let parsed =
				extract_field_type(&fields(&format!("type_definition: FieldType::{variant}")));
			assert_eq!(parsed, Some(expected), "failed to parse {variant}");
		}

		assert_eq!(
			extract_field_type(&fields("type_definition: FieldType::VarChar(255)")),
			Some(super::super::FieldType::VarChar(255))
		);
		assert_eq!(
			extract_field_type(&fields("type_definition: FieldType::Char(8)")),
			Some(super::super::FieldType::Char(8))
		);
		assert_eq!(
			extract_field_type(&fields(
				"type_definition: FieldType::Decimal { precision: 12, scale: 4 }",
			)),
			Some(super::super::FieldType::Decimal {
				precision: 12,
				scale: 4,
			})
		);
		assert_eq!(
			extract_field_type(&fields(
				"type_definition: FieldType::OneToOne { to: \"accounts.User\", on_delete: ForeignKeyAction::Cascade, on_update: ForeignKeyAction::SetDefault }",
			)),
			Some(super::super::FieldType::OneToOne {
				to: "accounts.User".into(),
				on_delete: super::super::ForeignKeyAction::Cascade,
				on_update: super::super::ForeignKeyAction::SetDefault,
			})
		);
		assert_eq!(
			extract_field_type(&fields(
				"type_definition: FieldType::ManyToMany { to: \"groups.Group\", through: Some(\"user_groups\") }",
			)),
			Some(super::super::FieldType::ManyToMany {
				to: "groups.Group".into(),
				through: Some("user_groups".into()),
			})
		);
		assert_eq!(
			extract_field_type(&fields("type_definition: FieldType::Custom(\"GEOGRAPHY\")")),
			Some(super::super::FieldType::Custom("GEOGRAPHY".into()))
		);
	}

	#[test]
	fn parses_field_and_index_helpers() {
		for (variant, expected) in [
			("Restrict", super::super::ForeignKeyAction::Restrict),
			("Cascade", super::super::ForeignKeyAction::Cascade),
			("SetNull", super::super::ForeignKeyAction::SetNull),
			("NoAction", super::super::ForeignKeyAction::NoAction),
			("SetDefault", super::super::ForeignKeyAction::SetDefault),
		] {
			assert_eq!(
				extract_foreign_key_action_field(
					&fields(&format!("on_delete: ForeignKeyAction::{variant}")),
					"on_delete",
				),
				Some(expected)
			);
		}

		for (variant, expected) in [
			("BTree", super::super::IndexType::BTree),
			("Hash", super::super::IndexType::Hash),
			("Gin", super::super::IndexType::Gin),
			("Gist", super::super::IndexType::Gist),
			("Brin", super::super::IndexType::Brin),
			("Fulltext", super::super::IndexType::Fulltext),
			("Spatial", super::super::IndexType::Spatial),
		] {
			assert_eq!(
				extract_index_type_field(
					&fields(&format!("index_type: Some(IndexType::{variant})")),
					"index_type",
				),
				Some(expected)
			);
		}

		let index_fields =
			fields("columns: vec![\"email\".to_string(), \"name\"], unique: false, default: None");
		assert_eq!(
			extract_string_vec_field(&index_fields, "columns"),
			["email", "name"]
		);
		assert_eq!(extract_bool_field(&index_fields, "unique"), Some(false));
		assert_eq!(extract_optional_str_field(&index_fields, "default"), None);
		assert_eq!(
			extract_optional_str_field(&fields("default: Some(\"guest\".to_string())"), "default"),
			Some("guest".into())
		);
		assert_eq!(
			extract_string_vec_from_to_string(
				&fields("columns: vec![\"id\".to_string(), \"name\"]"),
				"columns",
			),
			["id", "name"]
		);
		assert_eq!(
			extract_string_literal(&parse_expr("\"name\".to_string()")),
			Some("name".into())
		);
		assert_eq!(extract_string_literal(&parse_expr("42")), None);
	}

	#[test]
	fn parses_index_repair_mysql_options() {
		let operation = parse_single_operation(&parse_expr(
			r#"Operation::CreateIndexRepair {
				table: "accounts",
				name: Some("accounts_email_idx".to_string()),
				columns: vec!["email".to_string()],
				unique: false,
				index_type: None,
				where_clause: None,
				concurrently: false,
				expressions: None,
				mysql_options: Some(AlterTableOptions {
					algorithm: Some(MySqlAlgorithm::Inplace),
					lock: Some(MySqlLock::None),
				}),
				operator_class: None,
			}"#,
		))
		.expect("CreateIndexRepair should parse");

		assert!(matches!(
			operation,
			super::super::Operation::CreateIndexRepair {
				name: Some(name),
				mysql_options: Some(options),
				..
			} if name == "accounts_email_idx"
				&& options.algorithm == Some(super::super::operations::MySqlAlgorithm::Inplace)
				&& options.lock == Some(super::super::operations::MySqlLock::None)
		));
	}

	#[test]
	fn parses_column_defaults_and_rejects_invalid_shapes() {
		let parsed = column(
			"ColumnDefinition { name: \"status\", type_definition: UnknownType, not_null: true, unique: true, primary_key: true, auto_increment: true, default: Some(\"active\") }",
		);
		assert_eq!(parsed.name, "status");
		assert_eq!(
			parsed.type_definition,
			super::super::FieldType::Custom("UnknownType".into())
		);
		assert_eq!(
			extract_field_type(&fields("type_definition: FieldType::Other(\"unexpected\")")),
			None
		);
		assert!(parsed.not_null && parsed.unique && parsed.primary_key && parsed.auto_increment);
		assert_eq!(parsed.default.as_deref(), Some("active"));

		assert!(parse_column_definition(&parse_expr("Other { name: \"x\" }"),).is_none());
		assert!(parse_single_operation(&parse_expr("Operation::Unknown { value: 1 }")).is_none());
		assert!(parse_single_constraint(&parse_expr("Constraint::Unknown { value: 1 }")).is_none());
		assert!(
			extract_field_from_migration_struct(
				&parse_expr("Other { dependencies: [] }"),
				"dependencies"
			)
			.is_none()
		);
		assert!(extract_string_tuple(&parse_expr("(\"only\",)")).is_none());
		assert!(extract_string_tuple(&parse_expr("(1, 2)")).is_none());
		assert_eq!(
			parse_bool_return(&syn::parse_str("fn atomic() -> bool { 1 }").unwrap()),
			None
		);
		assert_eq!(parse_option_bool_expr(&parse_expr("None")), None);
		assert_eq!(
			parse_option_bool_expr(&parse_expr("Some(false)")),
			Some(false)
		);
		assert_eq!(parse_option_bool_expr(&parse_expr("Some(1)")), None);
		assert_eq!(parse_option_bool_expr(&parse_expr("1")), None);
		assert_eq!(
			parse_tuple_vec_expr(&parse_expr("[(\"app\", \"0001\")]")).unwrap(),
			[("app".into(), "0001".into())]
		);

		let empty_ast: syn::File = syn::parse_str("fn unrelated() {}").unwrap();
		assert_eq!(extract_dependencies(&empty_ast).unwrap(), []);
		assert_eq!(extract_atomic(&empty_ast), None);
		assert_eq!(extract_replaces(&empty_ast), None);
		assert_eq!(extract_initial(&empty_ast), None);
		assert_eq!(extract_operations(&empty_ast).unwrap(), []);
		assert_eq!(parse_operations_vec(&parse_expr("1")), []);
		assert_eq!(parse_single_operation(&parse_expr("1")), None);
		assert_eq!(extract_bool_field(&fields("value: 1"), "missing"), None);
		assert_eq!(
			extract_optional_str_field(&fields("default: Some()"), "default"),
			None
		);
		assert_eq!(
			extract_string_vec_field(&fields("value: 1"), "missing"),
			Vec::<String>::new()
		);
		assert_eq!(extract_string_vec(&parse_expr("1")), Vec::<String>::new());
		assert_eq!(extract_columns_field(&fields("value: 1")), None);
		assert_eq!(extract_string_field(&fields("value: 1"), "missing"), None);
		assert_eq!(
			extract_foreign_key_action_field(
				&fields("on_delete: ForeignKeyAction::Unknown"),
				"on_delete"
			),
			None
		);
		assert_eq!(
			extract_index_type_field(&fields("index_type: None"), "index_type"),
			None
		);
		assert_eq!(
			extract_index_type_field(
				&fields("index_type: Some(IndexType::Unknown)"),
				"index_type"
			),
			None
		);
		assert_eq!(
			extract_index_type_field(&fields("value: 1"), "missing"),
			None
		);
		assert_eq!(
			extract_string_vec_from_to_string(&fields("value: 1"), "missing"),
			Vec::<String>::new()
		);
		assert_eq!(
			parse_string_vec_with_to_string(&parse_expr("[\"id\".to_string(), \"name\"]")),
			["id", "name"]
		);
		assert_eq!(
			parse_string_vec_with_to_string(&parse_expr("1")),
			Vec::<String>::new()
		);
		assert_eq!(parse_single_constraint(&parse_expr("1")), None);
		assert_eq!(parse_constraints_vec(&parse_expr("1")), []);
		assert_eq!(extract_constraints_field(&fields("value: 1")), []);
		assert_eq!(
			extract_column_definition_field(&fields("value: 1"), "missing"),
			None
		);
		assert_eq!(parse_columns_vec(&parse_expr("1")), []);
		assert_eq!(parse_column_definition(&parse_expr("1")), None);
		assert!(
			extract_field_from_migration_struct(&parse_expr("Migration { value: 1 }"), "missing")
				.is_none()
		);
		assert_eq!(parse_tuple_vec_expr(&parse_expr("1")).unwrap(), []);
		assert_eq!(
			extract_string_literal(&parse_expr("\"name\".to_owned()")),
			None
		);
		assert_eq!(
			extract_field_type(&fields("type_definition: FieldType::Other(1)")),
			None
		);
		assert_eq!(extract_field_type(&fields("value: 1")), None);
		assert_eq!(
			extract_field_type(&fields("type_definition: FieldType::Other {}")),
			None
		);
	}
}
