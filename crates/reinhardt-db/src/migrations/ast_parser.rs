//! AST parser utilities for migration files
//!
//! Provides helper functions to extract migration metadata and operations
//! from parsed Rust ASTs. Cross-app `MoveModel` literals retain app labels,
//! the table-rename flag, and optional table names through filesystem round trips.

use super::source_assets::{SqlAssetScope, SqlPayloadField, parse_sql_payload};
use super::{Migration, MigrationError, Result};
use quote::ToTokens;
use reinhardt_query::value::Value as QueryValue;
use syn::{Expr, File, Item, ItemFn, Stmt};

/// Extract migration metadata from parsed AST
pub fn extract_migration_metadata(ast: &File, app_label: &str, name: &str) -> Result<Migration> {
	// Current generated sources use a builder chain. Reuse the strict parser so
	// filesystem loading does not silently drop operations or metadata from it.
	for function in migration_functions(ast) {
		let expression = migration_expression(function)?;
		if matches!(expression, Expr::Call(_) | Expr::MethodCall(_)) {
			return extract_migration_metadata_strict(ast, app_label, name);
		}
	}

	let dependencies = extract_dependencies(ast)?;
	let atomic = extract_atomic(ast)?.unwrap_or(true);
	let replaces = extract_replaces(ast).unwrap_or_default();
	let operations = extract_operations(ast, app_label, name)?;
	let initial = extract_initial(ast);
	let swappable_dependencies =
		extract_dependency_metadata(ast, "swappable_dependencies", |expr| {
			parse_swappable_dependency_expr(expr, "swappable_dependencies").ok()
		})?;
	let optional_dependencies =
		extract_dependency_metadata(ast, "optional_dependencies", |expr| {
			parse_optional_dependency_expr(expr, "optional_dependencies").ok()
		})?;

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

/// Extract migration metadata without accepting missing or malformed core metadata.
///
/// `app_label` and `name` are authoritative. Filesystem callers derive them from
/// the migration path rather than trusting duplicate identity fields in source.
/// Every cfg-gated `migration()` entrypoint is validated and must have identical
/// semantics, so the returned metadata is independent of cfg expansion.
///
/// Swappable and optional dependencies are parsed from their constructor forms.
/// Operation payloads that this parser cannot reconstruct exactly are rejected
/// with an operation and field position instead of being silently discarded.
/// Literal `RunSQL` includes require native `SqlAssetContext` and its explicit
/// source path and migration root. This pathless API never reads SQL files.
pub fn extract_migration_metadata_strict(
	ast: &File,
	app_label: &str,
	name: &str,
) -> Result<Migration> {
	extract_migration_metadata_with_assets(ast, app_label, name, &mut None)
}

pub(crate) fn extract_migration_metadata_with_assets(
	ast: &File,
	app_label: &str,
	name: &str,
	assets: &mut Option<SqlAssetScope<'_>>,
) -> Result<Migration> {
	let mut expressions = migration_functions(ast).map(migration_expression);
	let migration_expr = expressions.next().transpose()?.ok_or_else(|| {
		MigrationError::InvalidMigration("Missing migration() entrypoint".to_string())
	})?;
	let migration =
		extract_migration_expression_strict(ast, migration_expr, app_label, name, assets)?;
	for expression in expressions {
		let variant =
			extract_migration_expression_strict(ast, expression?, app_label, name, assets)?;
		if !same_migration_semantics(&migration, &variant) {
			return Err(MigrationError::InvalidMigration(
				"migration() entrypoints have different semantics before cfg expansion".to_string(),
			));
		}
	}
	Ok(migration)
}

pub(super) fn is_run_rust_struct_path(path: &syn::Path) -> bool {
	path.segments
		.last()
		.is_some_and(|segment| segment.ident == "RunRust")
}

pub(super) fn is_run_rust_expr(expr: &Expr) -> bool {
	match expr {
		Expr::Paren(paren) => is_run_rust_expr(&paren.expr),
		Expr::Group(group) => is_run_rust_expr(&group.expr),
		Expr::MethodCall(call) if call.method == "into" && call.args.is_empty() => {
			is_run_rust_expr(&call.receiver)
		}
		Expr::Struct(expr_struct) => is_run_rust_struct_path(&expr_struct.path),
		_ => false,
	}
}

pub(super) fn removed_run_rust_error(app_label: &str, name: &str) -> MigrationError {
	let subject =
		if !app_label.is_empty() && !name.is_empty() && app_label != "<app>" && name != "<name>" {
			format!("migration '{app_label}.{name}'")
		} else {
			"migration".to_string()
		};
	MigrationError::InvalidMigration(format!(
		"{subject} contains Operation::RunRust, which was removed because migration files are \
		 parsed rather than compiled; replace it with Operation::RunSQL or delete it (for an \
		 already-applied migration, record any still-needed data change in a new migration and \
		 delete the RunRust operation from the applied file)"
	))
}

pub(super) fn extract_migration_identity(ast: &File) -> Option<(String, String)> {
	for function in migration_functions(ast) {
		let Ok(mut expr) = migration_expression(function) else {
			continue;
		};
		while let Expr::MethodCall(call) = expr {
			expr = &call.receiver;
		}
		match expr {
			Expr::Call(call)
				if call_path_is(&call.func, "Migration", "new") && call.args.len() == 2 =>
			{
				let name = extract_string_expr(&call.args[0])?;
				let app_label = extract_string_expr(&call.args[1])?;
				return Some((app_label, name));
			}
			Expr::Struct(migration_struct)
				if migration_struct
					.path
					.segments
					.last()
					.is_some_and(|segment| segment.ident == "Migration") =>
			{
				let app_label = extract_string_field(&migration_struct.fields, "app_label")?;
				let name = extract_string_field(&migration_struct.fields, "name")?;
				return Some((app_label, name));
			}
			_ => {}
		}
	}
	None
}

pub(super) fn same_migration_semantics(left: &Migration, right: &Migration) -> bool {
	left.operations == right.operations
		&& left.dependencies == right.dependencies
		&& left.replaces == right.replaces
		&& left.atomic == right.atomic
		&& left.initial == right.initial
		&& left.state_only == right.state_only
		&& left.database_only == right.database_only
		&& left.swappable_dependencies == right.swappable_dependencies
		&& left.optional_dependencies == right.optional_dependencies
}

fn migration_functions(ast: &File) -> impl Iterator<Item = &ItemFn> {
	ast.items.iter().filter_map(|item| match item {
		Item::Fn(function) if function.sig.ident == "migration" => Some(function),
		_ => None,
	})
}

fn migration_expression(function: &ItemFn) -> Result<&Expr> {
	let Some(Stmt::Expr(expression, None)) = function.block.stmts.last() else {
		return Err(MigrationError::InvalidMigration(
			"migration() entrypoint must end with a Migration expression".to_string(),
		));
	};
	Ok(expression)
}

pub(super) fn extract_migration_expression_strict(
	ast: &File,
	migration_expr: &Expr,
	app_label: &str,
	name: &str,
	assets: &mut Option<SqlAssetScope<'_>>,
) -> Result<Migration> {
	format2::reject_attributed_expressions(migration_expr, "Migration")?;
	if matches!(migration_expr, Expr::Call(_) | Expr::MethodCall(_)) {
		let mut migration =
			parse_migration_builder_strict(migration_expr, app_label, name, assets)?;
		if let Some(standalone_atomic) = extract_atomic(ast)? {
			if builder_declares_atomic(migration_expr) && migration.atomic != standalone_atomic {
				return Err(MigrationError::InvalidMigration(
					"Migration builder atomic flag conflicts with atomic() entrypoint".to_string(),
				));
			}
			migration.atomic = standalone_atomic;
		}
		return Ok(migration);
	}

	let Expr::Struct(migration_struct) = migration_expr else {
		return Err(MigrationError::InvalidMigration(
			"migration() must return a Migration struct literal or builder expression".to_string(),
		));
	};
	if migration_struct
		.path
		.segments
		.last()
		.is_none_or(|segment| segment.ident != "Migration")
	{
		return Err(MigrationError::InvalidMigration(
			"migration() must return a Migration struct literal".to_string(),
		));
	}

	let dependencies_expr = extract_field_from_migration_struct(migration_expr, "dependencies")
		.ok_or_else(|| {
			MigrationError::InvalidMigration(
				"Migration metadata is missing required 'dependencies' field".to_string(),
			)
		})?;
	let operations_expr = extract_field_from_migration_struct(migration_expr, "operations")
		.ok_or_else(|| {
			MigrationError::InvalidMigration(
				"Migration metadata is missing required 'operations' field".to_string(),
			)
		})?;
	let dependencies = parse_tuple_vec_expr_strict(&dependencies_expr, "dependencies")?;
	let operations = parse_operations_vec_strict(&operations_expr, app_label, name, assets)?;
	let replaces = extract_field_from_migration_struct(migration_expr, "replaces")
		.map(|expression| parse_tuple_vec_expr_strict(&expression, "replaces"))
		.transpose()?
		.unwrap_or_default();
	let atomic_in_struct = parse_optional_bool_field(&migration_struct.fields, "atomic", true)?;
	let has_atomic_field = migration_struct
		.fields
		.iter()
		.any(|field| matches!(&field.member, syn::Member::Named(ident) if ident == "atomic"));
	let atomic = match extract_atomic(ast)? {
		Some(standalone_atomic) if has_atomic_field && standalone_atomic != atomic_in_struct => {
			return Err(MigrationError::InvalidMigration(
				"Migration atomic field conflicts with atomic() entrypoint".to_string(),
			));
		}
		Some(standalone_atomic) => standalone_atomic,
		None => atomic_in_struct,
	};
	let initial = parse_optional_initial_field(&migration_struct.fields)?;
	let state_only = parse_optional_bool_field(&migration_struct.fields, "state_only", false)?;
	let database_only =
		parse_optional_bool_field(&migration_struct.fields, "database_only", false)?;
	let swappable_dependencies =
		parse_swappable_dependencies(&migration_struct.fields, "swappable_dependencies")?;
	let optional_dependencies =
		parse_optional_dependencies(&migration_struct.fields, "optional_dependencies")?;

	Ok(Migration {
		app_label: app_label.to_string(),
		name: name.to_string(),
		operations,
		dependencies,
		atomic,
		replaces,
		initial,
		state_only,
		database_only,
		swappable_dependencies,
		optional_dependencies,
	})
}

fn builder_declares_atomic(mut expr: &Expr) -> bool {
	while let Expr::MethodCall(call) = expr {
		if call.method == "atomic" || call.method == "with_atomic" {
			return true;
		}
		expr = &call.receiver;
	}
	false
}

fn parse_migration_builder_strict(
	expr: &Expr,
	app_label: &str,
	name: &str,
	assets: &mut Option<SqlAssetScope<'_>>,
) -> Result<Migration> {
	// Collect borrowed calls from the outside in, then apply them in source order.
	// Recursing through receivers consumes stack space for every migration operation.
	let mut calls = Vec::new();
	let mut receiver = expr;
	while let Expr::MethodCall(call) = receiver {
		calls.push(call);
		receiver = &call.receiver;
	}
	match receiver {
		Expr::Call(call)
			if call_path_is(&call.func, "Migration", "new") && call.args.len() == 2 => {}
		_ => {
			return Err(MigrationError::InvalidMigration(
				"migration() must return a Migration struct literal or supported builder chain"
					.to_string(),
			));
		}
	}
	let mut migration = Migration::new(name, app_label);
	for call in calls.into_iter().rev() {
		match call.method.to_string().as_str() {
			"add_operation" if call.args.len() == 1 => {
				let index = migration.operations.len();
				migration.operations.push(parse_single_operation_strict(
					&call.args[0],
					index,
					app_label,
					name,
					assets,
				)?);
			}
			"add_dependency" if call.args.len() == 2 => {
				let dependency_app = extract_string_expr(&call.args[0]).ok_or_else(|| {
					MigrationError::InvalidMigration(
						"Migration builder dependency app label must be a string literal"
							.to_string(),
					)
				})?;
				let dependency_name = extract_string_expr(&call.args[1]).ok_or_else(|| {
					MigrationError::InvalidMigration(
						"Migration builder dependency name must be a string literal".to_string(),
					)
				})?;
				migration
					.dependencies
					.push((dependency_app, dependency_name));
			}
			"add_replacement" if call.args.len() == 2 => {
				let replacement_app = extract_string_expr(&call.args[0]).ok_or_else(|| {
					MigrationError::InvalidMigration(
						"Migration builder replacement app label must be a string literal"
							.to_string(),
					)
				})?;
				let replacement_name = extract_string_expr(&call.args[1]).ok_or_else(|| {
					MigrationError::InvalidMigration(
						"Migration builder replacement name must be a string literal".to_string(),
					)
				})?;
				migration.replaces.push((replacement_app, replacement_name));
			}
			"add_swappable_dependency" if call.args.len() == 1 => {
				migration
					.swappable_dependencies
					.push(parse_swappable_dependency_expr(&call.args[0], "builder")?);
			}
			"add_optional_dependency" if call.args.len() == 1 => {
				migration
					.optional_dependencies
					.push(parse_optional_dependency_expr(&call.args[0], "builder")?);
			}
			"atomic" | "with_atomic" if call.args.len() == 1 => {
				migration.atomic = parse_bool_expression(&call.args[0]).ok_or_else(|| {
					MigrationError::InvalidMigration(
						"Migration builder atomic flag must be a boolean literal".to_string(),
					)
				})?;
			}
			"initial" if call.args.len() == 1 => {
				migration.initial =
					Some(parse_bool_expression(&call.args[0]).ok_or_else(|| {
						MigrationError::InvalidMigration(
							"Migration builder initial flag must be a boolean literal".to_string(),
						)
					})?);
			}
			"with_initial" if call.args.len() == 1 => {
				migration.initial = parse_bool_expression(&call.args[0])
					.map(Some)
					.or_else(|| parse_optional_bool_expression(&call.args[0]))
					.ok_or_else(|| {
						MigrationError::InvalidMigration(
							"Migration builder initial flag must be bool, Some(bool), or None"
								.to_string(),
						)
					})?;
			}
			"state_only" | "with_state_only" if call.args.len() == 1 => {
				migration.state_only = parse_bool_expression(&call.args[0]).ok_or_else(|| {
					MigrationError::InvalidMigration(
						"Migration builder state_only flag must be a boolean literal".to_string(),
					)
				})?;
			}
			"database_only" | "with_database_only" if call.args.len() == 1 => {
				migration.database_only =
					parse_bool_expression(&call.args[0]).ok_or_else(|| {
						MigrationError::InvalidMigration(
							"Migration builder database_only flag must be a boolean literal"
								.to_string(),
						)
					})?;
			}
			unsupported => {
				return Err(MigrationError::InvalidMigration(format!(
					"Migration builder method '{unsupported}' is unsupported or malformed"
				)));
			}
		}
	}
	Ok(migration)
}

fn parse_bool_expression(expr: &Expr) -> Option<bool> {
	let Expr::Lit(literal) = expr else {
		return None;
	};
	let syn::Lit::Bool(value) = &literal.lit else {
		return None;
	};
	Some(value.value)
}

fn parse_optional_bool_expression(expr: &Expr) -> Option<Option<bool>> {
	if is_none_expression(expr) {
		return Some(None);
	}
	let Expr::Call(call) = expr else {
		return None;
	};
	if !matches!(&*call.func, Expr::Path(path) if path.path.is_ident("Some"))
		|| call.args.len() != 1
	{
		return None;
	}
	parse_bool_expression(&call.args[0]).map(Some)
}

fn dependency_metadata_expressions(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
) -> Result<Vec<Expr>> {
	let Some(field) = fields
		.iter()
		.find(|field| matches!(&field.member, syn::Member::Named(ident) if ident == field_name))
	else {
		return Ok(Vec::new());
	};
	parse_vec_expressions(&field.expr, field_name)
}

fn parse_swappable_dependencies(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
) -> Result<Vec<super::dependency::SwappableDependency>> {
	dependency_metadata_expressions(fields, field_name)?
		.iter()
		.map(|expression| parse_swappable_dependency_expr(expression, field_name))
		.collect()
}

fn parse_swappable_dependency_expr(
	expression: &Expr,
	context: &str,
) -> Result<super::dependency::SwappableDependency> {
	if let Expr::Struct(_) = expression {
		return parse_swappable_dependency(expression)
			.ok_or_else(|| malformed_dependency_metadata(context));
	}

	let Expr::Call(call) = expression else {
		return Err(malformed_dependency_metadata(context));
	};
	if !call_path_is(&call.func, "SwappableDependency", "new") || call.args.len() != 4 {
		return Err(malformed_dependency_metadata(context));
	}
	Ok(super::dependency::SwappableDependency::new(
		extract_string_expr(&call.args[0]).ok_or_else(|| malformed_dependency_metadata(context))?,
		extract_string_expr(&call.args[1]).ok_or_else(|| malformed_dependency_metadata(context))?,
		extract_string_expr(&call.args[2]).ok_or_else(|| malformed_dependency_metadata(context))?,
		extract_string_expr(&call.args[3]).ok_or_else(|| malformed_dependency_metadata(context))?,
	))
}

fn parse_optional_dependencies(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
) -> Result<Vec<super::dependency::OptionalDependency>> {
	dependency_metadata_expressions(fields, field_name)?
		.iter()
		.map(|expression| parse_optional_dependency_expr(expression, field_name))
		.collect()
}

fn parse_optional_dependency_expr(
	expression: &Expr,
	context: &str,
) -> Result<super::dependency::OptionalDependency> {
	if let Expr::Struct(_) = expression {
		return parse_optional_dependency(expression)
			.ok_or_else(|| malformed_dependency_metadata(context));
	}

	let Expr::Call(call) = expression else {
		return Err(malformed_dependency_metadata(context));
	};
	if !call_path_is(&call.func, "OptionalDependency", "new") || call.args.len() != 3 {
		return Err(malformed_dependency_metadata(context));
	}
	Ok(super::dependency::OptionalDependency::new(
		extract_string_expr(&call.args[0]).ok_or_else(|| malformed_dependency_metadata(context))?,
		extract_string_expr(&call.args[1]).ok_or_else(|| malformed_dependency_metadata(context))?,
		parse_dependency_condition(&call.args[2])
			.ok_or_else(|| malformed_dependency_metadata(context))?,
	))
}

fn parse_dependency_condition(expr: &Expr) -> Option<super::dependency::DependencyCondition> {
	let Expr::Call(call) = expr else {
		return None;
	};
	let Expr::Path(path) = &*call.func else {
		return None;
	};
	if call.args.len() != 1 {
		return None;
	}
	let value = extract_string_expr(&call.args[0])?;
	match path.path.segments.last()?.ident.to_string().as_str() {
		"AppInstalled" | "app_installed" => {
			Some(super::dependency::DependencyCondition::AppInstalled(value))
		}
		"SettingEnabled" | "setting_enabled" => Some(
			super::dependency::DependencyCondition::SettingEnabled(value),
		),
		"FeatureEnabled" | "feature_enabled" => Some(
			super::dependency::DependencyCondition::FeatureEnabled(value),
		),
		_ => None,
	}
}

fn call_path_is(function: &Expr, type_name: &str, function_name: &str) -> bool {
	let Expr::Path(path) = function else {
		return false;
	};
	let mut segments = path.path.segments.iter().rev();
	segments
		.next()
		.is_some_and(|segment| segment.ident == function_name)
		&& segments
			.next()
			.is_some_and(|segment| segment.ident == type_name)
}

fn malformed_dependency_metadata(field_name: &str) -> MigrationError {
	MigrationError::InvalidMigration(format!("Malformed migration '{}' metadata", field_name))
}

fn parse_optional_bool_field(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
	default: bool,
) -> Result<bool> {
	let Some(field) = fields
		.iter()
		.find(|field| matches!(&field.member, syn::Member::Named(ident) if ident == field_name))
	else {
		return Ok(default);
	};
	let Expr::Lit(literal) = &field.expr else {
		return Err(MigrationError::InvalidMigration(format!(
			"Malformed migration '{}' metadata",
			field_name
		)));
	};
	let syn::Lit::Bool(value) = &literal.lit else {
		return Err(MigrationError::InvalidMigration(format!(
			"Malformed migration '{}' metadata",
			field_name
		)));
	};
	Ok(value.value)
}

fn parse_optional_initial_field(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
) -> Result<Option<bool>> {
	let Some(field) = fields
		.iter()
		.find(|field| matches!(&field.member, syn::Member::Named(ident) if ident == "initial"))
	else {
		return Ok(None);
	};
	if let Expr::Path(path) = &field.expr
		&& path.path.is_ident("None")
	{
		return Ok(None);
	}
	if let Expr::Call(call) = &field.expr
		&& let Expr::Path(path) = &*call.func
		&& path.path.is_ident("Some")
		&& call.args.len() == 1
		&& let Expr::Lit(literal) = &call.args[0]
		&& let syn::Lit::Bool(value) = &literal.lit
	{
		return Ok(Some(value.value));
	}
	Err(MigrationError::InvalidMigration(
		"Malformed migration 'initial' metadata".to_string(),
	))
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
fn extract_atomic(ast: &File) -> Result<Option<bool>> {
	let mut functions = ast.items.iter().filter_map(|item| match item {
		Item::Fn(function) if function.sig.ident == "atomic" => Some(function),
		_ => None,
	});
	let atomic = functions.next().and_then(parse_bool_return);
	if functions.next().is_some() {
		return Err(MigrationError::InvalidMigration(
			"multiple atomic() entrypoints are ambiguous before cfg expansion".to_string(),
		));
	}
	Ok(atomic)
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
fn extract_operations(ast: &File, app_label: &str, name: &str) -> Result<Vec<super::Operation>> {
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
				operations = parse_operations_vec(&ops_expr, app_label, name)?;
			}
		}
	}

	Ok(operations)
}

