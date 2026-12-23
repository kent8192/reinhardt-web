//! Strict reconstruction of framework-owned privilege builders; never evaluates Rust.
use super::*;
use serde_json::{Value, json};

/// Parses a `PrivilegeOperation` struct expression written by the source renderer.
pub(super) fn parse(expression: &Expr, context: &str) -> Result<super::super::PrivilegeOperation> {
	let value = operation_value(expression, context)?;
	serde_json::from_value(value)
		.map_err(|error| MigrationError::InvalidMigration(format!("{context}: {error}")))
}

fn path_names(path: &syn::Path) -> Vec<String> {
	path.segments
		.iter()
		.map(|segment| segment.ident.to_string())
		.collect()
}

/// Returns `(owner, item)` for a path such as `PrivilegeKind::Select`.
fn owner_and_item(path: &syn::Path) -> Option<(String, String)> {
	let names = path_names(path);
	let [.., owner, item] = names.as_slice() else {
		return None;
	};
	Some((owner.clone(), item.clone()))
}

fn operation_value(expression: &Expr, context: &str) -> Result<Value> {
	let Expr::Struct(operation) = expression else {
		return Err(strict_payload_error(context, "privilege operation"));
	};
	let Some((owner, kind)) = owner_and_item(&operation.path) else {
		return Err(strict_payload_error(context, "privilege operation"));
	};
	if owner != "PrivilegeOperation" || operation.rest.is_some() {
		return Err(strict_payload_error(context, "privilege operation"));
	}
	let fields: &[&str] = match kind.as_str() {
		"Grant" | "GrantDefault" | "RevokeDefault" => &["definition"],
		"Revoke" => &["definition", "cascade"],
		_ => return Err(strict_payload_error(context, "privilege operation")),
	};
	validate_exact_named_fields(&operation.fields, fields, context)?;
	let definition = strict_field_expression(&operation.fields, "definition")
		.ok_or_else(|| strict_payload_error(context, "definition"))?;
	let mut value = json!({ "kind": kind });
	value["definition"] = match kind.as_str() {
		"Grant" | "Revoke" => object_privileges(definition, context)?,
		_ => default_privileges(definition, context)?,
	};
	if kind == "Revoke" {
		let cascade = strict_field_expression(&operation.fields, "cascade")
			.ok_or_else(|| strict_payload_error(context, "cascade"))?;
		value["cascade"] = bool_value(cascade, context, "cascade")?;
	}
	Ok(value)
}

fn bool_value(expression: &Expr, context: &str, field: &str) -> Result<Value> {
	parse_bool_expression(expression)
		.map(Value::Bool)
		.ok_or_else(|| strict_payload_error(context, field))
}

fn string_value(expression: &Expr, context: &str, field: &str) -> Result<Value> {
	extract_string_expr(expression)
		.map(Value::String)
		.ok_or_else(|| strict_payload_error(context, field))
}

fn list_value(
	expression: &Expr,
	context: &str,
	field: &str,
	item: fn(&Expr, &str) -> Result<Value>,
) -> Result<Value> {
	parse_vec_expressions(expression, field)
		.map_err(|_| strict_payload_error(context, field))?
		.iter()
		.map(|element| item(element, context))
		.collect::<Result<Vec<_>>>()
		.map(Value::Array)
}

fn string_item(expression: &Expr, context: &str) -> Result<Value> {
	string_value(expression, context, "name")
}

/// Accepts `Owner::Variant` when `Variant` is in `variants`.
fn unit_variant(expression: &Expr, owner: &str, variants: &[&str], context: &str) -> Result<Value> {
	if let Expr::Path(path) = expression
		&& let Some((found_owner, variant)) = owner_and_item(&path.path)
		&& found_owner == owner
		&& variants.contains(&variant.as_str())
	{
		return Ok(Value::String(variant));
	}
	Err(strict_payload_error(context, owner))
}

/// Returns the arguments of `Owner::method(...)` when it has `arity` arguments.
fn constructor_args<'a>(
	expression: &'a Expr,
	owner: &str,
	methods: &[&str],
	arity: usize,
	context: &str,
) -> Result<(String, Vec<&'a Expr>)> {
	if let Expr::Call(call) = expression
		&& let Expr::Path(path) = &*call.func
		&& let Some((found_owner, method)) = owner_and_item(&path.path)
		&& found_owner == owner
		&& methods.contains(&method.as_str())
		&& call.args.len() == arity
	{
		return Ok((method, call.args.iter().collect()));
	}
	Err(strict_payload_error(context, owner))
}

