//! Strict, iterative Format-2 migration source parser (ADR-0029).
//!
//! Reconstructs `Migration` and `Operation` values by unwinding method-call chains
//! iteratively (`O(1)` stack frames) and mapping an explicit allowlist of constructors,
//! `.with_*` setters, and 0-arg `.into()` conversions to `serde_json::Value` before
//! deserializing through Serde. Never evaluates Rust and never falls back to Format-1
//! or lenient parsing.

use super::super::operations::try_schema_expr_to_tokens;
use super::super::source_assets::{SqlAssetScope, SqlPayloadField, parse_sql_payload};
use super::super::{
	ColumnDefinition, ColumnType, Migration, MigrationError, Operation, Result, SchemaBinOper,
	SchemaExpr, SchemaFunc,
};
use super::{
	extract_atomic, is_run_rust_expr, migration_expression, migration_functions,
	removed_run_rust_error, same_migration_semantics,
};
use reinhardt_query::value::Value as QueryValue;
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use syn::{Expr, ExprCall, ExprMethodCall, File, PathArguments};

const ALLOWED_MODULE_PREFIXES: &[&str] = &[
	"reinhardt",
	"reinhardt_db",
	"reinhardt_query",
	"crate",
	"super",
	"db",
	"migrations",
	"migration",
	"autodetector",
	"operations",
	"fields",
	"field_domain",
	"dependency",
	"sequences",
	"row_security",
	"privileges",
	"prelude",
	"types",
	"ddl",
	"schema_expr",
];

/// Strictly parses a Format-2 migration source AST using explicit SQL asset coordinates.
pub(crate) fn extract_migration_metadata_format2_with_assets(
	ast: &File,
	app_label: &str,
	name: &str,
	assets: &mut Option<SqlAssetScope<'_>>,
) -> Result<Migration> {
	let mut expressions = migration_functions(ast).map(migration_expression);
	let first = expressions.next().transpose()?.ok_or_else(|| {
		MigrationError::InvalidMigration("Missing migration() entrypoint".to_string())
	})?;
	let migration = extract_migration_expression_format2(ast, first, app_label, name, assets)?;
	for expression in expressions {
		let variant =
			extract_migration_expression_format2(ast, expression?, app_label, name, assets)?;
		if !same_migration_semantics(&migration, &variant) {
			return Err(MigrationError::InvalidMigration(
				"migration() entrypoints have different semantics before cfg expansion".to_string(),
			));
		}
	}
	Ok(migration)
}

/// Strictly parses one Format-2 `migration()` return expression.
pub(crate) fn extract_migration_expression_format2(
	ast: &File,
	expr: &Expr,
	app_label: &str,
	name: &str,
	assets: &mut Option<SqlAssetScope<'_>>,
) -> Result<Migration> {
	reject_attributed_expressions(expr, "Migration")?;
	let (root, calls) = unwind_chain(expr, "Migration", false)?;
	let base_call = match root {
		Expr::Call(call) => call,
		_ => {
			return Err(invalid(
				"Migration",
				"migration() must return a Format-2 Migration::new(...) builder chain",
			));
		}
	};
	let (owner, constructor) = call_owner_and_item(base_call, "Migration")?;
	if owner != "Migration" || constructor != "new" || base_call.args.len() != 2 {
		return Err(invalid(
			"Migration",
			"migration() must start with Migration::new(name, app_label)",
		));
	}
	// Validate both constructor arguments as string literals even though filesystem
	// coordinates remain authoritative for the loaded migration's identity.
	let _ = parse_string_literal_only(&base_call.args[0], "Migration.name")?;
	let _ = parse_string_literal_only(&base_call.args[1], "Migration.app_label")?;

	let mut migration_obj = Map::new();
	migration_obj.insert("name".into(), Value::String(name.to_string()));
	migration_obj.insert("app_label".into(), Value::String(app_label.to_string()));

	let mut operations = Vec::new();
	let mut dependencies = Vec::new();
	let mut replaces = Vec::new();
	let mut swappable_dependencies = Vec::new();
	let mut optional_dependencies = Vec::new();
	let mut seen_setters: HashSet<String> = HashSet::new();
	let mut declared_atomic = false;

	for call in calls {
		let method = call.method.to_string();
		match method.as_str() {
			"add_operation" if call.args.len() == 1 => {
				let index = operations.len();
				let op_expr = &call.args[0];
				if is_run_rust_expr(op_expr) {
					return Err(removed_run_rust_error(app_label, name));
				}
				operations.push(parse_operation_value(op_expr, index, assets)?);
			}
			"add_dependency" if call.args.len() == 2 => {
				let dep_app =
					parse_string_literal_only(&call.args[0], "Migration.add_dependency.app")?;
				let dep_name =
					parse_string_literal_only(&call.args[1], "Migration.add_dependency.name")?;
				dependencies.push(json!([dep_app, dep_name]));
			}
			"add_replacement" if call.args.len() == 2 => {
				let rep_app =
					parse_string_literal_only(&call.args[0], "Migration.add_replacement.app")?;
				let rep_name =
					parse_string_literal_only(&call.args[1], "Migration.add_replacement.name")?;
				replaces.push(json!([rep_app, rep_name]));
			}
			"add_swappable_dependency" if call.args.len() == 1 => {
				swappable_dependencies.push(parse_swappable_dependency_value(
					&call.args[0],
					"Migration.swappable_dependencies",
				)?);
			}
			"add_optional_dependency" if call.args.len() == 1 => {
				optional_dependencies.push(parse_optional_dependency_value(
					&call.args[0],
					"Migration.optional_dependencies",
				)?);
			}
			"with_atomic" if call.args.len() == 1 => {
				record_unique_setter(&mut seen_setters, &method, "Migration")?;
				declared_atomic = true;
				let val = parse_bool(&call.args[0], "Migration.with_atomic")?;
				migration_obj.insert("atomic".into(), Value::Bool(val));
			}
			"with_initial" if call.args.len() == 1 => {
				record_unique_setter(&mut seen_setters, &method, "Migration")?;
				let val = parse_bool(&call.args[0], "Migration.with_initial")?;
				migration_obj.insert("initial".into(), Value::Bool(val));
			}
			"with_state_only" if call.args.len() == 1 => {
				record_unique_setter(&mut seen_setters, &method, "Migration")?;
				let val = parse_bool(&call.args[0], "Migration.with_state_only")?;
				migration_obj.insert("state_only".into(), Value::Bool(val));
			}
			"with_database_only" if call.args.len() == 1 => {
				record_unique_setter(&mut seen_setters, &method, "Migration")?;
				let val = parse_bool(&call.args[0], "Migration.with_database_only")?;
				migration_obj.insert("database_only".into(), Value::Bool(val));
			}
			other => {
				return Err(MigrationError::InvalidMigration(format!(
					"Migration builder method '{other}' is unsupported or malformed"
				)));
			}
		}
	}

	if !operations.is_empty() {
		migration_obj.insert("operations".into(), Value::Array(operations));
	}
	if !dependencies.is_empty() {
		migration_obj.insert("dependencies".into(), Value::Array(dependencies));
	}
	if !replaces.is_empty() {
		migration_obj.insert("replaces".into(), Value::Array(replaces));
	}
	if !swappable_dependencies.is_empty() {
		migration_obj.insert(
			"swappable_dependencies".into(),
			Value::Array(swappable_dependencies),
		);
	}
	if !optional_dependencies.is_empty() {
		migration_obj.insert(
			"optional_dependencies".into(),
			Value::Array(optional_dependencies),
		);
	}

	let mut migration: Migration = serde_json::from_value(Value::Object(migration_obj))
		.map_err(|error| MigrationError::InvalidMigration(format!("Migration: {error}")))?;
	for operation in &mut migration.operations {
		normalize_operation(operation);
		validate_operation(operation)?;
	}

	if let Some(standalone_atomic) = extract_atomic(ast)? {
		if declared_atomic && migration.atomic != standalone_atomic {
			return Err(MigrationError::InvalidMigration(
				"Migration builder atomic flag conflicts with atomic() entrypoint".to_string(),
			));
		}
		migration.atomic = standalone_atomic;
	}

	Ok(migration)
}

/// Strictly parses a single Format-2 operation builder expression into an [`Operation`].
pub(crate) fn parse_operation(
	expr: &Expr,
	index: usize,
	app_label: &str,
	name: &str,
	assets: &mut Option<SqlAssetScope<'_>>,
) -> Result<Operation> {
	if is_run_rust_expr(expr) {
		return Err(removed_run_rust_error(app_label, name));
	}
	reject_attributed_expressions(expr, &format!("operations[{index}]"))?;
	let value = parse_operation_value(expr, index, assets)?;
	let mut operation: Operation = serde_json::from_value(value).map_err(|error| {
		MigrationError::InvalidMigration(format!("operations[{index}]: {error}"))
	})?;
	normalize_operation(&mut operation);
	validate_operation(&operation)?;
	Ok(operation)
}

fn validate_operation(operation: &Operation) -> Result<()> {
	match operation {
		Operation::Privilege { operation } => operation.validate(),
		Operation::RowSecurity { operation } => operation.validate(),
		Operation::Sequence { operation } => operation.validate(),
		Operation::Identity { operation } => operation.validate(),
		_ => Ok(()),
	}
}

/// Applies builder normalization invariants so parsed Format-2 operations match
/// compiled Rust builder output identically (ADR-0029).
fn normalize_operation(operation: &mut Operation) {
	fn normalize_column(column: &mut ColumnDefinition) {
		if let Some(domain) = column.domain.take() {
			column.domain = Some(domain.canonicalized());
		}
	}

	match operation {
		Operation::CreateTable { columns, .. }
		| Operation::CreateInheritedTable { columns, .. } => {
			for column in columns {
				normalize_column(column);
			}
		}
		Operation::AddColumn { column, .. } => normalize_column(column),
		Operation::DropColumn {
			old_definition: Some(column),
			..
		} => normalize_column(column),
		Operation::AlterColumn {
			old_definition,
			new_definition,
			..
		} => {
			if let Some(column) = old_definition {
				normalize_column(column);
			}
			normalize_column(new_definition);
		}
		Operation::Identity { operation } => {
			if let (Some(old), Some(new)) = (&operation.old, &mut operation.new)
				&& new.sequence_name.is_none()
			{
				new.sequence_name = old.sequence_name.clone();
			}
		}
		_ => {}
	}
}

// ============================================================================
// Core expression peeling & allowlist path helpers
// ============================================================================

fn invalid(context: &str, detail: &str) -> MigrationError {
	MigrationError::InvalidMigration(format!("{context}: {detail}"))
}

pub(super) fn expr_has_outer_attrs(expr: &Expr) -> bool {
	match expr {
		Expr::Array(node) => !node.attrs.is_empty(),
		Expr::Assign(node) => !node.attrs.is_empty(),
		Expr::Async(node) => !node.attrs.is_empty(),
		Expr::Await(node) => !node.attrs.is_empty(),
		Expr::Binary(node) => !node.attrs.is_empty(),
		Expr::Block(node) => !node.attrs.is_empty(),
		Expr::Break(node) => !node.attrs.is_empty(),
		Expr::Call(node) => !node.attrs.is_empty(),
		Expr::Cast(node) => !node.attrs.is_empty(),
		Expr::Closure(node) => !node.attrs.is_empty(),
		Expr::Const(node) => !node.attrs.is_empty(),
		Expr::Continue(node) => !node.attrs.is_empty(),
		Expr::Field(node) => !node.attrs.is_empty(),
		Expr::ForLoop(node) => !node.attrs.is_empty(),
		Expr::Group(node) => !node.attrs.is_empty(),
		Expr::If(node) => !node.attrs.is_empty(),
		Expr::Index(node) => !node.attrs.is_empty(),
		Expr::Infer(node) => !node.attrs.is_empty(),
		Expr::Let(node) => !node.attrs.is_empty(),
		Expr::Lit(node) => !node.attrs.is_empty(),
		Expr::Loop(node) => !node.attrs.is_empty(),
		Expr::Macro(node) => !node.attrs.is_empty(),
		Expr::Match(node) => !node.attrs.is_empty(),
		Expr::MethodCall(node) => !node.attrs.is_empty(),
		Expr::Paren(node) => !node.attrs.is_empty(),
		Expr::Path(node) => !node.attrs.is_empty(),
		Expr::Range(node) => !node.attrs.is_empty(),
		Expr::RawAddr(node) => !node.attrs.is_empty(),
		Expr::Reference(node) => !node.attrs.is_empty(),
		Expr::Repeat(node) => !node.attrs.is_empty(),
		Expr::Return(node) => !node.attrs.is_empty(),
		Expr::Struct(node) => !node.attrs.is_empty(),
		Expr::Try(node) => !node.attrs.is_empty(),
		Expr::TryBlock(node) => !node.attrs.is_empty(),
		Expr::Tuple(node) => !node.attrs.is_empty(),
		Expr::Unary(node) => !node.attrs.is_empty(),
		Expr::Unsafe(node) => !node.attrs.is_empty(),
		Expr::While(node) => !node.attrs.is_empty(),
		Expr::Yield(node) => !node.attrs.is_empty(),
		Expr::Verbatim(_) => false,
		_ => false,
	}
}

/// Rejects any attributed or `#[cfg(...)]`-gated sub-expression inside a migration AST.
///
/// Unwinds `Expr::MethodCall` chains iteratively (`O(1)` stack frames) and inspects
/// `vec![...]` macro element lists so conditional items inside collections or method
/// arguments cannot be silently interpreted as unconditional schema changes.
pub(super) fn reject_attributed_expressions(expr: &Expr, context: &str) -> Result<()> {
	use syn::visit::Visit;

	#[derive(Default)]
	struct AttrFinder {
		found: bool,
	}

	impl<'ast> Visit<'ast> for AttrFinder {
		fn visit_expr(&mut self, node: &'ast Expr) {
			if self.found {
				return;
			}
			if expr_has_outer_attrs(node) {
				self.found = true;
				return;
			}
			syn::visit::visit_expr(self, node);
		}

		fn visit_expr_method_call(&mut self, node: &'ast ExprMethodCall) {
			if self.found {
				return;
			}
			let mut calls = Vec::new();
			let mut current = node;
			loop {
				if !current.attrs.is_empty() {
					self.found = true;
					return;
				}
				calls.push(current);
				match &*current.receiver {
					Expr::MethodCall(inner) => current = inner,
					other => {
						self.visit_expr(other);
						break;
					}
				}
			}
			for call in calls.into_iter().rev() {
				if self.found {
					return;
				}
				for arg in &call.args {
					self.visit_expr(arg);
					if self.found {
						return;
					}
				}
			}
		}

		fn visit_field_value(&mut self, node: &'ast syn::FieldValue) {
			if self.found {
				return;
			}
			if !node.attrs.is_empty() {
				self.found = true;
				return;
			}
			syn::visit::visit_field_value(self, node);
		}

		fn visit_expr_macro(&mut self, node: &'ast syn::ExprMacro) {
			if self.found {
				return;
			}
			if !node.attrs.is_empty() {
				self.found = true;
				return;
			}
			if node
				.mac
				.path
				.segments
				.last()
				.is_some_and(|seg| seg.ident == "vec")
				&& let Ok(elements) = node.mac.parse_body_with(
					syn::punctuated::Punctuated::<Expr, syn::Token![,]>::parse_terminated,
				) {
				for element in elements {
					self.visit_expr(&element);
					if self.found {
						return;
					}
				}
			}
		}
	}

	let mut finder = AttrFinder::default();
	finder.visit_expr(expr);
	if finder.found {
		return Err(invalid(
			context,
			"conditional or attributed expressions are unsupported",
		));
	}
	Ok(())
}

fn strip_wrappers(mut expr: &Expr) -> &Expr {
	loop {
		match expr {
			Expr::Paren(paren) => expr = &paren.expr,
			Expr::Group(group) => expr = &group.expr,
			_ => return expr,
		}
	}
}

/// Unwraps `<Enum>::from(inner)` when `expr` is a 1-arg `From::from` call on one of `owners`.
fn unwrap_enum_from<'a>(mut expr: &'a Expr, owners: &[&str], context: &str) -> Result<&'a Expr> {
	loop {
		expr = strip_wrappers(expr);
		if let Expr::Call(call) = expr
			&& let Expr::Path(path) = strip_wrappers(&call.func)
			&& let Some((owner, item)) = try_owner_and_item(&path.path)
			&& item == "from"
			&& owners.contains(&owner.as_str())
		{
			if call.args.len() != 1 {
				return Err(invalid(
					context,
					&format!("{owner}::from requires exactly one argument"),
				));
			}
			expr = &call.args[0];
			continue;
		}
		return Ok(expr);
	}
}

/// Unwinds `Expr::MethodCall` iteratively (`O(1)` stack depth).
///
/// When `allow_trailing_into` is true, permits a single outermost 0-arg `.into()`
/// with no type parameters. Any `.into()` with arguments, turbofish, or in the
/// middle of a chain is rejected.
fn unwind_chain<'a>(
	expr: &'a Expr,
	context: &str,
	allow_trailing_into: bool,
) -> Result<(&'a Expr, Vec<&'a ExprMethodCall>)> {
	let mut current = strip_wrappers(expr);
	if allow_trailing_into
		&& let Expr::MethodCall(call) = current
		&& call.method == "into"
	{
		if !call.args.is_empty()
			|| call
				.turbofish
				.as_ref()
				.is_some_and(|turbofish| !turbofish.args.is_empty())
		{
			return Err(invalid(
				context,
				".into() does not accept arguments or type parameters",
			));
		}
		current = strip_wrappers(&call.receiver);
	}

	let mut calls = Vec::new();
	while let Expr::MethodCall(call) = current {
		if call.turbofish.is_some() {
			return Err(invalid(
				context,
				&format!("method '.{}' does not accept turbofish", call.method),
			));
		}
		calls.push(call);
		current = strip_wrappers(&call.receiver);
	}
	calls.reverse();
	Ok((current, calls))
}