/// Parse operations from vec![...] expression
fn parse_operations_vec(expr: &Expr, app_label: &str, name: &str) -> Result<Vec<super::Operation>> {
	let mut operations = Vec::new();

	match expr {
		// Handle vec![...] macro
		Expr::Macro(expr_macro) if expr_macro.mac.path.is_ident("vec") => {
			let tokens = &expr_macro.mac.tokens;
			// The tokens contain the operation expressions separated by commas
			// We need to parse them as expressions
			if let Ok(parsed) = syn::parse2::<syn::ExprArray>(quote::quote! { [#tokens] }) {
				for elem in &parsed.elems {
					if is_run_rust_expr(elem) {
						return Err(removed_run_rust_error(app_label, name));
					}
					if let Some(op) = parse_single_operation(elem) {
						operations.push(op);
					}
				}
			}
		}
		// Handle array literal [...]
		Expr::Array(expr_array) => {
			for elem in &expr_array.elems {
				if is_run_rust_expr(elem) {
					return Err(removed_run_rust_error(app_label, name));
				}
				if let Some(op) = parse_single_operation(elem) {
					operations.push(op);
				}
			}
		}
		_ => {}
	}

	Ok(operations)
}

fn parse_operations_vec_strict(
	expr: &Expr,
	app_label: &str,
	name: &str,
	assets: &mut Option<SqlAssetScope<'_>>,
) -> Result<Vec<super::Operation>> {
	let expressions = parse_vec_expressions(expr, "operations")?;
	expressions
		.iter()
		.enumerate()
		.map(|(index, expression)| {
			parse_single_operation_strict(expression, index, app_label, name, assets)
		})
		.collect()
}

fn parse_single_operation_strict(
	expr: &Expr,
	index: usize,
	app_label: &str,
	name: &str,
	assets: &mut Option<SqlAssetScope<'_>>,
) -> Result<super::Operation> {
	if is_run_rust_expr(expr) {
		return Err(removed_run_rust_error(app_label, name));
	}
	if !matches!(expr, Expr::Struct(_)) {
		return format2::parse_operation(expr, index, app_label, name, assets);
	}
	let operation_name = match expr {
		Expr::Struct(operation) => operation
			.path
			.segments
			.last()
			.map(|segment| segment.ident.to_string())
			.unwrap_or_else(|| "<expression>".to_string()),
		_ => "<expression>".to_string(),
	};
	let context = format!("operations[{index}].{operation_name}");

	if let Expr::Struct(operation) = expr {
		match operation_name.as_str() {
			"Privilege" => {
				validate_exact_named_fields(&operation.fields, &["operation"], &context)?;
				let expression = strict_field_expression(&operation.fields, "operation")
					.ok_or_else(|| strict_payload_error(&context, "operation"))?;
				let operation = privileges::parse(expression, &context)?;
				operation.validate()?;
				return Ok(super::Operation::Privilege { operation });
			}
			"RowSecurity" => {
				validate_exact_named_fields(&operation.fields, &["operation"], &context)?;
				let expression = strict_field_expression(&operation.fields, "operation")
					.ok_or_else(|| strict_payload_error(&context, "operation"))?;
				let operation = row_security::parse(expression, &context, assets)?;
				operation.validate()?;
				return Ok(super::Operation::RowSecurity { operation });
			}
			"Sequence" | "Identity" => {
				validate_exact_named_fields(&operation.fields, &["operation"], &context)?;
				let expression = strict_field_expression(&operation.fields, "operation")
					.ok_or_else(|| strict_payload_error(&context, "operation"))?;
				return if operation_name == "Sequence" {
					let operation: super::SequenceOperation =
						sequences::parse(expression, &context)?;
					operation.validate()?;
					Ok(super::Operation::Sequence { operation })
				} else {
					let operation: super::IdentityOperation =
						sequences::parse(expression, &context)?;
					operation.validate()?;
					Ok(super::Operation::Identity { operation })
				};
			}

			"CreateTable" => {
				validate_exact_named_fields(
					&operation.fields,
					&[
						"name",
						"columns",
						"constraints",
						"without_rowid",
						"interleave_in_parent",
						"partition",
					],
					&context,
				)?;
				let name = parse_string_field_strict(&operation.fields, "name", &context)?;
				let columns =
					parse_column_vector_field_strict(&operation.fields, "columns", &context)?;
				let constraints = parse_constraint_vector_field_strict(
					&operation.fields,
					"constraints",
					&context,
				)?;
				return Ok(super::Operation::CreateTable {
					name,
					columns,
					constraints,
					without_rowid: parse_optional_bool_field_strict(
						&operation.fields,
						"without_rowid",
						&context,
					)?,
					interleave_in_parent: parse_optional_interleave_spec_field_strict(
						&operation.fields,
						"interleave_in_parent",
						&context,
					)?,
					partition: parse_optional_partition_options_field_strict(
						&operation.fields,
						"partition",
						&context,
					)?,
				});
			}
			"DropTable" => {
				validate_exact_named_fields(&operation.fields, &["name"], &context)?;
				return Ok(super::Operation::DropTable {
					name: parse_string_field_strict(&operation.fields, "name", &context)?,
				});
			}
			"AddColumn" => {
				validate_exact_named_fields(
					&operation.fields,
					&["table", "column", "mysql_options"],
					&context,
				)?;
				let table = parse_string_field_strict(&operation.fields, "table", &context)?;
				let column = parse_column_field_strict(&operation.fields, "column", &context)?;
				let mysql_options = parse_optional_alter_table_options_strict(
					&operation.fields,
					"mysql_options",
					&context,
				)?;
				return Ok(super::Operation::AddColumn {
					table,
					column,
					mysql_options,
				});
			}
			"DropColumn" => {
				validate_exact_named_fields(
					&operation.fields,
					&["table", "column", "old_definition"],
					&context,
				)?;
				let table = parse_string_field_strict(&operation.fields, "table", &context)?;
				let column = parse_string_field_strict(&operation.fields, "column", &context)?;
				let old_definition = parse_optional_column_definition_strict(
					&operation.fields,
					"old_definition",
					&context,
				)?;
				return Ok(super::Operation::DropColumn {
					table,
					column,
					old_definition,
				});
			}
			"AlterColumn" => {
				validate_exact_named_fields(
					&operation.fields,
					&[
						"table",
						"column",
						"old_definition",
						"new_definition",
						"mysql_options",
					],
					&context,
				)?;
				let table = parse_string_field_strict(&operation.fields, "table", &context)?;
				let column = parse_string_field_strict(&operation.fields, "column", &context)?;
				let new_definition =
					parse_column_field_strict(&operation.fields, "new_definition", &context)?;
				let old_definition = parse_optional_column_definition_strict(
					&operation.fields,
					"old_definition",
					&context,
				)?;
				let mysql_options = parse_optional_alter_table_options_strict(
					&operation.fields,
					"mysql_options",
					&context,
				)?;
				return Ok(super::Operation::AlterColumn {
					table,
					column,
					new_definition,
					old_definition,
					mysql_options,
				});
			}
			"RenameTable" => {
				validate_exact_named_fields(
					&operation.fields,
					&["old_name", "new_name"],
					&context,
				)?;
				return Ok(super::Operation::RenameTable {
					old_name: parse_string_field_strict(&operation.fields, "old_name", &context)?,
					new_name: parse_string_field_strict(&operation.fields, "new_name", &context)?,
				});
			}
			"RenameColumn" => {
				validate_exact_named_fields(
					&operation.fields,
					&["table", "old_name", "new_name"],
					&context,
				)?;
				return Ok(super::Operation::RenameColumn {
					table: parse_string_field_strict(&operation.fields, "table", &context)?,
					old_name: parse_string_field_strict(&operation.fields, "old_name", &context)?,
					new_name: parse_string_field_strict(&operation.fields, "new_name", &context)?,
				});
			}
			"AddConstraint" | "AddConstraintRepair" | "RestoreConstraintOnRollback" => {
				validate_exact_named_fields(
					&operation.fields,
					&["table", "constraint_sql"],
					&context,
				)?;
				let table = parse_string_field_strict(&operation.fields, "table", &context)?;
				let constraint_sql =
					parse_string_field_strict(&operation.fields, "constraint_sql", &context)?;
				return Ok(match operation_name.as_str() {
					"AddConstraint" => super::Operation::AddConstraint {
						table,
						constraint_sql,
					},
					"AddConstraintRepair" => super::Operation::AddConstraintRepair {
						table,
						constraint_sql,
					},
					_ => super::Operation::RestoreConstraintOnRollback {
						table,
						constraint_sql,
					},
				});
			}
			"AddConstraintDefinition" | "DropConstraintDefinition" => {
				validate_exact_named_fields(&operation.fields, &["table", "constraint"], &context)?;
				let table = parse_string_field_strict(&operation.fields, "table", &context)?;
				let constraint_expression =
					strict_field_expression(&operation.fields, "constraint")
						.ok_or_else(|| strict_payload_error(&context, "constraint"))?;
				let constraint = parse_constraint_strict(
					constraint_expression,
					&format!("{context}.constraint"),
				)?;
				return Ok(if operation_name == "AddConstraintDefinition" {
					super::Operation::AddConstraintDefinition { table, constraint }
				} else {
					super::Operation::DropConstraintDefinition { table, constraint }
				});
			}
			"DropConstraint" => {
				validate_exact_named_fields(
					&operation.fields,
					&["table", "constraint_name"],
					&context,
				)?;
				return Ok(super::Operation::DropConstraint {
					table: parse_string_field_strict(&operation.fields, "table", &context)?,
					constraint_name: parse_string_field_strict(
						&operation.fields,
						"constraint_name",
						&context,
					)?,
				});
			}
			"CreateIndex"
			| "CreateNamedIndex"
			| "CreateIndexRepair"
			| "RestoreIndexOnRollback"
			| "DropNamedIndex" => {
				return parse_index_operation_strict(operation, &operation_name, &context);
			}
			"DropIndex" => {
				validate_exact_named_fields(&operation.fields, &["table", "columns"], &context)?;
				return Ok(super::Operation::DropIndex {
					table: parse_string_field_strict(&operation.fields, "table", &context)?,
					columns: parse_string_vector_field_strict(
						&operation.fields,
						"columns",
						&context,
					)?,
				});
			}
			"RunSQL" => {
				validate_exact_named_fields(&operation.fields, &["sql", "reverse_sql"], &context)?;
				let sql = strict_field_expression(&operation.fields, "sql")
					.ok_or_else(|| strict_payload_error(&context, "sql"))?;
				let sql = parse_sql_payload(sql, SqlPayloadField::RunSql, &context, assets)?;
				let reverse = strict_field_expression(&operation.fields, "reverse_sql")
					.ok_or_else(|| strict_payload_error(&context, "reverse_sql"))?;
				let reverse_sql = if is_none_expression(reverse) {
					None
				} else if let Expr::Call(call) = reverse
					&& let Expr::Path(path) = &*call.func
					&& path.path.is_ident("Some")
					&& call.args.len() == 1
				{
					Some(parse_sql_payload(
						&call.args[0],
						SqlPayloadField::RunSqlReverse,
						&context,
						assets,
					)?)
				} else {
					return Err(strict_payload_error(&context, "reverse_sql"));
				};
				return Ok(super::Operation::RunSQL { sql, reverse_sql });
			}
			"AlterTableComment" => {
				validate_exact_named_fields(&operation.fields, &["table", "comment"], &context)?;
				return Ok(super::Operation::AlterTableComment {
					table: parse_string_field_strict(&operation.fields, "table", &context)?,
					comment: parse_optional_string_field_strict(
						&operation.fields,
						"comment",
						&context,
					)?,
				});
			}
			"AlterUniqueTogether" => {
				validate_exact_named_fields(
					&operation.fields,
					&["table", "unique_together"],
					&context,
				)?;
				return Ok(super::Operation::AlterUniqueTogether {
					table: parse_string_field_strict(&operation.fields, "table", &context)?,
					unique_together: parse_string_matrix_field_strict(
						&operation.fields,
						"unique_together",
						&context,
					)?,
				});
			}
			"AlterModelOptions" => {
				validate_exact_named_fields(&operation.fields, &["table", "options"], &context)?;
				return Ok(super::Operation::AlterModelOptions {
					table: parse_string_field_strict(&operation.fields, "table", &context)?,
					options: parse_string_map_field_strict(&operation.fields, "options", &context)?,
				});
			}
			"CreateInheritedTable" => {
				validate_exact_named_fields(
					&operation.fields,
					&["name", "columns", "base_table", "join_column"],
					&context,
				)?;
				return Ok(super::Operation::CreateInheritedTable {
					name: parse_string_field_strict(&operation.fields, "name", &context)?,
					columns: parse_column_vector_field_strict(
						&operation.fields,
						"columns",
						&context,
					)?,
					base_table: parse_string_field_strict(
						&operation.fields,
						"base_table",
						&context,
					)?,
					join_column: parse_string_field_strict(
						&operation.fields,
						"join_column",
						&context,
					)?,
				});
			}
			"AddDiscriminatorColumn" => {
				validate_exact_named_fields(
					&operation.fields,
					&["table", "column_name", "default_value"],
					&context,
				)?;
				return Ok(super::Operation::AddDiscriminatorColumn {
					table: parse_string_field_strict(&operation.fields, "table", &context)?,
					column_name: parse_string_field_strict(
						&operation.fields,
						"column_name",
						&context,
					)?,
					default_value: parse_string_field_strict(
						&operation.fields,
						"default_value",
						&context,
					)?,
				});
			}
			"CreateSchema" => {
				validate_exact_named_fields(
					&operation.fields,
					&["name", "if_not_exists"],
					&context,
				)?;
				return Ok(super::Operation::CreateSchema {
					name: parse_string_field_strict(&operation.fields, "name", &context)?,
					if_not_exists: parse_bool_field_strict(
						&operation.fields,
						"if_not_exists",
						&context,
					)?,
				});
			}
			"DropSchema" => {
				validate_exact_named_fields(
					&operation.fields,
					&["name", "cascade", "if_exists"],
					&context,
				)?;
				return Ok(super::Operation::DropSchema {
					name: parse_string_field_strict(&operation.fields, "name", &context)?,
					cascade: parse_bool_field_strict(&operation.fields, "cascade", &context)?,
					if_exists: parse_bool_field_strict(&operation.fields, "if_exists", &context)?,
				});
			}
			"BulkLoad" => {
				validate_exact_named_fields(
					&operation.fields,
					&["table", "source", "format", "options"],
					&context,
				)?;
				return Ok(super::Operation::BulkLoad {
					table: parse_string_field_strict(&operation.fields, "table", &context)?,
					source: parse_bulk_load_source_field_strict(
						&operation.fields,
						"source",
						&context,
					)?,
					format: parse_bulk_load_format_field_strict(
						&operation.fields,
						"format",
						&context,
					)?,
					options: parse_bulk_load_options_field_strict(
						&operation.fields,
						"options",
						&context,
					)?,
				});
			}
			"DropExtension" => {
				validate_exact_named_fields(
					&operation.fields,
					&["name", "if_exists", "cascade"],
					&context,
				)?;
				return Ok(super::Operation::DropExtension {
					name: parse_string_field_strict(&operation.fields, "name", &context)?,
					if_exists: parse_bool_field_strict(&operation.fields, "if_exists", &context)?,
					cascade: parse_bool_field_strict(&operation.fields, "cascade", &context)?,
				});
			}
			"CreateExtension" => {
				validate_exact_named_fields(
					&operation.fields,
					&["name", "if_not_exists", "schema"],
					&context,
				)?;
				return Ok(super::Operation::CreateExtension {
					name: parse_string_field_strict(&operation.fields, "name", &context)?,
					if_not_exists: parse_bool_field_strict(
						&operation.fields,
						"if_not_exists",
						&context,
					)?,
					schema: parse_optional_string_field_strict(
						&operation.fields,
						"schema",
						&context,
					)?,
				});
			}
			"MoveModel" => {
				validate_exact_named_fields(
					&operation.fields,
					&[
						"model_name",
						"from_app",
						"to_app",
						"rename_table",
						"old_table_name",
						"new_table_name",
					],
					&context,
				)?;
				return Ok(super::Operation::MoveModel {
					model_name: parse_string_field_strict(
						&operation.fields,
						"model_name",
						&context,
					)?,
					from_app: parse_string_field_strict(&operation.fields, "from_app", &context)?,
					to_app: parse_string_field_strict(&operation.fields, "to_app", &context)?,
					rename_table: parse_bool_field_strict(
						&operation.fields,
						"rename_table",
						&context,
					)?,
					old_table_name: parse_optional_string_field_strict(
						&operation.fields,
						"old_table_name",
						&context,
					)?,
					new_table_name: parse_optional_string_field_strict(
						&operation.fields,
						"new_table_name",
						&context,
					)?,
				});
			}
			"SetAutoIncrementValue" => {
				validate_exact_named_fields(
					&operation.fields,
					&["table", "column", "value"],
					&context,
				)?;
				return Ok(super::Operation::SetAutoIncrementValue {
					table: parse_string_field_strict(&operation.fields, "table", &context)?,
					column: parse_string_field_strict(&operation.fields, "column", &context)?,
					value: parse_i64_field_strict(&operation.fields, "value", &context)?,
				});
			}
			"CreateCompositePrimaryKey" => {
				validate_exact_named_fields(
					&operation.fields,
					&["table", "columns", "constraint_name"],
					&context,
				)?;
				return Ok(super::Operation::CreateCompositePrimaryKey {
					table: parse_string_field_strict(&operation.fields, "table", &context)?,
					columns: parse_string_vector_field_strict(
						&operation.fields,
						"columns",
						&context,
					)?,
					constraint_name: parse_optional_string_field_strict(
						&operation.fields,
						"constraint_name",
						&context,
					)?,
				});
			}
			_ => {}
		}
	}

	Err(MigrationError::InvalidMigration(format!(
		"{context} is unsupported or malformed"
	)))
}

fn parse_index_operation_strict(
	operation: &syn::ExprStruct,
	operation_name: &str,
	context: &str,
) -> Result<super::Operation> {
	let has_required_name = matches!(operation_name, "CreateNamedIndex" | "DropNamedIndex");
	let has_optional_name = matches!(
		operation_name,
		"CreateIndexRepair" | "RestoreIndexOnRollback"
	);
	let expected = if has_required_name || has_optional_name {
		&[
			"table",
			"name",
			"columns",
			"unique",
			"index_type",
			"where_clause",
			"concurrently",
			"expressions",
			"mysql_options",
			"operator_class",
		][..]
	} else {
		&[
			"table",
			"columns",
			"unique",
			"index_type",
			"where_clause",
			"concurrently",
			"expressions",
			"mysql_options",
			"operator_class",
		][..]
	};
	validate_exact_named_fields(&operation.fields, expected, context)?;

	let table = parse_string_field_strict(&operation.fields, "table", context)?;
	let columns = parse_string_vector_field_strict(&operation.fields, "columns", context)?;
	let unique = parse_bool_field_strict(&operation.fields, "unique", context)?;
	let index_type =
		parse_optional_index_type_field_strict(&operation.fields, "index_type", context)?;
	let where_clause =
		parse_optional_string_field_strict(&operation.fields, "where_clause", context)?;
	let concurrently = parse_bool_field_strict(&operation.fields, "concurrently", context)?;
	let expressions =
		parse_optional_string_vector_field_strict(&operation.fields, "expressions", context)?;
	let mysql_options =
		parse_optional_alter_table_options_strict(&operation.fields, "mysql_options", context)?;
	let operator_class =
		parse_optional_string_field_strict(&operation.fields, "operator_class", context)?;

	if operation_name == "CreateIndex" {
		return Ok(super::Operation::CreateIndex {
			table,
			columns,
			unique,
			index_type,
			where_clause,
			concurrently,
			expressions,
			mysql_options,
			operator_class,
		});
	}

	if has_optional_name {
		let name = parse_optional_string_field_strict(&operation.fields, "name", context)?;
		return Ok(if operation_name == "CreateIndexRepair" {
			super::Operation::CreateIndexRepair {
				table,
				name,
				columns,
				unique,
				index_type,
				where_clause,
				concurrently,
				expressions,
				mysql_options,
				operator_class,
			}
		} else {
			super::Operation::RestoreIndexOnRollback {
				table,
				name,
				columns,
				unique,
				index_type,
				where_clause,
				concurrently,
				expressions,
				mysql_options,
				operator_class,
			}
		});
	}

	let name = parse_string_field_strict(&operation.fields, "name", context)?;
	{
		Ok(if operation_name == "CreateNamedIndex" {
			super::Operation::CreateNamedIndex {
				table,
				name,
				columns,
				unique,
				index_type,
				where_clause,
				concurrently,
				expressions,
				mysql_options,
				operator_class,
			}
		} else {
			super::Operation::DropNamedIndex {
				table,
				name,
				columns,
				unique,
				index_type,
				where_clause,
				concurrently,
				expressions,
				mysql_options,
				operator_class,
			}
		})
	}
}

fn strict_field_expression<'a>(
	fields: &'a syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
) -> Option<&'a Expr> {
	fields.iter().find_map(|field| {
		matches!(&field.member, syn::Member::Named(ident) if ident == field_name)
			.then_some(&field.expr)
	})
}

fn strict_payload_error(context: &str, field_name: &str) -> MigrationError {
	MigrationError::InvalidMigration(format!(
		"{context}.{field_name} is unsupported or malformed"
	))
}

fn parse_string_field_strict(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
	context: &str,
) -> Result<String> {
	strict_field_expression(fields, field_name)
		.and_then(extract_string_expr)
		.ok_or_else(|| strict_payload_error(context, field_name))
}

fn is_none_expression(expr: &Expr) -> bool {
	matches!(expr, Expr::Path(path) if path.path.is_ident("None"))
}

fn parse_optional_bool_field_strict(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
	context: &str,
) -> Result<Option<bool>> {
	let expression = strict_field_expression(fields, field_name)
		.ok_or_else(|| strict_payload_error(context, field_name))?;
	if is_none_expression(expression) {
		return Ok(None);
	}
	let Expr::Call(call) = expression else {
		return Err(strict_payload_error(context, field_name));
	};
	let Expr::Path(some) = &*call.func else {
		return Err(strict_payload_error(context, field_name));
	};
	if !some.path.is_ident("Some") || call.args.len() != 1 {
		return Err(strict_payload_error(context, field_name));
	}
	parse_bool_expression(&call.args[0])
		.ok_or_else(|| strict_payload_error(context, field_name))
		.map(Some)
}

fn parse_optional_interleave_spec_field_strict(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
	context: &str,
) -> Result<Option<super::InterleaveSpec>> {
	let expression = strict_field_expression(fields, field_name)
		.ok_or_else(|| strict_payload_error(context, field_name))?;
	if is_none_expression(expression) {
		return Ok(None);
	}
	let Expr::Call(call) = expression else {
		return Err(strict_payload_error(context, field_name));
	};
	let Expr::Path(some) = &*call.func else {
		return Err(strict_payload_error(context, field_name));
	};
	if !some.path.is_ident("Some") || call.args.len() != 1 {
		return Err(strict_payload_error(context, field_name));
	}
	parse_interleave_spec_strict(&call.args[0], &format!("{context}.{field_name}")).map(Some)
}

fn parse_interleave_spec_strict(expr: &Expr, context: &str) -> Result<super::InterleaveSpec> {
	match expr {
		Expr::Struct(specification) => {
			if !path_ends_with(&specification.path, "InterleaveSpec") {
				return Err(MigrationError::InvalidMigration(format!(
					"{context} is unsupported or malformed"
				)));
			}
			validate_exact_named_fields(
				&specification.fields,
				&["parent_table", "parent_columns"],
				context,
			)?;
			Ok(super::InterleaveSpec {
				parent_table: parse_string_field_strict(
					&specification.fields,
					"parent_table",
					context,
				)?,
				parent_columns: parse_string_vector_field_strict(
					&specification.fields,
					"parent_columns",
					context,
				)?,
			})
		}
		Expr::Call(call) => {
			let Expr::Path(function) = &*call.func else {
				return Err(MigrationError::InvalidMigration(format!(
					"{context} is unsupported or malformed"
				)));
			};
			if !call_path_is(&Expr::Path(function.clone()), "InterleaveSpec", "new")
				|| call.args.len() != 2
			{
				return Err(MigrationError::InvalidMigration(format!(
					"{context} is unsupported or malformed"
				)));
			}
			Ok(super::InterleaveSpec::new(
				extract_string_expr(&call.args[0])
					.ok_or_else(|| strict_payload_error(context, "parent_table"))?,
				parse_string_vector_strict(&call.args[1], &format!("{context}.parent_columns"))?,
			))
		}
		_ => Err(MigrationError::InvalidMigration(format!(
			"{context} is unsupported or malformed"
		))),
	}
}

fn parse_optional_partition_options_field_strict(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
	context: &str,
) -> Result<Option<super::PartitionOptions>> {
	let expression = strict_field_expression(fields, field_name)
		.ok_or_else(|| strict_payload_error(context, field_name))?;
	if is_none_expression(expression) {
		return Ok(None);
	}
	let Expr::Call(call) = expression else {
		return Err(strict_payload_error(context, field_name));
	};
	let Expr::Path(some) = &*call.func else {
		return Err(strict_payload_error(context, field_name));
	};
	if !some.path.is_ident("Some") || call.args.len() != 1 {
		return Err(strict_payload_error(context, field_name));
	}
	parse_partition_options_strict(&call.args[0], &format!("{context}.{field_name}")).map(Some)
}

fn parse_partition_options_strict(expr: &Expr, context: &str) -> Result<super::PartitionOptions> {
	match expr {
		Expr::Struct(options) => parse_partition_options_struct_strict(options, context),
		Expr::Call(call) => parse_partition_options_constructor_strict(call, context),
		_ => Err(MigrationError::InvalidMigration(format!(
			"{context} is unsupported or malformed"
		))),
	}
}

fn parse_partition_options_struct_strict(
	options: &syn::ExprStruct,
	context: &str,
) -> Result<super::PartitionOptions> {
	if !path_ends_with(&options.path, "PartitionOptions") {
		return Err(MigrationError::InvalidMigration(format!(
			"{context} is unsupported or malformed"
		)));
	}
	validate_exact_named_fields(
		&options.fields,
		&["partition_type", "column", "partitions"],
		context,
	)?;
	let partition_type =
		parse_partition_type_field_strict(&options.fields, "partition_type", context)?;
	let column = parse_string_field_strict(&options.fields, "column", context)?;
	let partitions =
		parse_partition_definition_vector_field_strict(&options.fields, "partitions", context)?;
	Ok(super::PartitionOptions {
		partition_type,
		column,
		partitions,
	})
}

fn parse_partition_options_constructor_strict(
	call: &syn::ExprCall,
	context: &str,
) -> Result<super::PartitionOptions> {
	let Expr::Path(function) = &*call.func else {
		return Err(MigrationError::InvalidMigration(format!(
			"{context} is unsupported or malformed"
		)));
	};
	let mut segments = function.path.segments.iter().rev();
	let Some(method) = segments.next() else {
		return Err(MigrationError::InvalidMigration(format!(
			"{context} is unsupported or malformed"
		)));
	};
	if segments
		.next()
		.is_none_or(|segment| segment.ident != "PartitionOptions")
	{
		return Err(MigrationError::InvalidMigration(format!(
			"{context} is unsupported or malformed"
		)));
	}

	match method.ident.to_string().as_str() {
		"new" if call.args.len() == 3 => {
			let partition_type =
				parse_partition_type_strict(&call.args[0], &format!("{context}.partition_type"))?;
			parse_partition_options_parts_strict(
				partition_type,
				&call.args[1],
				&call.args[2],
				context,
			)
		}
		"range" if call.args.len() == 2 => parse_partition_options_parts_strict(
			super::PartitionType::Range,
			&call.args[0],
			&call.args[1],
			context,
		),
		"list" if call.args.len() == 2 => parse_partition_options_parts_strict(
			super::PartitionType::List,
			&call.args[0],
			&call.args[1],
			context,
		),
		"hash" if call.args.len() == 2 => {
			parse_partition_options_count_strict(super::PartitionType::Hash, call, context)
		}
		"key" if call.args.len() == 2 => {
			parse_partition_options_count_strict(super::PartitionType::Key, call, context)
		}
		_ => Err(MigrationError::InvalidMigration(format!(
			"{context} is unsupported or malformed"
		))),
	}
}

fn parse_partition_options_parts_strict(
	partition_type: super::PartitionType,
	column_expression: &Expr,
	partitions_expression: &Expr,
	context: &str,
) -> Result<super::PartitionOptions> {
	let column = extract_string_expr(column_expression)
		.ok_or_else(|| strict_payload_error(context, "column"))?;
	let partitions = parse_partition_definition_vector_strict(
		partitions_expression,
		&format!("{context}.partitions"),
	)?;
	Ok(super::PartitionOptions {
		partition_type,
		column,
		partitions,
	})
}

fn parse_partition_options_count_strict(
	partition_type: super::PartitionType,
	call: &syn::ExprCall,
	context: &str,
) -> Result<super::PartitionOptions> {
	let column = extract_string_expr(&call.args[0])
		.ok_or_else(|| strict_payload_error(context, "column"))?;
	let count = parse_u32_literal(&call.args[1])
		.ok_or_else(|| strict_payload_error(context, "partitions"))?;
	Ok(super::PartitionOptions {
		partition_type,
		column,
		partitions: vec![super::PartitionDef::new(
			"",
			super::PartitionValues::ModuloCount(count),
		)],
	})
}

fn parse_partition_type_field_strict(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
	context: &str,
) -> Result<super::PartitionType> {
	let expression = strict_field_expression(fields, field_name)
		.ok_or_else(|| strict_payload_error(context, field_name))?;
	parse_partition_type_strict(expression, &format!("{context}.{field_name}"))
}

