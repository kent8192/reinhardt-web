use super::*;
use proc_macro2::TokenStream;
use quote::{ToTokens, quote};

impl ToTokens for QualifiedName {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		let name = &self.name;
		let mut builder = quote! { QualifiedName::new(#name) };
		if let Some(schema) = &self.schema {
			builder.extend(quote! { .with_schema(#schema) });
		}
		tokens.extend(builder);
	}
}

impl ToTokens for SequenceKey {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		let app = &self.app_label;
		let logical = &self.logical_name;
		tokens.extend(quote! { SequenceKey::new(#app, #logical) });
	}
}

impl ToTokens for SequenceDataType {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		tokens.extend(match self {
			Self::SmallInteger => quote! { SequenceDataType::SmallInteger },
			Self::Integer => quote! { SequenceDataType::Integer },
			Self::BigInteger => quote! { SequenceDataType::BigInteger },
		});
	}
}

impl ToTokens for SequenceBound {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		tokens.extend(match self {
			Self::Default => quote! { SequenceBound::Default },
			Self::Value(value) => quote! { SequenceBound::value(#value) },
		});
	}
}

impl ToTokens for SequenceOptions {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		let mut builder = quote! { SequenceOptions::new() };
		if let Some(value) = self.data_type {
			builder.extend(quote! { .with_data_type(#value) });
		}
		if let Some(value) = self.increment {
			builder.extend(quote! { .with_increment(#value) });
		}
		if let Some(value) = self.min_value {
			builder.extend(quote! { .with_min_value(#value) });
		}
		if let Some(value) = self.max_value {
			builder.extend(quote! { .with_max_value(#value) });
		}
		if let Some(value) = self.start {
			builder.extend(quote! { .with_start(#value) });
		}
		if let Some(value) = self.cache {
			builder.extend(quote! { .with_cache(#value) });
		}
		if let Some(value) = self.cycle {
			builder.extend(quote! { .with_cycle(#value) });
		}
		tokens.extend(builder);
	}
}

impl ToTokens for SequenceOwner {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		let table = &self.table;
		let column = &self.column;
		tokens.extend(quote! { SequenceOwner::new(#table, #column) });
	}
}

impl ToTokens for SequenceDefinition {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		let key = &self.key;
		let name = &self.name;
		let mut builder = quote! { SequenceDefinition::new(#key, #name) };
		if self.options != SequenceOptions::new() {
			let options = &self.options;
			builder.extend(quote! { .with_options(#options) });
		}
		if let Some(owner) = &self.owned_by {
			builder.extend(quote! { .with_owned_by(#owner) });
		}
		tokens.extend(builder);
	}
}

impl ToTokens for SequenceDefault {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		let key = &self.key;
		let name = &self.name;
		tokens.extend(quote! { SequenceDefault::new(#key, #name) });
	}
}

impl ToTokens for IdentityGeneration {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		tokens.extend(match self {
			Self::Always => quote! { IdentityGeneration::Always },
			Self::ByDefault => quote! { IdentityGeneration::ByDefault },
		});
	}
}

impl ToTokens for IdentityDefinition {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		let generation = &self.generation;
		let mut builder = quote! { IdentityDefinition::new(#generation) };
		if let Some(name) = &self.sequence_name {
			builder.extend(quote! { .with_sequence_name(#name) });
		}
		if self.options != SequenceOptions::new() {
			let options = &self.options;
			builder.extend(quote! { .with_options(#options) });
		}
		tokens.extend(builder);
	}
}

impl ToTokens for IdentityOperation {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		let table = &self.table;
		let column = &self.column;
		let field_type = match self.field_type {
			FieldType::SmallInteger => quote! { FieldType::SmallInteger },
			FieldType::Integer => quote! { FieldType::Integer },
			FieldType::BigInteger => quote! { FieldType::BigInteger },
			_ => panic!("identity operation requires an integer column"),
		};
		let mut builder = quote! { IdentityOperation::new(#table, #column, #field_type) };
		if let Some(old) = &self.old {
			builder.extend(quote! { .with_old(#old) });
		}
		if let Some(new) = &self.new {
			builder.extend(quote! { .with_new(#new) });
		}
		if let Some(old_type) = &self.old_field_type {
			let old_type = match old_type {
				FieldType::SmallInteger => quote! { FieldType::SmallInteger },
				FieldType::Integer => quote! { FieldType::Integer },
				FieldType::BigInteger => quote! { FieldType::BigInteger },
				_ => panic!("identity operation requires an integer column"),
			};
			builder.extend(quote! { .with_old_field_type(#old_type) });
		}
		tokens.extend(builder);
	}
}

impl ToTokens for SequenceOperation {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		tokens.extend(match self {
			Self::Create { definition } => quote! { SequenceOperation::create(#definition) },
			Self::Drop { definition } => quote! { SequenceOperation::drop(#definition) },
			Self::Alter { old, new } => quote! { SequenceOperation::alter(#old, #new) },
			Self::Rename { key, old, new } => {
				quote! { SequenceOperation::rename(#key, #old, #new) }
			}
			Self::Ownership {
				key,
				name,
				old,
				new,
			} => {
				let mut builder = quote! { SequenceOperation::ownership(#key, #name) };
				if let Some(old) = old {
					builder.extend(quote! { .with_old(#old) });
				}
				if let Some(new) = new {
					builder.extend(quote! { .with_new(#new) });
				}
				builder
			}
			Self::RenameDeclaration { old, new } => {
				quote! { SequenceOperation::rename_declaration(#old, #new) }
			}
			Self::Restart {
				name,
				value,
				reverse_value,
			} => {
				let mut builder = quote! { SequenceOperation::restart(#name, #value) };
				if let Some(reverse_value) = reverse_value {
					builder.extend(quote! { .with_reverse_value(#reverse_value) });
				}
				builder
			}
		});
	}
}