fn record_unique_setter(seen: &mut HashSet<String>, method: &str, context: &str) -> Result<()> {
	if !seen.insert(method.to_string()) {
		return Err(invalid(
			context,
			&format!("duplicate builder setter '.{method}'"),
		));
	}
	Ok(())
}

fn try_owner_and_item(path: &syn::Path) -> Option<(String, String)> {
	let segments: Vec<_> = path.segments.iter().collect();
	if segments.len() < 2 {
		return None;
	}
	if segments
		.iter()
		.any(|segment| !matches!(segment.arguments, PathArguments::None))
	{
		return None;
	}
	for prefix in &segments[..segments.len() - 2] {
		let name = prefix.ident.to_string();
		if !ALLOWED_MODULE_PREFIXES.contains(&name.as_str()) {
			return None;
		}
	}
	let owner = segments[segments.len() - 2].ident.to_string();
	let item = segments[segments.len() - 1].ident.to_string();
	Some((owner, item))
}

fn call_owner_and_item(call: &ExprCall, context: &str) -> Result<(String, String)> {
	let Expr::Path(path) = strip_wrappers(&call.func) else {
		return Err(invalid(context, "expected a constructor path"));
	};
	if path.qself.is_some() {
		return Err(invalid(
			context,
			"qualified trait paths are not supported in Format-2 sources",
		));
	}
	try_owner_and_item(&path.path).ok_or_else(|| invalid(context, "unsupported constructor path"))
}

fn parse_unit_variant<'a>(
	expr: &Expr,
	expected_owner: &str,
	variants: &[(&'a str, &'a str)],
	context: &str,
) -> Result<&'a str> {
	let Expr::Path(path) = strip_wrappers(expr) else {
		return Err(invalid(
			context,
			&format!("expected {expected_owner} variant"),
		));
	};
	if path.qself.is_some() {
		return Err(invalid(context, "qualified trait paths are not supported"));
	}
	let (owner, item) = try_owner_and_item(&path.path)
		.ok_or_else(|| invalid(context, &format!("expected {expected_owner} variant")))?;
	if owner != expected_owner {
		return Err(invalid(
			context,
			&format!("expected {expected_owner}, found {owner}"),
		));
	}
	variants
		.iter()
		.find_map(|(rust_name, json_name)| (*rust_name == item).then_some(*json_name))
		.ok_or_else(|| {
			invalid(
				context,
				&format!("unknown {expected_owner} variant '{item}'"),
			)
		})
}

// ============================================================================
// Literal & collection parsers (never allow include_str! outside SQL slots)
// ============================================================================

fn parse_string_literal_only(expr: &Expr, context: &str) -> Result<String> {
	let mut current = strip_wrappers(expr);
	loop {
		match current {
			Expr::MethodCall(call)
				if call.args.is_empty()
					&& call
						.turbofish
						.as_ref()
						.is_none_or(|args| args.args.is_empty())
					&& matches!(
						call.method.to_string().as_str(),
						"to_string" | "to_owned" | "into"
					) =>
			{
				current = strip_wrappers(&call.receiver);
			}
			_ => break,
		}
	}
	match current {
		Expr::Lit(lit) => match &lit.lit {
			syn::Lit::Str(value) => Ok(value.value()),
			_ => Err(invalid(context, "expected a string literal")),
		},
		Expr::Macro(mac) if mac.mac.path.is_ident("include_str") => Err(invalid(
			context,
			"include_str! is only allowed in designated SQL payload fields",
		)),
		_ => Err(invalid(context, "expected a string literal")),
	}
}

fn parse_bool(expr: &Expr, context: &str) -> Result<bool> {
	match strip_wrappers(expr) {
		Expr::Lit(syn::ExprLit {
			lit: syn::Lit::Bool(value),
			..
		}) => Ok(value.value),
		_ => Err(invalid(context, "expected a boolean literal")),
	}
}

fn parse_char(expr: &Expr, context: &str) -> Result<char> {
	match strip_wrappers(expr) {
		Expr::Lit(syn::ExprLit {
			lit: syn::Lit::Char(value),
			..
		}) => Ok(value.value()),
		_ => Err(invalid(context, "expected a character literal")),
	}
}

fn parse_i64(expr: &Expr, context: &str) -> Result<i64> {
	match strip_wrappers(expr) {
		Expr::Lit(syn::ExprLit {
			lit: syn::Lit::Int(lit),
			..
		}) => {
			if !matches!(lit.suffix(), "" | "i64") {
				return Err(invalid(context, "expected an i64 integer literal"));
			}
			lit.base10_parse::<i64>()
				.map_err(|_| invalid(context, "i64 literal out of range"))
		}
		Expr::Unary(unary) if matches!(unary.op, syn::UnOp::Neg(_)) => {
			let Expr::Lit(syn::ExprLit {
				lit: syn::Lit::Int(lit),
				..
			}) = strip_wrappers(&unary.expr)
			else {
				return Err(invalid(context, "expected an i64 integer literal"));
			};
			if !matches!(lit.suffix(), "" | "i64") {
				return Err(invalid(context, "expected an i64 integer literal"));
			}
			let magnitude = lit
				.base10_parse::<u64>()
				.map_err(|_| invalid(context, "i64 literal out of range"))?;
			i64::try_from(-i128::from(magnitude))
				.map_err(|_| invalid(context, "i64 literal out of range"))
		}
		_ => Err(invalid(context, "expected an i64 integer literal")),
	}
}

fn parse_i32(expr: &Expr, context: &str) -> Result<i32> {
	match strip_wrappers(expr) {
		Expr::Lit(syn::ExprLit {
			lit: syn::Lit::Int(lit),
			..
		}) => {
			if !matches!(lit.suffix(), "" | "i32") {
				return Err(invalid(context, "expected an i32 integer literal"));
			}
			lit.base10_parse::<i32>()
				.map_err(|_| invalid(context, "i32 literal out of range"))
		}
		Expr::Unary(unary) if matches!(unary.op, syn::UnOp::Neg(_)) => {
			let Expr::Lit(syn::ExprLit {
				lit: syn::Lit::Int(lit),
				..
			}) = strip_wrappers(&unary.expr)
			else {
				return Err(invalid(context, "expected an i32 integer literal"));
			};
			if !matches!(lit.suffix(), "" | "i32") {
				return Err(invalid(context, "expected an i32 integer literal"));
			}
			let magnitude = lit
				.base10_parse::<u64>()
				.map_err(|_| invalid(context, "i32 literal out of range"))?;
			i32::try_from(-i128::from(magnitude))
				.map_err(|_| invalid(context, "i32 literal out of range"))
		}
		_ => Err(invalid(context, "expected an i32 integer literal")),
	}
}

fn parse_u32(expr: &Expr, context: &str) -> Result<u32> {
	let Expr::Lit(syn::ExprLit {
		lit: syn::Lit::Int(lit),
		..
	}) = strip_wrappers(expr)
	else {
		return Err(invalid(context, "expected a u32 integer literal"));
	};
	if !matches!(lit.suffix(), "" | "u32") {
		return Err(invalid(context, "expected a u32 integer literal"));
	}
	lit.base10_parse::<u32>()
		.map_err(|_| invalid(context, "u32 literal out of range"))
}

#[cfg(feature = "pgvector")]
fn parse_u16(expr: &Expr, context: &str) -> Result<u16> {
	let Expr::Lit(syn::ExprLit {
		lit: syn::Lit::Int(lit),
		..
	}) = strip_wrappers(expr)
	else {
		return Err(invalid(context, "expected a u16 integer literal"));
	};
	if !matches!(lit.suffix(), "" | "u16") {
		return Err(invalid(context, "expected a u16 integer literal"));
	}
	lit.base10_parse::<u16>()
		.map_err(|_| invalid(context, "u16 literal out of range"))
}

#[cfg(feature = "pgvector")]
fn parse_usize(expr: &Expr, context: &str) -> Result<usize> {
	let Expr::Lit(syn::ExprLit {
		lit: syn::Lit::Int(lit),
		..
	}) = strip_wrappers(expr)
	else {
		return Err(invalid(context, "expected a usize integer literal"));
	};
	if !matches!(lit.suffix(), "" | "usize") {
		return Err(invalid(context, "expected a usize integer literal"));
	}
	lit.base10_parse::<usize>()
		.map_err(|_| invalid(context, "usize literal out of range"))
}

fn is_vec_method_path(path: &syn::Path, method: &str) -> bool {
	let segments: Vec<_> = path.segments.iter().collect();
	if segments.len() < 2 {
		return false;
	}
	let last = segments[segments.len() - 1];
	let vec_seg = segments[segments.len() - 2];
	if last.ident != method
		|| !matches!(last.arguments, PathArguments::None)
		|| vec_seg.ident != "Vec"
	{
		return false;
	}
	match &segments[..segments.len() - 2] {
		[] => true,
		[a, b] => (a.ident == "std" || a.ident == "alloc") && b.ident == "vec",
		_ => false,
	}
}

/// Parses a Format-2 list literal: `vec![...]`, `[...]`, `Vec::new()`, or `Vec::from([...])`.
fn parse_list_elements(expr: &Expr, context: &str) -> Result<Vec<Expr>> {
	match strip_wrappers(expr) {
		Expr::Macro(mac) if mac.mac.path.is_ident("vec") => {
			if !mac.attrs.is_empty() {
				return Err(invalid(context, "attributed collection is unsupported"));
			}
			let elements: Vec<Expr> = mac
				.mac
				.parse_body_with(
					syn::punctuated::Punctuated::<Expr, syn::Token![,]>::parse_terminated,
				)
				.map(|items| items.into_iter().collect())
				.map_err(|_| invalid(context, "malformed vec![] literal"))?;
			if elements.iter().any(expr_has_outer_attrs) {
				return Err(invalid(
					context,
					"attributed collection elements are unsupported",
				));
			}
			Ok(elements)
		}
		Expr::Array(array) => {
			if !array.attrs.is_empty() {
				return Err(invalid(context, "attributed array is unsupported"));
			}
			let elements: Vec<Expr> = array.elems.iter().cloned().collect();
			if elements.iter().any(expr_has_outer_attrs) {
				return Err(invalid(
					context,
					"attributed collection elements are unsupported",
				));
			}
			Ok(elements)
		}
		Expr::Call(call) => {
			let Expr::Path(path) = strip_wrappers(&call.func) else {
				return Err(invalid(context, "expected a list literal"));
			};
			if path.qself.is_some() {
				return Err(invalid(context, "expected a list literal"));
			}
			if is_vec_method_path(&path.path, "new") && call.args.is_empty() {
				return Ok(Vec::new());
			}
			if is_vec_method_path(&path.path, "from") && call.args.len() == 1 {
				return parse_list_elements(&call.args[0], context);
			}
			Err(invalid(context, "expected a list literal"))
		}
		_ => Err(invalid(context, "expected a list literal")),
	}
}

fn parse_string_list(expr: &Expr, context: &str) -> Result<Value> {
	let elements = parse_list_elements(expr, context)?;
	let mut values = Vec::with_capacity(elements.len());
	for elem in &elements {
		values.push(Value::String(parse_string_literal_only(elem, context)?));
	}
	Ok(Value::Array(values))
}

fn parse_string_pair_list(expr: &Expr, context: &str) -> Result<Vec<(String, String)>> {
	let elements = parse_list_elements(expr, context)?;
	let mut pairs = Vec::with_capacity(elements.len());
	for elem in &elements {
		let Expr::Tuple(tuple) = strip_wrappers(elem) else {
			return Err(invalid(context, "expected a 2-tuple of string literals"));
		};
		if tuple.elems.len() != 2 || !tuple.attrs.is_empty() {
			return Err(invalid(context, "expected a 2-tuple of string literals"));
		}
		let first = parse_string_literal_only(&tuple.elems[0], context)?;
		let second = parse_string_literal_only(&tuple.elems[1], context)?;
		pairs.push((first, second));
	}
	Ok(pairs)
}

// ============================================================================
// Dependency metadata
// ============================================================================

fn parse_swappable_dependency_value(expr: &Expr, context: &str) -> Result<Value> {
	let Expr::Call(call) = strip_wrappers(expr) else {
		return Err(invalid(context, "expected SwappableDependency::new(...)"));
	};
	let (owner, item) = call_owner_and_item(call, context)?;
	if owner != "SwappableDependency" || item != "new" || call.args.len() != 4 {
		return Err(invalid(
			context,
			"expected SwappableDependency::new(setting_key, default_app, default_model, migration_name)",
		));
	}
	Ok(json!({
		"setting_key": parse_string_literal_only(&call.args[0], context)?,
		"default_app": parse_string_literal_only(&call.args[1], context)?,
		"default_model": parse_string_literal_only(&call.args[2], context)?,
		"migration_name": parse_string_literal_only(&call.args[3], context)?,
	}))
}

fn parse_optional_dependency_value(expr: &Expr, context: &str) -> Result<Value> {
	let Expr::Call(call) = strip_wrappers(expr) else {
		return Err(invalid(context, "expected OptionalDependency::new(...)"));
	};
	let (owner, item) = call_owner_and_item(call, context)?;
	if owner != "OptionalDependency" || item != "new" || call.args.len() != 3 {
		return Err(invalid(
			context,
			"expected OptionalDependency::new(app_label, migration_name, condition)",
		));
	}
	Ok(json!({
		"app_label": parse_string_literal_only(&call.args[0], context)?,
		"migration_name": parse_string_literal_only(&call.args[1], context)?,
		"condition": parse_dependency_condition_value(&call.args[2], context)?,
	}))
}

fn parse_dependency_condition_value(expr: &Expr, context: &str) -> Result<Value> {
	let Expr::Call(call) = strip_wrappers(expr) else {
		return Err(invalid(context, "expected DependencyCondition constructor"));
	};
	let (owner, item) = call_owner_and_item(call, context)?;
	if owner != "DependencyCondition" || call.args.len() != 1 {
		return Err(invalid(context, "expected DependencyCondition constructor"));
	}
	let arg = parse_string_literal_only(&call.args[0], context)?;
	match item.as_str() {
		"app_installed" => Ok(json!({ "AppInstalled": arg })),
		"setting_enabled" => Ok(json!({ "SettingEnabled": arg })),
		"feature_enabled" => Ok(json!({ "FeatureEnabled": arg })),
		_ => Err(invalid(
			context,
			&format!("unsupported DependencyCondition constructor '{item}'"),
		)),
	}
}

// ============================================================================
// Operation (37 Tier-1 constructors + direct sub-operation builders)
// ============================================================================