fn parse_partition_type_strict(expression: &Expr, context: &str) -> Result<super::PartitionType> {
	match extract_path_variant(expression).as_deref() {
		Some("Range") => Ok(super::PartitionType::Range),
		Some("List") => Ok(super::PartitionType::List),
		Some("Hash") => Ok(super::PartitionType::Hash),
		Some("Key") => Ok(super::PartitionType::Key),
		_ => Err(MigrationError::InvalidMigration(format!(
			"{context} is unsupported or malformed"
		))),
	}
}

fn parse_partition_definition_vector_field_strict(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
	context: &str,
) -> Result<Vec<super::PartitionDef>> {
	let expression = strict_field_expression(fields, field_name)
		.ok_or_else(|| strict_payload_error(context, field_name))?;
	parse_partition_definition_vector_strict(expression, &format!("{context}.{field_name}"))
}

fn parse_partition_definition_vector_strict(
	expr: &Expr,
	context: &str,
) -> Result<Vec<super::PartitionDef>> {
	parse_vec_expressions(expr, context)
		.map_err(|_| {
			MigrationError::InvalidMigration(format!("{context} is unsupported or malformed"))
		})?
		.iter()
		.enumerate()
		.map(|(index, expression)| {
			parse_partition_definition_strict(expression, &format!("{context}[{index}]"))
		})
		.collect()
}

fn parse_partition_definition_strict(expr: &Expr, context: &str) -> Result<super::PartitionDef> {
	match expr {
		Expr::Struct(definition) => parse_partition_definition_struct_strict(definition, context),
		Expr::Call(call) => parse_partition_definition_constructor_strict(call, context),
		_ => Err(MigrationError::InvalidMigration(format!(
			"{context} is unsupported or malformed"
		))),
	}
}

fn parse_partition_definition_struct_strict(
	definition: &syn::ExprStruct,
	context: &str,
) -> Result<super::PartitionDef> {
	if !path_ends_with(&definition.path, "PartitionDef") {
		return Err(MigrationError::InvalidMigration(format!(
			"{context} is unsupported or malformed"
		)));
	}
	validate_exact_named_fields(&definition.fields, &["name", "values"], context)?;
	Ok(super::PartitionDef {
		name: parse_string_field_strict(&definition.fields, "name", context)?,
		values: parse_partition_values_field_strict(&definition.fields, "values", context)?,
	})
}

fn parse_partition_definition_constructor_strict(
	call: &syn::ExprCall,
	context: &str,
) -> Result<super::PartitionDef> {
	let Expr::Path(function) = &*call.func else {
		return Err(MigrationError::InvalidMigration(format!(
			"{context} is unsupported or malformed"
		)));
	};
	let mut segments = function.path.segments.iter().rev();
	let Some(method) = segments.next() else {
		return Err(MigrationError::InvalidMigration(format!(
			"{context} is unsupported or malformed"
		)));
	};
	if segments
		.next()
		.is_none_or(|segment| segment.ident != "PartitionDef")
	{
		return Err(MigrationError::InvalidMigration(format!(
			"{context} is unsupported or malformed"
		)));
	}

	match method.ident.to_string().as_str() {
		"new" if call.args.len() == 2 => Ok(super::PartitionDef {
			name: extract_string_expr(&call.args[0])
				.ok_or_else(|| strict_payload_error(context, "name"))?,
			values: parse_partition_values_strict(&call.args[1], &format!("{context}.values"))?,
		}),
		"less_than" if call.args.len() == 2 => Ok(super::PartitionDef::less_than(
			extract_string_expr(&call.args[0])
				.ok_or_else(|| strict_payload_error(context, "name"))?,
			extract_string_expr(&call.args[1])
				.ok_or_else(|| strict_payload_error(context, "values"))?,
		)),
		"maxvalue" if call.args.len() == 1 => Ok(super::PartitionDef::maxvalue(
			extract_string_expr(&call.args[0])
				.ok_or_else(|| strict_payload_error(context, "name"))?,
		)),
		"list_in" if call.args.len() == 2 => Ok(super::PartitionDef::list_in(
			extract_string_expr(&call.args[0])
				.ok_or_else(|| strict_payload_error(context, "name"))?,
			parse_string_vector_strict(&call.args[1], &format!("{context}.values"))?,
		)),
		_ => Err(MigrationError::InvalidMigration(format!(
			"{context} is unsupported or malformed"
		))),
	}
}

fn parse_partition_values_field_strict(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
	context: &str,
) -> Result<super::PartitionValues> {
	let expression = strict_field_expression(fields, field_name)
		.ok_or_else(|| strict_payload_error(context, field_name))?;
	parse_partition_values_strict(expression, &format!("{context}.{field_name}"))
}

fn parse_partition_values_strict(expr: &Expr, context: &str) -> Result<super::PartitionValues> {
	let Expr::Call(call) = expr else {
		return Err(MigrationError::InvalidMigration(format!(
			"{context} is unsupported or malformed"
		)));
	};
	let Expr::Path(path) = &*call.func else {
		return Err(MigrationError::InvalidMigration(format!(
			"{context} is unsupported or malformed"
		)));
	};
	match path
		.path
		.segments
		.last()
		.map(|segment| segment.ident.to_string())
		.as_deref()
	{
		Some("LessThan") if call.args.len() == 1 => extract_string_expr(&call.args[0])
			.map(super::PartitionValues::LessThan)
			.ok_or_else(|| {
				MigrationError::InvalidMigration(format!("{context} is unsupported or malformed"))
			}),
		Some("In") if call.args.len() == 1 => {
			parse_string_vector_strict(&call.args[0], context).map(super::PartitionValues::In)
		}
		Some("ModuloCount") if call.args.len() == 1 => parse_u32_literal(&call.args[0])
			.map(super::PartitionValues::ModuloCount)
			.ok_or_else(|| {
				MigrationError::InvalidMigration(format!("{context} is unsupported or malformed"))
			}),
		_ => Err(MigrationError::InvalidMigration(format!(
			"{context} is unsupported or malformed"
		))),
	}
}

fn parse_column_vector_field_strict(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
	context: &str,
) -> Result<Vec<super::ColumnDefinition>> {
	let Some(expression) = strict_field_expression(fields, field_name) else {
		return Err(strict_payload_error(context, field_name));
	};
	parse_vec_expressions(expression, field_name)
		.map_err(|_| strict_payload_error(context, field_name))?
		.iter()
		.enumerate()
		.map(|(index, expression)| {
			parse_column_definition_strict(expression, &format!("{context}.{field_name}[{index}]"))
		})
		.collect()
}

fn parse_constraint_vector_field_strict(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
	context: &str,
) -> Result<Vec<super::Constraint>> {
	let Some(expression) = strict_field_expression(fields, field_name) else {
		return Err(strict_payload_error(context, field_name));
	};
	parse_vec_expressions(expression, field_name)
		.map_err(|_| strict_payload_error(context, field_name))?
		.iter()
		.enumerate()
		.map(|(index, expression)| {
			parse_constraint_strict(expression, &format!("{context}.{field_name}[{index}]"))
		})
		.collect()
}

fn parse_column_field_strict(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
	context: &str,
) -> Result<super::ColumnDefinition> {
	let expression = strict_field_expression(fields, field_name)
		.ok_or_else(|| strict_payload_error(context, field_name))?;
	parse_column_definition_strict(expression, &format!("{context}.{field_name}"))
}

fn parse_optional_column_definition_strict(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
	context: &str,
) -> Result<Option<super::ColumnDefinition>> {
	let Some(expression) = strict_field_expression(fields, field_name) else {
		return Err(strict_payload_error(context, field_name));
	};
	if is_none_expression(expression) {
		return Ok(None);
	}
	let Expr::Call(call) = expression else {
		return Err(strict_payload_error(context, field_name));
	};
	let Expr::Path(some) = &*call.func else {
		return Err(strict_payload_error(context, field_name));
	};
	if !some.path.is_ident("Some") || call.args.len() != 1 {
		return Err(strict_payload_error(context, field_name));
	}
	parse_column_definition_strict(&call.args[0], &format!("{context}.{field_name}")).map(Some)
}

fn parse_optional_alter_table_options_strict(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
	context: &str,
) -> Result<Option<super::AlterTableOptions>> {
	let Some(expression) = strict_field_expression(fields, field_name) else {
		return Err(strict_payload_error(context, field_name));
	};
	if is_none_expression(expression) {
		return Ok(None);
	}
	let Expr::Call(call) = expression else {
		return Err(strict_payload_error(context, field_name));
	};
	let Expr::Path(function) = &*call.func else {
		return Err(strict_payload_error(context, field_name));
	};
	if !function.path.is_ident("Some") || call.args.len() != 1 {
		return Err(strict_payload_error(context, field_name));
	}
	parse_alter_table_options_expr_strict(&call.args[0])
		.ok_or_else(|| strict_payload_error(context, field_name))
		.map(Some)
}

fn parse_alter_table_options_expr_strict(expr: &Expr) -> Option<super::AlterTableOptions> {
	use super::{AlterTableOptions, MySqlAlgorithm, MySqlLock};

	if let Expr::Call(call) = expr
		&& let Expr::Path(function) = &*call.func
		&& function
			.path
			.segments
			.last()
			.is_some_and(|segment| segment.ident == "new")
		&& call.args.is_empty()
	{
		return Some(AlterTableOptions::new());
	}
	if let Expr::MethodCall(call) = expr {
		let options = parse_alter_table_options_expr_strict(&call.receiver)?;
		let variant = call.args.first().and_then(extract_path_variant)?;
		return match call.method.to_string().as_str() {
			"with_algorithm" if call.args.len() == 1 => match variant.as_str() {
				"Instant" => Some(options.with_algorithm(MySqlAlgorithm::Instant)),
				"Inplace" => Some(options.with_algorithm(MySqlAlgorithm::Inplace)),
				"Copy" => Some(options.with_algorithm(MySqlAlgorithm::Copy)),
				"Default" => Some(options.with_algorithm(MySqlAlgorithm::Default)),
				_ => None,
			},
			"with_lock" if call.args.len() == 1 => match variant.as_str() {
				"None" => Some(options.with_lock(MySqlLock::None)),
				"Shared" => Some(options.with_lock(MySqlLock::Shared)),
				"Exclusive" => Some(options.with_lock(MySqlLock::Exclusive)),
				"Default" => Some(options.with_lock(MySqlLock::Default)),
				_ => None,
			},
			_ => None,
		};
	}
	let Expr::Struct(options) = expr else {
		return None;
	};
	if options
		.path
		.segments
		.last()
		.is_none_or(|segment| segment.ident != "AlterTableOptions")
		|| validate_exact_named_fields(&options.fields, &["algorithm", "lock"], "mysql_options")
			.is_err()
	{
		return None;
	}

	let algorithm = match parse_optional_path_variant_strict(&options.fields, "algorithm")? {
		Some(variant) => Some(match variant.as_str() {
			"Instant" => MySqlAlgorithm::Instant,
			"Inplace" => MySqlAlgorithm::Inplace,
			"Copy" => MySqlAlgorithm::Copy,
			"Default" => MySqlAlgorithm::Default,
			_ => return None,
		}),
		None => None,
	};
	let lock = match parse_optional_path_variant_strict(&options.fields, "lock")? {
		Some(variant) => Some(match variant.as_str() {
			"None" => MySqlLock::None,
			"Shared" => MySqlLock::Shared,
			"Exclusive" => MySqlLock::Exclusive,
			"Default" => MySqlLock::Default,
			_ => return None,
		}),
		None => None,
	};
	Some(AlterTableOptions { algorithm, lock })
}

fn parse_optional_path_variant_strict(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
) -> Option<Option<String>> {
	let expression = strict_field_expression(fields, field_name)?;
	if is_none_expression(expression) {
		return Some(None);
	}
	let Expr::Call(call) = expression else {
		return None;
	};
	let Expr::Path(some) = &*call.func else {
		return None;
	};
	if !some.path.is_ident("Some") || call.args.len() != 1 {
		return None;
	}
	Some(Some(extract_path_variant(&call.args[0])?))
}

