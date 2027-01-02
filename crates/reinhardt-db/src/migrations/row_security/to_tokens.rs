use super::*;
use proc_macro2::TokenStream;
use quote::{ToTokens, quote};

impl ToTokens for PolicyKind {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		tokens.extend(match self {
			Self::Permissive => quote! { PolicyKind::Permissive },
			Self::Restrictive => quote! { PolicyKind::Restrictive },
		});
	}
}

impl ToTokens for PolicyCommand {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		tokens.extend(match self {
			Self::All => quote! { PolicyCommand::All },
			Self::Select => quote! { PolicyCommand::Select },
			Self::Insert => quote! { PolicyCommand::Insert },
			Self::Update => quote! { PolicyCommand::Update },
			Self::Delete => quote! { PolicyCommand::Delete },
		});
	}
}

impl ToTokens for PolicyRole {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		tokens.extend(match self {
			Self::Role { name } => quote! { PolicyRole::role(#name) },
			Self::Public => quote! { PolicyRole::Public },
		});
	}
}

pub(crate) fn row_security_policy_to_tokens(
	policy: &RowSecurityPolicy,
	using_override: Option<&TokenStream>,
	check_override: Option<&TokenStream>,
) -> TokenStream {
	let table = &policy.table;
	let name = &policy.name;
	let kind = &policy.kind;
	let command = &policy.command;
	let roles = &policy.roles;
	let mut builder = quote! {
		RowSecurityPolicy::new(#table, #name, #kind, #command, vec![#(#roles),*])
	};
	if let Some(using_tokens) = using_override {
		builder.extend(quote! { .with_using(#using_tokens) });
	} else if let Some(using) = &policy.using {
		builder.extend(quote! { .with_using(#using) });
	}
	if let Some(check_tokens) = check_override {
		builder.extend(quote! { .with_check(#check_tokens) });
	} else if let Some(check) = &policy.check {
		builder.extend(quote! { .with_check(#check) });
	}
	builder
}

impl ToTokens for RowSecurityPolicy {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		tokens.extend(row_security_policy_to_tokens(self, None, None));
	}
}

pub(crate) fn row_security_operation_to_tokens(
	operation: &RowSecurityOperation,
	op_index: usize,
	overrides: &crate::migrations::operations::SqlSlotOverrides,
) -> TokenStream {
	use crate::migrations::operations::{PolicySlot, SqlPayloadSlot};

	let policy_tokens = |policy: &RowSecurityPolicy, slot: PolicySlot| {
		let using_override = overrides.get(&SqlPayloadSlot::RowSecurityUsing {
			op_index,
			policy: slot,
		});
		let check_override = overrides.get(&SqlPayloadSlot::RowSecurityCheck {
			op_index,
			policy: slot,
		});
		row_security_policy_to_tokens(policy, using_override, check_override)
	};
	match operation {
		RowSecurityOperation::CreatePolicy { definition } => {
			let definition = policy_tokens(definition, PolicySlot::Definition);
			quote! { RowSecurityOperation::create_policy(#definition) }
		}
		RowSecurityOperation::AlterPolicy { old, new } => {
			let old = policy_tokens(old, PolicySlot::Old);
			let new = policy_tokens(new, PolicySlot::New);
			quote! { RowSecurityOperation::alter_policy(#old, #new) }
		}
		RowSecurityOperation::DropPolicy { definition } => {
			let definition = policy_tokens(definition, PolicySlot::Definition);
			quote! { RowSecurityOperation::drop_policy(#definition) }
		}
		RowSecurityOperation::SetTableRowSecurity {
			table,
			enabled,
			forced,
		} => {
			let mut builder = quote! { RowSecurityOperation::set_table_row_security(#table) };
			if let Some(enabled) = enabled {
				builder.extend(quote! { .with_enabled(#enabled) });
			}
			if let Some(forced) = forced {
				builder.extend(quote! { .with_forced(#forced) });
			}
			builder
		}
	}
}

impl ToTokens for RowSecurityOperation {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		tokens.extend(row_security_operation_to_tokens(
			self,
			0,
			&crate::migrations::operations::SqlSlotOverrides::new(),
		));
	}
}