fn parse_operation_value(
	expr: &Expr,
	index: usize,
	assets: &mut Option<SqlAssetScope<'_>>,
) -> Result<Value> {
	let context = format!("operations[{index}]");
	let expr = unwrap_enum_from(expr, &["Operation"], &context)?;
	let (root, calls) = unwind_chain(expr, &context, true)?;
	let base_call = match root {
		Expr::Call(call) => call,
		_ => {
			return Err(invalid(
				&context,
				"expected a Format-2 Operation constructor call",
			));
		}
	};
	let (owner, item) = call_owner_and_item(base_call, &context)?;

	// Direct sub-operation shorthands that implement `Into<Operation>`:
	match owner.as_str() {
		"SequenceOperation" => {
			let sub_ctx = format!("{context}.Sequence");
			let inner = if calls.is_empty() {
				parse_sequence_operation_value(root, &sub_ctx)?
			} else {
				parse_sequence_operation_from_chain(base_call, &item, &calls, &sub_ctx)?
			};
			return Ok(json!({ "type": "Sequence", "operation": inner }));
		}
		"RowSecurityOperation" => {
			let sub_ctx = format!("{context}.RowSecurity");
			let inner = if calls.is_empty() {
				parse_row_security_operation_value(root, &sub_ctx, assets)?
			} else {
				parse_row_security_operation_from_chain(base_call, &item, &calls, &sub_ctx, assets)?
			};
			return Ok(json!({ "type": "RowSecurity", "operation": inner }));
		}
		"PrivilegeOperation" => {
			let sub_ctx = format!("{context}.Privilege");
			let inner = if calls.is_empty() {
				parse_privilege_operation_value(root, &sub_ctx)?
			} else {
				parse_privilege_operation_from_chain(base_call, &item, &calls, &sub_ctx)?
			};
			return Ok(json!({ "type": "Privilege", "operation": inner }));
		}
		"IdentityOperation" => {
			let inner = parse_identity_operation_from_chain(
				base_call,
				&item,
				&calls,
				&format!("{context}.Identity"),
			)?;
			return Ok(json!({ "type": "Identity", "operation": inner }));
		}
		"Operation" => {}
		other => {
			return Err(invalid(
				&context,
				&format!("unsupported operation type '{other}'"),
			));
		}
	}

	let op_ctx = format!("{context}.{item}");
	let args = &base_call.args;
	let mut seen = HashSet::new();

	match item.as_str() {
		"create_table" if args.len() == 1 => {
			let mut obj = Map::new();
			obj.insert("type".into(), json!("CreateTable"));
			obj.insert(
				"name".into(),
				Value::String(parse_string_literal_only(&args[0], &op_ctx)?),
			);
			for call in calls {
				let method = call.method.to_string();
				record_unique_setter(&mut seen, &method, &op_ctx)?;
				if call.args.len() != 1 {
					return Err(invalid(&op_ctx, &format!("'.{method}' takes 1 argument")));
				}
				match method.as_str() {
					"with_columns" => {
						let elems =
							parse_list_elements(&call.args[0], &format!("{op_ctx}.columns"))?;
						let cols = elems
							.iter()
							.map(|e| parse_column_definition_value(e, &format!("{op_ctx}.columns")))
							.collect::<Result<Vec<_>>>()?;
						obj.insert("columns".into(), Value::Array(cols));
					}
					"with_constraints" => {
						let elems =
							parse_list_elements(&call.args[0], &format!("{op_ctx}.constraints"))?;
						let constraints = elems
							.iter()
							.map(|e| parse_constraint_value(e, &format!("{op_ctx}.constraints")))
							.collect::<Result<Vec<_>>>()?;
						obj.insert("constraints".into(), Value::Array(constraints));
					}
					"with_without_rowid" => {
						obj.insert(
							"without_rowid".into(),
							Value::Bool(parse_bool(&call.args[0], &op_ctx)?),
						);
					}
					"with_interleave_in_parent" => {
						obj.insert(
							"interleave_in_parent".into(),
							parse_interleave_spec_value(&call.args[0], &op_ctx)?,
						);
					}
					"with_partition" => {
						obj.insert(
							"partition".into(),
							parse_partition_options_value(&call.args[0], &op_ctx)?,
						);
					}
					_ => return Err(invalid(&op_ctx, &format!("unsupported setter '.{method}'"))),
				}
			}
			Ok(Value::Object(obj))
		}
		"drop_table" if args.len() == 1 => {
			reject_setters(&calls, &op_ctx)?;
			Ok(json!({
				"type": "DropTable",
				"name": parse_string_literal_only(&args[0], &op_ctx)?,
			}))
		}
		"add_column" if args.len() == 2 => {
			let mut obj = Map::new();
			obj.insert("type".into(), json!("AddColumn"));
			obj.insert(
				"table".into(),
				Value::String(parse_string_literal_only(&args[0], &op_ctx)?),
			);
			obj.insert(
				"column".into(),
				parse_column_definition_value(&args[1], &format!("{op_ctx}.column"))?,
			);
			for call in calls {
				let method = call.method.to_string();
				record_unique_setter(&mut seen, &method, &op_ctx)?;
				if method == "with_mysql_options" && call.args.len() == 1 {
					obj.insert(
						"mysql_options".into(),
						parse_alter_table_options_value(&call.args[0], &op_ctx)?,
					);
				} else {
					return Err(invalid(&op_ctx, &format!("unsupported setter '.{method}'")));
				}
			}
			Ok(Value::Object(obj))
		}
		"drop_column" if args.len() == 2 => {
			let mut obj = Map::new();
			obj.insert("type".into(), json!("DropColumn"));
			obj.insert(
				"table".into(),
				Value::String(parse_string_literal_only(&args[0], &op_ctx)?),
			);
			obj.insert(
				"column".into(),
				Value::String(parse_string_literal_only(&args[1], &op_ctx)?),
			);
			for call in calls {
				let method = call.method.to_string();
				record_unique_setter(&mut seen, &method, &op_ctx)?;
				if method == "with_old_definition" && call.args.len() == 1 {
					obj.insert(
						"old_definition".into(),
						parse_column_definition_value(
							&call.args[0],
							&format!("{op_ctx}.old_definition"),
						)?,
					);
				} else {
					return Err(invalid(&op_ctx, &format!("unsupported setter '.{method}'")));
				}
			}
			Ok(Value::Object(obj))
		}
		"alter_column" if args.len() == 3 => {
			let mut obj = Map::new();
			obj.insert("type".into(), json!("AlterColumn"));
			obj.insert(
				"table".into(),
				Value::String(parse_string_literal_only(&args[0], &op_ctx)?),
			);
			obj.insert(
				"column".into(),
				Value::String(parse_string_literal_only(&args[1], &op_ctx)?),
			);
			obj.insert(
				"new_definition".into(),
				parse_column_definition_value(&args[2], &format!("{op_ctx}.new_definition"))?,
			);
			for call in calls {
				let method = call.method.to_string();
				record_unique_setter(&mut seen, &method, &op_ctx)?;
				if call.args.len() != 1 {
					return Err(invalid(&op_ctx, &format!("'.{method}' takes 1 argument")));
				}
				match method.as_str() {
					"with_old_definition" => {
						obj.insert(
							"old_definition".into(),
							parse_column_definition_value(
								&call.args[0],
								&format!("{op_ctx}.old_definition"),
							)?,
						);
					}
					"with_mysql_options" => {
						obj.insert(
							"mysql_options".into(),
							parse_alter_table_options_value(&call.args[0], &op_ctx)?,
						);
					}
					_ => return Err(invalid(&op_ctx, &format!("unsupported setter '.{method}'"))),
				}
			}
			Ok(Value::Object(obj))
		}
		"rename_table" if args.len() == 2 => {
			reject_setters(&calls, &op_ctx)?;
			Ok(json!({
				"type": "RenameTable",
				"old_name": parse_string_literal_only(&args[0], &op_ctx)?,
				"new_name": parse_string_literal_only(&args[1], &op_ctx)?,
			}))
		}
		"rename_column" if args.len() == 3 => {
			reject_setters(&calls, &op_ctx)?;
			Ok(json!({
				"type": "RenameColumn",
				"table": parse_string_literal_only(&args[0], &op_ctx)?,
				"old_name": parse_string_literal_only(&args[1], &op_ctx)?,
				"new_name": parse_string_literal_only(&args[2], &op_ctx)?,
			}))
		}
		"add_constraint" if args.len() == 2 => {
			reject_setters(&calls, &op_ctx)?;
			Ok(json!({
				"type": "AddConstraint",
				"table": parse_string_literal_only(&args[0], &op_ctx)?,
				"constraint_sql": parse_string_literal_only(&args[1], &op_ctx)?,
			}))
		}
		"add_constraint_definition" if args.len() == 2 => {
			reject_setters(&calls, &op_ctx)?;
			Ok(json!({
				"type": "AddConstraintDefinition",
				"table": parse_string_literal_only(&args[0], &op_ctx)?,
				"constraint": parse_constraint_value(&args[1], &format!("{op_ctx}.constraint"))?,
			}))
		}
		"add_constraint_repair" if args.len() == 2 => {
			reject_setters(&calls, &op_ctx)?;
			Ok(json!({
				"type": "AddConstraintRepair",
				"table": parse_string_literal_only(&args[0], &op_ctx)?,
				"constraint_sql": parse_string_literal_only(&args[1], &op_ctx)?,
			}))
		}
		"restore_constraint_on_rollback" if args.len() == 2 => {
			reject_setters(&calls, &op_ctx)?;
			Ok(json!({
				"type": "RestoreConstraintOnRollback",
				"table": parse_string_literal_only(&args[0], &op_ctx)?,
				"constraint_sql": parse_string_literal_only(&args[1], &op_ctx)?,
			}))
		}
		"drop_constraint" if args.len() == 2 => {
			reject_setters(&calls, &op_ctx)?;
			Ok(json!({
				"type": "DropConstraint",
				"table": parse_string_literal_only(&args[0], &op_ctx)?,
				"constraint_name": parse_string_literal_only(&args[1], &op_ctx)?,
			}))
		}
		"drop_constraint_definition" if args.len() == 2 => {
			reject_setters(&calls, &op_ctx)?;
			Ok(json!({
				"type": "DropConstraintDefinition",
				"table": parse_string_literal_only(&args[0], &op_ctx)?,
				"constraint": parse_constraint_value(&args[1], &format!("{op_ctx}.constraint"))?,
			}))
		}
		"create_index" if args.len() == 1 => {
			let mut obj = Map::new();
			obj.insert("type".into(), json!("CreateIndex"));
			obj.insert(
				"table".into(),
				Value::String(parse_string_literal_only(&args[0], &op_ctx)?),
			);
			apply_index_setters(&mut obj, &calls, &mut seen, false, &op_ctx)?;
			Ok(Value::Object(obj))
		}
		"create_named_index" if args.len() == 2 => {
			let mut obj = Map::new();
			obj.insert("type".into(), json!("CreateNamedIndex"));
			obj.insert(
				"table".into(),
				Value::String(parse_string_literal_only(&args[0], &op_ctx)?),
			);
			obj.insert(
				"name".into(),
				Value::String(parse_string_literal_only(&args[1], &op_ctx)?),
			);
			apply_index_setters(&mut obj, &calls, &mut seen, false, &op_ctx)?;
			Ok(Value::Object(obj))
		}
		"create_index_repair" if args.len() == 1 => {
			let mut obj = Map::new();
			obj.insert("type".into(), json!("CreateIndexRepair"));
			obj.insert(
				"table".into(),
				Value::String(parse_string_literal_only(&args[0], &op_ctx)?),
			);
			apply_index_setters(&mut obj, &calls, &mut seen, true, &op_ctx)?;
			Ok(Value::Object(obj))
		}
		"restore_index_on_rollback" if args.len() == 1 => {
			let mut obj = Map::new();
			obj.insert("type".into(), json!("RestoreIndexOnRollback"));
			obj.insert(
				"table".into(),
				Value::String(parse_string_literal_only(&args[0], &op_ctx)?),
			);
			apply_index_setters(&mut obj, &calls, &mut seen, true, &op_ctx)?;
			Ok(Value::Object(obj))
		}
		"drop_index" if args.len() == 2 => {
			reject_setters(&calls, &op_ctx)?;
			Ok(json!({
				"type": "DropIndex",
				"table": parse_string_literal_only(&args[0], &op_ctx)?,
				"columns": parse_string_list(&args[1], &format!("{op_ctx}.columns"))?,
			}))
		}
		"drop_named_index" if args.len() == 2 => {
			let mut obj = Map::new();
			obj.insert("type".into(), json!("DropNamedIndex"));
			obj.insert(
				"table".into(),
				Value::String(parse_string_literal_only(&args[0], &op_ctx)?),
			);
			obj.insert(
				"name".into(),
				Value::String(parse_string_literal_only(&args[1], &op_ctx)?),
			);
			apply_index_setters(&mut obj, &calls, &mut seen, false, &op_ctx)?;
			Ok(Value::Object(obj))
		}
		"run_sql" if args.len() == 1 => {
			let run_sql_ctx = format!("{context}.RunSQL");
			let mut obj = Map::new();
			obj.insert("type".into(), json!("RunSQL"));
			obj.insert(
				"sql".into(),
				Value::String(parse_sql_payload(
					&args[0],
					SqlPayloadField::RunSql,
					&run_sql_ctx,
					assets,
				)?),
			);
			for call in calls {
				let method = call.method.to_string();
				record_unique_setter(&mut seen, &method, &run_sql_ctx)?;
				if method == "with_reverse_sql" && call.args.len() == 1 {
					obj.insert(
						"reverse_sql".into(),
						Value::String(parse_sql_payload(
							&call.args[0],
							SqlPayloadField::RunSqlReverse,
							&run_sql_ctx,
							assets,
						)?),
					);
				} else {
					return Err(invalid(
						&run_sql_ctx,
						&format!("unsupported setter '.{method}'"),
					));
				}
			}
			Ok(Value::Object(obj))
		}
		"alter_table_comment" if args.len() == 1 => {
			let mut obj = Map::new();
			obj.insert("type".into(), json!("AlterTableComment"));
			obj.insert(
				"table".into(),
				Value::String(parse_string_literal_only(&args[0], &op_ctx)?),
			);
			for call in calls {
				let method = call.method.to_string();
				record_unique_setter(&mut seen, &method, &op_ctx)?;
				if method == "with_comment" && call.args.len() == 1 {
					obj.insert(
						"comment".into(),
						Value::String(parse_string_literal_only(&call.args[0], &op_ctx)?),
					);
				} else {
					return Err(invalid(&op_ctx, &format!("unsupported setter '.{method}'")));
				}
			}
			Ok(Value::Object(obj))
		}
		"alter_unique_together" if args.len() == 1 => {
			let mut obj = Map::new();
			obj.insert("type".into(), json!("AlterUniqueTogether"));
			obj.insert(
				"table".into(),
				Value::String(parse_string_literal_only(&args[0], &op_ctx)?),
			);
			for call in calls {
				let method = call.method.to_string();
				record_unique_setter(&mut seen, &method, &op_ctx)?;
				if method == "with_unique_together" && call.args.len() == 1 {
					let groups =
						parse_list_elements(&call.args[0], &format!("{op_ctx}.unique_together"))?;
					let sets = groups
						.iter()
						.map(|group| parse_string_list(group, &format!("{op_ctx}.unique_together")))
						.collect::<Result<Vec<_>>>()?;
					obj.insert("unique_together".into(), Value::Array(sets));
				} else {
					return Err(invalid(&op_ctx, &format!("unsupported setter '.{method}'")));
				}
			}
			Ok(Value::Object(obj))
		}
		"alter_model_options" if args.len() == 1 => {
			let mut obj = Map::new();
			obj.insert("type".into(), json!("AlterModelOptions"));
			obj.insert(
				"table".into(),
				Value::String(parse_string_literal_only(&args[0], &op_ctx)?),
			);
			for call in calls {
				let method = call.method.to_string();
				record_unique_setter(&mut seen, &method, &op_ctx)?;
				if method == "with_options" && call.args.len() == 1 {
					let pairs =
						parse_string_pair_list(&call.args[0], &format!("{op_ctx}.options"))?;
					let mut options_map = Map::new();
					for (k, v) in pairs {
						options_map.insert(k, Value::String(v));
					}
					obj.insert("options".into(), Value::Object(options_map));
				} else {
					return Err(invalid(&op_ctx, &format!("unsupported setter '.{method}'")));
				}
			}
			Ok(Value::Object(obj))
		}
		"create_inherited_table" if args.len() == 3 => {
			let mut obj = Map::new();
			obj.insert("type".into(), json!("CreateInheritedTable"));
			obj.insert(
				"name".into(),
				Value::String(parse_string_literal_only(&args[0], &op_ctx)?),
			);
			obj.insert(
				"base_table".into(),
				Value::String(parse_string_literal_only(&args[1], &op_ctx)?),
			);
			obj.insert(
				"join_column".into(),
				Value::String(parse_string_literal_only(&args[2], &op_ctx)?),
			);
			for call in calls {
				let method = call.method.to_string();
				record_unique_setter(&mut seen, &method, &op_ctx)?;
				if method == "with_columns" && call.args.len() == 1 {
					let elems = parse_list_elements(&call.args[0], &format!("{op_ctx}.columns"))?;
					let cols = elems
						.iter()
						.map(|e| parse_column_definition_value(e, &format!("{op_ctx}.columns")))
						.collect::<Result<Vec<_>>>()?;
					obj.insert("columns".into(), Value::Array(cols));
				} else {
					return Err(invalid(&op_ctx, &format!("unsupported setter '.{method}'")));
				}
			}
			Ok(Value::Object(obj))
		}
		"add_discriminator_column" if args.len() == 3 => {
			reject_setters(&calls, &op_ctx)?;
			Ok(json!({
				"type": "AddDiscriminatorColumn",
				"table": parse_string_literal_only(&args[0], &op_ctx)?,
				"column_name": parse_string_literal_only(&args[1], &op_ctx)?,
				"default_value": parse_string_literal_only(&args[2], &op_ctx)?,
			}))
		}
		"move_model" if args.len() == 3 => {
			let mut obj = Map::new();
			obj.insert("type".into(), json!("MoveModel"));
			obj.insert(
				"model_name".into(),
				Value::String(parse_string_literal_only(&args[0], &op_ctx)?),
			);
			obj.insert(
				"from_app".into(),
				Value::String(parse_string_literal_only(&args[1], &op_ctx)?),
			);
			obj.insert(
				"to_app".into(),
				Value::String(parse_string_literal_only(&args[2], &op_ctx)?),
			);
			for call in calls {
				let method = call.method.to_string();
				record_unique_setter(&mut seen, &method, &op_ctx)?;
				if call.args.len() != 1 {
					return Err(invalid(&op_ctx, &format!("'.{method}' takes 1 argument")));
				}
				match method.as_str() {
					"with_rename_table" => {
						obj.insert(
							"rename_table".into(),
							Value::Bool(parse_bool(&call.args[0], &op_ctx)?),
						);
					}
					"with_old_table_name" => {
						obj.insert(
							"old_table_name".into(),
							Value::String(parse_string_literal_only(&call.args[0], &op_ctx)?),
						);
					}
					"with_new_table_name" => {
						obj.insert(
							"new_table_name".into(),
							Value::String(parse_string_literal_only(&call.args[0], &op_ctx)?),
						);
					}
					_ => return Err(invalid(&op_ctx, &format!("unsupported setter '.{method}'"))),
				}
			}
			Ok(Value::Object(obj))
		}
		"create_schema" if args.len() == 1 => {
			let mut obj = Map::new();
			obj.insert("type".into(), json!("CreateSchema"));
			obj.insert(
				"name".into(),
				Value::String(parse_string_literal_only(&args[0], &op_ctx)?),
			);
			for call in calls {
				let method = call.method.to_string();
				record_unique_setter(&mut seen, &method, &op_ctx)?;
				if method == "with_if_not_exists" && call.args.len() == 1 {
					obj.insert(
						"if_not_exists".into(),
						Value::Bool(parse_bool(&call.args[0], &op_ctx)?),
					);
				} else {
					return Err(invalid(&op_ctx, &format!("unsupported setter '.{method}'")));
				}
			}
			Ok(Value::Object(obj))
		}
		"drop_schema" if args.len() == 1 => {
			let mut obj = Map::new();
			obj.insert("type".into(), json!("DropSchema"));
			obj.insert(
				"name".into(),
				Value::String(parse_string_literal_only(&args[0], &op_ctx)?),
			);
			for call in calls {
				let method = call.method.to_string();
				record_unique_setter(&mut seen, &method, &op_ctx)?;
				if call.args.len() != 1 {
					return Err(invalid(&op_ctx, &format!("'.{method}' takes 1 argument")));
				}
				match method.as_str() {
					"with_cascade" => {
						obj.insert(
							"cascade".into(),
							Value::Bool(parse_bool(&call.args[0], &op_ctx)?),
						);
					}
					"with_if_exists" => {
						obj.insert(
							"if_exists".into(),
							Value::Bool(parse_bool(&call.args[0], &op_ctx)?),
						);
					}
					_ => return Err(invalid(&op_ctx, &format!("unsupported setter '.{method}'"))),
				}
			}
			Ok(Value::Object(obj))
		}
		"create_extension" if args.len() == 1 => {
			let mut obj = Map::new();
			obj.insert("type".into(), json!("CreateExtension"));
			obj.insert(
				"name".into(),
				Value::String(parse_string_literal_only(&args[0], &op_ctx)?),
			);
			for call in calls {
				let method = call.method.to_string();
				record_unique_setter(&mut seen, &method, &op_ctx)?;
				if call.args.len() != 1 {
					return Err(invalid(&op_ctx, &format!("'.{method}' takes 1 argument")));
				}
				match method.as_str() {
					"with_if_not_exists" => {
						obj.insert(
							"if_not_exists".into(),
							Value::Bool(parse_bool(&call.args[0], &op_ctx)?),
						);
					}
					"with_schema" => {
						obj.insert(
							"schema".into(),
							Value::String(parse_string_literal_only(&call.args[0], &op_ctx)?),
						);
					}
					_ => return Err(invalid(&op_ctx, &format!("unsupported setter '.{method}'"))),
				}
			}
			Ok(Value::Object(obj))
		}
		"drop_extension" if args.len() == 1 => {
			let mut obj = Map::new();
			obj.insert("type".into(), json!("DropExtension"));
			obj.insert(
				"name".into(),
				Value::String(parse_string_literal_only(&args[0], &op_ctx)?),
			);
			for call in calls {
				let method = call.method.to_string();
				record_unique_setter(&mut seen, &method, &op_ctx)?;
				if call.args.len() != 1 {
					return Err(invalid(&op_ctx, &format!("'.{method}' takes 1 argument")));
				}
				match method.as_str() {
					"with_if_exists" => {
						obj.insert(
							"if_exists".into(),
							Value::Bool(parse_bool(&call.args[0], &op_ctx)?),
						);
					}
					"with_cascade" => {
						obj.insert(
							"cascade".into(),
							Value::Bool(parse_bool(&call.args[0], &op_ctx)?),
						);
					}
					_ => return Err(invalid(&op_ctx, &format!("unsupported setter '.{method}'"))),
				}
			}
			Ok(Value::Object(obj))
		}
		"bulk_load" if args.len() == 2 => {
			let mut obj = Map::new();
			obj.insert("type".into(), json!("BulkLoad"));
			obj.insert(
				"table".into(),
				Value::String(parse_string_literal_only(&args[0], &op_ctx)?),
			);
			obj.insert(
				"source".into(),
				parse_bulk_load_source_value(&args[1], &format!("{op_ctx}.source"))?,
			);
			for call in calls {
				let method = call.method.to_string();
				record_unique_setter(&mut seen, &method, &op_ctx)?;
				if call.args.len() != 1 {
					return Err(invalid(&op_ctx, &format!("'.{method}' takes 1 argument")));
				}
				match method.as_str() {
					"with_format" => {
						obj.insert(
							"format".into(),
							Value::String(
								parse_unit_variant(
									&call.args[0],
									"BulkLoadFormat",
									&[("Text", "text"), ("Csv", "csv"), ("Binary", "binary")],
									&op_ctx,
								)?
								.to_string(),
							),
						);
					}
					"with_options" => {
						obj.insert(
							"options".into(),
							parse_bulk_load_options_value(&call.args[0], &op_ctx)?,
						);
					}
					_ => return Err(invalid(&op_ctx, &format!("unsupported setter '.{method}'"))),
				}
			}
			Ok(Value::Object(obj))
		}
		"set_auto_increment_value" if args.len() == 3 => {
			reject_setters(&calls, &op_ctx)?;
			Ok(json!({
				"type": "SetAutoIncrementValue",
				"table": parse_string_literal_only(&args[0], &op_ctx)?,
				"column": parse_string_literal_only(&args[1], &op_ctx)?,
				"value": parse_i64(&args[2], &op_ctx)?,
			}))
		}
		"create_composite_primary_key" if args.len() == 2 => {
			let mut obj = Map::new();
			obj.insert("type".into(), json!("CreateCompositePrimaryKey"));
			obj.insert(
				"table".into(),
				Value::String(parse_string_literal_only(&args[0], &op_ctx)?),
			);
			obj.insert(
				"columns".into(),
				parse_string_list(&args[1], &format!("{op_ctx}.columns"))?,
			);
			for call in calls {
				let method = call.method.to_string();
				record_unique_setter(&mut seen, &method, &op_ctx)?;
				if method == "with_constraint_name" && call.args.len() == 1 {
					obj.insert(
						"constraint_name".into(),
						Value::String(parse_string_literal_only(&call.args[0], &op_ctx)?),
					);
				} else {
					return Err(invalid(&op_ctx, &format!("unsupported setter '.{method}'")));
				}
			}
			Ok(Value::Object(obj))
		}
		"row_security" if args.len() == 1 => {
			reject_setters(&calls, &op_ctx)?;
			Ok(json!({
				"type": "RowSecurity",
				"operation": parse_row_security_operation_value(
					&args[0],
					&format!("{context}.RowSecurity"),
					assets,
				)?,
			}))
		}
		"sequence" if args.len() == 1 => {
			reject_setters(&calls, &op_ctx)?;
			Ok(json!({
				"type": "Sequence",
				"operation": parse_sequence_operation_value(
					&args[0],
					&format!("{context}.Sequence"),
				)?,
			}))
		}
		"identity" if args.len() == 1 => {
			reject_setters(&calls, &op_ctx)?;
			Ok(json!({
				"type": "Identity",
				"operation": parse_identity_operation_value(
					&args[0],
					&format!("{context}.Identity"),
				)?,
			}))
		}
		"privilege" if args.len() == 1 => {
			reject_setters(&calls, &op_ctx)?;
			Ok(json!({
				"type": "Privilege",
				"operation": parse_privilege_operation_value(
					&args[0],
					&format!("{context}.Privilege"),
				)?,
			}))
		}
		_ => Err(invalid(
			&context,
			&format!("unsupported Operation constructor '{item}' or wrong arity"),
		)),
	}
}