fn parse_vec_expressions(expr: &Expr, field_name: &str) -> Result<Vec<Expr>> {
	match expr {
		Expr::Macro(expr_macro) if expr_macro.mac.path.is_ident("vec") => {
			let tokens = &expr_macro.mac.tokens;
			let parsed =
				syn::parse2::<syn::ExprArray>(quote::quote! { [#tokens] }).map_err(|_| {
					MigrationError::InvalidMigration(format!(
						"Malformed migration '{}' metadata",
						field_name
					))
				})?;
			let elements: Vec<Expr> = parsed.elems.into_iter().collect();
			if elements.iter().any(format2::expr_has_outer_attrs) {
				return Err(MigrationError::InvalidMigration(format!(
					"Migration '{}' metadata contains attributed elements; conditional entries are unsupported",
					field_name
				)));
			}
			Ok(elements)
		}
		Expr::Array(array) => {
			let elements: Vec<Expr> = array.elems.iter().cloned().collect();
			if elements.iter().any(format2::expr_has_outer_attrs) {
				return Err(MigrationError::InvalidMigration(format!(
					"Migration '{}' metadata contains attributed elements; conditional entries are unsupported",
					field_name
				)));
			}
			Ok(elements)
		}
		Expr::Call(call) => {
			let Expr::Path(func_path) = &*call.func else {
				return Err(MigrationError::InvalidMigration(format!(
					"Malformed migration '{}' metadata",
					field_name
				)));
			};
			if call.args.is_empty()
				&& !func_path.path.segments.is_empty()
				&& func_path
					.path
					.segments
					.last()
					.is_some_and(|segment| segment.ident == "new")
				&& func_path
					.path
					.segments
					.iter()
					.any(|segment| segment.ident == "Vec")
			{
				Ok(Vec::new())
			} else {
				Err(MigrationError::InvalidMigration(format!(
					"Malformed migration '{}' metadata",
					field_name
				)))
			}
		}
		_ => Err(MigrationError::InvalidMigration(format!(
			"Malformed migration '{}' metadata",
			field_name
		))),
	}
}

/// Parse a single Operation from an expression
fn parse_single_operation(expr: &Expr) -> Option<super::Operation> {
	// Handle Operation::CreateTable { ... }
	if let Expr::Struct(expr_struct) = expr {
		// Extract the variant name
		let variant_name = expr_struct.path.segments.last()?.ident.to_string();

		match variant_name.as_str() {
			"DropExtension" => {
				return Some(super::Operation::DropExtension {
					name: extract_string_field(&expr_struct.fields, "name")?,
					if_exists: extract_bool_field(&expr_struct.fields, "if_exists").unwrap_or(true),
					cascade: extract_bool_field(&expr_struct.fields, "cascade").unwrap_or(false),
				});
			}
			"CreateExtension" => {
				let name = extract_string_field(&expr_struct.fields, "name")?;
				let if_not_exists =
					extract_bool_field(&expr_struct.fields, "if_not_exists").unwrap_or(true);
				let schema = extract_optional_str_field(&expr_struct.fields, "schema");
				return Some(super::Operation::CreateExtension {
					name,
					if_not_exists,
					schema,
				});
			}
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
				let mysql_options =
					extract_alter_table_options_field(&expr_struct.fields, "mysql_options");
				return Some(super::Operation::AddColumn {
					table,
					column,
					mysql_options,
				});
			}
			"DropColumn" => {
				let table = extract_string_field(&expr_struct.fields, "table")?;
				let column = extract_string_field(&expr_struct.fields, "column")?;
				let old_definition =
					extract_optional_column_definition_field(&expr_struct.fields, "old_definition");
				return Some(super::Operation::DropColumn {
					table,
					column,
					old_definition,
				});
			}
			"AlterColumn" => {
				let table = extract_string_field(&expr_struct.fields, "table")?;
				let column = extract_string_field(&expr_struct.fields, "column")?;
				let new_definition =
					extract_column_definition_field(&expr_struct.fields, "new_definition")?;
				let old_definition =
					extract_optional_column_definition_field(&expr_struct.fields, "old_definition");
				let mysql_options =
					extract_alter_table_options_field(&expr_struct.fields, "mysql_options");
				return Some(super::Operation::AlterColumn {
					table,
					column,
					new_definition,
					old_definition,
					mysql_options,
				});
			}
			"RenameTable" => {
				let old_name = extract_string_field(&expr_struct.fields, "old_name")?;
				let new_name = extract_string_field(&expr_struct.fields, "new_name")?;
				return Some(super::Operation::RenameTable { old_name, new_name });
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
			"CreateIndex" | "CreateNamedIndex" | "CreateIndexRepair" | "RestoreIndexOnRollback" => {
				let table = extract_string_field(&expr_struct.fields, "table")?;
				let name = if variant_name == "CreateNamedIndex" {
					Some(extract_string_field(&expr_struct.fields, "name")?)
				} else {
					extract_optional_str_field(&expr_struct.fields, "name")
				};
				let columns = extract_string_vec_field(&expr_struct.fields, "columns");
				let unique = extract_bool_field(&expr_struct.fields, "unique").unwrap_or(false);
				let index_type = extract_index_type_field(&expr_struct.fields, "index_type");
				let where_clause = extract_optional_str_field(&expr_struct.fields, "where_clause");
				let concurrently =
					extract_bool_field(&expr_struct.fields, "concurrently").unwrap_or(false);
				let expressions =
					extract_optional_string_vec_field(&expr_struct.fields, "expressions");
				let mysql_options =
					extract_alter_table_options_field(&expr_struct.fields, "mysql_options");
				let operator_class =
					extract_optional_str_field(&expr_struct.fields, "operator_class");

				return Some(match variant_name.as_str() {
					"CreateIndex" => super::Operation::CreateIndex {
						table,
						columns,
						unique,
						index_type,
						where_clause,
						concurrently,
						expressions,
						mysql_options,
						operator_class,
					},
					"CreateNamedIndex" => super::Operation::CreateNamedIndex {
						table,
						name: name?,
						columns,
						unique,
						index_type,
						where_clause,
						concurrently,
						expressions,
						mysql_options,
						operator_class,
					},
					"CreateIndexRepair" => super::Operation::CreateIndexRepair {
						table,
						name,
						columns,
						unique,
						index_type,
						where_clause,
						concurrently,
						expressions,
						mysql_options,
						operator_class,
					},
					_ => super::Operation::RestoreIndexOnRollback {
						table,
						name,
						columns,
						unique,
						index_type,
						where_clause,
						concurrently,
						expressions,
						mysql_options,
						operator_class,
					},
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
				let expressions =
					extract_optional_string_vec_field(&expr_struct.fields, "expressions");
				let mysql_options =
					extract_alter_table_options_field(&expr_struct.fields, "mysql_options");
				let operator_class =
					extract_optional_str_field(&expr_struct.fields, "operator_class");
				return Some(super::Operation::DropNamedIndex {
					table,
					name,
					columns,
					unique,
					index_type,
					where_clause,
					concurrently,
					expressions,
					mysql_options,
					operator_class,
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
			"AddConstraintDefinition" => {
				let table = extract_string_field(&expr_struct.fields, "table")?;
				let constraint = expr_struct.fields.iter().find_map(|field| {
					matches!(&field.member, syn::Member::Named(ident) if ident == "constraint")
						.then(|| parse_single_constraint(&field.expr))
						.flatten()
				})?;
				return Some(super::Operation::AddConstraintDefinition { table, constraint });
			}
			"AddConstraintRepair" => {
				let table = extract_string_field(&expr_struct.fields, "table")?;
				let constraint_sql = extract_string_field(&expr_struct.fields, "constraint_sql")?;
				return Some(super::Operation::AddConstraintRepair {
					table,
					constraint_sql,
				});
			}
			"RestoreConstraintOnRollback" => {
				let table = extract_string_field(&expr_struct.fields, "table")?;
				let constraint_sql = extract_string_field(&expr_struct.fields, "constraint_sql")?;
				return Some(super::Operation::RestoreConstraintOnRollback {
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
			"DropConstraintDefinition" => {
				let table = extract_string_field(&expr_struct.fields, "table")?;
				let constraint = expr_struct
					.fields
					.iter()
					.find(|field| field.member.to_token_stream().to_string() == "constraint")
					.and_then(|field| parse_single_constraint(&field.expr))?;
				return Some(super::Operation::DropConstraintDefinition { table, constraint });
			}
			"RunSQL" => {
				// Use extract_string_field to handle both literal and .to_string() patterns (#1336)
				let sql = extract_string_field(&expr_struct.fields, "sql")?;
				let reverse_sql = extract_optional_str_field(&expr_struct.fields, "reverse_sql");
				return Some(super::Operation::RunSQL { sql, reverse_sql });
			}
			"MoveModel" => {
				let model_name = extract_string_field(&expr_struct.fields, "model_name")?;
				let from_app = extract_string_field(&expr_struct.fields, "from_app")?;
				let to_app = extract_string_field(&expr_struct.fields, "to_app")?;
				let rename_table = extract_bool_field(&expr_struct.fields, "rename_table")?;
				let old_table_name =
					extract_optional_str_field(&expr_struct.fields, "old_table_name");
				let new_table_name =
					extract_optional_str_field(&expr_struct.fields, "new_table_name");
				return Some(super::Operation::MoveModel {
					model_name,
					from_app,
					to_app,
					rename_table,
					old_table_name,
					new_table_name,
				});
			}
			"SetAutoIncrementValue" => {
				let table = extract_string_field(&expr_struct.fields, "table")?;
				let column = extract_string_field(&expr_struct.fields, "column")?;
				let value = expr_struct.fields.iter().find_map(|field| {
					matches!(&field.member, syn::Member::Named(ident) if ident == "value")
						.then(|| parse_i64_expression(&field.expr))
						.flatten()
				})?;
				return Some(super::Operation::SetAutoIncrementValue {
					table,
					column,
					value,
				});
			}
			"CreateCompositePrimaryKey" => {
				let table = extract_string_field(&expr_struct.fields, "table")?;
				let columns = extract_string_vec_field(&expr_struct.fields, "columns");
				let constraint_name =
					extract_optional_str_field(&expr_struct.fields, "constraint_name");
				return Some(super::Operation::CreateCompositePrimaryKey {
					table,
					columns,
					constraint_name,
				});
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

	if !matches!(expr, Expr::Struct(_)) {
		return format2::parse_operation(expr, 0, "", "", &mut None).ok();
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

fn extract_optional_expr_tokens_field(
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
				&& expr_call.args.len() == 1
			{
				let expr = unwrap_box_new_expr(&expr_call.args[0]).unwrap_or(&expr_call.args[0]);
				return Some(expr.to_token_stream().to_string());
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

fn extract_optional_string_vec_field(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
) -> Option<Vec<String>> {
	fields.iter().find_map(|field| {
		let syn::Member::Named(ident) = &field.member else {
			return None;
		};
		if ident != field_name {
			return None;
		}
		let Expr::Call(call) = &field.expr else {
			return None;
		};
		let Expr::Path(path) = &*call.func else {
			return None;
		};
		path.path
			.is_ident("Some")
			.then(|| call.args.first().map(extract_string_vec))
			.flatten()
	})
}

fn extract_alter_table_options_field(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
) -> Option<super::AlterTableOptions> {
	fields.iter().find_map(|field| {
		let syn::Member::Named(ident) = &field.member else {
			return None;
		};
		if ident != field_name {
			return None;
		}
		let Expr::Call(call) = &field.expr else {
			return None;
		};
		let Expr::Path(path) = &*call.func else {
			return None;
		};
		if !path.path.is_ident("Some") {
			return None;
		}
		parse_alter_table_options_expr(call.args.first()?)
	})
}

fn parse_alter_table_options_expr(expr: &Expr) -> Option<super::AlterTableOptions> {
	use super::{AlterTableOptions, MySqlAlgorithm, MySqlLock};

	if let Expr::Call(call) = expr
		&& let Expr::Path(function) = &*call.func
		&& function
			.path
			.segments
			.last()
			.is_some_and(|segment| segment.ident == "new")
		&& call.args.is_empty()
	{
		return Some(AlterTableOptions::new());
	}
	if let Expr::MethodCall(call) = expr {
		let options = parse_alter_table_options_expr(&call.receiver)?;
		let variant = call.args.first().and_then(extract_path_variant)?;
		return match call.method.to_string().as_str() {
			"with_algorithm" if call.args.len() == 1 => match variant.as_str() {
				"Instant" => Some(options.with_algorithm(MySqlAlgorithm::Instant)),
				"Inplace" => Some(options.with_algorithm(MySqlAlgorithm::Inplace)),
				"Copy" => Some(options.with_algorithm(MySqlAlgorithm::Copy)),
				"Default" => Some(options.with_algorithm(MySqlAlgorithm::Default)),
				_ => None,
			},
			"with_lock" if call.args.len() == 1 => match variant.as_str() {
				"None" => Some(options.with_lock(MySqlLock::None)),
				"Shared" => Some(options.with_lock(MySqlLock::Shared)),
				"Exclusive" => Some(options.with_lock(MySqlLock::Exclusive)),
				"Default" => Some(options.with_lock(MySqlLock::Default)),
				_ => None,
			},
			_ => None,
		};
	}
	let Expr::Struct(options) = expr else {
		return None;
	};

	let algorithm =
		extract_optional_path_variant_field(&options.fields, "algorithm").and_then(|variant| {
			match variant.as_str() {
				"Instant" => Some(MySqlAlgorithm::Instant),
				"Inplace" => Some(MySqlAlgorithm::Inplace),
				"Copy" => Some(MySqlAlgorithm::Copy),
				"Default" => Some(MySqlAlgorithm::Default),
				_ => None,
			}
		});
	let lock = extract_optional_path_variant_field(&options.fields, "lock").and_then(|variant| {
		match variant.as_str() {
			"None" => Some(MySqlLock::None),
			"Shared" => Some(MySqlLock::Shared),
			"Exclusive" => Some(MySqlLock::Exclusive),
			"Default" => Some(MySqlLock::Default),
			_ => None,
		}
	});
	Some(AlterTableOptions { algorithm, lock })
}

fn extract_path_variant(expr: &Expr) -> Option<String> {
	let Expr::Path(path) = expr else {
		return None;
	};
	path.path
		.segments
		.last()
		.map(|segment| segment.ident.to_string())
}

fn extract_optional_path_variant_field(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
) -> Option<String> {
	fields.iter().find_map(|field| {
		let syn::Member::Named(ident) = &field.member else {
			return None;
		};
		if ident != field_name {
			return None;
		}
		let Expr::Call(call) = &field.expr else {
			return None;
		};
		let Expr::Path(some) = &*call.func else {
			return None;
		};
		if !some.path.is_ident("Some") {
			return None;
		}
		let Expr::Path(variant) = call.args.first()? else {
			return None;
		};
		Some(variant.path.segments.last()?.ident.to_string())
	})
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
			{
				match &expr_call.args[0] {
					Expr::Path(variant_path) => {
						let variant = variant_path.path.segments.last()?.ident.to_string();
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
					Expr::Struct(variant) => {
						let variant_name = variant.path.segments.last()?.ident.to_string();
						return match variant_name.as_str() {
							#[cfg(feature = "pgvector")]
							"Hnsw" => Some(IndexType::Hnsw {
								m: extract_optional_integer_field(&variant.fields, "m")
									.and_then(|value| u16::try_from(value).ok()),
								ef_construction: extract_optional_integer_field(
									&variant.fields,
									"ef_construction",
								)
								.and_then(|value| u16::try_from(value).ok()),
							}),
							#[cfg(feature = "pgvector")]
							"Ivfflat" => Some(IndexType::Ivfflat {
								lists: extract_optional_integer_field(&variant.fields, "lists")
									.and_then(|value| u32::try_from(value).ok()),
							}),
							_ => None,
						};
					}
					_ => {}
				}
			}
		}
	}
	None
}

#[cfg(feature = "pgvector")]
fn extract_optional_integer_field(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
) -> Option<u64> {
	fields.iter().find_map(|field| {
		let syn::Member::Named(ident) = &field.member else {
			return None;
		};
		if ident != field_name {
			return None;
		}
		let Expr::Call(call) = &field.expr else {
			return None;
		};
		let Expr::Path(path) = &*call.func else {
			return None;
		};
		if !path.path.is_ident("Some") {
			return None;
		}
		let Expr::Lit(value) = call.args.first()? else {
			return None;
		};
		let syn::Lit::Int(value) = &value.lit else {
			return None;
		};
		value.base10_parse().ok()
	})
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
				let deferrable = extract_deferrable_option_field(&expr_struct.fields, "deferrable");

				return Some(super::Constraint::ForeignKey {
					name,
					columns,
					referenced_table,
					referenced_columns,
					on_delete,
					on_update,
					deferrable,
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
			"EnumDomain" => {
				let name = extract_string_field(&expr_struct.fields, "name")?;
				let column = extract_string_field(&expr_struct.fields, "column")?;
				let domain = expr_struct.fields.iter().find_map(|field| {
					matches!(&field.member, syn::Member::Named(ident) if ident == "domain")
						.then(|| parse_field_domain(&field.expr))
						.flatten()
				})?;

				return Some(super::Constraint::EnumDomain {
					name,
					column,
					domain,
				});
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
				let deferrable = extract_deferrable_option_field(&expr_struct.fields, "deferrable");

				return Some(super::Constraint::OneToOne {
					name,
					column,
					referenced_table,
					referenced_column,
					on_delete,
					on_update,
					deferrable,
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

fn extract_deferrable_option_field(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
) -> Option<super::DeferrableOption> {
	let field = fields
		.iter()
		.find(|field| matches!(&field.member, syn::Member::Named(ident) if ident == field_name))?;
	let Expr::Call(call) = &field.expr else {
		return None;
	};
	let Expr::Path(function) = &*call.func else {
		return None;
	};
	if !function.path.is_ident("Some") || call.args.len() != 1 {
		return None;
	}
	let Expr::Path(value) = &call.args[0] else {
		return None;
	};
	match value.path.segments.last()?.ident.to_string().as_str() {
		"Immediate" => Some(super::DeferrableOption::Immediate),
		"Deferred" => Some(super::DeferrableOption::Deferred),
		_ => None,
	}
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

/// Extract an `Option<ColumnDefinition>` field.
fn extract_optional_column_definition_field(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
) -> Option<super::ColumnDefinition> {
	for field in fields {
		if let syn::Member::Named(ident) = &field.member
			&& ident == field_name
		{
			return parse_optional_column_definition(&field.expr);
		}
	}
	None
}

fn parse_optional_column_definition(expr: &Expr) -> Option<super::ColumnDefinition> {
	if let Expr::Path(expr_path) = expr
		&& expr_path.path.is_ident("None")
	{
		return None;
	}

	if let Expr::Call(expr_call) = expr
		&& let Expr::Path(func_path) = &*expr_call.func
		&& func_path.path.is_ident("Some")
	{
		return parse_column_definition(expr_call.args.first()?);
	}

	parse_column_definition(expr)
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
	if let Ok(column) = parse_column_definition_builder_strict(expr, "ColumnDefinition") {
		return Some(column);
	}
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
		let generated = extract_generated_column_field(&expr_struct.fields);
		let domain = extract_field_domain(&expr_struct.fields);

		return Some(super::ColumnDefinition {
			name,
			type_definition,
			not_null,
			unique,
			primary_key,
			auto_increment,
			default,
			generated,
			domain,
			identity: None,
			sequence_default: None,
		});
	}

	None
}

fn parse_column_definition_strict(expr: &Expr, context: &str) -> Result<super::ColumnDefinition> {
	if !matches!(expr, Expr::Struct(_)) {
		return parse_column_definition_builder_strict(expr, context);
	}
	let Expr::Struct(column) = expr else {
		unreachable!("struct expression checked above");
	};
	if column
		.path
		.segments
		.last()
		.is_none_or(|segment| segment.ident != "ColumnDefinition")
	{
		return Err(MigrationError::InvalidMigration(format!(
			"{context} is unsupported or malformed"
		)));
	}
	validate_exact_named_fields(
		&column.fields,
		&[
			"name",
			"type_definition",
			"not_null",
			"unique",
			"primary_key",
			"auto_increment",
			"default",
			"generated",
			"domain",
		],
		context,
	)?;

	let name = parse_string_field_strict(&column.fields, "name", context)?;
	let type_expression = strict_field_expression(&column.fields, "type_definition")
		.ok_or_else(|| strict_payload_error(context, "type_definition"))?;
	let is_serial_type = is_field_type_path_variant(type_expression, "Serial");
	let type_definition = parse_field_type_strict(type_expression)
		.ok_or_else(|| strict_payload_error(context, "type_definition"))?;
	let not_null = parse_bool_field_strict(&column.fields, "not_null", context)?;
	let unique = parse_bool_field_strict(&column.fields, "unique", context)?;
	let primary_key = parse_bool_field_strict(&column.fields, "primary_key", context)?;
	let auto_increment =
		parse_bool_field_strict(&column.fields, "auto_increment", context)? || is_serial_type;
	let default = parse_optional_string_field_strict(&column.fields, "default", context)?;
	let generated = parse_optional_generated_field_strict(&column.fields, "generated", context)?;
	let domain = parse_optional_domain_field_strict(&column.fields, "domain", context)?;

	Ok(super::ColumnDefinition {
		name,
		type_definition,
		not_null,
		unique,
		primary_key,
		auto_increment,
		default,
		generated,
		domain,
		identity: None,
		sequence_default: None,
	})
}

fn parse_column_definition_builder_strict(
	expr: &Expr,
	context: &str,
) -> Result<super::ColumnDefinition> {
	match expr {
		Expr::Call(call)
			if call_path_is(&call.func, "ColumnDefinition", "new") && call.args.len() == 2 =>
		{
			let name = extract_string_expr(&call.args[0])
				.ok_or_else(|| strict_payload_error(context, "name"))?;
			let type_definition = parse_field_type_strict(&call.args[1])
				.ok_or_else(|| strict_payload_error(context, "type_definition"))?;
			Ok(super::ColumnDefinition::new(name, type_definition))
		}
		Expr::MethodCall(call) => {
			let mut column = parse_column_definition_builder_strict(&call.receiver, context)?;
			let argument = call
				.args
				.first()
				.ok_or_else(|| strict_payload_error(context, &call.method.to_string()))?;
			if call.args.len() != 1 {
				return Err(strict_payload_error(context, &call.method.to_string()));
			}
			match call.method.to_string().as_str() {
				"with_identity" => {
					column.identity = sequences::parse(argument, &format!("{context}.identity"))?;
				}
				"with_sequence_default" => {
					column.sequence_default =
						sequences::parse(argument, &format!("{context}.sequence_default"))?;
				}

				"with_not_null" => {
					column.not_null = parse_bool_expression(argument)
						.ok_or_else(|| strict_payload_error(context, "not_null"))?
				}
				"with_unique" => {
					column.unique = parse_bool_expression(argument)
						.ok_or_else(|| strict_payload_error(context, "unique"))?
				}
				"with_primary_key" => {
					column.primary_key = parse_bool_expression(argument)
						.ok_or_else(|| strict_payload_error(context, "primary_key"))?
				}
				"with_auto_increment" => {
					column.auto_increment = parse_bool_expression(argument)
						.ok_or_else(|| strict_payload_error(context, "auto_increment"))?
				}
				"with_default" => {
					column.default = extract_string_expr(argument)
						.map(Some)
						.or_else(|| parse_optional_string_strict(argument))
						.ok_or_else(|| strict_payload_error(context, "default"))?;
				}
				"with_generated" => {
					column.generated = if is_none_expression(argument)
						|| matches!(
							argument,
							Expr::Call(call)
								if matches!(&*call.func, Expr::Path(some) if some.path.is_ident("Some"))
						) {
						parse_optional_generated_expression_strict(
							argument,
							&format!("{context}.generated"),
						)?
					} else {
						Some(parse_generated_column_definition_strict(
							argument,
							&format!("{context}.generated"),
						)?)
					};
				}
				"with_domain_option" => {
					column.domain = parse_optional_domain_expression_strict(
						argument,
						&format!("{context}.domain"),
					)?;
				}
				"with_domain" => {
					column.domain = Some(parse_field_domain_strict(
						argument,
						&format!("{context}.domain"),
					)?);
				}
				method => return Err(strict_payload_error(context, method)),
			}
			Ok(column)
		}
		_ => Err(MigrationError::InvalidMigration(format!(
			"{context} is unsupported or malformed"
		))),
	}
}

fn parse_bool_field_strict(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
	context: &str,
) -> Result<bool> {
	let expression = strict_field_expression(fields, field_name)
		.ok_or_else(|| strict_payload_error(context, field_name))?;
	let Expr::Lit(syn::ExprLit {
		lit: syn::Lit::Bool(value),
		..
	}) = expression
	else {
		return Err(strict_payload_error(context, field_name));
	};
	Ok(value.value)
}

fn parse_i64_field_strict(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
	context: &str,
) -> Result<i64> {
	let expression = strict_field_expression(fields, field_name)
		.ok_or_else(|| strict_payload_error(context, field_name))?;
	parse_i64_expression(expression).ok_or_else(|| strict_payload_error(context, field_name))
}

fn parse_i64_expression(expression: &Expr) -> Option<i64> {
	match expression {
		Expr::Lit(syn::ExprLit {
			lit: syn::Lit::Int(value),
			..
		}) => value.base10_parse().ok(),
		Expr::Unary(unary) if matches!(unary.op, syn::UnOp::Neg(_)) => {
			let Expr::Lit(syn::ExprLit {
				lit: syn::Lit::Int(value),
				..
			}) = &*unary.expr
			else {
				return None;
			};
			i64::try_from(value.base10_parse::<i128>().ok()?.checked_neg()?).ok()
		}
		_ => None,
	}
}

fn parse_optional_string_field_strict(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
	context: &str,
) -> Result<Option<String>> {
	let expression = strict_field_expression(fields, field_name)
		.ok_or_else(|| strict_payload_error(context, field_name))?;
	parse_optional_string_strict(expression)
		.ok_or_else(|| strict_payload_error(context, field_name))
}

fn parse_optional_string_strict(expr: &Expr) -> Option<Option<String>> {
	if is_none_expression(expr) {
		return Some(None);
	}
	let Expr::Call(call) = expr else {
		return None;
	};
	let Expr::Path(some) = &*call.func else {
		return None;
	};
	if !some.path.is_ident("Some") || call.args.len() != 1 {
		return None;
	}
	Some(Some(extract_string_expr(&call.args[0])?))
}

fn parse_optional_generated_field_strict(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
	context: &str,
) -> Result<Option<super::GeneratedColumnDefinition>> {
	let expression = strict_field_expression(fields, field_name)
		.ok_or_else(|| strict_payload_error(context, field_name))?;
	parse_optional_generated_expression_strict(expression, &format!("{context}.{field_name}"))
}

fn parse_optional_generated_expression_strict(
	expression: &Expr,
	context: &str,
) -> Result<Option<super::GeneratedColumnDefinition>> {
	if is_none_expression(expression) {
		return Ok(None);
	}
	let Expr::Call(call) = expression else {
		return Err(MigrationError::InvalidMigration(format!(
			"{context} is unsupported or malformed"
		)));
	};
	let Expr::Path(some) = &*call.func else {
		return Err(MigrationError::InvalidMigration(format!(
			"{context} is unsupported or malformed"
		)));
	};
	if !some.path.is_ident("Some") || call.args.len() != 1 {
		return Err(MigrationError::InvalidMigration(format!(
			"{context} is unsupported or malformed"
		)));
	}
	parse_generated_column_definition_strict(&call.args[0], context).map(Some)
}

fn parse_optional_domain_field_strict(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
	context: &str,
) -> Result<Option<crate::field_domain::FieldDomain>> {
	let expression = strict_field_expression(fields, field_name)
		.ok_or_else(|| strict_payload_error(context, field_name))?;
	parse_optional_domain_expression_strict(expression, &format!("{context}.{field_name}"))
}

fn parse_optional_domain_expression_strict(
	expression: &Expr,
	context: &str,
) -> Result<Option<crate::field_domain::FieldDomain>> {
	if is_none_expression(expression) {
		return Ok(None);
	}
	let Expr::Call(call) = expression else {
		return Err(strict_payload_error(context, "domain"));
	};
	let Expr::Path(some) = &*call.func else {
		return Err(strict_payload_error(context, "domain"));
	};
	if !some.path.is_ident("Some") || call.args.len() != 1 {
		return Err(strict_payload_error(context, "domain"));
	}
	parse_field_domain_strict(&call.args[0], &format!("{context}.domain")).map(Some)
}

fn parse_string_vector_strict(expr: &Expr, context: &str) -> Result<Vec<String>> {
	parse_vec_expressions(expr, context)
		.map_err(|_| {
			MigrationError::InvalidMigration(format!("{context} is unsupported or malformed"))
		})?
		.iter()
		.enumerate()
		.map(|(index, expression)| {
			extract_string_expr(expression).ok_or_else(|| {
				MigrationError::InvalidMigration(format!(
					"{context}[{index}] is unsupported or malformed"
				))
			})
		})
		.collect()
}

fn parse_string_vector_field_strict(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
	context: &str,
) -> Result<Vec<String>> {
	let expression = strict_field_expression(fields, field_name)
		.ok_or_else(|| strict_payload_error(context, field_name))?;
	parse_string_vector_strict(expression, &format!("{context}.{field_name}"))
}

fn parse_string_matrix_field_strict(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
	context: &str,
) -> Result<Vec<Vec<String>>> {
	let expression = strict_field_expression(fields, field_name)
		.ok_or_else(|| strict_payload_error(context, field_name))?;
	let nested = parse_vec_expressions(expression, &format!("{context}.{field_name}"))
		.map_err(|_| strict_payload_error(context, field_name))?;
	nested
		.iter()
		.enumerate()
		.map(|(index, expression)| {
			parse_string_vector_strict(expression, &format!("{context}.{field_name}[{index}]"))
		})
		.collect()
}

fn parse_string_map_field_strict(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
	context: &str,
) -> Result<std::collections::HashMap<String, String>> {
	let expression = strict_field_expression(fields, field_name)
		.ok_or_else(|| strict_payload_error(context, field_name))?;
	let Expr::Block(block) = expression else {
		return Err(strict_payload_error(context, field_name));
	};
	if let [syn::Stmt::Expr(expression, None)] = block.block.stmts.as_slice()
		&& is_empty_string_map_constructor(expression)
	{
		return Ok(std::collections::HashMap::new());
	}

	let mut options = std::collections::HashMap::new();
	let mut map_name = None;
	for (index, statement) in block.block.stmts.iter().enumerate() {
		match statement {
			syn::Stmt::Local(local) if map_name.is_none() => {
				let syn::Pat::Ident(binding) = &local.pat else {
					return Err(strict_payload_error(context, field_name));
				};
				let Some(initializer) = &local.init else {
					return Err(strict_payload_error(context, field_name));
				};
				if binding.mutability.is_none()
					|| !is_empty_string_map_constructor(&initializer.expr)
				{
					return Err(strict_payload_error(context, field_name));
				}
				map_name = Some(binding.ident.to_string());
			}
			syn::Stmt::Expr(Expr::MethodCall(call), Some(_)) => {
				let Some(map_name) = map_name.as_deref() else {
					return Err(strict_payload_error(context, field_name));
				};
				let Expr::Path(receiver) = &*call.receiver else {
					return Err(strict_payload_error(context, field_name));
				};
				if !receiver.path.is_ident(map_name)
					|| call.method != "insert"
					|| call.args.len() != 2
				{
					return Err(strict_payload_error(context, field_name));
				}
				let Some(key) = extract_string_expr(&call.args[0]) else {
					return Err(strict_payload_error(context, field_name));
				};
				let Some(value) = extract_string_expr(&call.args[1]) else {
					return Err(strict_payload_error(context, field_name));
				};
				options.insert(key, value);
			}
			syn::Stmt::Expr(Expr::Path(path), None)
				if index + 1 == block.block.stmts.len()
					&& map_name
						.as_deref()
						.is_some_and(|map_name| path.path.is_ident(map_name)) =>
			{
				return Ok(options);
			}
			_ => return Err(strict_payload_error(context, field_name)),
		}
	}

	Err(strict_payload_error(context, field_name))
}

fn is_empty_string_map_constructor(expr: &Expr) -> bool {
	let Expr::Call(call) = expr else {
		return false;
	};
	let Expr::Path(constructor) = &*call.func else {
		return false;
	};
	if !call.args.is_empty() {
		return false;
	}
	let mut segments = constructor.path.segments.iter().rev();
	matches!(segments.next(), Some(segment) if segment.ident == "new")
		&& matches!(segments.next(), Some(segment) if segment.ident == "HashMap")
}

fn path_ends_with(path: &syn::Path, name: &str) -> bool {
	path.segments
		.last()
		.is_some_and(|segment| segment.ident == name)
}

fn parse_bulk_load_source_field_strict(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
	context: &str,
) -> Result<super::BulkLoadSource> {
	let expression = strict_field_expression(fields, field_name)
		.ok_or_else(|| strict_payload_error(context, field_name))?;
	if let Expr::Path(path) = expression
		&& path_ends_with(&path.path, "Stdin")
	{
		return Ok(super::BulkLoadSource::Stdin);
	}
	let Expr::Call(call) = expression else {
		return Err(strict_payload_error(context, field_name));
	};
	let Expr::Path(path) = &*call.func else {
		return Err(strict_payload_error(context, field_name));
	};
	if call.args.len() != 1 {
		return Err(strict_payload_error(context, field_name));
	}
	let value = extract_string_expr(&call.args[0])
		.ok_or_else(|| strict_payload_error(context, field_name))?;
	if path_ends_with(&path.path, "File") {
		Ok(super::BulkLoadSource::File(value))
	} else if path_ends_with(&path.path, "Program") {
		Ok(super::BulkLoadSource::Program(value))
	} else {
		Err(strict_payload_error(context, field_name))
	}
}

fn parse_bulk_load_format_field_strict(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
	context: &str,
) -> Result<super::BulkLoadFormat> {
	let expression = strict_field_expression(fields, field_name)
		.ok_or_else(|| strict_payload_error(context, field_name))?;
	let Expr::Path(path) = expression else {
		return Err(strict_payload_error(context, field_name));
	};
	if path_ends_with(&path.path, "Text") {
		Ok(super::BulkLoadFormat::Text)
	} else if path_ends_with(&path.path, "Csv") {
		Ok(super::BulkLoadFormat::Csv)
	} else if path_ends_with(&path.path, "Binary") {
		Ok(super::BulkLoadFormat::Binary)
	} else {
		Err(strict_payload_error(context, field_name))
	}
}

fn parse_optional_char_strict(expr: &Expr) -> Option<Option<char>> {
	if is_none_expression(expr) {
		return Some(None);
	}
	let Expr::Call(call) = expr else {
		return None;
	};
	let Expr::Path(path) = &*call.func else {
		return None;
	};
	if !path.path.is_ident("Some") || call.args.len() != 1 {
		return None;
	}
	let Expr::Lit(syn::ExprLit {
		lit: syn::Lit::Char(value),
		..
	}) = &call.args[0]
	else {
		return None;
	};
	Some(Some(value.value()))
}

fn parse_char_expression(expr: &Expr) -> Option<Option<char>> {
	match expr {
		Expr::Lit(syn::ExprLit {
			lit: syn::Lit::Char(value),
			..
		}) => Some(Some(value.value())),
		_ => None,
	}
}

fn parse_optional_char_field_strict(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
	context: &str,
) -> Result<Option<char>> {
	let expression = strict_field_expression(fields, field_name)
		.ok_or_else(|| strict_payload_error(context, field_name))?;
	parse_optional_char_strict(expression).ok_or_else(|| strict_payload_error(context, field_name))
}

fn parse_bulk_load_options_field_strict(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
	context: &str,
) -> Result<super::BulkLoadOptions> {
	let expression = strict_field_expression(fields, field_name)
		.ok_or_else(|| strict_payload_error(context, field_name))?;
	parse_bulk_load_options_expr_strict(expression, context)
}

fn parse_bulk_load_options_expr_strict(
	expression: &Expr,
	context: &str,
) -> Result<super::BulkLoadOptions> {
	if let Expr::Call(call) = expression
		&& call.args.is_empty()
		&& call_path_is(&call.func, "BulkLoadOptions", "new")
	{
		return Ok(super::BulkLoadOptions::new());
	}
	if let Expr::MethodCall(call) = expression {
		let mut options = parse_bulk_load_options_expr_strict(&call.receiver, context)?;
		if call.args.len() != 1 {
			return Err(strict_payload_error(context, &call.method.to_string()));
		}
		let argument = &call.args[0];
		match call.method.to_string().as_str() {
			"with_delimiter" => {
				options.delimiter = parse_char_expression(argument)
					.ok_or_else(|| strict_payload_error(context, "delimiter"))?;
			}
			"with_delimiter_option" => {
				options.delimiter = parse_optional_char_strict(argument)
					.ok_or_else(|| strict_payload_error(context, "delimiter"))?;
			}
			"with_null_string" => {
				options.null_string = Some(
					extract_string_expr(argument)
						.ok_or_else(|| strict_payload_error(context, "null_string"))?,
				);
			}
			"with_null_string_option" => {
				options.null_string = parse_optional_string_strict(argument)
					.ok_or_else(|| strict_payload_error(context, "null_string"))?;
			}
			"with_header" => {
				options.header = parse_bool_expression(argument)
					.ok_or_else(|| strict_payload_error(context, "header"))?;
			}
			"with_columns" => {
				options.columns = Some(parse_string_vector_strict(argument, context)?);
			}
			"with_columns_option" => {
				options.columns =
					parse_optional_string_vector_expression_strict(argument, context)?;
			}
			"with_local" => {
				options.local = parse_bool_expression(argument)
					.ok_or_else(|| strict_payload_error(context, "local"))?;
			}
			"with_quote" => {
				options.quote = parse_char_expression(argument)
					.ok_or_else(|| strict_payload_error(context, "quote"))?;
			}
			"with_quote_option" => {
				options.quote = parse_optional_char_strict(argument)
					.ok_or_else(|| strict_payload_error(context, "quote"))?;
			}
			"with_escape" => {
				options.escape = parse_char_expression(argument)
					.ok_or_else(|| strict_payload_error(context, "escape"))?;
			}
			"with_escape_option" => {
				options.escape = parse_optional_char_strict(argument)
					.ok_or_else(|| strict_payload_error(context, "escape"))?;
			}
			"with_line_terminator" => {
				options.line_terminator = Some(
					extract_string_expr(argument)
						.ok_or_else(|| strict_payload_error(context, "line_terminator"))?,
				);
			}
			"with_line_terminator_option" => {
				options.line_terminator = parse_optional_string_strict(argument)
					.ok_or_else(|| strict_payload_error(context, "line_terminator"))?;
			}
			"with_encoding" => {
				options.encoding = Some(
					extract_string_expr(argument)
						.ok_or_else(|| strict_payload_error(context, "encoding"))?,
				);
			}
			"with_encoding_option" => {
				options.encoding = parse_optional_string_strict(argument)
					.ok_or_else(|| strict_payload_error(context, "encoding"))?;
			}
			method => return Err(strict_payload_error(context, method)),
		}
		return Ok(options);
	}
	let Expr::Struct(options) = expression else {
		return Err(strict_payload_error(context, "options"));
	};
	if !path_ends_with(&options.path, "BulkLoadOptions") {
		return Err(strict_payload_error(context, "options"));
	}
	validate_exact_named_fields(
		&options.fields,
		&[
			"delimiter",
			"null_string",
			"header",
			"columns",
			"local",
			"quote",
			"escape",
			"line_terminator",
			"encoding",
		],
		context,
	)?;
	Ok(super::BulkLoadOptions {
		delimiter: parse_optional_char_field_strict(&options.fields, "delimiter", context)?,
		null_string: parse_optional_string_field_strict(&options.fields, "null_string", context)?,
		header: parse_bool_field_strict(&options.fields, "header", context)?,
		columns: parse_optional_string_vector_field_strict(&options.fields, "columns", context)?,
		local: parse_bool_field_strict(&options.fields, "local", context)?,
		quote: parse_optional_char_field_strict(&options.fields, "quote", context)?,
		escape: parse_optional_char_field_strict(&options.fields, "escape", context)?,
		line_terminator: parse_optional_string_field_strict(
			&options.fields,
			"line_terminator",
			context,
		)?,
		encoding: parse_optional_string_field_strict(&options.fields, "encoding", context)?,
	})
}

fn parse_optional_string_vector_field_strict(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
	context: &str,
) -> Result<Option<Vec<String>>> {
	let expression = strict_field_expression(fields, field_name)
		.ok_or_else(|| strict_payload_error(context, field_name))?;
	if is_none_expression(expression) {
		return Ok(None);
	}
	let Expr::Call(call) = expression else {
		return Err(strict_payload_error(context, field_name));
	};
	let Expr::Path(some) = &*call.func else {
		return Err(strict_payload_error(context, field_name));
	};
	if !some.path.is_ident("Some") || call.args.len() != 1 {
		return Err(strict_payload_error(context, field_name));
	}
	parse_string_vector_strict(&call.args[0], &format!("{context}.{field_name}")).map(Some)
}

fn parse_optional_string_vector_expression_strict(
	expression: &Expr,
	context: &str,
) -> Result<Option<Vec<String>>> {
	if is_none_expression(expression) {
		return Ok(None);
	}
	let Expr::Call(call) = expression else {
		return Err(strict_payload_error(context, "columns"));
	};
	if !matches!(&*call.func, Expr::Path(path) if path.path.is_ident("Some"))
		|| call.args.len() != 1
	{
		return Err(strict_payload_error(context, "columns"));
	}
	parse_string_vector_strict(&call.args[0], &format!("{context}.columns")).map(Some)
}

fn parse_optional_index_type_field_strict(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
	context: &str,
) -> Result<Option<super::IndexType>> {
	let expression = strict_field_expression(fields, field_name)
		.ok_or_else(|| strict_payload_error(context, field_name))?;
	if is_none_expression(expression) {
		return Ok(None);
	}
	let Expr::Call(call) = expression else {
		return Err(strict_payload_error(context, field_name));
	};
	let Expr::Path(some) = &*call.func else {
		return Err(strict_payload_error(context, field_name));
	};
	if !some.path.is_ident("Some") || call.args.len() != 1 {
		return Err(strict_payload_error(context, field_name));
	}
	parse_index_type_strict(&call.args[0])
		.ok_or_else(|| strict_payload_error(context, field_name))
		.map(Some)
}

fn parse_index_type_strict(expr: &Expr) -> Option<super::IndexType> {
	use super::IndexType;

	match expr {
		Expr::Path(path) => match path.path.segments.last()?.ident.to_string().as_str() {
			"BTree" => Some(IndexType::BTree),
			"Hash" => Some(IndexType::Hash),
			"Gin" => Some(IndexType::Gin),
			"Gist" => Some(IndexType::Gist),
			"Brin" => Some(IndexType::Brin),
			"Fulltext" => Some(IndexType::Fulltext),
			"Spatial" => Some(IndexType::Spatial),
			_ => None,
		},
		#[cfg(feature = "pgvector")]
		Expr::Struct(index_type)
			if index_type
				.path
				.segments
				.last()
				.is_some_and(|segment| segment.ident == "Hnsw") =>
		{
			if validate_exact_named_fields(
				&index_type.fields,
				&["m", "ef_construction"],
				"index_type",
			)
			.is_err()
			{
				return None;
			}
			Some(IndexType::Hnsw {
				m: parse_optional_unsigned_integer_field_strict::<u16>(&index_type.fields, "m")?,
				ef_construction: parse_optional_unsigned_integer_field_strict::<u16>(
					&index_type.fields,
					"ef_construction",
				)?,
			})
		}
		#[cfg(feature = "pgvector")]
		Expr::Struct(index_type)
			if index_type
				.path
				.segments
				.last()
				.is_some_and(|segment| segment.ident == "Ivfflat") =>
		{
			if validate_exact_named_fields(&index_type.fields, &["lists"], "index_type").is_err() {
				return None;
			}
			Some(IndexType::Ivfflat {
				lists: parse_optional_unsigned_integer_field_strict::<u32>(
					&index_type.fields,
					"lists",
				)?,
			})
		}
		_ => None,
	}
}

#[cfg(feature = "pgvector")]
fn parse_optional_unsigned_integer_field_strict<T>(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
) -> Option<Option<T>>
where
	T: TryFrom<u64>,
{
	let expression = strict_field_expression(fields, field_name)?;
	if is_none_expression(expression) {
		return Some(None);
	}
	let Expr::Call(call) = expression else {
		return None;
	};
	let Expr::Path(some) = &*call.func else {
		return None;
	};
	if !some.path.is_ident("Some") || call.args.len() != 1 {
		return None;
	}
	let Expr::Lit(syn::ExprLit {
		lit: syn::Lit::Int(value),
		..
	}) = &call.args[0]
	else {
		return None;
	};
	Some(Some(T::try_from(value.base10_parse().ok()?).ok()?))
}

fn parse_foreign_key_action_field_strict(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
	context: &str,
) -> Result<super::ForeignKeyAction> {
	extract_foreign_key_action_field(fields, field_name)
		.ok_or_else(|| strict_payload_error(context, field_name))
}

fn parse_optional_deferrable_field_strict(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
	context: &str,
) -> Result<Option<super::DeferrableOption>> {
	let expression = strict_field_expression(fields, field_name)
		.ok_or_else(|| strict_payload_error(context, field_name))?;
	if is_none_expression(expression) {
		return Ok(None);
	}
	extract_deferrable_option_field(fields, field_name)
		.ok_or_else(|| strict_payload_error(context, field_name))
		.map(Some)
}

fn validate_exact_named_fields(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	expected: &[&str],
	context: &str,
) -> Result<()> {
	let mut seen = Vec::with_capacity(fields.len());
	for field in fields {
		let syn::Member::Named(name) = &field.member else {
			return Err(MigrationError::InvalidMigration(format!(
				"{context} is unsupported or malformed"
			)));
		};
		if !expected.iter().any(|expected| name == expected) {
			return Err(MigrationError::InvalidMigration(format!(
				"{context}.{name} is unsupported or malformed"
			)));
		}
		if seen.contains(&name) {
			return Err(MigrationError::InvalidMigration(format!(
				"{context}.{name} is duplicated"
			)));
		}
		seen.push(name);
	}
	Ok(())
}

fn parse_constraint_strict(expr: &Expr, context: &str) -> Result<super::Constraint> {
	let Expr::Struct(constraint) = expr else {
		return Err(MigrationError::InvalidMigration(format!(
			"{context} is unsupported or malformed"
		)));
	};
	let variant = constraint
		.path
		.segments
		.last()
		.map(|segment| segment.ident.to_string())
		.ok_or_else(|| {
			MigrationError::InvalidMigration(format!("{context} is unsupported or malformed"))
		})?;
	let fields = &constraint.fields;

	match variant.as_str() {
		"PrimaryKey" => {
			validate_exact_named_fields(fields, &["name", "columns"], context)?;
			Ok(super::Constraint::PrimaryKey {
				name: parse_string_field_strict(fields, "name", context)?,
				columns: parse_string_vector_field_strict(fields, "columns", context)?,
			})
		}
		"ForeignKey" => {
			validate_exact_named_fields(
				fields,
				&[
					"name",
					"columns",
					"referenced_table",
					"referenced_columns",
					"on_delete",
					"on_update",
					"deferrable",
				],
				context,
			)?;
			Ok(super::Constraint::ForeignKey {
				name: parse_string_field_strict(fields, "name", context)?,
				columns: parse_string_vector_field_strict(fields, "columns", context)?,
				referenced_table: parse_string_field_strict(fields, "referenced_table", context)?,
				referenced_columns: parse_string_vector_field_strict(
					fields,
					"referenced_columns",
					context,
				)?,
				on_delete: parse_foreign_key_action_field_strict(fields, "on_delete", context)?,
				on_update: parse_foreign_key_action_field_strict(fields, "on_update", context)?,
				deferrable: parse_optional_deferrable_field_strict(fields, "deferrable", context)?,
			})
		}
		"Unique" => {
			validate_exact_named_fields(fields, &["name", "columns"], context)?;
			Ok(super::Constraint::Unique {
				name: parse_string_field_strict(fields, "name", context)?,
				columns: parse_string_vector_field_strict(fields, "columns", context)?,
			})
		}
		"Check" => {
			validate_exact_named_fields(fields, &["name", "expression"], context)?;
			Ok(super::Constraint::Check {
				name: parse_string_field_strict(fields, "name", context)?,
				expression: parse_string_field_strict(fields, "expression", context)?,
			})
		}
		"EnumDomain" => {
			validate_exact_named_fields(fields, &["name", "column", "domain"], context)?;
			let domain_expression = strict_field_expression(fields, "domain")
				.ok_or_else(|| strict_payload_error(context, "domain"))?;
			let domain =
				parse_field_domain_strict(domain_expression, &format!("{context}.domain"))?;
			Ok(super::Constraint::EnumDomain {
				name: parse_string_field_strict(fields, "name", context)?,
				column: parse_string_field_strict(fields, "column", context)?,
				domain,
			})
		}
		"OneToOne" => {
			validate_exact_named_fields(
				fields,
				&[
					"name",
					"column",
					"referenced_table",
					"referenced_column",
					"on_delete",
					"on_update",
					"deferrable",
				],
				context,
			)?;
			Ok(super::Constraint::OneToOne {
				name: parse_string_field_strict(fields, "name", context)?,
				column: parse_string_field_strict(fields, "column", context)?,
				referenced_table: parse_string_field_strict(fields, "referenced_table", context)?,
				referenced_column: parse_string_field_strict(fields, "referenced_column", context)?,
				on_delete: parse_foreign_key_action_field_strict(fields, "on_delete", context)?,
				on_update: parse_foreign_key_action_field_strict(fields, "on_update", context)?,
				deferrable: parse_optional_deferrable_field_strict(fields, "deferrable", context)?,
			})
		}
		"ManyToMany" => {
			validate_exact_named_fields(
				fields,
				&[
					"name",
					"through_table",
					"source_column",
					"target_column",
					"target_table",
				],
				context,
			)?;
			Ok(super::Constraint::ManyToMany {
				name: parse_string_field_strict(fields, "name", context)?,
				through_table: parse_string_field_strict(fields, "through_table", context)?,
				source_column: parse_string_field_strict(fields, "source_column", context)?,
				target_column: parse_string_field_strict(fields, "target_column", context)?,
				target_table: parse_string_field_strict(fields, "target_table", context)?,
			})
		}
		_ => Err(MigrationError::InvalidMigration(format!(
			"{context} is unsupported or malformed"
		))),
	}
}

fn extract_field_domain(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
) -> Option<crate::field_domain::FieldDomain> {
	let expr = fields.iter().find_map(|field| {
		matches!(&field.member, syn::Member::Named(ident) if ident == "domain")
			.then_some(&field.expr)
	})?;
	let Expr::Call(call) = expr else {
		return None;
	};
	let Expr::Path(path) = &*call.func else {
		return None;
	};
	if !path.path.is_ident("Some") || call.args.len() != 1 {
		return None;
	}
	parse_field_domain(&call.args[0])
}

fn parse_field_domain_strict(
	expr: &Expr,
	context: &str,
) -> Result<crate::field_domain::FieldDomain> {
	use crate::field_domain::{FieldDomain, ModelEnumRepr, ModelEnumValue};

	let Expr::Struct(domain) = expr else {
		return Err(MigrationError::InvalidMigration(format!(
			"{context} is unsupported or malformed"
		)));
	};
	if domain
		.path
		.segments
		.last()
		.is_none_or(|segment| segment.ident != "Enum")
	{
		return Err(MigrationError::InvalidMigration(format!(
			"{context} is unsupported or malformed"
		)));
	}
	validate_exact_named_fields(&domain.fields, &["repr", "values"], context)?;

	let repr_expression = strict_field_expression(&domain.fields, "repr")
		.ok_or_else(|| strict_payload_error(context, "repr"))?;
	let repr = match extract_path_variant(repr_expression).as_deref() {
		Some("String") => ModelEnumRepr::String,
		Some("I32") => ModelEnumRepr::I32,
		_ => return Err(strict_payload_error(context, "repr")),
	};
	let values_expression = strict_field_expression(&domain.fields, "values")
		.ok_or_else(|| strict_payload_error(context, "values"))?;
	let values = parse_vec_expressions(values_expression, "values")
		.map_err(|_| strict_payload_error(context, "values"))?
		.iter()
		.enumerate()
		.map(|(index, expression)| {
			let item_context = format!("{context}.values[{index}]");
			let Expr::Call(call) = expression else {
				return Err(MigrationError::InvalidMigration(format!(
					"{item_context} is unsupported or malformed"
				)));
			};
			let Expr::Path(variant) = &*call.func else {
				return Err(MigrationError::InvalidMigration(format!(
					"{item_context} is unsupported or malformed"
				)));
			};
			if call.args.len() != 1 {
				return Err(MigrationError::InvalidMigration(format!(
					"{item_context} is unsupported or malformed"
				)));
			}
			match variant.path.segments.last().map(|segment| &segment.ident) {
				Some(name) if name == "String" => extract_string_expr(&call.args[0])
					.map(ModelEnumValue::String)
					.ok_or_else(|| {
						MigrationError::InvalidMigration(format!(
							"{item_context} is unsupported or malformed"
						))
					}),
				Some(name) if name == "I32" => parse_i32_expr(&call.args[0])
					.map(ModelEnumValue::I32)
					.ok_or_else(|| {
						MigrationError::InvalidMigration(format!(
							"{item_context} is unsupported or malformed"
						))
					}),
				_ => Err(MigrationError::InvalidMigration(format!(
					"{item_context} is unsupported or malformed"
				))),
			}
		})
		.collect::<Result<Vec<_>>>()?;

	Ok(FieldDomain::Enum { repr, values }.canonicalized())
}

fn parse_field_domain(expr: &Expr) -> Option<crate::field_domain::FieldDomain> {
	let Expr::Struct(domain) = expr else {
		return None;
	};
	if domain.path.segments.last()?.ident != "Enum" {
		return None;
	}
	let repr_expr = domain.fields.iter().find_map(|field| {
		matches!(&field.member, syn::Member::Named(ident) if ident == "repr").then_some(&field.expr)
	})?;
	let repr_path = match repr_expr {
		Expr::Path(path) => path.path.segments.last()?.ident.to_string(),
		_ => return None,
	};
	let repr = match repr_path.as_str() {
		"String" => crate::field_domain::ModelEnumRepr::String,
		"I32" => crate::field_domain::ModelEnumRepr::I32,
		_ => return None,
	};
	let values_expr = domain.fields.iter().find_map(|field| {
		matches!(&field.member, syn::Member::Named(ident) if ident == "values")
			.then_some(&field.expr)
	})?;
	let values = parse_model_enum_values(values_expr)?;
	Some(crate::field_domain::FieldDomain::Enum { repr, values }.canonicalized())
}

fn parse_model_enum_values(expr: &Expr) -> Option<Vec<crate::field_domain::ModelEnumValue>> {
	let Expr::Macro(expr_macro) = expr else {
		return None;
	};
	if !expr_macro.mac.path.is_ident("vec") {
		return None;
	}
	let values = expr_macro
		.mac
		.parse_body_with(syn::punctuated::Punctuated::<Expr, syn::Token![,]>::parse_terminated)
		.ok()?;
	values.iter().map(parse_model_enum_value).collect()
}

fn parse_model_enum_value(expr: &Expr) -> Option<crate::field_domain::ModelEnumValue> {
	let Expr::Call(call) = expr else {
		return None;
	};
	let Expr::Path(path) = &*call.func else {
		return None;
	};
	let variant = path.path.segments.last()?.ident.to_string();
	let value = call.args.first()?;
	match variant.as_str() {
		"String" => extract_string_expr(value).map(crate::field_domain::ModelEnumValue::String),
		"I32" => parse_i32_expr(value).map(crate::field_domain::ModelEnumValue::I32),
		_ => None,
	}
}

fn parse_i32_expr(expr: &Expr) -> Option<i32> {
	i32::try_from(parse_signed_integer_expr(expr)?).ok()
}

fn parse_signed_integer_expr(expr: &Expr) -> Option<i128> {
	match expr {
		Expr::Lit(syn::ExprLit {
			lit: syn::Lit::Int(value),
			..
		}) => value.base10_parse().ok(),
		Expr::Unary(unary) if matches!(unary.op, syn::UnOp::Neg(_)) => {
			parse_signed_integer_expr(&unary.expr)?.checked_neg()
		}
		_ => None,
	}
}

fn extract_string_expr(expr: &Expr) -> Option<String> {
	match expr {
		Expr::MethodCall(call)
			if call.args.is_empty()
				&& call
					.turbofish
					.as_ref()
					.is_none_or(|arguments| arguments.args.is_empty())
				&& (call.method == "to_string"
					|| call.method == "into"
					|| call.method == "to_owned") =>
		{
			extract_string_expr(&call.receiver)
		}
		Expr::Lit(syn::ExprLit {
			lit: syn::Lit::Str(value),
			..
		}) => Some(value.value()),
		_ => None,
	}
}

fn extract_generated_column_field(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
) -> Option<super::GeneratedColumnDefinition> {
	for field in fields {
		if let syn::Member::Named(ident) = &field.member
			&& ident == "generated"
		{
			return parse_optional_generated_column_definition(&field.expr);
		}
	}
	None
}

fn parse_optional_generated_column_definition(
	expr: &Expr,
) -> Option<super::GeneratedColumnDefinition> {
	if let Expr::Path(expr_path) = expr
		&& expr_path.path.is_ident("None")
	{
		return None;
	}

	if let Expr::Call(expr_call) = expr
		&& let Expr::Path(func_path) = &*expr_call.func
		&& func_path.path.is_ident("Some")
		&& expr_call.args.len() == 1
	{
		return parse_generated_column_definition(&expr_call.args[0]);
	}

	None
}

fn parse_generated_column_definition(expr: &Expr) -> Option<super::GeneratedColumnDefinition> {
	if let Expr::Struct(expr_struct) = expr {
		let struct_name = expr_struct.path.segments.last()?.ident.to_string();
		if struct_name != "GeneratedColumnDefinition" {
			return None;
		}

		let expr_tokens = extract_optional_str_field(&expr_struct.fields, "expr_tokens")
			.or_else(|| extract_optional_expr_tokens_field(&expr_struct.fields, "expr"));
		let expr = extract_optional_schema_expr_field(&expr_struct.fields, "expr")
			.or_else(|| expr_tokens.as_deref().and_then(parse_schema_expr_tokens));
		let raw_sql = extract_optional_str_field(&expr_struct.fields, "raw_sql");
		let storage = extract_generated_storage_field(&expr_struct.fields)
			.unwrap_or(super::GeneratedStorage::Stored);

		return Some(super::GeneratedColumnDefinition {
			expr: expr.map(Box::new),
			expr_tokens,
			raw_sql,
			storage,
		});
	}

	if let Expr::Call(expr_call) = expr {
		let Expr::Path(func_path) = &*expr_call.func else {
			return None;
		};
		let constructor = func_path.path.segments.last()?.ident.to_string();
		return match constructor.as_str() {
			"typed" if expr_call.args.len() == 2 => {
				let expr = parse_schema_expr(&expr_call.args[0])?;
				let storage = parse_generated_storage_expr(&expr_call.args[1])?;
				Some(super::GeneratedColumnDefinition::typed(expr, storage))
			}
			"typed" if expr_call.args.len() == 3 => {
				let expr = parse_schema_expr(&expr_call.args[0])?;
				let expr_tokens = extract_string_literal(&expr_call.args[1])?;
				let storage = parse_generated_storage_expr(&expr_call.args[2])?;
				Some(super::GeneratedColumnDefinition {
					expr: Some(Box::new(expr)),
					expr_tokens: Some(expr_tokens),
					raw_sql: None,
					storage,
				})
			}
			"raw_sql" if expr_call.args.len() == 2 => {
				let raw_sql = extract_string_literal(&expr_call.args[0])?;
				let storage = parse_generated_storage_expr(&expr_call.args[1])?;
				Some(super::GeneratedColumnDefinition {
					expr: None,
					expr_tokens: None,
					raw_sql: Some(raw_sql),
					storage,
				})
			}
			"tokens" if expr_call.args.len() == 2 => {
				let expr_tokens = extract_string_literal(&expr_call.args[0])?;
				let storage = parse_generated_storage_expr(&expr_call.args[1])?;
				Some(super::GeneratedColumnDefinition {
					expr: None,
					expr_tokens: Some(expr_tokens),
					raw_sql: None,
					storage,
				})
			}
			_ => None,
		};
	}

	None
}

fn parse_generated_column_definition_strict(
	expr: &Expr,
	context: &str,
) -> Result<super::GeneratedColumnDefinition> {
	if let Expr::Struct(generated) = expr {
		if generated
			.path
			.segments
			.last()
			.is_none_or(|segment| segment.ident != "GeneratedColumnDefinition")
		{
			return Err(MigrationError::InvalidMigration(format!(
				"{context} is unsupported or malformed"
			)));
		}
		validate_exact_named_fields(
			&generated.fields,
			&["expr", "expr_tokens", "raw_sql", "storage"],
			context,
		)?;
		let expr = parse_optional_schema_expr_field_strict(&generated.fields, "expr", context)?;
		let expr_tokens =
			parse_optional_string_field_strict(&generated.fields, "expr_tokens", context)?;
		let raw_sql = parse_optional_string_field_strict(&generated.fields, "raw_sql", context)?;
		let storage_expression = strict_field_expression(&generated.fields, "storage")
			.ok_or_else(|| strict_payload_error(context, "storage"))?;
		let storage = parse_generated_storage_expr(storage_expression)
			.ok_or_else(|| strict_payload_error(context, "storage"))?;
		let token_expr = expr_tokens
			.as_deref()
			.map(|tokens| {
				parse_schema_expr_tokens(tokens)
					.ok_or_else(|| strict_payload_error(context, "expr_tokens"))
			})
			.transpose()?;
		if let (Some(expr), Some(token_expr)) = (&expr, &token_expr)
			&& expr != token_expr
		{
			return Err(strict_payload_error(context, "expr_tokens"));
		}
		if expr.is_none() && token_expr.is_none() && raw_sql.is_none() {
			return Err(MigrationError::InvalidMigration(format!(
				"{context} is unsupported or malformed"
			)));
		}
		return Ok(super::GeneratedColumnDefinition {
			expr: expr.or(token_expr).map(Box::new),
			expr_tokens,
			raw_sql,
			storage,
		});
	}

	parse_generated_column_definition(expr).ok_or_else(|| {
		MigrationError::InvalidMigration(format!("{context} is unsupported or malformed"))
	})
}

fn parse_optional_schema_expr_field_strict(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
	context: &str,
) -> Result<Option<super::SchemaExpr>> {
	let expression = strict_field_expression(fields, field_name)
		.ok_or_else(|| strict_payload_error(context, field_name))?;
	if is_none_expression(expression) {
		return Ok(None);
	}
	let Expr::Call(call) = expression else {
		return Err(strict_payload_error(context, field_name));
	};
	let Expr::Path(some) = &*call.func else {
		return Err(strict_payload_error(context, field_name));
	};
	if !some.path.is_ident("Some") || call.args.len() != 1 {
		return Err(strict_payload_error(context, field_name));
	}
	let inner = unwrap_box_new_expr(&call.args[0]).unwrap_or(&call.args[0]);
	parse_schema_expr(inner)
		.ok_or_else(|| strict_payload_error(context, field_name))
		.map(Some)
}

pub(crate) fn parse_schema_expr_tokens(tokens: &str) -> Option<super::SchemaExpr> {
	syn::parse_str::<Expr>(tokens)
		.ok()
		.and_then(|expr| parse_schema_expr(&expr))
}

fn extract_optional_schema_expr_field(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
) -> Option<super::SchemaExpr> {
	for field in fields {
		if let syn::Member::Named(ident) = &field.member
			&& ident == field_name
		{
			return parse_optional_schema_expr(&field.expr);
		}
	}
	None
}

fn parse_optional_schema_expr(expr: &Expr) -> Option<super::SchemaExpr> {
	if let Expr::Path(expr_path) = expr
		&& expr_path.path.is_ident("None")
	{
		return None;
	}

	if let Expr::Call(expr_call) = expr
		&& let Expr::Path(func_path) = &*expr_call.func
		&& func_path.path.is_ident("Some")
		&& expr_call.args.len() == 1
	{
		let expr = unwrap_box_new_expr(&expr_call.args[0]).unwrap_or(&expr_call.args[0]);
		return parse_schema_expr(expr);
	}

	None
}

fn parse_schema_expr(expr: &Expr) -> Option<super::SchemaExpr> {
	match expr {
		Expr::Paren(expr_paren) => parse_schema_expr(&expr_paren.expr),
		Expr::Group(expr_group) => parse_schema_expr(&expr_group.expr),
		Expr::MethodCall(method_call) => {
			let receiver = parse_schema_expr(&method_call.receiver)?;
			match method_call.method.to_string().as_str() {
				"binary" if method_call.args.len() == 2 => {
					let op = parse_schema_bin_oper(&method_call.args[0])?;
					let right = parse_schema_expr(&method_call.args[1])?;
					Some(receiver.binary(op, right))
				}
				"cast" if method_call.args.len() == 1 => {
					let ty = parse_query_column_type(&method_call.args[0])?;
					Some(receiver.cast(ty))
				}
				_ => None,
			}
		}
		Expr::Call(expr_call) => {
			let Expr::Path(func_path) = &*expr_call.func else {
				return None;
			};
			let func = func_path.path.segments.last()?.ident.to_string();
			match func.as_str() {
				"col" if expr_call.args.len() == 1 => {
					let name = extract_string_literal(&expr_call.args[0])?;
					Some(super::SchemaExpr::col(name))
				}
				"val" if expr_call.args.len() == 1 => {
					let value = parse_schema_value(&expr_call.args[0])?;
					Some(super::SchemaExpr::Value(value))
				}
				"concat" if expr_call.args.len() == 1 => {
					let args = parse_schema_expr_items(&expr_call.args[0])?;
					Some(super::SchemaExpr::concat(args))
				}
				"coalesce" if expr_call.args.len() == 1 => {
					let args = parse_schema_expr_items(&expr_call.args[0])?;
					if args.is_empty() {
						return None;
					}
					Some(super::SchemaExpr::coalesce(args))
				}
				"function" if expr_call.args.len() == 2 => {
					let func = match &expr_call.args[0] {
						Expr::Path(path) => {
							match path.path.segments.last()?.ident.to_string().as_str() {
								"Concat" => super::SchemaFunc::Concat,
								"Coalesce" => super::SchemaFunc::Coalesce,
								_ => return None,
							}
						}
						_ => return None,
					};
					let args = parse_schema_expr_items(&expr_call.args[1])?;
					if func == super::SchemaFunc::Coalesce && args.is_empty() {
						return None;
					}
					Some(super::SchemaExpr::function(func, args))
				}
				"null_bool" if expr_call.args.is_empty() => Some(super::SchemaExpr::null_bool()),
				"null_i8" if expr_call.args.is_empty() => Some(super::SchemaExpr::null_i8()),
				"null_i16" if expr_call.args.is_empty() => Some(super::SchemaExpr::null_i16()),
				"null_i32" if expr_call.args.is_empty() => Some(super::SchemaExpr::null_i32()),
				"null_i64" if expr_call.args.is_empty() => Some(super::SchemaExpr::null_i64()),
				"null_u8" if expr_call.args.is_empty() => Some(super::SchemaExpr::null_u8()),
				"null_u16" if expr_call.args.is_empty() => Some(super::SchemaExpr::null_u16()),
				"null_u32" if expr_call.args.is_empty() => Some(super::SchemaExpr::null_u32()),
				"null_u64" if expr_call.args.is_empty() => Some(super::SchemaExpr::null_u64()),
				"null_f32" if expr_call.args.is_empty() => Some(super::SchemaExpr::null_f32()),
				"null_f64" if expr_call.args.is_empty() => Some(super::SchemaExpr::null_f64()),
				"null_char" if expr_call.args.is_empty() => Some(super::SchemaExpr::null_char()),
				"null_string" if expr_call.args.is_empty() => {
					Some(super::SchemaExpr::null_string())
				}
				_ => None,
			}
		}
		_ => None,
	}
}

fn parse_schema_expr_items(expr: &Expr) -> Option<Vec<super::SchemaExpr>> {
	match expr {
		Expr::Array(expr_array) => expr_array.elems.iter().map(parse_schema_expr).collect(),
		Expr::Macro(expr_macro) if expr_macro.mac.path.is_ident("vec") => {
			let tokens = &expr_macro.mac.tokens;
			let parsed = syn::parse2::<syn::ExprArray>(quote::quote! { [#tokens] }).ok()?;
			parsed.elems.iter().map(parse_schema_expr).collect()
		}
		_ => None,
	}
}

fn parse_schema_bin_oper(expr: &Expr) -> Option<super::SchemaBinOper> {
	let Expr::Path(expr_path) = expr else {
		return None;
	};
	match expr_path.path.segments.last()?.ident.to_string().as_str() {
		"Add" => Some(super::SchemaBinOper::Add),
		"Sub" => Some(super::SchemaBinOper::Sub),
		"Mul" => Some(super::SchemaBinOper::Mul),
		"Div" => Some(super::SchemaBinOper::Div),
		_ => None,
	}
}

fn parse_schema_value(expr: &Expr) -> Option<QueryValue> {
	match expr {
		Expr::Path(expr_path) => parse_option_none_schema_value(&expr_path.path),
		Expr::Lit(expr_lit) => match &expr_lit.lit {
			syn::Lit::Str(lit_str) => Some(QueryValue::String(Some(Box::new(lit_str.value())))),
			syn::Lit::Bool(lit_bool) => Some(QueryValue::Bool(Some(lit_bool.value))),
			syn::Lit::Char(lit_char) => Some(QueryValue::Char(Some(lit_char.value()))),
			syn::Lit::Int(lit_int) => parse_integer_schema_value(lit_int),
			syn::Lit::Float(lit_float) => parse_float_schema_value(lit_float),
			_ => None,
		},
		Expr::Unary(expr_unary) => {
			if !matches!(expr_unary.op, syn::UnOp::Neg(_)) {
				return None;
			}
			if let Expr::Lit(expr_lit) = &*expr_unary.expr
				&& let syn::Lit::Int(lit_int) = &expr_lit.lit
			{
				return parse_negative_integer_schema_value(lit_int);
			}
			match parse_schema_value(&expr_unary.expr)? {
				QueryValue::TinyInt(Some(value)) => {
					Some(QueryValue::TinyInt(Some(value.checked_neg()?)))
				}
				QueryValue::SmallInt(Some(value)) => {
					Some(QueryValue::SmallInt(Some(value.checked_neg()?)))
				}
				QueryValue::Int(Some(value)) => Some(QueryValue::Int(Some(value.checked_neg()?))),
				QueryValue::BigInt(Some(value)) => {
					Some(QueryValue::BigInt(Some(value.checked_neg()?)))
				}
				QueryValue::Float(Some(value)) => Some(QueryValue::Float(Some(-value))),
				QueryValue::Double(Some(value)) => Some(QueryValue::Double(Some(-value))),
				_ => None,
			}
		}
		_ => None,
	}
}

fn parse_negative_integer_schema_value(lit_int: &syn::LitInt) -> Option<QueryValue> {
	let magnitude = lit_int.base10_parse::<u64>().ok()?;
	let value = -i128::from(magnitude);
	match lit_int.suffix() {
		"i8" => i8::try_from(value)
			.map(|value| QueryValue::TinyInt(Some(value)))
			.ok(),
		"i16" => i16::try_from(value)
			.map(|value| QueryValue::SmallInt(Some(value)))
			.ok(),
		"i32" => i32::try_from(value)
			.map(|value| QueryValue::Int(Some(value)))
			.ok(),
		"i64" => i64::try_from(value)
			.map(|value| QueryValue::BigInt(Some(value)))
			.ok(),
		"" => i32::try_from(value)
			.map(|value| QueryValue::Int(Some(value)))
			.or_else(|_| i64::try_from(value).map(|value| QueryValue::BigInt(Some(value))))
			.ok(),
		_ => None,
	}
}

fn parse_integer_schema_value(lit_int: &syn::LitInt) -> Option<QueryValue> {
	match lit_int.suffix() {
		"i8" => lit_int
			.base10_parse::<i8>()
			.map(|value| QueryValue::TinyInt(Some(value)))
			.ok(),
		"i16" => lit_int
			.base10_parse::<i16>()
			.map(|value| QueryValue::SmallInt(Some(value)))
			.ok(),
		"i32" => lit_int
			.base10_parse::<i32>()
			.map(|value| QueryValue::Int(Some(value)))
			.ok(),
		"i64" => lit_int
			.base10_parse::<i64>()
			.map(|value| QueryValue::BigInt(Some(value)))
			.ok(),
		"u8" => lit_int
			.base10_parse::<u8>()
			.map(|value| QueryValue::TinyUnsigned(Some(value)))
			.ok(),
		"u16" => lit_int
			.base10_parse::<u16>()
			.map(|value| QueryValue::SmallUnsigned(Some(value)))
			.ok(),
		"u32" => lit_int
			.base10_parse::<u32>()
			.map(|value| QueryValue::Unsigned(Some(value)))
			.ok(),
		"u64" => lit_int
			.base10_parse::<u64>()
			.map(|value| QueryValue::BigUnsigned(Some(value)))
			.ok(),
		"" => lit_int
			.base10_parse::<i32>()
			.map(|value| QueryValue::Int(Some(value)))
			.or_else(|_| {
				lit_int
					.base10_parse::<i64>()
					.map(|value| QueryValue::BigInt(Some(value)))
			})
			.ok(),
		_ => None,
	}
}

fn parse_float_schema_value(lit_float: &syn::LitFloat) -> Option<QueryValue> {
	match lit_float.suffix() {
		"f32" => lit_float
			.base10_parse::<f32>()
			.ok()
			.filter(|value| value.is_finite())
			.map(|value| QueryValue::Float(Some(value))),
		"f64" | "" => lit_float
			.base10_parse::<f64>()
			.ok()
			.filter(|value| value.is_finite())
			.map(|value| QueryValue::Double(Some(value))),
		_ => None,
	}
}

fn parse_option_none_schema_value(path: &syn::Path) -> Option<QueryValue> {
	let mut segments = path.segments.iter();
	let option_segment = segments.next()?;
	let none_segment = segments.next()?;
	if segments.next().is_some() || option_segment.ident != "Option" || none_segment.ident != "None"
	{
		return None;
	}

	let syn::PathArguments::AngleBracketed(arguments) = &option_segment.arguments else {
		return None;
	};
	if arguments.args.len() != 1 {
		return None;
	}
	let Some(syn::GenericArgument::Type(syn::Type::Path(type_path))) = arguments.args.first()
	else {
		return None;
	};
	let ident = type_path.path.segments.last()?.ident.to_string();
	match ident.as_str() {
		"bool" => Some(QueryValue::Bool(None)),
		"i8" => Some(QueryValue::TinyInt(None)),
		"i16" => Some(QueryValue::SmallInt(None)),
		"i32" => Some(QueryValue::Int(None)),
		"i64" => Some(QueryValue::BigInt(None)),
		"u8" => Some(QueryValue::TinyUnsigned(None)),
		"u16" => Some(QueryValue::SmallUnsigned(None)),
		"u32" => Some(QueryValue::Unsigned(None)),
		"u64" => Some(QueryValue::BigUnsigned(None)),
		"f32" => Some(QueryValue::Float(None)),
		"f64" => Some(QueryValue::Double(None)),
		"char" => Some(QueryValue::Char(None)),
		"String" => Some(QueryValue::String(None)),
		_ => None,
	}
}

fn parse_query_column_type(expr: &Expr) -> Option<super::ColumnType> {
	match expr {
		Expr::Path(expr_path) => match expr_path.path.segments.last()?.ident.to_string().as_str() {
			"Text" => Some(super::ColumnType::Text),
			"TinyInteger" => Some(super::ColumnType::TinyInteger),
			"SmallInteger" => Some(super::ColumnType::SmallInteger),
			"Integer" => Some(super::ColumnType::Integer),
			"BigInteger" => Some(super::ColumnType::BigInteger),
			"Float" => Some(super::ColumnType::Float),
			"Double" => Some(super::ColumnType::Double),
			"Boolean" => Some(super::ColumnType::Boolean),
			"Date" => Some(super::ColumnType::Date),
			"Time" => Some(super::ColumnType::Time),
			"DateTime" => Some(super::ColumnType::DateTime),
			"Timestamp" => Some(super::ColumnType::Timestamp),
			"TimestampWithTimeZone" => Some(super::ColumnType::TimestampWithTimeZone),
			"Blob" => Some(super::ColumnType::Blob),
			"Uuid" => Some(super::ColumnType::Uuid),
			"Json" => Some(super::ColumnType::Json),
			"Jsonb" => Some(super::ColumnType::Jsonb),
			_ => None,
		},
		Expr::Call(expr_call) => {
			let Expr::Path(func_path) = &*expr_call.func else {
				return None;
			};
			let variant = func_path.path.segments.last()?.ident.to_string();
			match variant.as_str() {
				"Char" if expr_call.args.len() == 1 => Some(super::ColumnType::Char(
					parse_optional_u32(&expr_call.args[0])?,
				)),
				"String" if expr_call.args.len() == 1 => Some(super::ColumnType::String(
					parse_optional_u32(&expr_call.args[0])?,
				)),
				"Decimal" if expr_call.args.len() == 1 => Some(super::ColumnType::Decimal(
					parse_optional_u32_pair(&expr_call.args[0])?,
				)),
				"Binary" if expr_call.args.len() == 1 => Some(super::ColumnType::Binary(
					parse_optional_u32(&expr_call.args[0])?,
				)),
				"VarBinary" if expr_call.args.len() == 1 => Some(super::ColumnType::VarBinary(
					parse_u32_literal(&expr_call.args[0])?,
				)),
				"Array" if expr_call.args.len() == 1 => {
					let inner = unwrap_box_new_expr(&expr_call.args[0])?;
					Some(super::ColumnType::Array(Box::new(parse_query_column_type(
						inner,
					)?)))
				}
				#[cfg(feature = "pgvector")]
				"Vector" if expr_call.args.len() == 1 => Some(super::ColumnType::Vector(parse_u32_literal(
					&expr_call.args[0],
				)?)),
				"Custom" | "custom" if expr_call.args.len() == 1 => Some(
					super::ColumnType::Custom(extract_string_literal(&expr_call.args[0])?),
				),
				"char_len" if expr_call.args.len() == 1 => Some(super::ColumnType::char_len(
					parse_u32_literal(&expr_call.args[0])?,
				)),
				"char_unbounded" if expr_call.args.is_empty() => {
					Some(super::ColumnType::char_unbounded())
				}
				"string_len" if expr_call.args.len() == 1 => Some(super::ColumnType::string_len(
					parse_u32_literal(&expr_call.args[0])?,
				)),
				"string_unbounded" if expr_call.args.is_empty() => {
					Some(super::ColumnType::string_unbounded())
				}
				"decimal_len" if expr_call.args.len() == 2 => Some(super::ColumnType::decimal_len(
					parse_u32_literal(&expr_call.args[0])?,
					parse_u32_literal(&expr_call.args[1])?,
				)),
				"decimal_unbounded" if expr_call.args.is_empty() => {
					Some(super::ColumnType::decimal_unbounded())
				}
				"binary_len" if expr_call.args.len() == 1 => Some(super::ColumnType::binary_len(
					parse_u32_literal(&expr_call.args[0])?,
				)),
				"binary_unbounded" if expr_call.args.is_empty() => {
					Some(super::ColumnType::binary_unbounded())
				}
				"var_binary" if expr_call.args.len() == 1 => Some(super::ColumnType::var_binary(
					parse_u32_literal(&expr_call.args[0])?,
				)),
				"array" if expr_call.args.len() == 1 => Some(super::ColumnType::array(
					parse_query_column_type(&expr_call.args[0])?,
				)),
				#[cfg(feature = "pgvector")]
				"vector" if expr_call.args.len() == 1 => Some(super::ColumnType::vector(parse_u32_literal(
					&expr_call.args[0],
				)?)),
				_ => None,
			}
		}
		_ => None,
	}
}

fn parse_optional_u32(expr: &Expr) -> Option<Option<u32>> {
	if let Expr::Path(expr_path) = expr
		&& expr_path.path.is_ident("None")
	{
		return Some(None);
	}
	if let Expr::Call(expr_call) = expr
		&& let Expr::Path(func_path) = &*expr_call.func
		&& func_path.path.is_ident("Some")
		&& expr_call.args.len() == 1
	{
		return Some(Some(parse_u32_literal(&expr_call.args[0])?));
	}
	None
}

fn parse_optional_u32_pair(expr: &Expr) -> Option<Option<(u32, u32)>> {
	if let Expr::Path(expr_path) = expr
		&& expr_path.path.is_ident("None")
	{
		return Some(None);
	}
	if let Expr::Call(expr_call) = expr
		&& let Expr::Path(func_path) = &*expr_call.func
		&& func_path.path.is_ident("Some")
		&& expr_call.args.len() == 1
		&& let Expr::Tuple(tuple) = &expr_call.args[0]
		&& tuple.elems.len() == 2
	{
		return Some(Some((
			parse_u32_literal(&tuple.elems[0])?,
			parse_u32_literal(&tuple.elems[1])?,
		)));
	}
	None
}

fn parse_u32_literal(expr: &Expr) -> Option<u32> {
	let Expr::Lit(expr_lit) = expr else {
		return None;
	};
	let syn::Lit::Int(lit_int) = &expr_lit.lit else {
		return None;
	};
	lit_int.base10_parse::<u32>().ok()
}

fn unwrap_box_new_expr(expr: &Expr) -> Option<&Expr> {
	let Expr::Call(expr_call) = expr else {
		return None;
	};
	let Expr::Path(func_path) = &*expr_call.func else {
		return None;
	};
	if func_path
		.path
		.segments
		.last()
		.is_some_and(|segment| segment.ident == "new")
		&& func_path
			.path
			.segments
			.iter()
			.any(|segment| segment.ident == "Box")
		&& expr_call.args.len() == 1
	{
		return Some(&expr_call.args[0]);
	}
	None
}

fn extract_generated_storage_field(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
) -> Option<super::GeneratedStorage> {
	for field in fields {
		if let syn::Member::Named(ident) = &field.member
			&& ident == "storage"
		{
			return parse_generated_storage_expr(&field.expr);
		}
	}
	None
}

fn parse_generated_storage_expr(expr: &Expr) -> Option<super::GeneratedStorage> {
	if let Expr::Path(expr_path) = expr
		&& let Some(last_segment) = expr_path.path.segments.last()
	{
		return match last_segment.ident.to_string().as_str() {
			"Stored" => Some(super::GeneratedStorage::Stored),
			"Virtual" => Some(super::GeneratedStorage::Virtual),
			_ => None,
		};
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

fn parse_tuple_vec_expr_strict(expr: &Expr, field_name: &str) -> Result<Vec<(String, String)>> {
	parse_vec_expressions(expr, field_name)?
		.iter()
		.map(|expression| {
			extract_string_tuple(expression).ok_or_else(|| {
				MigrationError::InvalidMigration(format!(
					"Malformed migration '{}' metadata",
					field_name
				))
			})
		})
		.collect()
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

#[cfg(test)]
mod parser_tests {
	use quote::ToTokens;
	use rstest::rstest;

	use super::{extract_migration_metadata, extract_migration_metadata_strict};
	use crate::field_domain::{FieldDomain, ModelEnumRepr, ModelEnumValue};
	use crate::migrations::{
		AlterTableOptions, ColumnDefinition, ColumnType, Constraint, FieldType, GeneratedStorage,
		IndexType, InterleaveSpec, MigrationError, MySqlAlgorithm, MySqlLock, Operation,
		PartitionDef, PartitionOptions, PartitionType, PartitionValues, SchemaExpr,
	};

	#[rstest]
	#[case(
		"pub fn not_a_migration() {}",
		"Invalid migration: Missing migration() entrypoint"
	)]
	#[case(
		r#"pub fn migration() -> Migration {
			Migration { operations: vec![], replaces: vec![] }
		}"#,
		"Invalid migration: Migration metadata is missing required 'dependencies' field"
	)]
	#[case(
		r#"pub fn migration() -> Migration {
			Migration { dependencies: vec![], replaces: vec![] }
		}"#,
		"Invalid migration: Migration metadata is missing required 'operations' field"
	)]
	#[case(
		r#"pub fn migration() -> Migration {
			let migration = Migration::new("0001_initial", "blog");
			migration
		}"#,
		"Invalid migration: migration() must return a Migration struct literal or builder expression"
	)]
	fn strict_metadata_rejects_missing_entrypoint_and_required_fields(
		#[case] source: &str,
		#[case] expected: &str,
	) {
		// Arrange
		let ast = syn::parse_file(source).unwrap();

		// Act
		let error = extract_migration_metadata_strict(&ast, "blog", "0001_initial").unwrap_err();

		// Assert
		assert_eq!(error.to_string(), expected);
	}

	#[test]
	fn strict_metadata_rejects_cfg_entrypoint_without_tail_expression() {
		let ast = syn::parse_file(
			r#"
			#[cfg(feature = "postgres")]
			pub fn migration() -> Migration {
				Migration::new("0001_backend", "blog")
			}

			#[cfg(feature = "sqlite")]
			pub fn migration() -> Migration {
				let migration = Migration::new("0001_backend", "blog");
			}
			"#,
		)
		.unwrap();

		let error = extract_migration_metadata_strict(&ast, "blog", "0001_backend").unwrap_err();

		assert_eq!(
			error.to_string(),
			"Invalid migration: migration() entrypoint must end with a Migration expression"
		);
	}

	#[test]
	fn strict_metadata_rejects_cfg_gated_entrypoints_with_different_semantics() {
		let ast = syn::parse_file(
			r#"
			#[cfg(feature = "postgres")]
			pub fn migration() -> Migration {
				Migration::new("0001_backend", "blog").add_operation(Operation::RunSQL {
					sql: "SELECT 1".to_string(),
					reverse_sql: None,
				})
			}

			#[cfg(feature = "sqlite")]
			pub fn migration() -> Migration {
				Migration::new("0001_backend", "blog").add_operation(Operation::RunSQL {
					sql: "SELECT 2".to_string(),
					reverse_sql: None,
				})
			}
			"#,
		)
		.unwrap();

		let error = extract_migration_metadata_strict(&ast, "blog", "0001_backend").unwrap_err();

		assert_eq!(
			error.to_string(),
			"Invalid migration: migration() entrypoints have different semantics before cfg expansion"
		);
	}

	#[rstest]
	fn strict_metadata_rejects_ambiguous_cfg_gated_atomic_entrypoints() {
		let ast = syn::parse_file(
			r#"
			#[cfg(feature = "postgres")]
			pub fn migration() -> Migration {
				Migration::new("0001_backend", "blog")
			}

			#[cfg(feature = "sqlite")]
			pub fn migration() -> Migration {
				Migration::new("0001_backend", "blog")
			}

			#[cfg(feature = "postgres")]
			pub fn atomic() -> bool {
				true
			}

			#[cfg(feature = "sqlite")]
			pub fn atomic() -> bool {
				false
			}
			"#,
		)
		.unwrap();

		let error = extract_migration_metadata_strict(&ast, "blog", "0001_backend").unwrap_err();

		assert_eq!(
			error.to_string(),
			"Invalid migration: multiple atomic() entrypoints are ambiguous before cfg expansion"
		);
	}

	#[rstest]
	#[case(
		"Operation::UnknownOperation { value: 1 }",
		"Invalid migration: operations[0].UnknownOperation is unsupported or malformed"
	)]
	#[case(
		r#"Operation::DropTable { wrong_name: "posts".to_string() }"#,
		"Invalid migration: operations[0].DropTable.wrong_name is unsupported or malformed"
	)]
	fn strict_metadata_rejects_unknown_and_malformed_operations(
		#[case] operation: &str,
		#[case] expected: &str,
	) {
		// Arrange
		let source = format!(
			r#"pub fn migration() -> Migration {{
				Migration {{
					operations: vec![{operation}],
					dependencies: vec![],
					replaces: vec![],
				}}
			}}"#
		);
		let ast = syn::parse_file(&source).unwrap();

		// Act
		let error = extract_migration_metadata_strict(&ast, "blog", "0001_initial").unwrap_err();

		// Assert
		assert_eq!(error.to_string(), expected);
	}

	#[test]
	fn strict_metadata_round_trips_filesystem_executable_operations() {
		// Arrange
		let source = r#"pub fn migration() -> Migration {
			Migration {
				operations: vec![
					Operation::CreateSchema { name: "analytics".to_string(), if_not_exists: true },
					Operation::DropSchema { name: "obsolete".to_string(), cascade: true, if_exists: false },
					Operation::BulkLoad {
						table: "events".to_string(),
						source: BulkLoadSource::File("/tmp/events.csv".to_string()),
						format: BulkLoadFormat::Csv,
						options: BulkLoadOptions {
							delimiter: Some(','), null_string: None, header: true, columns: None,
							local: false, quote: Some('"'), escape: None,
							line_terminator: None, encoding: Some("utf8".to_string()),
						},
					},
					Operation::SetAutoIncrementValue {
						table: "events".to_string(), column: "id".to_string(), value: 42,
					},
					Operation::CreateCompositePrimaryKey {
						table: "events".to_string(), columns: vec!["tenant_id".to_string(), "id".to_string()],
						constraint_name: Some("events_pkey".to_string()),
					},
				],
				dependencies: vec![], replaces: vec![],
			}
		}"#;
		let ast = syn::parse_file(source).unwrap();

		// Act
		let metadata = extract_migration_metadata_strict(&ast, "blog", "0001_initial").unwrap();

		// Assert
		assert_eq!(metadata.operations.len(), 5);
		assert!(matches!(
			metadata.operations[0],
			Operation::CreateSchema { .. }
		));
		assert!(matches!(
			metadata.operations[1],
			Operation::DropSchema { .. }
		));
		assert!(matches!(metadata.operations[2], Operation::BulkLoad { .. }));
		assert!(matches!(
			metadata.operations[3],
			Operation::SetAutoIncrementValue { .. }
		));
		assert!(matches!(
			metadata.operations[4],
			Operation::CreateCompositePrimaryKey { .. }
		));
	}

	#[test]
	fn strict_metadata_parses_builder_migration_entrypoint() {
		let ast = syn::parse_file(
			r#"pub fn migration() -> Migration {
				Migration::new("ignored", "ignored")
					.add_dependency("blog", "0001_initial")
					.add_operation(Operation::RunSQL {
						sql: "SELECT 1".to_string(),
						reverse_sql: None,
					})
			}"#,
		)
		.unwrap();

		let metadata = extract_migration_metadata_strict(&ast, "blog", "0002_seed").unwrap();

		assert_eq!(metadata.app_label, "blog");
		assert_eq!(metadata.name, "0002_seed");
		assert_eq!(
			metadata.dependencies,
			[("blog".to_string(), "0001_initial".to_string())]
		);
		assert!(matches!(
			metadata.operations.as_slice(),
			[Operation::RunSQL { .. }]
		));
	}

	#[rstest]
	fn strict_metadata_accepts_builder_style_migrations() {
		// Arrange
		let source = r#"pub fn migration() -> Migration {
			Migration::new("0001_initial", "blog")
				.add_operation(Operation::RunSQL {
					sql: "CREATE TABLE posts (id INTEGER)".to_string(),
					reverse_sql: None,
				})
				.add_dependency("core", "0001_initial")
				.add_swappable_dependency(SwappableDependency::new(
					"AUTH_USER_MODEL", "auth", "User", "0001_initial",
				))
				.add_optional_dependency(OptionalDependency::new(
					"gis", "0001_initial", DependencyCondition::FeatureEnabled("gis".to_string()),
				))
				.atomic(false)
				.initial(true)
				.state_only(true)
				.database_only(false)
		}"#;
		let ast = syn::parse_file(source).unwrap();

		// Act
		let migration = extract_migration_metadata_strict(&ast, "blog", "0001_initial").unwrap();

		// Assert
		assert_eq!(
			migration.dependencies,
			vec![("core".to_string(), "0001_initial".to_string())]
		);
		assert_eq!(migration.operations.len(), 1);
		assert!(!migration.atomic);
		assert_eq!(migration.initial, Some(true));
		assert!(migration.state_only);
		assert!(!migration.database_only);
		assert_eq!(migration.swappable_dependencies.len(), 1);
		assert_eq!(migration.optional_dependencies.len(), 1);
	}

	#[rstest]
	#[case::struct_literal(
		r#"pub fn migration() -> Migration {
			Migration {
				operations: vec![Operation::RunRust {
					code: "seed_data()".to_string(),
					reverse_code: Some("remove_seed_data()".to_string()),
				}],
				dependencies: vec![],
				replaces: vec![],
			}
		}"#
	)]
	#[case::builder_chain(
		r#"pub fn migration() -> Migration {
			Migration::new("0001_initial", "blog").add_operation(Operation::RunRust {
				code: "seed_data()".into(),
				reverse_code: None,
			})
		}"#
	)]
	#[case::qualified_reinhardt_path(
		r#"pub fn migration() -> Migration {
			Migration {
				operations: vec![reinhardt::db::migrations::Operation::RunRust {
					code: "seed_data()".to_string(),
					reverse_code: None,
				}],
				dependencies: vec![],
				replaces: vec![],
			}
		}"#
	)]
	#[case::qualified_reinhardt_db_path(
		r#"pub fn migration() -> Migration {
			Migration::new("0001_initial", "blog").add_operation(
				reinhardt_db::migrations::operations::Operation::RunRust {
					code: "seed_data()".to_string(),
					reverse_code: None,
				}
			)
		}"#
	)]
	#[case::bare_variant_name(
		r#"pub fn migration() -> Migration {
			Migration {
				operations: [RunRust {
					code: "seed_data()".to_string(),
					reverse_code: None,
				}],
				dependencies: vec![],
				replaces: vec![],
			}
		}"#
	)]
	#[case::aliased_struct_literal(
		r#"use reinhardt_db::migrations::Operation as Op;
		pub fn migration() -> Migration {
			Migration {
				operations: vec![Op::RunRust {
					code: "seed_data()".to_string(),
					reverse_code: None,
				}],
				dependencies: vec![],
				replaces: vec![],
			}
		}"#
	)]
	#[case::aliased_builder_chain(
		r#"use reinhardt_db::migrations::Operation as Op;
		pub fn migration() -> Migration {
			Migration::new("0001_initial", "blog").add_operation(Op::RunRust {
				code: "seed_data()".into(),
				reverse_code: None,
			})
		}"#
	)]
	fn strict_and_lenient_parsers_reject_leftover_run_rust_with_remedy(#[case] source: &str) {
		// Arrange
		let ast = syn::parse_file(source).unwrap();
		let expected = "Invalid migration: migration 'blog.0001_initial' contains \
			Operation::RunRust, which was removed because migration files are parsed rather than \
			compiled; replace it with Operation::RunSQL or delete it (for an already-applied \
			migration, record any still-needed data change in a new migration and delete the \
			RunRust operation from the applied file)";

		// Act
		let strict_error =
			extract_migration_metadata_strict(&ast, "blog", "0001_initial").unwrap_err();
		let lenient_error = extract_migration_metadata(&ast, "blog", "0001_initial").unwrap_err();

		// Assert
		assert!(matches!(strict_error, MigrationError::InvalidMigration(_)));
		assert!(matches!(lenient_error, MigrationError::InvalidMigration(_)));
		assert_eq!(strict_error.to_string(), expected);
		assert_eq!(lenient_error.to_string(), expected);
	}

	#[test]
	fn removed_run_rust_error_omits_placeholder_identity_when_unavailable() {
		// Arrange
		let source = r#"pub fn migration() -> Migration {
			Migration {
				operations: vec![Operation::RunRust {
					code: "seed_data()".to_string(),
					reverse_code: None,
				}],
				dependencies: vec![],
			}
		}"#;
		let ast = syn::parse_file(source).unwrap();

		// Act
		let error = extract_migration_metadata_strict(&ast, "<app>", "<name>").unwrap_err();

		// Assert
		assert_eq!(
			error.to_string(),
			"Invalid migration: migration contains Operation::RunRust, which was removed because \
			 migration files are parsed rather than compiled; replace it with Operation::RunSQL \
			 or delete it (for an already-applied migration, record any still-needed data change \
			 in a new migration and delete the RunRust operation from the applied file)"
		);
	}

	#[rstest]
	#[case(
		r#"Operation::CreateIndex {
			table: "posts".to_string(),
			columns: vec!["slug".to_string()],
			unique: true,
			unique: false,
			index_type: None,
			where_clause: None,
			concurrently: false,
			expressions: None,
			mysql_options: None,
			operator_class: None,
		}"#,
		"operations[0].CreateIndex.unique is duplicated"
	)]
	#[case(
		r#"Operation::AddConstraintDefinition {
			table: "posts".to_string(),
			constraint: Constraint::Unique {
				name: "posts_slug_key".to_string(),
				columns: vec!["slug".to_string()],
				columns: vec!["tenant_id".to_string(), "slug".to_string()],
			},
		}"#,
		"operations[0].AddConstraintDefinition.constraint.columns is duplicated"
	)]
	fn strict_metadata_rejects_duplicate_named_fields(
		#[case] operation: &str,
		#[case] expected: &str,
	) {
		let source = format!(
			r#"pub fn migration() -> Migration {{
				Migration {{
					operations: vec![{operation}],
					dependencies: vec![],
					replaces: vec![],
				}}
			}}"#
		);
		let ast = syn::parse_file(&source).unwrap();

		let error = extract_migration_metadata_strict(&ast, "blog", "0001_initial").unwrap_err();

		let MigrationError::InvalidMigration(message) = error else {
			panic!("duplicate field must return InvalidMigration");
		};
		assert_eq!(message, expected);
	}

	#[test]
	fn strict_metadata_preserves_supported_operation_payloads() {
		// Arrange
		let ast = syn::parse_file(
			r#"pub fn migration() -> Migration {
				Migration {
					operations: vec![
						Operation::AddColumn {
							table: "posts".to_string(),
							column: ColumnDefinition {
								name: "title".to_string(),
								type_definition: FieldType::Text,
								not_null: false,
								unique: false,
								primary_key: false,
								auto_increment: false,
								default: None,
								generated: None,
								domain: None,
							},
							mysql_options: Some(
								AlterTableOptions::new()
									.with_algorithm(MySqlAlgorithm::Inplace)
									.with_lock(MySqlLock::Shared),
							),
						},
						Operation::AlterColumn {
							table: "posts".to_string(),
							column: "title".to_string(),
							new_definition: ColumnDefinition {
								name: "title".to_string(),
								type_definition: FieldType::VarChar(255),
								not_null: false,
								unique: false,
								primary_key: false,
								auto_increment: false,
								default: None,
								generated: None,
								domain: None,
							},
							old_definition: Some(ColumnDefinition {
								name: "title".to_string(),
								type_definition: FieldType::Text,
								not_null: false,
								unique: false,
								primary_key: false,
								auto_increment: false,
								default: None,
								generated: None,
								domain: None,
							}),
							mysql_options: Some(AlterTableOptions::new()),
						},
						Operation::AddConstraintDefinition {
							table: "posts".to_string(),
							constraint: Constraint::Unique {
								name: "posts_tenant_slug_key".to_string(),
								columns: vec![
									"tenant_id".to_string(),
									"slug".to_string(),
								],
							},
						},
						Operation::CreateIndex {
							table: "posts".to_string(),
							columns: vec![
								"tenant_id".to_string(),
								"slug".to_string(),
							],
							unique: true,
							index_type: Some(IndexType::BTree),
							where_clause: Some("deleted_at IS NULL".to_string()),
							concurrently: true,
							expressions: Some(vec![
								"LOWER(slug)".to_string(),
								"tenant_id".to_string(),
							]),
							mysql_options: Some(AlterTableOptions {
								algorithm: Some(MySqlAlgorithm::Inplace),
								lock: Some(MySqlLock::Shared),
							}),
							operator_class: Some("text_pattern_ops".to_string()),
						},
					],
					dependencies: vec![],
					replaces: vec![],
				}
			}"#,
		)
		.unwrap();

		// Act
		let migration =
			extract_migration_metadata_strict(&ast, "blog", "0002_change_title").unwrap();

		// Assert
		assert!(matches!(
			&migration.operations[0],
			Operation::AddColumn {
				mysql_options: Some(options),
				..
			} if options.algorithm == Some(MySqlAlgorithm::Inplace)
				&& options.lock == Some(MySqlLock::Shared)
		));
		assert!(matches!(
			&migration.operations[1],
			Operation::AlterColumn {
				old_definition: Some(ColumnDefinition {
					type_definition: FieldType::Text,
					..
				}),
				mysql_options: Some(options),
				..
			} if options == &AlterTableOptions::new()
		));
		assert!(matches!(
			&migration.operations[2],
			Operation::AddConstraintDefinition {
				constraint: Constraint::Unique { columns, .. },
				..
			} if columns == &["tenant_id".to_string(), "slug".to_string()]
		));
		assert!(matches!(
			&migration.operations[3],
			Operation::CreateIndex {
				columns,
				unique: true,
				index_type: Some(IndexType::BTree),
				where_clause: Some(where_clause),
				concurrently: true,
				expressions: Some(expressions),
				mysql_options: Some(options),
				operator_class: Some(operator_class),
				..
			} if columns == &["tenant_id".to_string(), "slug".to_string()]
				&& where_clause == "deleted_at IS NULL"
				&& expressions == &["LOWER(slug)".to_string(), "tenant_id".to_string()]
				&& options.algorithm == Some(MySqlAlgorithm::Inplace)
				&& options.lock == Some(MySqlLock::Shared)
				&& operator_class == "text_pattern_ops"
		));
	}

	#[rstest]
	#[case(
		r#"Operation::CreateTable {
			name: "posts".to_string(),
			columns: vec![],
			constraints: vec![
				Constraint::Unique {
					name: "posts_slug_key".to_string(),
					columns: vec!["slug".to_string()],
				},
				Constraint::Unknown { value: 1 },
			],
			without_rowid: None,
			interleave_in_parent: None,
			partition: None,
		}"#,
		"Invalid migration: operations[0].CreateTable.constraints[1] is unsupported or malformed"
	)]
	#[case(
		r#"Operation::AddColumn {
			table: "posts".to_string(),
			column: ColumnDefinition {
				name: "title".to_string(),
				type_definition: FieldType::Text,
				not_null: false,
				unique: false,
				primary_key: false,
				auto_increment: false,
				default: None,
				generated: None,
				domain: None,
			},
			mysql_options: Some(AlterTableOptions::unknown()),
		}"#,
		"Invalid migration: operations[0].AddColumn.mysql_options is unsupported or malformed"
	)]
	fn strict_metadata_rejects_payloads_that_cannot_be_preserved(
		#[case] operation: &str,
		#[case] expected: &str,
	) {
		// Arrange
		let source = format!(
			r#"pub fn migration() -> Migration {{
				Migration {{
					operations: vec![{operation}],
					dependencies: vec![],
					replaces: vec![],
				}}
			}}"#
		);
		let ast = syn::parse_file(&source).unwrap();

		// Act
		let error = extract_migration_metadata_strict(&ast, "blog", "0001_initial").unwrap_err();

		// Assert
		assert_eq!(error.to_string(), expected);
	}

	#[test]
	fn strict_metadata_rejects_unparsed_model_option_map_statements() {
		// Arrange
		let ast = syn::parse_file(
			r#"pub fn migration() -> Migration {
				Migration {
					operations: vec![Operation::AlterModelOptions {
						table: "posts".to_string(),
						options: {
							std::collections::HashMap::from([(
								"ordering".to_string(),
								"title".to_string(),
							)])
						},
					}],
					dependencies: vec![],
					replaces: vec![],
				}
			}"#,
		)
		.unwrap();

		// Act
		let error = extract_migration_metadata_strict(&ast, "blog", "0001_initial").unwrap_err();

		// Assert
		assert_eq!(
			error.to_string(),
			"Invalid migration: operations[0].AlterModelOptions.options is unsupported or malformed"
		);
	}

	#[test]
	fn strict_metadata_preserves_model_options_from_map_insertions() {
		// Arrange
		let ast = syn::parse_file(
			r#"pub fn migration() -> Migration {
				Migration {
					operations: vec![Operation::AlterModelOptions {
						table: "posts".to_string(),
						options: {
							let mut map = std::collections::HashMap::new();
							map.insert("ordering".to_string(), "title".to_string());
							map
						},
					}],
					dependencies: vec![],
					replaces: vec![],
				}
			}"#,
		)
		.unwrap();

		// Act
		let migration = extract_migration_metadata_strict(&ast, "blog", "0001_initial").unwrap();

		// Assert
		assert_eq!(
			migration.operations,
			vec![Operation::AlterModelOptions {
				table: "posts".to_string(),
				options: std::collections::HashMap::from([(
					"ordering".to_string(),
					"title".to_string(),
				)]),
			}]
		);
	}

	#[test]
	fn strict_metadata_preserves_create_table_backend_options() {
		// Arrange
		let ast = syn::parse_file(
			r#"pub fn migration() -> Migration {
				Migration {
					operations: vec![Operation::CreateTable {
						name: "events".to_string(),
						columns: vec![],
						constraints: vec![],
						without_rowid: Some(true),
						interleave_in_parent: Some(InterleaveSpec {
							parent_table: "accounts".to_string(),
							parent_columns: vec!["id".to_string()],
						}),
						partition: Some(PartitionOptions::new(
							PartitionType::Range,
							"created_at",
							vec![PartitionDef::new(
								"before_2026",
								PartitionValues::LessThan("2026-01-01".to_string()),
							)],
						)),
					}],
					dependencies: vec![],
					replaces: vec![],
				}
			}"#,
		)
		.unwrap();

		// Act
		let metadata = extract_migration_metadata_strict(&ast, "blog", "0001_initial").unwrap();

		// Assert
		assert_eq!(
			metadata.operations,
			vec![Operation::CreateTable {
				name: "events".to_string(),
				columns: vec![],
				constraints: vec![],
				without_rowid: Some(true),
				interleave_in_parent: Some(InterleaveSpec {
					parent_table: "accounts".to_string(),
					parent_columns: vec!["id".to_string()],
				}),
				partition: Some(PartitionOptions {
					partition_type: PartitionType::Range,
					column: "created_at".to_string(),
					partitions: vec![PartitionDef {
						name: "before_2026".to_string(),
						values: PartitionValues::LessThan("2026-01-01".to_string()),
					}],
				}),
			}]
		);

		let operation = metadata
			.operations
			.into_iter()
			.next()
			.expect("migration must contain the create-table operation");
		let tokens = operation.to_token_stream().to_string();
		let expression: syn::Expr =
			syn::parse_str(&tokens).expect("generated operation tokens must parse");

		assert_eq!(
			super::parse_single_operation_strict(&expression, 0, "blog", "0001_initial", &mut None)
				.unwrap(),
			operation,
			"generated operation tokens must preserve CreateTable backend options: {tokens}"
		);
	}

	#[rstest]
	#[case(
		r#"Operation::AddColumn {
			table: "posts".to_string(),
			column: ColumnDefinition {
				name: "payload".to_string(),
				type_definition: FieldType::Binary,
				not_null: false,
				unique: false,
				primary_key: false,
				auto_increment: false,
				default: None,
				generated: Some(GeneratedColumnDefinition::typed(
					SchemaExpr::val(Value::Bytes(Some(Box::new(vec![1u8])))),
					"SchemaExpr::val(Value::Bytes(Some(Box::new(vec![1u8]))))",
					GeneratedStorage::Stored,
				)),
				domain: None,
			},
			mysql_options: None,
		}"#,
		"Invalid migration: operations[0].AddColumn.column.generated is unsupported or malformed"
	)]
	#[case(
		r#"Operation::AddColumn {
			table: "posts".to_string(),
			column: ColumnDefinition {
				name: "payload".to_string(),
				type_definition: FieldType::UnknownBinary,
				not_null: false,
				unique: false,
				primary_key: false,
				auto_increment: false,
				default: None,
				generated: None,
				domain: None,
			},
			mysql_options: None,
		}"#,
		"Invalid migration: operations[0].AddColumn.column.type_definition is unsupported or malformed"
	)]
	#[case(
		r#"Operation::AddColumn {
			table: "posts".to_string(),
			column: ColumnDefinition {
				name: "payload".to_string(),
				type_definition: FieldType::Binary,
				not_null: "false",
				unique: false,
				primary_key: false,
				auto_increment: false,
				default: None,
				generated: None,
				domain: None,
			},
			mysql_options: None,
		}"#,
		"Invalid migration: operations[0].AddColumn.column.not_null is unsupported or malformed"
	)]
	fn strict_metadata_rejects_lossy_nested_column_fields(
		#[case] operation: &str,
		#[case] expected: &str,
	) {
		let source = format!(
			r#"pub fn migration() -> Migration {{
				Migration {{
					operations: vec![{operation}],
					dependencies: vec![],
					replaces: vec![],
				}}
			}}"#
		);
		let ast = syn::parse_file(&source).unwrap();

		let error = extract_migration_metadata_strict(&ast, "blog", "0001_initial").unwrap_err();

		assert_eq!(error.to_string(), expected);
	}

	#[rstest]
	#[case(
		r#"Operation::CreateTable {
			name: "posts".to_string(),
			columns: vec![
				ColumnDefinition {
					name: "id".to_string(),
					type_definition: FieldType::Integer,
					not_null: true,
					unique: false,
					primary_key: true,
					auto_increment: true,
					default: None,
					generated: None,
					domain: None,
				},
				42,
			],
			constraints: vec![],
			without_rowid: None,
			interleave_in_parent: None,
			partition: None,
		}"#,
		"Invalid migration: operations[0].CreateTable.columns[1] is unsupported or malformed"
	)]
	#[case(
		r#"Operation::CreateTable {
			name: "posts".to_string(),
			columns: vec![],
			constraints: vec![Constraint::Unique {
				name: "posts_slug_key".to_string(),
				columns: vec!["slug".to_string(), 42],
			}],
			without_rowid: None,
			interleave_in_parent: None,
			partition: None,
		}"#,
		"Invalid migration: operations[0].CreateTable.constraints[0].columns[1] is unsupported or malformed"
	)]
	fn strict_metadata_rejects_nested_vector_element_loss(
		#[case] operation: &str,
		#[case] expected: &str,
	) {
		let source = format!(
			r#"pub fn migration() -> Migration {{
				Migration {{
					operations: vec![{operation}],
					dependencies: vec![],
					replaces: vec![],
				}}
			}}"#
		);
		let ast = syn::parse_file(&source).unwrap();

		let error = extract_migration_metadata_strict(&ast, "blog", "0001_initial").unwrap_err();

		assert_eq!(error.to_string(), expected);
	}

	#[rstest]
	#[case(
		r#"Operation::AddConstraintDefinition {
			table: "posts".to_string(),
			constraint: Constraint::Unique {
				name: "posts_tenant_slug_key".to_string(),
				columns: vec!["tenant_id".to_string(), slug.to_owned()],
			},
		}"#,
		"Invalid migration: operations[0].AddConstraintDefinition.constraint.columns[1] is unsupported or malformed"
	)]
	#[case(
		r#"Operation::DropConstraintDefinition {
			table: "posts".to_string(),
			constraint: Constraint::ForeignKey {
				name: "posts_tenant_fk".to_string(),
				columns: vec!["tenant_id".to_string()],
				referenced_table: "tenants".to_string(),
				referenced_columns: vec!["id".to_string(), 42],
				on_delete: ForeignKeyAction::Cascade,
				on_update: ForeignKeyAction::NoAction,
				deferrable: None,
			},
		}"#,
		"Invalid migration: operations[0].DropConstraintDefinition.constraint.referenced_columns[1] is unsupported or malformed"
	)]
	#[case(
		r#"Operation::AddConstraintDefinition {
			table: "posts".to_string(),
			constraint: Constraint::Unique {
				name: "posts_slug_key".to_string(),
				columns: vec!["slug".to_string()],
				scope: "tenant".to_string(),
			},
		}"#,
		"Invalid migration: operations[0].AddConstraintDefinition.constraint.scope is unsupported or malformed"
	)]
	#[case(
		r#"Operation::AddConstraintDefinition {
			table: "posts".to_string(),
			constraint: Constraint::EnumDomain {
				name: "posts_status_domain".to_string(),
				column: "status".to_string(),
				domain: FieldDomain::Enum {
					repr: ModelEnumRepr::String,
					values: vec![],
					collation: "C".to_string(),
				},
			},
		}"#,
		"Invalid migration: operations[0].AddConstraintDefinition.constraint.domain.collation is unsupported or malformed"
	)]
	fn strict_metadata_rejects_lossy_constraint_definition_payloads(
		#[case] operation: &str,
		#[case] expected: &str,
	) {
		let source = format!(
			r#"pub fn migration() -> Migration {{
				Migration {{
					operations: vec![{operation}],
					dependencies: vec![],
					replaces: vec![],
				}}
			}}"#
		);
		let ast = syn::parse_file(&source).unwrap();

		let error = extract_migration_metadata_strict(&ast, "blog", "0001_initial").unwrap_err();

		assert_eq!(error.to_string(), expected);
	}

	#[rstest]
	#[case(
		"unique: \"true\",",
		"Invalid migration: operations[0].CreateIndex.unique is unsupported or malformed"
	)]
	#[case(
		r#"columns: vec!["tenant_id".to_string(), slug.to_owned()],"#,
		"Invalid migration: operations[0].CreateIndex.columns[1] is unsupported or malformed"
	)]
	#[case(
		r#"expressions: Some(vec![index_expression.to_owned()]),"#,
		"Invalid migration: operations[0].CreateIndex.expressions[0] is unsupported or malformed"
	)]
	#[case(
		r#"mysql_options: Some(AlterTableOptions {
			algorithm: Some(MySqlAlgorithm::Unknown),
			lock: None,
		}),"#,
		"Invalid migration: operations[0].CreateIndex.mysql_options is unsupported or malformed"
	)]
	fn strict_metadata_rejects_lossy_index_payloads(
		#[case] replacement: &str,
		#[case] expected: &str,
	) {
		let mut fields = [
			r#"table: "posts".to_string(),"#,
			r#"columns: vec!["tenant_id".to_string(), "slug".to_string()],"#,
			"unique: true,",
			"index_type: None,",
			"where_clause: None,",
			"concurrently: false,",
			"expressions: None,",
			"mysql_options: None,",
			"operator_class: None,",
		];
		let field_name = replacement
			.split(':')
			.next()
			.expect("replacement must name an index field");
		let target = fields
			.iter_mut()
			.find(|field| field.starts_with(field_name))
			.expect("replacement field must exist");
		*target = replacement;
		let operation = format!("Operation::CreateIndex {{ {} }}", fields.join(" "));
		let source = format!(
			r#"pub fn migration() -> Migration {{
				Migration {{
					operations: vec![{operation}],
					dependencies: vec![],
					replaces: vec![],
				}}
			}}"#
		);
		let ast = syn::parse_file(&source).unwrap();

		let error = extract_migration_metadata_strict(&ast, "blog", "0001_initial").unwrap_err();

		assert_eq!(error.to_string(), expected);
	}

	#[rstest]
	#[case(
		r#"dependencies: vec![("blog", 1)], replaces: vec![]"#,
		"Invalid migration: Malformed migration 'dependencies' metadata"
	)]
	#[case(
		r#"dependencies: vec![], replaces: vec![("blog",)]"#,
		"Invalid migration: Malformed migration 'replaces' metadata"
	)]
	fn strict_metadata_rejects_malformed_relationship_metadata(
		#[case] metadata: &str,
		#[case] expected: &str,
	) {
		// Arrange
		let source = format!(
			r#"pub fn migration() -> Migration {{
				Migration {{
					operations: vec![],
					{metadata},
				}}
			}}"#
		);
		let ast = syn::parse_file(&source).unwrap();

		// Act
		let error = extract_migration_metadata_strict(&ast, "blog", "0001_initial").unwrap_err();

		// Assert
		assert_eq!(error.to_string(), expected);
	}

	#[test]
	fn strict_metadata_accepts_vec_new_relationship_metadata() {
		let source = r#"pub fn migration() -> Migration {
			Migration {
				operations: vec![],
				dependencies: Vec::new(),
				replaces: Vec::new(),
				swappable_dependencies: Vec::new(),
				optional_dependencies: Vec::new(),
			}
		}"#;

		let ast = syn::parse_file(source).unwrap();

		let migration = extract_migration_metadata_strict(&ast, "blog", "0001_initial").unwrap();

		assert_eq!(migration.app_label, "blog");
		assert_eq!(migration.name, "0001_initial");
		assert_eq!(migration.dependencies, Vec::<(String, String)>::new());
		assert_eq!(migration.replaces, Vec::<(String, String)>::new());
		assert_eq!(migration.swappable_dependencies.len(), 0);
		assert_eq!(migration.optional_dependencies.len(), 0);
	}

	#[test]
	fn strict_metadata_preserves_catalog_flags_and_replacements() {
		// Arrange
		let ast = syn::parse_file(
			r#"pub fn migration() -> Migration {
				Migration {
					operations: vec![],
					dependencies: vec![("accounts", "0001_initial")],
					replaces: vec![("blog", "0001_old")],
					atomic: false,
					initial: Some(false),
					state_only: true,
					database_only: true,
				}
			}"#,
		)
		.unwrap();

		// Act
		let migration = extract_migration_metadata_strict(&ast, "blog", "0001_squashed").unwrap();

		// Assert
		assert_eq!(
			migration.dependencies,
			vec![("accounts".to_string(), "0001_initial".to_string())]
		);
		assert_eq!(
			migration.replaces,
			vec![("blog".to_string(), "0001_old".to_string())]
		);
		assert!(!migration.atomic);
		assert_eq!(migration.initial, Some(false));
		assert!(migration.state_only);
		assert!(migration.database_only);
	}

	#[test]
	fn strict_metadata_preserves_conditional_dependencies() {
		// Arrange
		let ast = syn::parse_file(
			r#"pub fn migration() -> Migration {
				Migration {
					operations: vec![],
					dependencies: vec![],
					replaces: vec![],
					swappable_dependencies: vec![
						SwappableDependency::new(
							"AUTH_USER_MODEL", "auth", "User", "0001_initial"
						)
					],
					optional_dependencies: vec![
						OptionalDependency::new(
							"gis",
							"0001_initial",
							DependencyCondition::AppInstalled("gis".to_string()),
						),
						OptionalDependency::new(
							"audit",
							"0002_events",
							DependencyCondition::SettingEnabled("AUDIT_ENABLED".to_string()),
						),
						OptionalDependency::new(
							"search",
							"0003_index",
							DependencyCondition::FeatureEnabled("search".to_string()),
						),
					],
				}
			}"#,
		)
		.unwrap();

		// Act
		let migration = extract_migration_metadata_strict(&ast, "blog", "0001_initial").unwrap();

		// Assert
		assert_eq!(
			migration.swappable_dependencies,
			vec![super::super::dependency::SwappableDependency::new(
				"AUTH_USER_MODEL",
				"auth",
				"User",
				"0001_initial",
			)]
		);
		assert_eq!(migration.optional_dependencies.len(), 3);
		assert!(matches!(
			migration.optional_dependencies[0].condition,
			super::super::dependency::DependencyCondition::AppInstalled(ref value)
				if value == "gis"
		));
		assert!(matches!(
			migration.optional_dependencies[1].condition,
			super::super::dependency::DependencyCondition::SettingEnabled(ref value)
				if value == "AUDIT_ENABLED"
		));
		assert!(matches!(
			migration.optional_dependencies[2].condition,
			super::super::dependency::DependencyCondition::FeatureEnabled(ref value)
				if value == "search"
		));
	}

	#[test]
	fn drop_named_index_tokens_reparse() {
		let operation = Operation::DropNamedIndex {
			table: "articles".to_string(),
			name: "idx_articles_title".to_string(),
			columns: vec!["title".to_string()],
			unique: true,
			index_type: Some(IndexType::Hash),
			where_clause: Some("deleted_at IS NULL".to_string()),
			concurrently: false,
			expressions: None,
			mysql_options: None,
			operator_class: None,
		};
		let expression: syn::Expr = syn::parse_str(&operation.to_token_stream().to_string())
			.expect("generated DropNamedIndex tokens should parse as Rust");

		assert_eq!(
			super::parse_single_operation(&expression),
			Some(operation.clone())
		);
		assert_eq!(
			super::parse_single_operation_strict(&expression, 0, "blog", "0001_initial", &mut None)
				.expect("generated DropNamedIndex should pass strict parsing"),
			operation
		);
	}

	#[test]
	#[cfg(feature = "pgvector")]
	fn vector_index_tokens_reparse_data_bearing_index_types() {
		let operations = [
			Operation::CreateIndex {
				table: "source".to_string(),
				columns: vec!["embedding".to_string()],
				unique: false,
				index_type: Some(IndexType::Hnsw {
					m: Some(16),
					ef_construction: Some(64),
				}),
				where_clause: Some("tenant_id IS NOT NULL".to_string()),
				concurrently: true,
				expressions: None,
				mysql_options: Some(
					AlterTableOptions::new()
						.with_algorithm(MySqlAlgorithm::Inplace)
						.with_lock(MySqlLock::Shared),
				),
				operator_class: Some("vector_cosine_ops".to_string()),
			},
			Operation::CreateNamedIndex {
				table: "source".to_string(),
				name: "source_embedding_ann".to_string(),
				columns: vec!["embedding".to_string()],
				unique: false,
				index_type: Some(IndexType::Hnsw {
					m: Some(16),
					ef_construction: Some(64),
				}),
				where_clause: None,
				concurrently: false,
				expressions: None,
				mysql_options: None,
				operator_class: Some("vector_cosine_ops".to_string()),
			},
			Operation::CreateIndexRepair {
				table: "source".to_string(),
				name: Some("source_normalized_embedding_l2".to_string()),
				columns: vec![],
				unique: false,
				index_type: Some(IndexType::Ivfflat { lists: Some(100) }),
				where_clause: Some("active".to_string()),
				concurrently: true,
				expressions: Some(vec!["normalize(embedding)".to_string()]),
				mysql_options: Some(
					AlterTableOptions::new()
						.with_algorithm(MySqlAlgorithm::Copy)
						.with_lock(MySqlLock::Exclusive),
				),
				operator_class: Some("vector_l2_ops".to_string()),
			},
			Operation::RestoreIndexOnRollback {
				table: "source".to_string(),
				name: Some("source_embedding_ip".to_string()),
				columns: vec!["embedding".to_string()],
				unique: false,
				index_type: Some(IndexType::Hnsw {
					m: None,
					ef_construction: None,
				}),
				where_clause: None,
				concurrently: false,
				expressions: None,
				mysql_options: Some(AlterTableOptions::default()),
				operator_class: Some("vector_ip_ops".to_string()),
			},
			Operation::DropNamedIndex {
				table: "source".to_string(),
				name: "source_embedding_ann".to_string(),
				columns: vec!["embedding".to_string()],
				unique: false,
				index_type: Some(IndexType::Hnsw {
					m: Some(16),
					ef_construction: Some(64),
				}),
				where_clause: None,
				concurrently: false,
				expressions: None,
				mysql_options: None,
				operator_class: Some("vector_cosine_ops".to_string()),
			},
		];

		for operation in operations {
			let tokens = operation.to_token_stream().to_string();
			let expression: syn::Expr =
				syn::parse_str(&tokens).expect("generated operation tokens must parse");

			assert_eq!(
				super::parse_single_operation(&expression),
				Some(operation),
				"generated operation tokens must preserve vector index metadata: {tokens}"
			);
		}
	}

	#[test]
	fn drop_constraint_ast_accepts_legacy_and_typed_variants() {
		let legacy: syn::Expr = syn::parse_str(
			r#"Operation::DropConstraint {
				table: "jobs".to_string(),
				constraint_name: "jobs_status_check".to_string(),
			}"#,
		)
		.expect("legacy operation should parse as Rust syntax");
		assert_eq!(
			super::parse_single_operation(&legacy),
			Some(Operation::DropConstraint {
				table: "jobs".to_string(),
				constraint_name: "jobs_status_check".to_string(),
			})
		);

		let typed: syn::Expr = syn::parse_str(
			r#"Operation::DropConstraintDefinition {
				table: "jobs".to_string(),
				constraint: Constraint::EnumDomain {
					name: "jobs_status_check".to_string(),
					column: "status".to_string(),
					domain: FieldDomain::Enum {
						repr: ModelEnumRepr::String,
						values: vec![ModelEnumValue::String("queued".to_string())],
					},
				},
			}"#,
		)
		.expect("typed operation should parse as Rust syntax");
		assert!(matches!(
			super::parse_single_operation(&typed),
			Some(Operation::DropConstraintDefinition {
				constraint: Constraint::EnumDomain { column, .. },
				..
			}) if column == "status"
		));
	}

	#[test]
	fn extract_migration_metadata_restores_model_enum_domain() {
		let source = r#"
use reinhardt_db::migrations::prelude::*;

pub(super) fn migration() -> Migration {
	Migration {
		app_label: "jobs".to_string(),
		name: "0001_initial".to_string(),
		operations: vec![Operation::AddColumn {
			table: "jobs".to_string(),
			column: ColumnDefinition {
				name: "job_status".to_string(),
				type_definition: FieldType::VarChar(32),
				not_null: true,
				unique: false,
				primary_key: false,
				auto_increment: false,
				default: None,
				generated: None,
				domain: Some(FieldDomain::Enum {
					repr: ModelEnumRepr::String,
					values: vec![
						ModelEnumValue::String("queued".to_string()),
						ModelEnumValue::String("running".to_string()),
					],
				}),
			},
			mysql_options: None,
		}],
		dependencies: vec![], atomic: true, replaces: vec![], initial: None,
		state_only: false, database_only: false,
		swappable_dependencies: vec![], optional_dependencies: vec![],
	}

}
"#;
		let ast = syn::parse_file(source).expect("migration source must parse");

		let migration = extract_migration_metadata(&ast, "jobs", "0001_initial")
			.expect("migration metadata must parse");
		let Operation::AddColumn { column, .. } = &migration.operations[0] else {
			panic!("expected AddColumn operation");
		};

		assert_eq!(
			column.domain,
			Some(FieldDomain::Enum {
				repr: ModelEnumRepr::String,
				values: vec![
					ModelEnumValue::String("queued".to_string()),
					ModelEnumValue::String("running".to_string()),
				],
			})
		);
	}

	#[test]
	fn extract_migration_metadata_restores_negative_enum_domain_constraint() {
		let source = r#"
use reinhardt_db::migrations::prelude::*;

pub(super) fn migration() -> Migration {
	Migration {
		app_label: "jobs".to_string(), name: "0001_initial".to_string(),
		operations: vec![Operation::CreateTable {
			name: "jobs".to_string(), columns: vec![],
			constraints: vec![Constraint::EnumDomain {
				name: "jobs_status_model_enum_check".to_string(),
				column: "status".to_string(),
				domain: FieldDomain::Enum {
					repr: ModelEnumRepr::I32,
					values: vec![ModelEnumValue::I32(-2147483648i32), ModelEnumValue::I32(1)],
				},
			}],
			without_rowid: None, interleave_in_parent: None, partition: None,
		}],
		dependencies: vec![], atomic: true, replaces: vec![], initial: Some(true),
		state_only: false, database_only: false,
		swappable_dependencies: vec![], optional_dependencies: vec![],
	}
}
"#;
		let ast = syn::parse_file(source).expect("migration source must parse");

		let migration = extract_migration_metadata(&ast, "jobs", "0001_initial")
			.expect("migration metadata must parse");
		let Operation::CreateTable { constraints, .. } = &migration.operations[0] else {
			panic!("expected CreateTable operation");
		};

		assert_eq!(
			constraints,
			&vec![crate::migrations::Constraint::EnumDomain {
				name: "jobs_status_model_enum_check".to_string(),
				column: "status".to_string(),
				domain: FieldDomain::Enum {
					repr: ModelEnumRepr::I32,
					values: vec![ModelEnumValue::I32(i32::MIN), ModelEnumValue::I32(1)],
				},
			}]
		);
	}

	#[test]
	fn extract_migration_metadata_restores_typed_generated_expression() {
		let source = r#"
use reinhardt_db::migrations::prelude::*;

pub(super) fn migration() -> Migration {
	Migration {
		app_label: "accounts".to_string(),
		name: "0002_full_name".to_string(),
		operations: vec![
			Operation::AddColumn {
				table: "users".to_string(),
				column: ColumnDefinition {
					name: "full_name".to_string(),
					type_definition: FieldType::VarChar(201),
					not_null: false,
					unique: false,
					primary_key: false,
					auto_increment: false,
					default: None,
					generated: Some(GeneratedColumnDefinition {
						expr: Some(Box::new(SchemaExpr::concat([
							SchemaExpr::col("first_name"),
							SchemaExpr::val(" "),
							SchemaExpr::col("last_name"),
						]))),
						expr_tokens: Some("SchemaExpr::concat([SchemaExpr::col(\"first_name\"), SchemaExpr::val(\" \"), SchemaExpr::col(\"last_name\")])".to_string()),
						raw_sql: None,
						storage: GeneratedStorage::Stored,
					}),
					domain: None,
				},
				mysql_options: None,
			},
		],
		dependencies: vec![],
		atomic: true,
		replaces: vec![],
		initial: None,
		state_only: false,
		database_only: false,
		swappable_dependencies: vec![],
		optional_dependencies: vec![],
	}
}
"#;
		let ast = syn::parse_file(source).expect("migration source must parse");

		let migration = extract_migration_metadata(&ast, "accounts", "0002_full_name")
			.expect("migration metadata must parse");

		let Operation::AddColumn { column, .. } = &migration.operations[0] else {
			panic!("expected AddColumn operation");
		};
		let generated = column
			.generated
			.as_ref()
			.expect("generated metadata must be restored");
		assert_eq!(generated.storage, GeneratedStorage::Stored);
		assert_eq!(
			generated.expr.as_deref(),
			Some(&SchemaExpr::concat([
				SchemaExpr::col("first_name"),
				SchemaExpr::val(" "),
				SchemaExpr::col("last_name"),
			]))
		);
	}

	#[test]
	fn extract_migration_metadata_restores_generated_constructor_calls() {
		let source = r#"
use reinhardt_db::migrations::prelude::*;

pub(super) fn migration() -> Migration {
	Migration {
		app_label: "accounts".to_string(),
		name: "0002_full_name".to_string(),
		operations: vec![
			Operation::AddColumn {
				table: "users".to_string(),
				column: ColumnDefinition {
					name: "full_name".to_string(),
					type_definition: FieldType::VarChar(201),
					not_null: false,
					unique: false,
					primary_key: false,
					auto_increment: false,
					default: None,
					generated: Some(GeneratedColumnDefinition::typed(
						SchemaExpr::concat([
							SchemaExpr::col("first_name"),
							SchemaExpr::val(" "),
							SchemaExpr::col("last_name"),
						]),
						"SchemaExpr::concat([SchemaExpr::col(\"first_name\"), SchemaExpr::val(\" \"), SchemaExpr::col(\"last_name\")])",
						GeneratedStorage::Stored,
					)),
					domain: None,
				},
				mysql_options: None,
			},
			Operation::AddColumn {
				table: "users".to_string(),
				column: ColumnDefinition {
					name: "search_name".to_string(),
					type_definition: FieldType::VarChar(201),
					not_null: false,
					unique: false,
					primary_key: false,
					auto_increment: false,
					default: None,
					generated: Some(GeneratedColumnDefinition::raw_sql("LOWER(full_name)", GeneratedStorage::Virtual)),
					domain: None,
				},
				mysql_options: None,
			},
		],
		dependencies: vec![],
		atomic: true,
		replaces: vec![],
		initial: None,
		state_only: false,
		database_only: false,
		swappable_dependencies: vec![],
		optional_dependencies: vec![],
	}
}
"#;
		let ast = syn::parse_file(source).expect("migration source must parse");

		let migration = extract_migration_metadata(&ast, "accounts", "0002_full_name")
			.expect("migration metadata must parse");

		let Operation::AddColumn { column, .. } = &migration.operations[0] else {
			panic!("expected AddColumn operation");
		};
		let generated = column
			.generated
			.as_ref()
			.expect("typed generated metadata must be restored");
		assert_eq!(generated.storage, GeneratedStorage::Stored);
		assert_eq!(
			generated.expr.as_deref(),
			Some(&SchemaExpr::concat([
				SchemaExpr::col("first_name"),
				SchemaExpr::val(" "),
				SchemaExpr::col("last_name"),
			]))
		);

		let Operation::AddColumn { column, .. } = &migration.operations[1] else {
			panic!("expected AddColumn operation");
		};
		let generated = column
			.generated
			.as_ref()
			.expect("raw generated metadata must be restored");
		assert_eq!(generated.storage, GeneratedStorage::Virtual);
		assert_eq!(generated.raw_sql.as_deref(), Some("LOWER(full_name)"));
	}

	#[test]
	fn parse_schema_expr_tokens_accepts_custom_cast_to_string_tokens() {
		let parsed = super::parse_schema_expr_tokens(
			r#"SchemaExpr::col("name").cast(ColumnType::Custom("CITEXT".to_string()))"#,
		)
		.expect("custom cast tokens should parse");

		assert_eq!(
			parsed,
			SchemaExpr::col("name").cast(ColumnType::Custom("CITEXT".to_string()))
		);
	}

	#[cfg(feature = "pgvector")]
	#[test]
	fn parse_schema_expr_tokens_accepts_vector_casts() {
		let parsed = super::parse_schema_expr_tokens(
			r#"SchemaExpr::col("embedding").cast(ColumnType::Vector(3))"#,
		)
		.expect("vector cast tokens should parse");

		assert_eq!(
			parsed,
			SchemaExpr::col("embedding").cast(ColumnType::Vector(3))
		);
	}

	#[cfg(feature = "pgvector")]
	#[test]
	fn extract_field_type_accepts_vector_arrays() {
		let column: syn::ExprStruct = syn::parse_quote! {
			ColumnDefinition {
				type_definition: FieldType::Array(Box::new(FieldType::Vector {
					dimensions: 3,
				}))
			}
		};

		assert_eq!(
			super::extract_field_type(&column.fields),
			Some(FieldType::Array(Box::new(FieldType::Vector {
				dimensions: 3,
			})))
		);
	}
}