/// Splits `receiver.with_field(argument)` into its parts.
fn setter<'a>(expression: &'a Expr, context: &str) -> Result<Option<(&'a Expr, String, &'a Expr)>> {
	let Expr::MethodCall(call) = expression else {
		return Ok(None);
	};
	let method = call.method.to_string();
	if call.turbofish.is_some() || call.args.len() != 1 {
		return Err(strict_payload_error(context, &method));
	}
	Ok(Some((&call.receiver, method, &call.args[0])))
}

fn privilege_kind(expression: &Expr, context: &str) -> Result<Value> {
	unit_variant(
		expression,
		"PrivilegeKind",
		&[
			"Select",
			"Insert",
			"Update",
			"Delete",
			"Truncate",
			"References",
			"Trigger",
			"Usage",
			"Create",
			"Execute",
		],
		context,
	)
}

fn target(expression: &Expr, context: &str) -> Result<Value> {
	let (method, args) = constructor_args(
		expression,
		"PrivilegeTarget",
		&["table", "sequence", "schema"],
		1,
		context,
	)?;
	let kind = match method.as_str() {
		"table" => "Table",
		"sequence" => "Sequence",
		_ => "Schema",
	};
	Ok(json!({ "kind": kind, "name": string_value(args[0], context, "target")? }))
}

fn grantee(expression: &Expr, context: &str) -> Result<Value> {
	if unit_variant(expression, "PrivilegeGrantee", &["Public"], context).is_ok() {
		return Ok(json!({ "kind": "Public" }));
	}
	let (_, args) = constructor_args(expression, "PrivilegeGrantee", &["role"], 1, context)?;
	Ok(json!({ "kind": "Role", "name": string_value(args[0], context, "grantee")? }))
}

fn entry(expression: &Expr, context: &str) -> Result<Value> {
	if let Some((receiver, method, argument)) = setter(expression, context)? {
		let mut value = entry(receiver, context)?;
		if method != "with_columns" || !value["columns"].is_null() {
			return Err(strict_payload_error(context, &method));
		}
		value["columns"] = list_value(argument, context, "columns", string_item)?;
		return Ok(value);
	}
	let (_, args) = constructor_args(expression, "PrivilegeEntry", &["new"], 1, context)?;
	Ok(json!({ "privilege": privilege_kind(args[0], context)?, "columns": null }))
}

fn object_privileges(expression: &Expr, context: &str) -> Result<Value> {
	if let Some((receiver, method, argument)) = setter(expression, context)? {
		let mut value = object_privileges(receiver, context)?;
		let field = match method.as_str() {
			"with_grant_option" => "grant_option",
			"with_option_only" => "option_only",
			_ => return Err(strict_payload_error(context, &method)),
		};
		value[field] = bool_value(argument, context, field)?;
		return Ok(value);
	}
	let (_, args) = constructor_args(expression, "ObjectPrivileges", &["new"], 3, context)?;
	Ok(json!({
		"target": target(args[0], context)?,
		"privileges": list_value(args[1], context, "privileges", entry)?,
		"grantees": list_value(args[2], context, "grantees", grantee)?,
		"grant_option": false,
		"option_only": false,
	}))
}

fn default_target(expression: &Expr, context: &str) -> Result<Value> {
	unit_variant(
		expression,
		"DefaultPrivilegeTarget",
		&["Tables", "Sequences", "Functions", "Types", "Schemas"],
		context,
	)
}

fn default_privileges(expression: &Expr, context: &str) -> Result<Value> {
	if let Some((receiver, method, argument)) = setter(expression, context)? {
		let mut value = default_privileges(receiver, context)?;
		match method.as_str() {
			"with_schemas" => {
				value["schemas"] = list_value(argument, context, "schemas", string_item)?;
			}
			"with_grant_option" => {
				value["grant_option"] = bool_value(argument, context, "grant_option")?;
			}
			"with_option_only" => {
				value["option_only"] = bool_value(argument, context, "option_only")?;
			}
			_ => return Err(strict_payload_error(context, &method)),
		}
		return Ok(value);
	}
	let (_, args) = constructor_args(expression, "DefaultPrivileges", &["new"], 4, context)?;
	Ok(json!({
		"target_roles": list_value(args[0], context, "target_roles", string_item)?,
		"schemas": [],
		"object": default_target(args[1], context)?,
		"privileges": list_value(args[2], context, "privileges", privilege_kind)?,
		"grantees": list_value(args[3], context, "grantees", grantee)?,
		"grant_option": false,
		"option_only": false,
	}))
}