fn reject_setters(calls: &[&ExprMethodCall], context: &str) -> Result<()> {
	if let Some(call) = calls.first() {
		return Err(invalid(
			context,
			&format!("unsupported builder setter '.{}'", call.method),
		));
	}
	Ok(())
}

fn apply_index_setters(
	obj: &mut Map<String, Value>,
	calls: &[&ExprMethodCall],
	seen: &mut HashSet<String>,
	allow_name: bool,
	context: &str,
) -> Result<()> {
	for call in calls {
		let method = call.method.to_string();
		record_unique_setter(seen, &method, context)?;
		if call.args.len() != 1 {
			return Err(invalid(context, &format!("'.{method}' takes 1 argument")));
		}
		match method.as_str() {
			"with_name" if allow_name => {
				obj.insert(
					"name".into(),
					Value::String(parse_string_literal_only(&call.args[0], context)?),
				);
			}
			"with_columns" => {
				obj.insert(
					"columns".into(),
					parse_string_list(&call.args[0], &format!("{context}.columns"))?,
				);
			}
			"with_unique" => {
				obj.insert(
					"unique".into(),
					Value::Bool(parse_bool(&call.args[0], context)?),
				);
			}
			"with_index_type" => {
				obj.insert(
					"index_type".into(),
					parse_index_type_value(&call.args[0], &format!("{context}.index_type"))?,
				);
			}
			"with_where_clause" => {
				obj.insert(
					"where_clause".into(),
					Value::String(parse_string_literal_only(&call.args[0], context)?),
				);
			}
			"with_concurrently" => {
				obj.insert(
					"concurrently".into(),
					Value::Bool(parse_bool(&call.args[0], context)?),
				);
			}
			"with_expressions" => {
				obj.insert(
					"expressions".into(),
					parse_string_list(&call.args[0], &format!("{context}.expressions"))?,
				);
			}
			"with_mysql_options" => {
				obj.insert(
					"mysql_options".into(),
					parse_alter_table_options_value(&call.args[0], context)?,
				);
			}
			"with_operator_class" => {
				obj.insert(
					"operator_class".into(),
					Value::String(parse_string_literal_only(&call.args[0], context)?),
				);
			}
			_ => return Err(invalid(context, &format!("unsupported setter '.{method}'"))),
		}
	}
	Ok(())
}

// ============================================================================
// ColumnDefinition & GeneratedColumnDefinition
// ============================================================================

fn parse_column_definition_value(expr: &Expr, context: &str) -> Result<Value> {
	let (root, calls) = unwind_chain(expr, context, false)?;
	let Expr::Call(base_call) = root else {
		return Err(invalid(context, "expected ColumnDefinition::new(...)"));
	};
	let (owner, item) = call_owner_and_item(base_call, context)?;
	if owner != "ColumnDefinition" || item != "new" || base_call.args.len() != 2 {
		return Err(invalid(
			context,
			"expected ColumnDefinition::new(name, field_type)",
		));
	}
	let mut obj = Map::new();
	obj.insert(
		"name".into(),
		Value::String(parse_string_literal_only(&base_call.args[0], context)?),
	);
	obj.insert(
		"type_definition".into(),
		parse_field_type_value(&base_call.args[1], &format!("{context}.type_definition"))?,
	);
	let mut seen = HashSet::new();
	for call in calls {
		let method = call.method.to_string();
		record_unique_setter(&mut seen, &method, context)?;
		if call.args.len() != 1 {
			return Err(invalid(context, &format!("'.{method}' takes 1 argument")));
		}
		match method.as_str() {
			"with_not_null" => {
				obj.insert(
					"not_null".into(),
					Value::Bool(parse_bool(&call.args[0], context)?),
				);
			}
			"with_unique" => {
				obj.insert(
					"unique".into(),
					Value::Bool(parse_bool(&call.args[0], context)?),
				);
			}
			"with_primary_key" => {
				obj.insert(
					"primary_key".into(),
					Value::Bool(parse_bool(&call.args[0], context)?),
				);
			}
			"with_auto_increment" => {
				obj.insert(
					"auto_increment".into(),
					Value::Bool(parse_bool(&call.args[0], context)?),
				);
			}
			"with_default" => {
				obj.insert(
					"default".into(),
					Value::String(parse_string_literal_only(&call.args[0], context)?),
				);
			}
			"with_generated" => {
				obj.insert(
					"generated".into(),
					parse_generated_column_value(&call.args[0], &format!("{context}.generated"))?,
				);
			}
			"with_domain" => {
				obj.insert(
					"domain".into(),
					parse_field_domain_value(&call.args[0], &format!("{context}.domain"))?,
				);
			}
			"with_identity" => {
				obj.insert(
					"identity".into(),
					parse_identity_definition_value(&call.args[0], &format!("{context}.identity"))?,
				);
			}
			"with_sequence_default" => {
				obj.insert(
					"sequence_default".into(),
					parse_sequence_default_value(
						&call.args[0],
						&format!("{context}.sequence_default"),
					)?,
				);
			}
			_ => return Err(invalid(context, &format!("unsupported setter '.{method}'"))),
		}
	}
	Ok(Value::Object(obj))
}

fn parse_generated_column_value(expr: &Expr, context: &str) -> Result<Value> {
	let Expr::Call(call) = strip_wrappers(expr) else {
		return Err(invalid(
			context,
			"expected GeneratedColumnDefinition constructor",
		));
	};
	let (owner, item) = call_owner_and_item(call, context)?;
	if owner != "GeneratedColumnDefinition" || call.args.len() != 2 {
		return Err(invalid(
			context,
			"expected GeneratedColumnDefinition::{typed, raw_sql, tokens}(arg, storage)",
		));
	}
	let storage = parse_unit_variant(
		&call.args[1],
		"GeneratedStorage",
		&[("Stored", "stored"), ("Virtual", "virtual")],
		context,
	)?;
	match item.as_str() {
		"typed" => {
			let schema_expr = parse_schema_expr_format2(&call.args[0], context)?;
			let tokens = try_schema_expr_to_tokens(&schema_expr)
				.ok_or_else(|| {
					invalid(
						context,
						"unsupported SchemaExpr in GeneratedColumnDefinition",
					)
				})?
				.to_string();
			Ok(json!({
				"expr_tokens": tokens,
				"raw_sql": null,
				"storage": storage,
			}))
		}
		"raw_sql" => {
			let sql = parse_string_literal_only(&call.args[0], context)?;
			Ok(json!({
				"expr_tokens": null,
				"raw_sql": sql,
				"storage": storage,
			}))
		}
		"tokens" => {
			let tokens = parse_string_literal_only(&call.args[0], context)?;
			if super::parse_schema_expr_tokens(&tokens).is_none() {
				return Err(invalid(
					context,
					"GeneratedColumnDefinition::tokens contains unsupported expression tokens",
				));
			}
			Ok(json!({
				"expr_tokens": tokens,
				"raw_sql": null,
				"storage": storage,
			}))
		}
		_ => Err(invalid(
			context,
			&format!("unsupported GeneratedColumnDefinition constructor '{item}'"),
		)),
	}
}

/// Parses a strict Format-2 `SchemaExpr` iteratively over `.binary` / `.cast` chains.
fn parse_schema_expr_format2(expr: &Expr, context: &str) -> Result<SchemaExpr> {
	let (root, calls) = unwind_chain(expr, context, false)?;
	let Expr::Call(base_call) = root else {
		return Err(invalid(context, "expected SchemaExpr constructor"));
	};
	let (owner, item) = call_owner_and_item(base_call, context)?;
	if owner != "SchemaExpr" {
		return Err(invalid(
			context,
			&format!("expected SchemaExpr constructor, found {owner}"),
		));
	}
	let mut current = match item.as_str() {
		"col" if base_call.args.len() == 1 => {
			SchemaExpr::col(parse_string_literal_only(&base_call.args[0], context)?)
		}
		"val" if base_call.args.len() == 1 => {
			SchemaExpr::Value(parse_schema_value_format2(&base_call.args[0], context)?)
		}
		"concat" if base_call.args.len() == 1 => {
			let items = parse_schema_expr_list_format2(&base_call.args[0], context)?;
			SchemaExpr::concat(items)
		}
		"coalesce" if base_call.args.len() == 1 => {
			let items = parse_schema_expr_list_format2(&base_call.args[0], context)?;
			if items.is_empty() {
				return Err(invalid(
					context,
					"SchemaExpr::coalesce requires at least one argument",
				));
			}
			SchemaExpr::coalesce(items)
		}
		"function" if base_call.args.len() == 2 => {
			let func = match parse_unit_variant(
				&base_call.args[0],
				"SchemaFunc",
				&[("Concat", "Concat"), ("Coalesce", "Coalesce")],
				context,
			)? {
				"Concat" => SchemaFunc::Concat,
				_ => SchemaFunc::Coalesce,
			};
			let items = parse_schema_expr_list_format2(&base_call.args[1], context)?;
			if func == SchemaFunc::Coalesce && items.is_empty() {
				return Err(invalid(
					context,
					"SchemaExpr::function(SchemaFunc::Coalesce, ...) requires at least one argument",
				));
			}
			SchemaExpr::function(func, items)
		}
		"null_bool" if base_call.args.is_empty() => SchemaExpr::null_bool(),
		"null_i8" if base_call.args.is_empty() => SchemaExpr::null_i8(),
		"null_i16" if base_call.args.is_empty() => SchemaExpr::null_i16(),
		"null_i32" if base_call.args.is_empty() => SchemaExpr::null_i32(),
		"null_i64" if base_call.args.is_empty() => SchemaExpr::null_i64(),
		"null_u8" if base_call.args.is_empty() => SchemaExpr::null_u8(),
		"null_u16" if base_call.args.is_empty() => SchemaExpr::null_u16(),
		"null_u32" if base_call.args.is_empty() => SchemaExpr::null_u32(),
		"null_u64" if base_call.args.is_empty() => SchemaExpr::null_u64(),
		"null_f32" if base_call.args.is_empty() => SchemaExpr::null_f32(),
		"null_f64" if base_call.args.is_empty() => SchemaExpr::null_f64(),
		"null_char" if base_call.args.is_empty() => SchemaExpr::null_char(),
		"null_string" if base_call.args.is_empty() => SchemaExpr::null_string(),
		_ => {
			return Err(invalid(
				context,
				&format!("unsupported SchemaExpr constructor '{item}'"),
			));
		}
	};

	for call in calls {
		match call.method.to_string().as_str() {
			"binary" if call.args.len() == 2 => {
				let op = match parse_unit_variant(
					&call.args[0],
					"SchemaBinOper",
					&[
						("Add", "Add"),
						("Sub", "Sub"),
						("Mul", "Mul"),
						("Div", "Div"),
					],
					context,
				)? {
					"Add" => SchemaBinOper::Add,
					"Sub" => SchemaBinOper::Sub,
					"Mul" => SchemaBinOper::Mul,
					_ => SchemaBinOper::Div,
				};
				let right = parse_schema_expr_format2(&call.args[1], context)?;
				current = current.binary(op, right);
			}
			"cast" if call.args.len() == 1 => {
				let ty = parse_query_column_type_format2(&call.args[0], context)?;
				current = current.cast(ty);
			}
			other => {
				return Err(invalid(
					context,
					&format!("unsupported SchemaExpr method '.{other}'"),
				));
			}
		}
	}
	Ok(current)
}