fn parse_field_type_strict(expr: &Expr) -> Option<super::FieldType> {
	use super::FieldType;

	match expr {
		Expr::Path(path) => match path.path.segments.last()?.ident.to_string().as_str() {
			"BigInteger" => Some(FieldType::BigInteger),
			"Integer" => Some(FieldType::Integer),
			// Legacy migration sources represented auto-incrementing integers as Serial.
			"Serial" => Some(FieldType::Integer),
			"SmallInteger" => Some(FieldType::SmallInteger),
			"TinyInt" => Some(FieldType::TinyInt),
			"MediumInt" => Some(FieldType::MediumInt),
			"Text" => Some(FieldType::Text),
			"TinyText" => Some(FieldType::TinyText),
			"MediumText" => Some(FieldType::MediumText),
			"LongText" => Some(FieldType::LongText),
			"Date" => Some(FieldType::Date),
			"Time" => Some(FieldType::Time),
			"DateTime" => Some(FieldType::DateTime),
			"TimestampTz" => Some(FieldType::TimestampTz),
			"Float" => Some(FieldType::Float),
			"Double" => Some(FieldType::Double),
			"Real" => Some(FieldType::Real),
			"Boolean" => Some(FieldType::Boolean),
			"Binary" => Some(FieldType::Binary),
			"Blob" => Some(FieldType::Blob),
			"TinyBlob" => Some(FieldType::TinyBlob),
			"MediumBlob" => Some(FieldType::MediumBlob),
			"LongBlob" => Some(FieldType::LongBlob),
			"Bytea" => Some(FieldType::Bytea),
			"Json" => Some(FieldType::Json),
			"Jsonb" => Some(FieldType::Jsonb),
			"HStore" => Some(FieldType::HStore),
			"CIText" => Some(FieldType::CIText),
			"Int4Range" => Some(FieldType::Int4Range),
			"Int8Range" => Some(FieldType::Int8Range),
			"NumRange" => Some(FieldType::NumRange),
			"DateRange" => Some(FieldType::DateRange),
			"TsRange" => Some(FieldType::TsRange),
			"TsTzRange" => Some(FieldType::TsTzRange),
			"TsVector" => Some(FieldType::TsVector),
			"TsQuery" => Some(FieldType::TsQuery),
			"Uuid" => Some(FieldType::Uuid),
			"Year" => Some(FieldType::Year),
			_ => None,
		},
		Expr::Call(call) => {
			let Expr::Path(function) = &*call.func else {
				return None;
			};
			match function.path.segments.last()?.ident.to_string().as_str() {
				"Char" if call.args.len() == 1 => {
					Some(FieldType::Char(parse_u32_literal(&call.args[0])?))
				}
				"VarChar" if call.args.len() == 1 => {
					Some(FieldType::VarChar(parse_u32_literal(&call.args[0])?))
				}
				"Array" if call.args.len() == 1 => {
					let inner = unwrap_box_new_expr(&call.args[0])?;
					Some(FieldType::Array(Box::new(parse_field_type_strict(inner)?)))
				}
				"Custom" if call.args.len() == 1 => {
					Some(FieldType::Custom(extract_string_expr(&call.args[0])?))
				}
				_ => None,
			}
		}
		Expr::Struct(field_type) => {
			let variant = field_type.path.segments.last()?.ident.to_string();
			let fields = &field_type.fields;
			match variant.as_str() {
				"Decimal" => {
					validate_exact_named_fields(
						fields,
						&["precision", "scale"],
						"FieldType::Decimal",
					)
					.ok()?;
					Some(FieldType::Decimal {
						precision: parse_u32_field_exact(fields, "precision")?,
						scale: parse_u32_field_exact(fields, "scale")?,
					})
				}
				#[cfg(feature = "pgvector")]
				"Vector" => {
					validate_exact_named_fields(fields, &["dimensions"], "FieldType::Vector")
						.ok()?;
					Some(FieldType::Vector {
						dimensions: usize::try_from(parse_u64_field_exact(fields, "dimensions")?)
							.ok()?,
					})
				}
				"Enum" => {
					validate_exact_named_fields(fields, &["values"], "FieldType::Enum").ok()?;
					Some(FieldType::Enum {
						values: parse_string_vector_field_exact(fields, "values")?,
					})
				}
				"Set" => {
					validate_exact_named_fields(fields, &["values"], "FieldType::Set").ok()?;
					Some(FieldType::Set {
						values: parse_string_vector_field_exact(fields, "values")?,
					})
				}
				"ForeignKey" => {
					validate_exact_named_fields(
						fields,
						&["to_table", "to_field", "on_delete"],
						"FieldType::ForeignKey",
					)
					.ok()?;
					Some(FieldType::ForeignKey {
						to_table: extract_string_field(fields, "to_table")?,
						to_field: extract_string_field(fields, "to_field")?,
						on_delete: extract_foreign_key_action_field(fields, "on_delete")?,
					})
				}
				"OneToOne" => {
					validate_exact_named_fields(
						fields,
						&["to", "on_delete", "on_update"],
						"FieldType::OneToOne",
					)
					.ok()?;
					Some(FieldType::OneToOne {
						to: extract_string_field(fields, "to")?,
						on_delete: extract_foreign_key_action_field(fields, "on_delete")?,
						on_update: extract_foreign_key_action_field(fields, "on_update")?,
					})
				}
				"ManyToMany" => {
					validate_exact_named_fields(
						fields,
						&["to", "through"],
						"FieldType::ManyToMany",
					)
					.ok()?;
					let through_expression = strict_field_expression(fields, "through")?;
					Some(FieldType::ManyToMany {
						to: extract_string_field(fields, "to")?,
						through: parse_optional_string_strict(through_expression)?,
					})
				}
				_ => None,
			}
		}
		_ => None,
	}
}

