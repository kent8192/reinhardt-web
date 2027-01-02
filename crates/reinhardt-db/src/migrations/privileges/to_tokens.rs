use super::*;
use proc_macro2::TokenStream;
use quote::{ToTokens, quote};

fn string_vec_tokens(values: &[String]) -> TokenStream {
	if values.is_empty() {
		quote! { Vec::<String>::new() }
	} else {
		quote! { vec![#(#values),*] }
	}
}

impl ToTokens for PrivilegeKind {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		tokens.extend(match self {
			Self::Select => quote! { PrivilegeKind::Select },
			Self::Insert => quote! { PrivilegeKind::Insert },
			Self::Update => quote! { PrivilegeKind::Update },
			Self::Delete => quote! { PrivilegeKind::Delete },
			Self::Truncate => quote! { PrivilegeKind::Truncate },
			Self::References => quote! { PrivilegeKind::References },
			Self::Trigger => quote! { PrivilegeKind::Trigger },
			Self::Usage => quote! { PrivilegeKind::Usage },
			Self::Create => quote! { PrivilegeKind::Create },
			Self::Execute => quote! { PrivilegeKind::Execute },
		});
	}
}

impl ToTokens for PrivilegeTarget {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		tokens.extend(match self {
			Self::Table { name } => quote! { PrivilegeTarget::table(#name) },
			Self::Sequence { name } => quote! { PrivilegeTarget::sequence(#name) },
			Self::Schema { name } => quote! { PrivilegeTarget::schema(#name) },
		});
	}
}

impl ToTokens for PrivilegeGrantee {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		tokens.extend(match self {
			Self::Role { name } => quote! { PrivilegeGrantee::role(#name) },
			Self::Public => quote! { PrivilegeGrantee::Public },
		});
	}
}

impl ToTokens for PrivilegeEntry {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		let privilege = &self.privilege;
		let mut builder = quote! { PrivilegeEntry::new(#privilege) };
		if let Some(columns) = &self.columns {
			let columns_tokens = string_vec_tokens(columns);
			builder.extend(quote! { .with_columns(#columns_tokens) });
		}
		tokens.extend(builder);
	}
}

impl ToTokens for ObjectPrivileges {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		let target = &self.target;
		let privileges = if self.privileges.is_empty() {
			quote! { Vec::<PrivilegeEntry>::new() }
		} else {
			let items = &self.privileges;
			quote! { vec![#(#items),*] }
		};
		let grantees = &self.grantees;
		let mut builder = quote! {
			ObjectPrivileges::new(#target, #privileges, vec![#(#grantees),*])
		};
		if self.grant_option {
			builder.extend(quote! { .with_grant_option(true) });
		}
		if self.option_only {
			builder.extend(quote! { .with_option_only(true) });
		}
		tokens.extend(builder);
	}
}

impl ToTokens for DefaultPrivilegeTarget {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		tokens.extend(match self {
			Self::Tables => quote! { DefaultPrivilegeTarget::Tables },
			Self::Sequences => quote! { DefaultPrivilegeTarget::Sequences },
			Self::Functions => quote! { DefaultPrivilegeTarget::Functions },
			Self::Types => quote! { DefaultPrivilegeTarget::Types },
			Self::Schemas => quote! { DefaultPrivilegeTarget::Schemas },
		});
	}
}

impl ToTokens for DefaultPrivileges {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		let roles = string_vec_tokens(&self.target_roles);
		let object = &self.object;
		let privileges = &self.privileges;
		let grantees = &self.grantees;
		let mut builder = quote! {
			DefaultPrivileges::new(#roles, #object, vec![#(#privileges),*], vec![#(#grantees),*])
		};
		if !self.schemas.is_empty() {
			let schemas = &self.schemas;
			builder.extend(quote! { .with_schemas(vec![#(#schemas),*]) });
		}
		if self.grant_option {
			builder.extend(quote! { .with_grant_option(true) });
		}
		if self.option_only {
			builder.extend(quote! { .with_option_only(true) });
		}
		tokens.extend(builder);
	}
}

impl ToTokens for PrivilegeOperation {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		tokens.extend(match self {
			Self::Grant { definition } => {
				quote! { PrivilegeOperation::grant(#definition) }
			}
			Self::Revoke {
				definition,
				cascade,
			} => {
				let mut builder = quote! { PrivilegeOperation::revoke(#definition) };
				if *cascade {
					builder.extend(quote! { .with_cascade(true) });
				}
				builder
			}
			Self::GrantDefault { definition } => {
				quote! { PrivilegeOperation::grant_default(#definition) }
			}
			Self::RevokeDefault { definition } => {
				quote! { PrivilegeOperation::revoke_default(#definition) }
			}
		});
	}
}