fn parse_schema_expr_list_format2(expr: &Expr, context: &str) -> Result<Vec<SchemaExpr>> {
	let elements = parse_list_elements(expr, context)?;
	elements
		.iter()
		.map(|elem| parse_schema_expr_format2(elem, context))
		.collect()
}

fn parse_schema_value_format2(expr: &Expr, context: &str) -> Result<QueryValue> {
	let stripped = strip_wrappers(expr);
	// Format-2 explicitly forbids `Option::<T>::None` (use `SchemaExpr::null_*()` instead).
	if matches!(stripped, Expr::Path(_)) {
		return Err(invalid(
			context,
			"SchemaExpr::val requires a scalar literal in Format 2; use SchemaExpr::null_*() for typed nulls",
		));
	}
	if let Ok(text) = parse_string_literal_only(stripped, context) {
		return Ok(QueryValue::String(Some(Box::new(text))));
	}
	match stripped {
		Expr::Lit(expr_lit) => match &expr_lit.lit {
			syn::Lit::Bool(value) => Ok(QueryValue::Bool(Some(value.value))),
			syn::Lit::Char(value) => Ok(QueryValue::Char(Some(value.value()))),
			syn::Lit::Int(lit_int) => parse_positive_schema_int(lit_int, context),
			syn::Lit::Float(lit_float) => parse_schema_float(lit_float, false, context),
			_ => Err(invalid(context, "unsupported SchemaExpr::val literal")),
		},
		Expr::Unary(unary) if matches!(unary.op, syn::UnOp::Neg(_)) => {
			match strip_wrappers(&unary.expr) {
				Expr::Lit(syn::ExprLit {
					lit: syn::Lit::Int(lit_int),
					..
				}) => parse_negative_schema_int(lit_int, context),
				Expr::Lit(syn::ExprLit {
					lit: syn::Lit::Float(lit_float),
					..
				}) => parse_schema_float(lit_float, true, context),
				_ => Err(invalid(
					context,
					"unsupported negated SchemaExpr::val literal",
				)),
			}
		}
		_ => Err(invalid(context, "unsupported SchemaExpr::val expression")),
	}
}

fn parse_positive_schema_int(lit_int: &syn::LitInt, context: &str) -> Result<QueryValue> {
	match lit_int.suffix() {
		"i8" => lit_int
			.base10_parse::<i8>()
			.map(|v| QueryValue::TinyInt(Some(v))),
		"i16" => lit_int
			.base10_parse::<i16>()
			.map(|v| QueryValue::SmallInt(Some(v))),
		"i32" => lit_int
			.base10_parse::<i32>()
			.map(|v| QueryValue::Int(Some(v))),
		"i64" => lit_int
			.base10_parse::<i64>()
			.map(|v| QueryValue::BigInt(Some(v))),
		"u8" => lit_int
			.base10_parse::<u8>()
			.map(|v| QueryValue::TinyUnsigned(Some(v))),
		"u16" => lit_int
			.base10_parse::<u16>()
			.map(|v| QueryValue::SmallUnsigned(Some(v))),
		"u32" => lit_int
			.base10_parse::<u32>()
			.map(|v| QueryValue::Unsigned(Some(v))),
		"u64" => lit_int
			.base10_parse::<u64>()
			.map(|v| QueryValue::BigUnsigned(Some(v))),
		"" => lit_int
			.base10_parse::<i32>()
			.map(|v| QueryValue::Int(Some(v)))
			.or_else(|_| {
				lit_int
					.base10_parse::<i64>()
					.map(|v| QueryValue::BigInt(Some(v)))
			}),
		_ => {
			return Err(invalid(
				context,
				"unsupported integer suffix in SchemaExpr::val",
			));
		}
	}
	.map_err(|_| invalid(context, "integer literal out of range in SchemaExpr::val"))
}

fn parse_negative_schema_int(lit_int: &syn::LitInt, context: &str) -> Result<QueryValue> {
	let magnitude = lit_int
		.base10_parse::<u64>()
		.map_err(|_| invalid(context, "negative integer literal out of range"))?;
	let value = -i128::from(magnitude);
	match lit_int.suffix() {
		"i8" => i8::try_from(value)
			.map(|v| QueryValue::TinyInt(Some(v)))
			.map_err(|_| invalid(context, "i8 literal out of range")),
		"i16" => i16::try_from(value)
			.map(|v| QueryValue::SmallInt(Some(v)))
			.map_err(|_| invalid(context, "i16 literal out of range")),
		"i32" => i32::try_from(value)
			.map(|v| QueryValue::Int(Some(v)))
			.map_err(|_| invalid(context, "i32 literal out of range")),
		"i64" => i64::try_from(value)
			.map(|v| QueryValue::BigInt(Some(v)))
			.map_err(|_| invalid(context, "i64 literal out of range")),
		"" => i32::try_from(value)
			.map(|v| QueryValue::Int(Some(v)))
			.or_else(|_| i64::try_from(value).map(|v| QueryValue::BigInt(Some(v))))
			.map_err(|_| invalid(context, "negative integer literal out of range")),
		_ => Err(invalid(
			context,
			"unsupported negative integer suffix in SchemaExpr::val",
		)),
	}
}

fn parse_schema_float(
	lit_float: &syn::LitFloat,
	negate: bool,
	context: &str,
) -> Result<QueryValue> {
	match lit_float.suffix() {
		"f32" => {
			let value = lit_float
				.base10_parse::<f32>()
				.map_err(|_| invalid(context, "invalid f32 literal"))?;
			let value = if negate { -value } else { value };
			if !value.is_finite() {
				return Err(invalid(context, "non-finite f32 literal is unsupported"));
			}
			Ok(QueryValue::Float(Some(value)))
		}
		"f64" | "" => {
			let value = lit_float
				.base10_parse::<f64>()
				.map_err(|_| invalid(context, "invalid f64 literal"))?;
			let value = if negate { -value } else { value };
			if !value.is_finite() {
				return Err(invalid(context, "non-finite f64 literal is unsupported"));
			}
			Ok(QueryValue::Double(Some(value)))
		}
		_ => Err(invalid(
			context,
			"unsupported float suffix in SchemaExpr::val",
		)),
	}
}

fn parse_query_column_type_format2(expr: &Expr, context: &str) -> Result<ColumnType> {
	match strip_wrappers(expr) {
		Expr::Path(_) => {
			let variant = parse_unit_variant(
				expr,
				"ColumnType",
				&[
					("Text", "Text"),
					("TinyInteger", "TinyInteger"),
					("SmallInteger", "SmallInteger"),
					("Integer", "Integer"),
					("BigInteger", "BigInteger"),
					("Float", "Float"),
					("Double", "Double"),
					("Boolean", "Boolean"),
					("Date", "Date"),
					("Time", "Time"),
					("DateTime", "DateTime"),
					("Timestamp", "Timestamp"),
					("TimestampWithTimeZone", "TimestampWithTimeZone"),
					("Blob", "Blob"),
					("Uuid", "Uuid"),
					("Json", "Json"),
					("Jsonb", "Jsonb"),
				],
				context,
			)?;
			Ok(match variant {
				"Text" => ColumnType::Text,
				"TinyInteger" => ColumnType::TinyInteger,
				"SmallInteger" => ColumnType::SmallInteger,
				"Integer" => ColumnType::Integer,
				"BigInteger" => ColumnType::BigInteger,
				"Float" => ColumnType::Float,
				"Double" => ColumnType::Double,
				"Boolean" => ColumnType::Boolean,
				"Date" => ColumnType::Date,
				"Time" => ColumnType::Time,
				"DateTime" => ColumnType::DateTime,
				"Timestamp" => ColumnType::Timestamp,
				"TimestampWithTimeZone" => ColumnType::TimestampWithTimeZone,
				"Blob" => ColumnType::Blob,
				"Uuid" => ColumnType::Uuid,
				"Json" => ColumnType::Json,
				_ => ColumnType::Jsonb,
			})
		}
		Expr::Call(call) => {
			let (owner, item) = call_owner_and_item(call, context)?;
			if owner != "ColumnType" {
				return Err(invalid(
					context,
					&format!("expected ColumnType constructor, found {owner}"),
				));
			}
			match item.as_str() {
				"char_len" if call.args.len() == 1 => {
					Ok(ColumnType::char_len(parse_u32(&call.args[0], context)?))
				}
				"char_unbounded" if call.args.is_empty() => Ok(ColumnType::char_unbounded()),
				"string_len" if call.args.len() == 1 => {
					Ok(ColumnType::string_len(parse_u32(&call.args[0], context)?))
				}
				"string_unbounded" if call.args.is_empty() => Ok(ColumnType::string_unbounded()),
				"decimal_len" if call.args.len() == 2 => Ok(ColumnType::decimal_len(
					parse_u32(&call.args[0], context)?,
					parse_u32(&call.args[1], context)?,
				)),
				"decimal_unbounded" if call.args.is_empty() => Ok(ColumnType::decimal_unbounded()),
				"binary_len" if call.args.len() == 1 => {
					Ok(ColumnType::binary_len(parse_u32(&call.args[0], context)?))
				}
				"binary_unbounded" if call.args.is_empty() => Ok(ColumnType::binary_unbounded()),
				"var_binary" if call.args.len() == 1 => {
					Ok(ColumnType::var_binary(parse_u32(&call.args[0], context)?))
				}
				"array" if call.args.len() == 1 => Ok(ColumnType::array(
					parse_query_column_type_format2(&call.args[0], context)?,
				)),
				#[cfg(feature = "pgvector")]
				"vector" if call.args.len() == 1 => Ok(ColumnType::vector(parse_u32(&call.args[0], context)?)),
				"custom" if call.args.len() == 1 => Ok(ColumnType::custom(
					parse_string_literal_only(&call.args[0], context)?,
				)),
				_ => Err(invalid(
					context,
					&format!("unsupported ColumnType constructor '{item}'"),
				)),
			}
		}
		_ => Err(invalid(context, "expected ColumnType expression")),
	}
}

// ============================================================================
// Constraint, FieldType, IndexType, FieldDomain
// ============================================================================

fn parse_foreign_key_action_value(expr: &Expr, context: &str) -> Result<Value> {
	let variant = parse_unit_variant(
		expr,
		"ForeignKeyAction",
		&[
			("Restrict", "Restrict"),
			("Cascade", "Cascade"),
			("SetNull", "SetNull"),
			("NoAction", "NoAction"),
			("SetDefault", "SetDefault"),
		],
		context,
	)?;
	Ok(Value::String(variant.to_string()))
}

fn parse_deferrable_option_value(expr: &Expr, context: &str) -> Result<Value> {
	let variant = parse_unit_variant(
		expr,
		"DeferrableOption",
		&[("Immediate", "immediate"), ("Deferred", "deferred")],
		context,
	)?;
	Ok(Value::String(variant.to_string()))
}

fn parse_constraint_value(expr: &Expr, context: &str) -> Result<Value> {
	let expr = unwrap_enum_from(expr, &["Constraint"], context)?;
	let (root, calls) = unwind_chain(expr, context, true)?;
	let Expr::Call(base_call) = root else {
		return Err(invalid(context, "expected Constraint constructor"));
	};
	let (owner, item) = call_owner_and_item(base_call, context)?;
	if owner != "Constraint" {
		return Err(invalid(
			context,
			&format!("expected Constraint constructor, found {owner}"),
		));
	}
	let args = &base_call.args;
	let mut seen = HashSet::new();
	match item.as_str() {
		"primary_key" if args.len() == 2 => {
			reject_setters(&calls, context)?;
			Ok(json!({
				"type": "PrimaryKey",
				"name": parse_string_literal_only(&args[0], context)?,
				"columns": parse_string_list(&args[1], context)?,
			}))
		}
		"foreign_key" if args.len() == 6 => {
			let mut obj = Map::new();
			obj.insert("type".into(), json!("ForeignKey"));
			obj.insert(
				"name".into(),
				Value::String(parse_string_literal_only(&args[0], context)?),
			);
			obj.insert("columns".into(), parse_string_list(&args[1], context)?);
			obj.insert(
				"referenced_table".into(),
				Value::String(parse_string_literal_only(&args[2], context)?),
			);
			obj.insert(
				"referenced_columns".into(),
				parse_string_list(&args[3], context)?,
			);
			obj.insert(
				"on_delete".into(),
				parse_foreign_key_action_value(&args[4], context)?,
			);
			obj.insert(
				"on_update".into(),
				parse_foreign_key_action_value(&args[5], context)?,
			);
			for call in calls {
				let method = call.method.to_string();
				record_unique_setter(&mut seen, &method, context)?;
				if method == "with_deferrable" && call.args.len() == 1 {
					obj.insert(
						"deferrable".into(),
						parse_deferrable_option_value(&call.args[0], context)?,
					);
				} else {
					return Err(invalid(context, &format!("unsupported setter '.{method}'")));
				}
			}
			Ok(Value::Object(obj))
		}
		"unique" if args.len() == 2 => {
			reject_setters(&calls, context)?;
			Ok(json!({
				"type": "Unique",
				"name": parse_string_literal_only(&args[0], context)?,
				"columns": parse_string_list(&args[1], context)?,
			}))
		}
		"check" if args.len() == 2 => {
			reject_setters(&calls, context)?;
			Ok(json!({
				"type": "Check",
				"name": parse_string_literal_only(&args[0], context)?,
				"expression": parse_string_literal_only(&args[1], context)?,
			}))
		}
		"enum_domain" if args.len() == 3 => {
			reject_setters(&calls, context)?;
			Ok(json!({
				"type": "EnumDomain",
				"name": parse_string_literal_only(&args[0], context)?,
				"column": parse_string_literal_only(&args[1], context)?,
				"domain": parse_field_domain_value(&args[2], context)?,
			}))
		}
		"one_to_one" if args.len() == 6 => {
			let mut obj = Map::new();
			obj.insert("type".into(), json!("OneToOne"));
			obj.insert(
				"name".into(),
				Value::String(parse_string_literal_only(&args[0], context)?),
			);
			obj.insert(
				"column".into(),
				Value::String(parse_string_literal_only(&args[1], context)?),
			);
			obj.insert(
				"referenced_table".into(),
				Value::String(parse_string_literal_only(&args[2], context)?),
			);
			obj.insert(
				"referenced_column".into(),
				Value::String(parse_string_literal_only(&args[3], context)?),
			);
			obj.insert(
				"on_delete".into(),
				parse_foreign_key_action_value(&args[4], context)?,
			);
			obj.insert(
				"on_update".into(),
				parse_foreign_key_action_value(&args[5], context)?,
			);
			for call in calls {
				let method = call.method.to_string();
				record_unique_setter(&mut seen, &method, context)?;
				if method == "with_deferrable" && call.args.len() == 1 {
					obj.insert(
						"deferrable".into(),
						parse_deferrable_option_value(&call.args[0], context)?,
					);
				} else {
					return Err(invalid(context, &format!("unsupported setter '.{method}'")));
				}
			}
			Ok(Value::Object(obj))
		}
		"many_to_many" if args.len() == 5 => {
			reject_setters(&calls, context)?;
			Ok(json!({
				"type": "ManyToMany",
				"name": parse_string_literal_only(&args[0], context)?,
				"through_table": parse_string_literal_only(&args[1], context)?,
				"source_column": parse_string_literal_only(&args[2], context)?,
				"target_column": parse_string_literal_only(&args[3], context)?,
				"target_table": parse_string_literal_only(&args[4], context)?,
			}))
		}
		"exclude" if args.len() == 2 => {
			let pairs = parse_string_pair_list(&args[1], context)?;
			let elements = pairs
				.into_iter()
				.map(|(col, op)| json!([col, op]))
				.collect::<Vec<_>>();
			let mut obj = Map::new();
			obj.insert("type".into(), json!("Exclude"));
			obj.insert(
				"name".into(),
				Value::String(parse_string_literal_only(&args[0], context)?),
			);
			obj.insert("elements".into(), Value::Array(elements));
			for call in calls {
				let method = call.method.to_string();
				record_unique_setter(&mut seen, &method, context)?;
				if call.args.len() != 1 {
					return Err(invalid(context, &format!("'.{method}' takes 1 argument")));
				}
				match method.as_str() {
					"with_using" => {
						obj.insert(
							"using".into(),
							Value::String(parse_string_literal_only(&call.args[0], context)?),
						);
					}
					"with_where_clause" => {
						obj.insert(
							"where_clause".into(),
							Value::String(parse_string_literal_only(&call.args[0], context)?),
						);
					}
					_ => return Err(invalid(context, &format!("unsupported setter '.{method}'"))),
				}
			}
			Ok(Value::Object(obj))
		}
		_ => Err(invalid(
			context,
			&format!("unsupported Constraint constructor '{item}'"),
		)),
	}
}