fn is_field_type_path_variant(expression: &Expr, variant: &str) -> bool {
	let Expr::Path(path) = expression else {
		return false;
	};
	path.path
		.segments
		.last()
		.is_some_and(|segment| segment.ident == variant)
}

fn parse_u32_field_exact(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
) -> Option<u32> {
	parse_u64_field_exact(fields, field_name).and_then(|value| u32::try_from(value).ok())
}

fn parse_u64_field_exact(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
) -> Option<u64> {
	let expression = strict_field_expression(fields, field_name)?;
	let Expr::Lit(syn::ExprLit {
		lit: syn::Lit::Int(value),
		..
	}) = expression
	else {
		return None;
	};
	value.base10_parse().ok()
}

fn parse_string_vector_field_exact(
	fields: &syn::punctuated::Punctuated<syn::FieldValue, syn::token::Comma>,
	field_name: &str,
) -> Option<Vec<String>> {
	let expression = strict_field_expression(fields, field_name)?;
	let expressions = parse_vec_expressions(expression, field_name).ok()?;
	expressions.iter().map(extract_string_expr).collect()
}

/// Extract FieldType from type_definition field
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
				"Serial" | "Integer" => FieldType::Integer,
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
				"Jsonb" | "JsonBinary" => FieldType::Jsonb,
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
				#[cfg(feature = "pgvector")]
				"Vector" => {
					let field = fields.iter().find(
						|field| matches!(&field.member, syn::Member::Named(ident) if ident == "dimensions"),
					)?;
					let Expr::Lit(literal) = &field.expr else {
						return None;
					};
					let syn::Lit::Int(dimensions) = &literal.lit else {
						return None;
					};
					Some(FieldType::Vector {
						dimensions: dimensions.base10_parse().ok()?,
					})
				}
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
	#[case::json_binary(FieldType::Jsonb)]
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
	fn parses_array_forms_and_field_type_variants() {
		let operations = parse_operations_vec(
			&parse_expr("[Operation::DropTable { name: \"archive\" }]"),
			"blog",
			"0001_initial",
		)
		.unwrap();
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
			("Jsonb", super::super::FieldType::Jsonb),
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
		assert_eq!(extract_atomic(&empty_ast).unwrap(), None);
		assert_eq!(extract_replaces(&empty_ast), None);
		assert_eq!(extract_initial(&empty_ast), None);
		assert_eq!(extract_operations(&empty_ast, "", "").unwrap(), []);
		assert_eq!(parse_operations_vec(&parse_expr("1"), "", "").unwrap(), []);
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

pub(crate) mod format2;
mod privileges;
mod row_security;
mod sequences;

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
