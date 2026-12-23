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

impl ToTokens for RowSecurityPolicy {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		let table = &self.table;
		let name = &self.name;
		let kind = &self.kind;
		let command = &self.command;
		let roles = &self.roles;
		let mut builder = quote! {
			RowSecurityPolicy::new(#table, #name, #kind, #command, vec![#(#roles),*])
		};
		if let Some(using) = &self.using {
			builder.extend(quote! { .with_using(#using) });
		}
		if let Some(check) = &self.check {
			builder.extend(quote! { .with_check(#check) });
		}
		tokens.extend(builder);
	}
}

fn optional_flag(flag: &Option<bool>) -> TokenStream {
	match flag {
		Some(value) => quote! { Some(#value) },
		None => quote! { None },
	}
}

impl ToTokens for RowSecurityOperation {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		tokens.extend(match self {
			Self::CreatePolicy { definition } => {
				quote! { RowSecurityOperation::CreatePolicy { definition: #definition } }
			}
			Self::AlterPolicy { old, new } => {
				quote! { RowSecurityOperation::AlterPolicy { old: #old, new: #new } }
			}
			Self::DropPolicy { definition } => {
				quote! { RowSecurityOperation::DropPolicy { definition: #definition } }
			}
			Self::SetTableRowSecurity {
				table,
				enabled,
				forced,
			} => {
				let enabled = optional_flag(enabled);
				let forced = optional_flag(forced);
				quote! {
					RowSecurityOperation::SetTableRowSecurity {
						table: #table.to_string(),
						enabled: #enabled,
						forced: #forced,
					}
				}
			}
		});
	}
}