fn parse_field_type_value(expr: &Expr, context: &str) -> Result<Value> {
	let expr = unwrap_enum_from(expr, &["FieldType"], context)?;
	let (root, calls) = unwind_chain(expr, context, true)?;
	if let Expr::Path(_) = root {
		reject_setters(&calls, context)?;
		let variant = parse_unit_variant(
			root,
			"FieldType",
			&[
				("BigInteger", "BigInteger"),
				("Integer", "Integer"),
				("SmallInteger", "SmallInteger"),
				("TinyInt", "TinyInt"),
				("MediumInt", "MediumInt"),
				("Text", "Text"),
				("TinyText", "TinyText"),
				("MediumText", "MediumText"),
				("LongText", "LongText"),
				("Date", "Date"),
				("Time", "Time"),
				("DateTime", "DateTime"),
				("TimestampTz", "TimestampTz"),
				("Float", "Float"),
				("Double", "Double"),
				("Real", "Real"),
				("Boolean", "Boolean"),
				("Binary", "Binary"),
				("Blob", "Blob"),
				("TinyBlob", "TinyBlob"),
				("MediumBlob", "MediumBlob"),
				("LongBlob", "LongBlob"),
				("Bytea", "Bytea"),
				("Json", "Json"),
				("Jsonb", "Jsonb"),
				("HStore", "HStore"),
				("CIText", "CIText"),
				("Int4Range", "Int4Range"),
				("Int8Range", "Int8Range"),
				("NumRange", "NumRange"),
				("DateRange", "DateRange"),
				("TsRange", "TsRange"),
				("TsTzRange", "TsTzRange"),
				("TsVector", "TsVector"),
				("TsQuery", "TsQuery"),
				("Uuid", "Uuid"),
				("Year", "Year"),
			],
			context,
		)?;
		return Ok(Value::String(variant.to_string()));
	}

	let Expr::Call(base_call) = root else {
		return Err(invalid(
			context,
			"expected FieldType variant or constructor",
		));
	};
	let (owner, item) = call_owner_and_item(base_call, context)?;
	if owner != "FieldType" {
		return Err(invalid(
			context,
			&format!("expected FieldType constructor, found {owner}"),
		));
	}
	let args = &base_call.args;
	let mut seen = HashSet::new();
	match item.as_str() {
		"char" if args.len() == 1 => {
			reject_setters(&calls, context)?;
			Ok(json!({ "Char": parse_u32(&args[0], context)? }))
		}
		"varchar" if args.len() == 1 => {
			reject_setters(&calls, context)?;
			Ok(json!({ "VarChar": parse_u32(&args[0], context)? }))
		}
		"decimal" if args.len() == 2 => {
			reject_setters(&calls, context)?;
			Ok(json!({
				"Decimal": {
					"precision": parse_u32(&args[0], context)?,
					"scale": parse_u32(&args[1], context)?,
				}
			}))
		}
		"array" if args.len() == 1 => {
			reject_setters(&calls, context)?;
			Ok(json!({ "Array": parse_field_type_value(&args[0], context)? }))
		}
		#[cfg(feature = "pgvector")]
		"vector" if args.len() == 1 => {
			reject_setters(&calls, context)?;
			Ok(json!({ "Vector": { "dimensions": parse_usize(&args[0], context)? } }))
		}
		"enum_values" if args.len() == 1 => {
			reject_setters(&calls, context)?;
			Ok(json!({ "Enum": { "values": parse_string_list(&args[0], context)? } }))
		}
		"set" if args.len() == 1 => {
			reject_setters(&calls, context)?;
			Ok(json!({ "Set": { "values": parse_string_list(&args[0], context)? } }))
		}
		"foreign_key" if args.len() == 3 => {
			reject_setters(&calls, context)?;
			Ok(json!({
				"ForeignKey": {
					"to_table": parse_string_literal_only(&args[0], context)?,
					"to_field": parse_string_literal_only(&args[1], context)?,
					"on_delete": parse_foreign_key_action_value(&args[2], context)?,
				}
			}))
		}
		"one_to_one" if args.len() == 3 => {
			reject_setters(&calls, context)?;
			Ok(json!({
				"OneToOne": {
					"to": parse_string_literal_only(&args[0], context)?,
					"on_delete": parse_foreign_key_action_value(&args[1], context)?,
					"on_update": parse_foreign_key_action_value(&args[2], context)?,
				}
			}))
		}
		"many_to_many" if args.len() == 1 => {
			let mut inner = Map::new();
			inner.insert(
				"to".into(),
				Value::String(parse_string_literal_only(&args[0], context)?),
			);
			for call in calls {
				let method = call.method.to_string();
				record_unique_setter(&mut seen, &method, context)?;
				if method == "with_through" && call.args.len() == 1 {
					inner.insert(
						"through".into(),
						Value::String(parse_string_literal_only(&call.args[0], context)?),
					);
				} else {
					return Err(invalid(context, &format!("unsupported setter '.{method}'")));
				}
			}
			Ok(json!({ "ManyToMany": Value::Object(inner) }))
		}
		"custom" if args.len() == 1 => {
			reject_setters(&calls, context)?;
			Ok(json!({ "Custom": parse_string_literal_only(&args[0], context)? }))
		}
		_ => Err(invalid(
			context,
			&format!("unsupported FieldType constructor '{item}'"),
		)),
	}
}

fn parse_index_type_value(expr: &Expr, context: &str) -> Result<Value> {
	let expr = unwrap_enum_from(expr, &["IndexType"], context)?;
	let (root, calls) = unwind_chain(expr, context, true)?;
	if let Expr::Path(_) = root {
		reject_setters(&calls, context)?;
		let variant = parse_unit_variant(
			root,
			"IndexType",
			&[
				("BTree", "btree"),
				("Hash", "hash"),
				("Gin", "gin"),
				("Gist", "gist"),
				("Brin", "brin"),
				("Fulltext", "fulltext"),
				("Spatial", "spatial"),
			],
			context,
		)?;
		return Ok(Value::String(variant.to_string()));
	}
	#[cfg(feature = "pgvector")]
	if let Expr::Call(base_call) = root {
		let (owner, item) = call_owner_and_item(base_call, context)?;
		if owner != "IndexType" || !base_call.args.is_empty() {
			return Err(invalid(context, "unsupported IndexType constructor"));
		}
		let mut seen = HashSet::new();
		match item.as_str() {
			"hnsw" => {
				let mut inner = Map::new();
				for call in calls {
					let method = call.method.to_string();
					record_unique_setter(&mut seen, &method, context)?;
					if call.args.len() != 1 {
						return Err(invalid(context, &format!("'.{method}' takes 1 argument")));
					}
					match method.as_str() {
						"with_m" => {
							inner.insert("m".into(), json!(parse_u16(&call.args[0], context)?));
						}
						"with_ef_construction" => {
							inner.insert(
								"ef_construction".into(),
								json!(parse_u16(&call.args[0], context)?),
							);
						}
						_ => {
							return Err(invalid(
								context,
								&format!("unsupported setter '.{method}'"),
							));
						}
					}
				}
				return Ok(json!({ "hnsw": Value::Object(inner) }));
			}
			"ivfflat" => {
				let mut inner = Map::new();
				for call in calls {
					let method = call.method.to_string();
					record_unique_setter(&mut seen, &method, context)?;
					if method == "with_lists" && call.args.len() == 1 {
						inner.insert("lists".into(), json!(parse_u32(&call.args[0], context)?));
					} else {
						return Err(invalid(context, &format!("unsupported setter '.{method}'")));
					}
				}
				return Ok(json!({ "ivfflat": Value::Object(inner) }));
			}
			_ => {}
		}
	}
	Err(invalid(context, "unsupported IndexType expression"))
}

fn parse_field_domain_value(expr: &Expr, context: &str) -> Result<Value> {
	let expr = unwrap_enum_from(expr, &["FieldDomain"], context)?;
	let (root, calls) = unwind_chain(expr, context, true)?;
	reject_setters(&calls, context)?;
	let Expr::Call(call) = root else {
		return Err(invalid(context, "expected FieldDomain::enum_domain(...)"));
	};
	let (owner, item) = call_owner_and_item(call, context)?;
	if owner != "FieldDomain" || item != "enum_domain" || call.args.len() != 2 {
		return Err(invalid(
			context,
			"expected FieldDomain::enum_domain(repr, values)",
		));
	}
	let repr = parse_unit_variant(
		&call.args[0],
		"ModelEnumRepr",
		&[("String", "String"), ("I32", "I32")],
		context,
	)?;
	let elems = parse_list_elements(&call.args[1], context)?;
	let values = elems
		.iter()
		.map(|e| parse_model_enum_value(e, context))
		.collect::<Result<Vec<_>>>()?;
	Ok(json!({
		"Enum": {
			"repr": repr,
			"values": values,
		}
	}))
}

fn parse_model_enum_value(expr: &Expr, context: &str) -> Result<Value> {
	let Expr::Call(call) = strip_wrappers(expr) else {
		return Err(invalid(context, "expected ModelEnumValue constructor"));
	};
	let (owner, item) = call_owner_and_item(call, context)?;
	if owner != "ModelEnumValue" || call.args.len() != 1 {
		return Err(invalid(context, "expected ModelEnumValue constructor"));
	}
	match item.as_str() {
		"string" => Ok(json!({ "String": parse_string_literal_only(&call.args[0], context)? })),
		"i32" => Ok(json!({ "I32": parse_i32(&call.args[0], context)? })),
		_ => Err(invalid(
			context,
			&format!("unsupported ModelEnumValue constructor '{item}'"),
		)),
	}
}

// ============================================================================
// Table options, partitioning, interleave, bulk load
// ============================================================================

fn parse_alter_table_options_value(expr: &Expr, context: &str) -> Result<Value> {
	let (root, calls) = unwind_chain(expr, context, false)?;
	let Expr::Call(base_call) = root else {
		return Err(invalid(context, "expected AlterTableOptions::new()"));
	};
	let (owner, item) = call_owner_and_item(base_call, context)?;
	if owner != "AlterTableOptions" || item != "new" || !base_call.args.is_empty() {
		return Err(invalid(context, "expected AlterTableOptions::new()"));
	}
	let mut obj = Map::new();
	let mut seen = HashSet::new();
	for call in calls {
		let method = call.method.to_string();
		record_unique_setter(&mut seen, &method, context)?;
		if call.args.len() != 1 {
			return Err(invalid(context, &format!("'.{method}' takes 1 argument")));
		}
		match method.as_str() {
			"with_algorithm" => {
				let alg = parse_unit_variant(
					&call.args[0],
					"MySqlAlgorithm",
					&[
						("Instant", "INSTANT"),
						("Inplace", "INPLACE"),
						("Copy", "COPY"),
						("Default", "DEFAULT"),
					],
					context,
				)?;
				obj.insert("algorithm".into(), Value::String(alg.to_string()));
			}
			"with_lock" => {
				let lock = parse_unit_variant(
					&call.args[0],
					"MySqlLock",
					&[
						("None", "NONE"),
						("Shared", "SHARED"),
						("Exclusive", "EXCLUSIVE"),
						("Default", "DEFAULT"),
					],
					context,
				)?;
				obj.insert("lock".into(), Value::String(lock.to_string()));
			}
			_ => return Err(invalid(context, &format!("unsupported setter '.{method}'"))),
		}
	}
	Ok(Value::Object(obj))
}

fn parse_interleave_spec_value(expr: &Expr, context: &str) -> Result<Value> {
	let Expr::Call(call) = strip_wrappers(expr) else {
		return Err(invalid(context, "expected InterleaveSpec::new(...)"));
	};
	let (owner, item) = call_owner_and_item(call, context)?;
	if owner != "InterleaveSpec" || item != "new" || call.args.len() != 2 {
		return Err(invalid(
			context,
			"expected InterleaveSpec::new(parent_table, parent_columns)",
		));
	}
	Ok(json!({
		"parent_table": parse_string_literal_only(&call.args[0], context)?,
		"parent_columns": parse_string_list(&call.args[1], context)?,
	}))
}

fn parse_partition_values_value(expr: &Expr, context: &str) -> Result<Value> {
	let Expr::Call(call) = strip_wrappers(expr) else {
		return Err(invalid(context, "expected PartitionValues constructor"));
	};
	let (owner, item) = call_owner_and_item(call, context)?;
	if owner != "PartitionValues" || call.args.len() != 1 {
		return Err(invalid(context, "expected PartitionValues constructor"));
	}
	match item.as_str() {
		"less_than" => Ok(json!({
			"type": "LessThan",
			"value": parse_string_literal_only(&call.args[0], context)?,
		})),
		"list_in" => Ok(json!({
			"type": "In",
			"value": parse_string_list(&call.args[0], context)?,
		})),
		"modulo_count" => Ok(json!({
			"type": "ModuloCount",
			"value": parse_u32(&call.args[0], context)?,
		})),
		_ => Err(invalid(
			context,
			&format!("unsupported PartitionValues constructor '{item}'"),
		)),
	}
}

fn parse_partition_def_value(expr: &Expr, context: &str) -> Result<Value> {
	let Expr::Call(call) = strip_wrappers(expr) else {
		return Err(invalid(context, "expected PartitionDef constructor"));
	};
	let (owner, item) = call_owner_and_item(call, context)?;
	if owner != "PartitionDef" {
		return Err(invalid(context, "expected PartitionDef constructor"));
	}
	match item.as_str() {
		"new" if call.args.len() == 2 => Ok(json!({
			"name": parse_string_literal_only(&call.args[0], context)?,
			"values": parse_partition_values_value(&call.args[1], context)?,
		})),
		"less_than" if call.args.len() == 2 => Ok(json!({
			"name": parse_string_literal_only(&call.args[0], context)?,
			"values": {
				"type": "LessThan",
				"value": parse_string_literal_only(&call.args[1], context)?,
			},
		})),
		"maxvalue" if call.args.len() == 1 => Ok(json!({
			"name": parse_string_literal_only(&call.args[0], context)?,
			"values": {
				"type": "LessThan",
				"value": "MAXVALUE",
			},
		})),
		"list_in" if call.args.len() == 2 => Ok(json!({
			"name": parse_string_literal_only(&call.args[0], context)?,
			"values": {
				"type": "In",
				"value": parse_string_list(&call.args[1], context)?,
			},
		})),
		_ => Err(invalid(
			context,
			&format!("unsupported PartitionDef constructor '{item}'"),
		)),
	}
}

fn parse_partition_options_value(expr: &Expr, context: &str) -> Result<Value> {
	let Expr::Call(call) = strip_wrappers(expr) else {
		return Err(invalid(context, "expected PartitionOptions constructor"));
	};
	let (owner, item) = call_owner_and_item(call, context)?;
	if owner != "PartitionOptions" {
		return Err(invalid(context, "expected PartitionOptions constructor"));
	}
	let parse_defs = |expr: &Expr| -> Result<Value> {
		let elems = parse_list_elements(expr, context)?;
		let defs = elems
			.iter()
			.map(|e| parse_partition_def_value(e, context))
			.collect::<Result<Vec<_>>>()?;
		Ok(Value::Array(defs))
	};
	match item.as_str() {
		"new" if call.args.len() == 3 => {
			let kind = parse_unit_variant(
				&call.args[0],
				"PartitionType",
				&[
					("Range", "RANGE"),
					("List", "LIST"),
					("Hash", "HASH"),
					("Key", "KEY"),
				],
				context,
			)?;
			Ok(json!({
				"partition_type": kind,
				"column": parse_string_literal_only(&call.args[1], context)?,
				"partitions": parse_defs(&call.args[2])?,
			}))
		}
		"range" if call.args.len() == 2 => Ok(json!({
			"partition_type": "RANGE",
			"column": parse_string_literal_only(&call.args[0], context)?,
			"partitions": parse_defs(&call.args[1])?,
		})),
		"list" if call.args.len() == 2 => Ok(json!({
			"partition_type": "LIST",
			"column": parse_string_literal_only(&call.args[0], context)?,
			"partitions": parse_defs(&call.args[1])?,
		})),
		"hash" if call.args.len() == 2 => Ok(json!({
			"partition_type": "HASH",
			"column": parse_string_literal_only(&call.args[0], context)?,
			"partitions": [{
				"name": "",
				"values": {
					"type": "ModuloCount",
					"value": parse_u32(&call.args[1], context)?,
				},
			}],
		})),
		"key" if call.args.len() == 2 => Ok(json!({
			"partition_type": "KEY",
			"column": parse_string_literal_only(&call.args[0], context)?,
			"partitions": [{
				"name": "",
				"values": {
					"type": "ModuloCount",
					"value": parse_u32(&call.args[1], context)?,
				},
			}],
		})),
		_ => Err(invalid(
			context,
			&format!("unsupported PartitionOptions constructor '{item}'"),
		)),
	}
}

fn parse_bulk_load_source_value(expr: &Expr, context: &str) -> Result<Value> {
	match strip_wrappers(expr) {
		Expr::Path(_) => {
			let variant =
				parse_unit_variant(expr, "BulkLoadSource", &[("Stdin", "Stdin")], context)?;
			Ok(json!({ "type": variant }))
		}
		Expr::Call(call) => {
			let (owner, item) = call_owner_and_item(call, context)?;
			if owner != "BulkLoadSource" || call.args.len() != 1 {
				return Err(invalid(context, "expected BulkLoadSource constructor"));
			}
			let arg = parse_string_literal_only(&call.args[0], context)?;
			match item.as_str() {
				"file" => Ok(json!({ "type": "File", "value": arg })),
				"program" => Ok(json!({ "type": "Program", "value": arg })),
				_ => Err(invalid(
					context,
					&format!("unsupported BulkLoadSource constructor '{item}'"),
				)),
			}
		}
		_ => Err(invalid(context, "expected BulkLoadSource expression")),
	}
}

