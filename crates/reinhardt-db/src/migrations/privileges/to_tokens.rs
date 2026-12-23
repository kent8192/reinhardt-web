use super::*;
use proc_macro2::TokenStream;
use quote::{ToTokens, quote};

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
			builder.extend(quote! { .with_columns(vec![#(#columns),*]) });
		}
		tokens.extend(builder);
	}
}

impl ToTokens for ObjectPrivileges {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		let target = &self.target;
		let privileges = &self.privileges;
		let grantees = &self.grantees;
		let mut builder = quote! {
			ObjectPrivileges::new(#target, vec![#(#privileges),*], vec![#(#grantees),*])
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
		let roles = &self.target_roles;
		let object = &self.object;
		let privileges = &self.privileges;
		let grantees = &self.grantees;
		let mut builder = quote! {
			DefaultPrivileges::new(vec![#(#roles),*], #object, vec![#(#privileges),*], vec![#(#grantees),*])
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
				quote! { PrivilegeOperation::Grant { definition: #definition } }
			}
			Self::Revoke {
				definition,
				cascade,
			} => {
				quote! { PrivilegeOperation::Revoke { definition: #definition, cascade: #cascade } }
			}
			Self::GrantDefault { definition } => {
				quote! { PrivilegeOperation::GrantDefault { definition: #definition } }
			}
			Self::RevokeDefault { definition } => {
				quote! { PrivilegeOperation::RevokeDefault { definition: #definition } }
			}
		});
	}
}
