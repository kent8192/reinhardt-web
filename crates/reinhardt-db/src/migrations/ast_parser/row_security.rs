//! Strict reconstruction of framework-owned row security builders; never evaluates Rust.
use super::*;
use crate::migrations::row_security::{
	PolicyCommand, PolicyKind, PolicyRole, RowSecurityOperation, RowSecurityPolicy,
};

/// Parses a `RowSecurityOperation` expression written by the source renderer.
pub(super) fn parse(
	expression: &Expr,
	context: &str,
	assets: &mut Option<SqlAssetScope<'_>>,
) -> Result<RowSecurityOperation> {
	let Expr::Struct(operation) = expression else {
		return Err(strict_payload_error(context, "row security operation"));
	};
	if operation.rest.is_some() || owner_and_item(&operation.path).0 != "RowSecurityOperation" {
		return Err(strict_payload_error(context, "row security operation"));
	}
	let fields = &operation.fields;
	let policy = |name: &str, assets: &mut Option<SqlAssetScope<'_>>| {
		let expression = strict_field_expression(fields, name)
			.ok_or_else(|| strict_payload_error(context, name))?;
		parse_policy(expression, &format!("{context}.{name}"), assets)
	};
	match owner_and_item(&operation.path).1.as_str() {
		"CreatePolicy" => {
			validate_exact_named_fields(fields, &["definition"], context)?;
			Ok(RowSecurityOperation::CreatePolicy {
				definition: policy("definition", assets)?,
			})
		}
		"DropPolicy" => {
			validate_exact_named_fields(fields, &["definition"], context)?;
			Ok(RowSecurityOperation::DropPolicy {
				definition: policy("definition", assets)?,
			})
		}
		"AlterPolicy" => {
			validate_exact_named_fields(fields, &["old", "new"], context)?;
			Ok(RowSecurityOperation::AlterPolicy {
				old: policy("old", assets)?,
				new: policy("new", assets)?,
			})
		}
		"SetTableRowSecurity" => {
			validate_exact_named_fields(fields, &["table", "enabled", "forced"], context)?;
			Ok(RowSecurityOperation::SetTableRowSecurity {
				table: parse_string_field_strict(fields, "table", context)?,
				enabled: parse_optional_bool_field_strict(fields, "enabled", context)?,
				forced: parse_optional_bool_field_strict(fields, "forced", context)?,
			})
		}
		_ => Err(strict_payload_error(context, "row security operation")),
	}
}

/// Returns `(owner, item)` for a path such as `PolicyKind::Permissive`.
fn owner_and_item(path: &syn::Path) -> (String, String) {
	let mut segments = path.segments.iter().rev();
	let item = segments
		.next()
		.map(|segment| segment.ident.to_string())
		.unwrap_or_default();
	let owner = segments
		.next()
		.map(|segment| segment.ident.to_string())
		.unwrap_or_default();
	(owner, item)
}

fn unit_variant<'a>(expression: &Expr, owner: &str, variants: &[&'a str]) -> Option<&'a str> {
	let Expr::Path(path) = expression else {
		return None;
	};
	let (found_owner, item) = owner_and_item(&path.path);
	if found_owner != owner {
		return None;
	}
	variants.iter().copied().find(|variant| *variant == item)
}

fn policy_kind(expression: &Expr, context: &str) -> Result<PolicyKind> {
	match unit_variant(expression, "PolicyKind", &["Permissive", "Restrictive"]) {
		Some("Permissive") => Ok(PolicyKind::Permissive),
		Some(_) => Ok(PolicyKind::Restrictive),
		None => Err(strict_payload_error(context, "kind")),
	}
}

fn policy_command(expression: &Expr, context: &str) -> Result<PolicyCommand> {
	let variants = ["All", "Select", "Insert", "Update", "Delete"];
	match unit_variant(expression, "PolicyCommand", &variants) {
		Some("All") => Ok(PolicyCommand::All),
		Some("Select") => Ok(PolicyCommand::Select),
		Some("Insert") => Ok(PolicyCommand::Insert),
		Some("Update") => Ok(PolicyCommand::Update),
		Some(_) => Ok(PolicyCommand::Delete),
		None => Err(strict_payload_error(context, "command")),
	}
}

fn policy_role(expression: &Expr, context: &str) -> Result<PolicyRole> {
	if unit_variant(expression, "PolicyRole", &["Public"]).is_some() {
		return Ok(PolicyRole::Public);
	}
	if let Expr::Call(call) = expression
		&& let Expr::Path(path) = &*call.func
		&& owner_and_item(&path.path) == ("PolicyRole".to_string(), "role".to_string())
		&& call.args.len() == 1
		&& let Some(name) = extract_string_expr(&call.args[0])
	{
		return Ok(PolicyRole::role(name));
	}
	Err(strict_payload_error(context, "roles"))
}

/// Parses `RowSecurityPolicy::new(...)` followed by at most one `with_using`
/// and one `with_check`, whose arguments may be SQL assets.
fn parse_policy(
	expression: &Expr,
	context: &str,
	assets: &mut Option<SqlAssetScope<'_>>,
) -> Result<RowSecurityPolicy> {
	if let Expr::MethodCall(call) = expression {
		let method = call.method.to_string();
		let payload = match method.as_str() {
			"with_using" => SqlPayloadField::PolicyUsing,
			"with_check" => SqlPayloadField::PolicyCheck,
			_ => return Err(strict_payload_error(context, &method)),
		};
		if call.turbofish.is_some() || call.args.len() != 1 {
			return Err(strict_payload_error(context, &method));
		}
		let policy = parse_policy(&call.receiver, context, assets)?;
		let already_set = match payload {
			SqlPayloadField::PolicyUsing => policy.using.is_some(),
			_ => policy.check.is_some(),
		};
		if already_set {
			return Err(strict_payload_error(context, &method));
		}
		let sql = parse_sql_payload(&call.args[0], payload, context, assets)?;
		return Ok(match payload {
			SqlPayloadField::PolicyUsing => policy.with_using(sql),
			_ => policy.with_check(sql),
		});
	}
	let Expr::Call(call) = expression else {
		return Err(strict_payload_error(context, "RowSecurityPolicy"));
	};
	let Expr::Path(path) = &*call.func else {
		return Err(strict_payload_error(context, "RowSecurityPolicy"));
	};
	if owner_and_item(&path.path) != ("RowSecurityPolicy".to_string(), "new".to_string())
		|| call.args.len() != 5
	{
		return Err(strict_payload_error(context, "RowSecurityPolicy"));
	}
	let args: Vec<&Expr> = call.args.iter().collect();
	let table =
		extract_string_expr(args[0]).ok_or_else(|| strict_payload_error(context, "table"))?;
	let name = extract_string_expr(args[1]).ok_or_else(|| strict_payload_error(context, "name"))?;
	let roles = parse_vec_expressions(args[4], "roles")
		.map_err(|_| strict_payload_error(context, "roles"))?
		.iter()
		.map(|role| policy_role(role, context))
		.collect::<Result<Vec<_>>>()?;
	Ok(RowSecurityPolicy::new(
		table,
		name,
		policy_kind(args[2], context)?,
		policy_command(args[3], context)?,
		roles,
	))
}