fn parse_bulk_load_options_value(expr: &Expr, context: &str) -> Result<Value> {
	let (root, calls) = unwind_chain(expr, context, false)?;
	let Expr::Call(base_call) = root else {
		return Err(invalid(context, "expected BulkLoadOptions::new()"));
	};
	let (owner, item) = call_owner_and_item(base_call, context)?;
	if owner != "BulkLoadOptions" || item != "new" || !base_call.args.is_empty() {
		return Err(invalid(context, "expected BulkLoadOptions::new()"));
	}
	let mut obj = Map::new();
	let mut seen = HashSet::new();
	for call in calls {
		let method = call.method.to_string();
		record_unique_setter(&mut seen, &method, context)?;
		if call.args.len() != 1 {
			return Err(invalid(context, &format!("'.{method}' takes 1 argument")));
		}
		match method.as_str() {
			"with_delimiter" => {
				obj.insert(
					"delimiter".into(),
					Value::String(parse_char(&call.args[0], context)?.to_string()),
				);
			}
			"with_null_string" => {
				obj.insert(
					"null_string".into(),
					Value::String(parse_string_literal_only(&call.args[0], context)?),
				);
			}
			"with_header" => {
				obj.insert(
					"header".into(),
					Value::Bool(parse_bool(&call.args[0], context)?),
				);
			}
			"with_columns" => {
				obj.insert("columns".into(), parse_string_list(&call.args[0], context)?);
			}
			"with_local" => {
				obj.insert(
					"local".into(),
					Value::Bool(parse_bool(&call.args[0], context)?),
				);
			}
			"with_quote" => {
				obj.insert(
					"quote".into(),
					Value::String(parse_char(&call.args[0], context)?.to_string()),
				);
			}
			"with_escape" => {
				obj.insert(
					"escape".into(),
					Value::String(parse_char(&call.args[0], context)?.to_string()),
				);
			}
			"with_line_terminator" => {
				obj.insert(
					"line_terminator".into(),
					Value::String(parse_string_literal_only(&call.args[0], context)?),
				);
			}
			"with_encoding" => {
				obj.insert(
					"encoding".into(),
					Value::String(parse_string_literal_only(&call.args[0], context)?),
				);
			}
			_ => return Err(invalid(context, &format!("unsupported setter '.{method}'"))),
		}
	}
	Ok(Value::Object(obj))
}

// ============================================================================
// Sequences & Identity
// ============================================================================

fn parse_qualified_name_value(expr: &Expr, context: &str, allow_bare_str: bool) -> Result<Value> {
	if allow_bare_str && let Ok(name) = parse_string_literal_only(expr, context) {
		return Ok(json!({ "name": name }));
	}
	let (root, calls) = unwind_chain(expr, context, false)?;
	let Expr::Call(base_call) = root else {
		return Err(invalid(context, "expected QualifiedName::new(...)"));
	};
	let (owner, item) = call_owner_and_item(base_call, context)?;
	if owner != "QualifiedName" || item != "new" || base_call.args.len() != 1 {
		return Err(invalid(context, "expected QualifiedName::new(name)"));
	}
	let mut obj = Map::new();
	obj.insert(
		"name".into(),
		Value::String(parse_string_literal_only(&base_call.args[0], context)?),
	);
	let mut seen = HashSet::new();
	for call in calls {
		let method = call.method.to_string();
		record_unique_setter(&mut seen, &method, context)?;
		if method == "with_schema" && call.args.len() == 1 {
			obj.insert(
				"schema".into(),
				Value::String(parse_string_literal_only(&call.args[0], context)?),
			);
		} else {
			return Err(invalid(context, &format!("unsupported setter '.{method}'")));
		}
	}
	Ok(Value::Object(obj))
}

fn parse_sequence_key_value(expr: &Expr, context: &str) -> Result<Value> {
	let Expr::Call(call) = strip_wrappers(expr) else {
		return Err(invalid(context, "expected SequenceKey::new(...)"));
	};
	let (owner, item) = call_owner_and_item(call, context)?;
	if owner != "SequenceKey" || item != "new" || call.args.len() != 2 {
		return Err(invalid(
			context,
			"expected SequenceKey::new(app_label, logical_name)",
		));
	}
	Ok(json!({
		"app_label": parse_string_literal_only(&call.args[0], context)?,
		"logical_name": parse_string_literal_only(&call.args[1], context)?,
	}))
}

fn parse_sequence_bound_value(expr: &Expr, context: &str) -> Result<Value> {
	match strip_wrappers(expr) {
		Expr::Path(_) => {
			let variant =
				parse_unit_variant(expr, "SequenceBound", &[("Default", "Default")], context)?;
			Ok(Value::String(variant.to_string()))
		}
		Expr::Call(call) => {
			let (owner, item) = call_owner_and_item(call, context)?;
			if owner != "SequenceBound" || item != "value" || call.args.len() != 1 {
				return Err(invalid(
					context,
					"expected SequenceBound::Default or SequenceBound::value(i64)",
				));
			}
			Ok(json!({ "Value": parse_i64(&call.args[0], context)? }))
		}
		_ => Err(invalid(context, "expected SequenceBound expression")),
	}
}

fn parse_sequence_options_value(expr: &Expr, context: &str) -> Result<Value> {
	let (root, calls) = unwind_chain(expr, context, false)?;
	let Expr::Call(base_call) = root else {
		return Err(invalid(context, "expected SequenceOptions::new()"));
	};
	let (owner, item) = call_owner_and_item(base_call, context)?;
	if owner != "SequenceOptions" || item != "new" || !base_call.args.is_empty() {
		return Err(invalid(context, "expected SequenceOptions::new()"));
	}
	let mut obj = Map::new();
	let mut seen = HashSet::new();
	for call in calls {
		let method = call.method.to_string();
		record_unique_setter(&mut seen, &method, context)?;
		if call.args.len() != 1 {
			return Err(invalid(context, &format!("'.{method}' takes 1 argument")));
		}
		match method.as_str() {
			"with_data_type" => {
				let dt = parse_unit_variant(
					&call.args[0],
					"SequenceDataType",
					&[
						("SmallInteger", "SmallInteger"),
						("Integer", "Integer"),
						("BigInteger", "BigInteger"),
					],
					context,
				)?;
				obj.insert("data_type".into(), Value::String(dt.to_string()));
			}
			"with_increment" => {
				obj.insert(
					"increment".into(),
					json!(parse_i64(&call.args[0], context)?),
				);
			}
			"with_min_value" => {
				obj.insert(
					"min_value".into(),
					parse_sequence_bound_value(&call.args[0], context)?,
				);
			}
			"with_max_value" => {
				obj.insert(
					"max_value".into(),
					parse_sequence_bound_value(&call.args[0], context)?,
				);
			}
			"with_start" => {
				obj.insert("start".into(), json!(parse_i64(&call.args[0], context)?));
			}
			"with_cache" => {
				obj.insert("cache".into(), json!(parse_i64(&call.args[0], context)?));
			}
			"with_cycle" => {
				obj.insert(
					"cycle".into(),
					Value::Bool(parse_bool(&call.args[0], context)?),
				);
			}
			_ => return Err(invalid(context, &format!("unsupported setter '.{method}'"))),
		}
	}
	Ok(Value::Object(obj))
}

fn parse_sequence_owner_value(expr: &Expr, context: &str) -> Result<Value> {
	let Expr::Call(call) = strip_wrappers(expr) else {
		return Err(invalid(context, "expected SequenceOwner::new(...)"));
	};
	let (owner, item) = call_owner_and_item(call, context)?;
	if owner != "SequenceOwner" || item != "new" || call.args.len() != 2 {
		return Err(invalid(
			context,
			"expected SequenceOwner::new(table, column)",
		));
	}
	Ok(json!({
		"table": parse_qualified_name_value(&call.args[0], context, false)?,
		"column": parse_string_literal_only(&call.args[1], context)?,
	}))
}

fn parse_sequence_definition_value(expr: &Expr, context: &str) -> Result<Value> {
	let (root, calls) = unwind_chain(expr, context, false)?;
	let Expr::Call(base_call) = root else {
		return Err(invalid(context, "expected SequenceDefinition::new(...)"));
	};
	let (owner, item) = call_owner_and_item(base_call, context)?;
	if owner != "SequenceDefinition" || item != "new" || base_call.args.len() != 2 {
		return Err(invalid(
			context,
			"expected SequenceDefinition::new(key, name)",
		));
	}
	let mut obj = Map::new();
	obj.insert(
		"key".into(),
		parse_sequence_key_value(&base_call.args[0], context)?,
	);
	obj.insert(
		"name".into(),
		parse_qualified_name_value(&base_call.args[1], context, false)?,
	);
	let mut seen = HashSet::new();
	for call in calls {
		let method = call.method.to_string();
		record_unique_setter(&mut seen, &method, context)?;
		if call.args.len() != 1 {
			return Err(invalid(context, &format!("'.{method}' takes 1 argument")));
		}
		match method.as_str() {
			"with_options" => {
				obj.insert(
					"options".into(),
					parse_sequence_options_value(&call.args[0], context)?,
				);
			}
			"with_owned_by" => {
				obj.insert(
					"owned_by".into(),
					parse_sequence_owner_value(&call.args[0], context)?,
				);
			}
			_ => return Err(invalid(context, &format!("unsupported setter '.{method}'"))),
		}
	}
	Ok(Value::Object(obj))
}

fn parse_sequence_default_value(expr: &Expr, context: &str) -> Result<Value> {
	let Expr::Call(call) = strip_wrappers(expr) else {
		return Err(invalid(context, "expected SequenceDefault::new(...)"));
	};
	let (owner, item) = call_owner_and_item(call, context)?;
	if owner != "SequenceDefault" || item != "new" || call.args.len() != 2 {
		return Err(invalid(context, "expected SequenceDefault::new(key, name)"));
	}
	Ok(json!({
		"key": parse_sequence_key_value(&call.args[0], context)?,
		"name": parse_qualified_name_value(&call.args[1], context, false)?,
	}))
}

fn parse_identity_definition_value(expr: &Expr, context: &str) -> Result<Value> {
	let (root, calls) = unwind_chain(expr, context, false)?;
	let Expr::Call(base_call) = root else {
		return Err(invalid(context, "expected IdentityDefinition::new(...)"));
	};
	let (owner, item) = call_owner_and_item(base_call, context)?;
	if owner != "IdentityDefinition" || item != "new" || base_call.args.len() != 1 {
		return Err(invalid(
			context,
			"expected IdentityDefinition::new(generation)",
		));
	}
	let generation = parse_unit_variant(
		&base_call.args[0],
		"IdentityGeneration",
		&[("Always", "Always"), ("ByDefault", "ByDefault")],
		context,
	)?;
	let mut obj = Map::new();
	obj.insert("generation".into(), Value::String(generation.to_string()));
	let mut seen = HashSet::new();
	for call in calls {
		let method = call.method.to_string();
		record_unique_setter(&mut seen, &method, context)?;
		if call.args.len() != 1 {
			return Err(invalid(context, &format!("'.{method}' takes 1 argument")));
		}
		match method.as_str() {
			"with_sequence_name" => {
				obj.insert(
					"sequence_name".into(),
					parse_qualified_name_value(&call.args[0], context, false)?,
				);
			}
			"with_options" => {
				obj.insert(
					"options".into(),
					parse_sequence_options_value(&call.args[0], context)?,
				);
			}
			_ => return Err(invalid(context, &format!("unsupported setter '.{method}'"))),
		}
	}
	Ok(Value::Object(obj))
}

fn parse_identity_operation_value(expr: &Expr, context: &str) -> Result<Value> {
	let (root, calls) = unwind_chain(expr, context, false)?;
	let Expr::Call(base_call) = root else {
		return Err(invalid(context, "expected IdentityOperation::new(...)"));
	};
	let (owner, item) = call_owner_and_item(base_call, context)?;
	if owner != "IdentityOperation" {
		return Err(invalid(
			context,
			&format!("expected IdentityOperation, found {owner}"),
		));
	}
	parse_identity_operation_from_chain(base_call, &item, &calls, context)
}

fn parse_identity_operation_from_chain(
	base_call: &ExprCall,
	item: &str,
	calls: &[&ExprMethodCall],
	context: &str,
) -> Result<Value> {
	if item != "new" || base_call.args.len() != 3 {
		return Err(invalid(
			context,
			"expected IdentityOperation::new(table, column, field_type)",
		));
	}
	let mut obj = Map::new();
	obj.insert(
		"table".into(),
		parse_qualified_name_value(&base_call.args[0], context, true)?,
	);
	obj.insert(
		"column".into(),
		Value::String(parse_string_literal_only(&base_call.args[1], context)?),
	);
	obj.insert(
		"field_type".into(),
		parse_field_type_value(&base_call.args[2], context)?,
	);
	let mut seen = HashSet::new();
	for call in calls {
		let method = call.method.to_string();
		record_unique_setter(&mut seen, &method, context)?;
		if call.args.len() != 1 {
			return Err(invalid(context, &format!("'.{method}' takes 1 argument")));
		}
		match method.as_str() {
			"with_old" => {
				obj.insert(
					"old".into(),
					parse_identity_definition_value(&call.args[0], context)?,
				);
			}
			"with_new" => {
				obj.insert(
					"new".into(),
					parse_identity_definition_value(&call.args[0], context)?,
				);
			}
			"with_old_field_type" => {
				obj.insert(
					"old_field_type".into(),
					parse_field_type_value(&call.args[0], context)?,
				);
			}
			_ => return Err(invalid(context, &format!("unsupported setter '.{method}'"))),
		}
	}
	Ok(Value::Object(obj))
}

fn parse_sequence_operation_value(expr: &Expr, context: &str) -> Result<Value> {
	let expr = unwrap_enum_from(expr, &["SequenceOperation"], context)?;
	let (root, calls) = unwind_chain(expr, context, true)?;
	let Expr::Call(base_call) = root else {
		return Err(invalid(context, "expected SequenceOperation constructor"));
	};
	let (owner, item) = call_owner_and_item(base_call, context)?;
	if owner != "SequenceOperation" {
		return Err(invalid(
			context,
			&format!("expected SequenceOperation constructor, found {owner}"),
		));
	}
	parse_sequence_operation_from_chain(base_call, &item, &calls, context)
}

fn parse_sequence_operation_from_chain(
	base_call: &ExprCall,
	item: &str,
	calls: &[&ExprMethodCall],
	context: &str,
) -> Result<Value> {
	let args = &base_call.args;
	let mut seen = HashSet::new();
	match item {
		"create" if args.len() == 1 => {
			reject_setters(calls, context)?;
			Ok(json!({
				"kind": "Create",
				"definition": parse_sequence_definition_value(&args[0], context)?,
			}))
		}
		"drop" if args.len() == 1 => {
			reject_setters(calls, context)?;
			Ok(json!({
				"kind": "Drop",
				"definition": parse_sequence_definition_value(&args[0], context)?,
			}))
		}
		"alter" if args.len() == 2 => {
			reject_setters(calls, context)?;
			Ok(json!({
				"kind": "Alter",
				"old": parse_sequence_definition_value(&args[0], context)?,
				"new": parse_sequence_definition_value(&args[1], context)?,
			}))
		}
		"rename" if args.len() == 3 => {
			reject_setters(calls, context)?;
			Ok(json!({
				"kind": "Rename",
				"key": parse_sequence_key_value(&args[0], context)?,
				"old": parse_qualified_name_value(&args[1], context, false)?,
				"new": parse_qualified_name_value(&args[2], context, false)?,
			}))
		}
		"ownership" if args.len() == 2 => {
			let mut obj = Map::new();
			obj.insert("kind".into(), json!("Ownership"));
			obj.insert("key".into(), parse_sequence_key_value(&args[0], context)?);
			obj.insert(
				"name".into(),
				parse_qualified_name_value(&args[1], context, false)?,
			);
			for call in calls {
				let method = call.method.to_string();
				record_unique_setter(&mut seen, &method, context)?;
				if call.args.len() != 1 {
					return Err(invalid(context, &format!("'.{method}' takes 1 argument")));
				}
				match method.as_str() {
					"with_old" => {
						obj.insert(
							"old".into(),
							parse_sequence_owner_value(&call.args[0], context)?,
						);
					}
					"with_new" => {
						obj.insert(
							"new".into(),
							parse_sequence_owner_value(&call.args[0], context)?,
						);
					}
					_ => return Err(invalid(context, &format!("unsupported setter '.{method}'"))),
				}
			}
			Ok(Value::Object(obj))
		}
		"rename_declaration" if args.len() == 2 => {
			reject_setters(calls, context)?;
			Ok(json!({
				"kind": "RenameDeclaration",
				"old": parse_sequence_key_value(&args[0], context)?,
				"new": parse_sequence_key_value(&args[1], context)?,
			}))
		}
		"restart" if args.len() == 2 => {
			let mut obj = Map::new();
			obj.insert("kind".into(), json!("Restart"));
			obj.insert(
				"name".into(),
				parse_qualified_name_value(&args[0], context, false)?,
			);
			obj.insert("value".into(), json!(parse_i64(&args[1], context)?));
			for call in calls {
				let method = call.method.to_string();
				record_unique_setter(&mut seen, &method, context)?;
				if method == "with_reverse_value" && call.args.len() == 1 {
					obj.insert(
						"reverse_value".into(),
						json!(parse_i64(&call.args[0], context)?),
					);
				} else {
					return Err(invalid(context, &format!("unsupported setter '.{method}'")));
				}
			}
			Ok(Value::Object(obj))
		}
		_ => Err(invalid(
			context,
			&format!("unsupported SequenceOperation constructor '{item}'"),
		)),
	}
}

// ============================================================================
// Row Security (with SQL asset slots for PolicyUsing and PolicyCheck)
// ============================================================================

fn parse_policy_role_value(expr: &Expr, context: &str) -> Result<Value> {
	match strip_wrappers(expr) {
		Expr::Path(_) => {
			let variant = parse_unit_variant(expr, "PolicyRole", &[("Public", "Public")], context)?;
			Ok(json!({ "kind": variant }))
		}
		Expr::Call(call) => {
			let (owner, item) = call_owner_and_item(call, context)?;
			if owner != "PolicyRole" || item != "role" || call.args.len() != 1 {
				return Err(invalid(
					context,
					"expected PolicyRole::role(name) or PolicyRole::Public",
				));
			}
			Ok(json!({
				"kind": "Role",
				"name": parse_string_literal_only(&call.args[0], context)?,
			}))
		}
		_ => Err(invalid(context, "expected PolicyRole expression")),
	}
}

fn parse_row_security_policy_value(
	expr: &Expr,
	context: &str,
	assets: &mut Option<SqlAssetScope<'_>>,
) -> Result<Value> {
	let (root, calls) = unwind_chain(expr, context, false)?;
	let Expr::Call(base_call) = root else {
		return Err(invalid(context, "expected RowSecurityPolicy::new(...)"));
	};
	let (owner, item) = call_owner_and_item(base_call, context)?;
	if owner != "RowSecurityPolicy" || item != "new" || base_call.args.len() != 5 {
		return Err(invalid(
			context,
			"expected RowSecurityPolicy::new(table, name, kind, command, roles)",
		));
	}
	let kind = parse_unit_variant(
		&base_call.args[2],
		"PolicyKind",
		&[("Permissive", "Permissive"), ("Restrictive", "Restrictive")],
		context,
	)?;
	let command = parse_unit_variant(
		&base_call.args[3],
		"PolicyCommand",
		&[
			("All", "All"),
			("Select", "Select"),
			("Insert", "Insert"),
			("Update", "Update"),
			("Delete", "Delete"),
		],
		context,
	)?;
	let role_elems = parse_list_elements(&base_call.args[4], context)?;
	let roles = role_elems
		.iter()
		.map(|e| parse_policy_role_value(e, context))
		.collect::<Result<Vec<_>>>()?;

	let mut obj = Map::new();
	obj.insert(
		"table".into(),
		Value::String(parse_string_literal_only(&base_call.args[0], context)?),
	);
	obj.insert(
		"name".into(),
		Value::String(parse_string_literal_only(&base_call.args[1], context)?),
	);
	obj.insert("kind".into(), Value::String(kind.to_string()));
	obj.insert("command".into(), Value::String(command.to_string()));
	obj.insert("roles".into(), Value::Array(roles));

	let mut seen = HashSet::new();
	for call in calls {
		let method = call.method.to_string();
		record_unique_setter(&mut seen, &method, context)?;
		if call.args.len() != 1 {
			return Err(invalid(context, &format!("'.{method}' takes 1 argument")));
		}
		match method.as_str() {
			"with_using" => {
				let sql = parse_sql_payload(
					&call.args[0],
					SqlPayloadField::PolicyUsing,
					context,
					assets,
				)?;
				obj.insert("using".into(), Value::String(sql));
			}
			"with_check" => {
				let sql = parse_sql_payload(
					&call.args[0],
					SqlPayloadField::PolicyCheck,
					context,
					assets,
				)?;
				obj.insert("check".into(), Value::String(sql));
			}
			_ => return Err(invalid(context, &format!("unsupported setter '.{method}'"))),
		}
	}
	Ok(Value::Object(obj))
}

fn parse_row_security_operation_value(
	expr: &Expr,
	context: &str,
	assets: &mut Option<SqlAssetScope<'_>>,
) -> Result<Value> {
	let expr = unwrap_enum_from(expr, &["RowSecurityOperation"], context)?;
	let (root, calls) = unwind_chain(expr, context, true)?;
	let Expr::Call(base_call) = root else {
		return Err(invalid(
			context,
			"expected RowSecurityOperation constructor",
		));
	};
	let (owner, item) = call_owner_and_item(base_call, context)?;
	if owner != "RowSecurityOperation" {
		return Err(invalid(
			context,
			&format!("expected RowSecurityOperation constructor, found {owner}"),
		));
	}
	parse_row_security_operation_from_chain(base_call, &item, &calls, context, assets)
}

fn parse_row_security_operation_from_chain(
	base_call: &ExprCall,
	item: &str,
	calls: &[&ExprMethodCall],
	context: &str,
	assets: &mut Option<SqlAssetScope<'_>>,
) -> Result<Value> {
	let args = &base_call.args;
	let mut seen = HashSet::new();
	match item {
		"create_policy" if args.len() == 1 => {
			reject_setters(calls, context)?;
			Ok(json!({
				"kind": "CreatePolicy",
				"definition": parse_row_security_policy_value(
					&args[0],
					&format!("{context}.definition"),
					assets,
				)?,
			}))
		}
		"drop_policy" if args.len() == 1 => {
			reject_setters(calls, context)?;
			Ok(json!({
				"kind": "DropPolicy",
				"definition": parse_row_security_policy_value(
					&args[0],
					&format!("{context}.definition"),
					assets,
				)?,
			}))
		}
		"alter_policy" if args.len() == 2 => {
			reject_setters(calls, context)?;
			Ok(json!({
				"kind": "AlterPolicy",
				"old": parse_row_security_policy_value(
					&args[0],
					&format!("{context}.old"),
					assets,
				)?,
				"new": parse_row_security_policy_value(
					&args[1],
					&format!("{context}.new"),
					assets,
				)?,
			}))
		}
		"set_table_row_security" if args.len() == 1 => {
			let mut obj = Map::new();
			obj.insert("kind".into(), json!("SetTableRowSecurity"));
			obj.insert(
				"table".into(),
				Value::String(parse_string_literal_only(&args[0], context)?),
			);
			for call in calls {
				let method = call.method.to_string();
				record_unique_setter(&mut seen, &method, context)?;
				if call.args.len() != 1 {
					return Err(invalid(context, &format!("'.{method}' takes 1 argument")));
				}
				match method.as_str() {
					"with_enabled" => {
						obj.insert(
							"enabled".into(),
							Value::Bool(parse_bool(&call.args[0], context)?),
						);
					}
					"with_forced" => {
						obj.insert(
							"forced".into(),
							Value::Bool(parse_bool(&call.args[0], context)?),
						);
					}
					_ => return Err(invalid(context, &format!("unsupported setter '.{method}'"))),
				}
			}
			Ok(Value::Object(obj))
		}
		_ => Err(invalid(
			context,
			&format!("unsupported RowSecurityOperation constructor '{item}'"),
		)),
	}
}

// ============================================================================
// Privileges
// ============================================================================

fn parse_privilege_kind_value(expr: &Expr, context: &str) -> Result<Value> {
	let variant = parse_unit_variant(
		expr,
		"PrivilegeKind",
		&[
			("Select", "Select"),
			("Insert", "Insert"),
			("Update", "Update"),
			("Delete", "Delete"),
			("Truncate", "Truncate"),
			("References", "References"),
			("Trigger", "Trigger"),
			("Usage", "Usage"),
			("Create", "Create"),
			("Execute", "Execute"),
		],
		context,
	)?;
	Ok(Value::String(variant.to_string()))
}

fn parse_privilege_target_value(expr: &Expr, context: &str) -> Result<Value> {
	let Expr::Call(call) = strip_wrappers(expr) else {
		return Err(invalid(context, "expected PrivilegeTarget constructor"));
	};
	let (owner, item) = call_owner_and_item(call, context)?;
	if owner != "PrivilegeTarget" || call.args.len() != 1 {
		return Err(invalid(context, "expected PrivilegeTarget constructor"));
	}
	let kind = match item.as_str() {
		"table" => "Table",
		"sequence" => "Sequence",
		"schema" => "Schema",
		_ => {
			return Err(invalid(
				context,
				&format!("unsupported PrivilegeTarget constructor '{item}'"),
			));
		}
	};
	Ok(json!({
		"kind": kind,
		"name": parse_string_literal_only(&call.args[0], context)?,
	}))
}

fn parse_privilege_grantee_value(expr: &Expr, context: &str) -> Result<Value> {
	match strip_wrappers(expr) {
		Expr::Path(_) => {
			let variant =
				parse_unit_variant(expr, "PrivilegeGrantee", &[("Public", "Public")], context)?;
			Ok(json!({ "kind": variant }))
		}
		Expr::Call(call) => {
			let (owner, item) = call_owner_and_item(call, context)?;
			if owner != "PrivilegeGrantee" || item != "role" || call.args.len() != 1 {
				return Err(invalid(
					context,
					"expected PrivilegeGrantee::role(name) or PrivilegeGrantee::Public",
				));
			}
			Ok(json!({
				"kind": "Role",
				"name": parse_string_literal_only(&call.args[0], context)?,
			}))
		}
		_ => Err(invalid(context, "expected PrivilegeGrantee expression")),
	}
}

fn parse_privilege_entry_value(expr: &Expr, context: &str) -> Result<Value> {
	let stripped = strip_wrappers(expr);
	// `ObjectPrivileges::new` accepts `PE: Into<PrivilegeEntry>`, which includes bare `PrivilegeKind`.
	if let Expr::Path(_) = stripped {
		return Ok(json!({
			"privilege": parse_privilege_kind_value(stripped, context)?,
		}));
	}
	let (root, calls) = unwind_chain(stripped, context, true)?;
	let Expr::Call(base_call) = root else {
		return Err(invalid(context, "expected PrivilegeEntry::new(...)"));
	};
	let (owner, item) = call_owner_and_item(base_call, context)?;
	if owner != "PrivilegeEntry" || item != "new" || base_call.args.len() != 1 {
		return Err(invalid(context, "expected PrivilegeEntry::new(kind)"));
	}
	let mut obj = Map::new();
	obj.insert(
		"privilege".into(),
		parse_privilege_kind_value(&base_call.args[0], context)?,
	);
	let mut seen = HashSet::new();
	for call in calls {
		let method = call.method.to_string();
		record_unique_setter(&mut seen, &method, context)?;
		if method == "with_columns" && call.args.len() == 1 {
			obj.insert("columns".into(), parse_string_list(&call.args[0], context)?);
		} else {
			return Err(invalid(context, &format!("unsupported setter '.{method}'")));
		}
	}
	Ok(Value::Object(obj))
}

fn parse_object_privileges_value(expr: &Expr, context: &str) -> Result<Value> {
	let (root, calls) = unwind_chain(expr, context, false)?;
	let Expr::Call(base_call) = root else {
		return Err(invalid(context, "expected ObjectPrivileges::new(...)"));
	};
	let (owner, item) = call_owner_and_item(base_call, context)?;
	if owner != "ObjectPrivileges" || item != "new" || base_call.args.len() != 3 {
		return Err(invalid(
			context,
			"expected ObjectPrivileges::new(target, privileges, grantees)",
		));
	}
	let priv_elems = parse_list_elements(&base_call.args[1], context)?;
	let privileges = priv_elems
		.iter()
		.map(|e| parse_privilege_entry_value(e, context))
		.collect::<Result<Vec<_>>>()?;
	let grantee_elems = parse_list_elements(&base_call.args[2], context)?;
	let grantees = grantee_elems
		.iter()
		.map(|e| parse_privilege_grantee_value(e, context))
		.collect::<Result<Vec<_>>>()?;

	let mut obj = Map::new();
	obj.insert(
		"target".into(),
		parse_privilege_target_value(&base_call.args[0], context)?,
	);
	obj.insert("privileges".into(), Value::Array(privileges));
	obj.insert("grantees".into(), Value::Array(grantees));

	let mut seen = HashSet::new();
	for call in calls {
		let method = call.method.to_string();
		record_unique_setter(&mut seen, &method, context)?;
		if call.args.len() != 1 {
			return Err(invalid(context, &format!("'.{method}' takes 1 argument")));
		}
		match method.as_str() {
			"with_grant_option" => {
				obj.insert(
					"grant_option".into(),
					Value::Bool(parse_bool(&call.args[0], context)?),
				);
			}
			"with_option_only" => {
				obj.insert(
					"option_only".into(),
					Value::Bool(parse_bool(&call.args[0], context)?),
				);
			}
			_ => return Err(invalid(context, &format!("unsupported setter '.{method}'"))),
		}
	}
	Ok(Value::Object(obj))
}

fn parse_default_privileges_value(expr: &Expr, context: &str) -> Result<Value> {
	let (root, calls) = unwind_chain(expr, context, false)?;
	let Expr::Call(base_call) = root else {
		return Err(invalid(context, "expected DefaultPrivileges::new(...)"));
	};
	let (owner, item) = call_owner_and_item(base_call, context)?;
	if owner != "DefaultPrivileges" || item != "new" || base_call.args.len() != 4 {
		return Err(invalid(
			context,
			"expected DefaultPrivileges::new(target_roles, object, privileges, grantees)",
		));
	}
	let object = parse_unit_variant(
		&base_call.args[1],
		"DefaultPrivilegeTarget",
		&[
			("Tables", "Tables"),
			("Sequences", "Sequences"),
			("Functions", "Functions"),
			("Types", "Types"),
			("Schemas", "Schemas"),
		],
		context,
	)?;
	let priv_elems = parse_list_elements(&base_call.args[2], context)?;
	let privileges = priv_elems
		.iter()
		.map(|e| parse_privilege_kind_value(e, context))
		.collect::<Result<Vec<_>>>()?;
	let grantee_elems = parse_list_elements(&base_call.args[3], context)?;
	let grantees = grantee_elems
		.iter()
		.map(|e| parse_privilege_grantee_value(e, context))
		.collect::<Result<Vec<_>>>()?;

	let mut obj = Map::new();
	obj.insert(
		"target_roles".into(),
		parse_string_list(&base_call.args[0], context)?,
	);
	obj.insert("object".into(), Value::String(object.to_string()));
	obj.insert("privileges".into(), Value::Array(privileges));
	obj.insert("grantees".into(), Value::Array(grantees));

	let mut seen = HashSet::new();
	for call in calls {
		let method = call.method.to_string();
		record_unique_setter(&mut seen, &method, context)?;
		if call.args.len() != 1 {
			return Err(invalid(context, &format!("'.{method}' takes 1 argument")));
		}
		match method.as_str() {
			"with_schemas" => {
				obj.insert("schemas".into(), parse_string_list(&call.args[0], context)?);
			}
			"with_grant_option" => {
				obj.insert(
					"grant_option".into(),
					Value::Bool(parse_bool(&call.args[0], context)?),
				);
			}
			"with_option_only" => {
				obj.insert(
					"option_only".into(),
					Value::Bool(parse_bool(&call.args[0], context)?),
				);
			}
			_ => return Err(invalid(context, &format!("unsupported setter '.{method}'"))),
		}
	}
	Ok(Value::Object(obj))
}

fn parse_privilege_operation_value(expr: &Expr, context: &str) -> Result<Value> {
	let expr = unwrap_enum_from(expr, &["PrivilegeOperation"], context)?;
	let (root, calls) = unwind_chain(expr, context, true)?;
	let Expr::Call(base_call) = root else {
		return Err(invalid(context, "expected PrivilegeOperation constructor"));
	};
	let (owner, item) = call_owner_and_item(base_call, context)?;
	if owner != "PrivilegeOperation" {
		return Err(invalid(
			context,
			&format!("expected PrivilegeOperation constructor, found {owner}"),
		));
	}
	parse_privilege_operation_from_chain(base_call, &item, &calls, context)
}

fn parse_privilege_operation_from_chain(
	base_call: &ExprCall,
	item: &str,
	calls: &[&ExprMethodCall],
	context: &str,
) -> Result<Value> {
	let args = &base_call.args;
	let mut seen = HashSet::new();
	match item {
		"grant" if args.len() == 1 => {
			reject_setters(calls, context)?;
			Ok(json!({
				"kind": "Grant",
				"definition": parse_object_privileges_value(&args[0], context)?,
			}))
		}
		"revoke" if args.len() == 1 => {
			let mut obj = Map::new();
			obj.insert("kind".into(), json!("Revoke"));
			obj.insert(
				"definition".into(),
				parse_object_privileges_value(&args[0], context)?,
			);
			for call in calls {
				let method = call.method.to_string();
				record_unique_setter(&mut seen, &method, context)?;
				if method == "with_cascade" && call.args.len() == 1 {
					obj.insert(
						"cascade".into(),
						Value::Bool(parse_bool(&call.args[0], context)?),
					);
				} else {
					return Err(invalid(context, &format!("unsupported setter '.{method}'")));
				}
			}
			Ok(Value::Object(obj))
		}
		"grant_default" if args.len() == 1 => {
			reject_setters(calls, context)?;
			Ok(json!({
				"kind": "GrantDefault",
				"definition": parse_default_privileges_value(&args[0], context)?,
			}))
		}
		"revoke_default" if args.len() == 1 => {
			reject_setters(calls, context)?;
			Ok(json!({
				"kind": "RevokeDefault",
				"definition": parse_default_privileges_value(&args[0], context)?,
			}))
		}
		_ => Err(invalid(
			context,
			&format!("unsupported PrivilegeOperation constructor '{item}'"),
		)),
	}
}
