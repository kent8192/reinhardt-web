//! Attribute macro implementation for `#[model(...)]`

use crate::crate_paths::{get_reinhardt_crate, get_serde_crate};
use crate::model_derive::{generate_named_model_form_contract, parse_model_attributes};
use proc_macro2::TokenStream;
use quote::quote;
use syn::parse::Parser;
use syn::{Attribute, Field, ItemStruct, Result, Type};

/// Rewrite the literal before Rust checks generic arguments. Keep the caller's
/// marker path so imports and facade aliases continue to work.
fn normalize_reference(
	field: &mut Field,
	app: Option<&str>,
	root: &TokenStream,
) -> Result<Option<Type>> {
	let Type::Path(path) = &mut field.ty else {
		return Ok(None);
	};
	let Some(segment) = path.path.segments.last_mut() else {
		return Ok(None);
	};
	if segment.ident != "ForeignKeyField" && segment.ident != "OneToOneField" {
		return Ok(None);
	}
	let syn::PathArguments::AngleBracketed(args) = &mut segment.arguments else {
		return Err(syn::Error::new_spanned(
			segment,
			"expected a relationship target",
		));
	};
	use syn::GenericArgument::{Const, Type as Ty};
	match args.args.iter().collect::<Vec<_>>().as_slice() {
		[Ty(target)] => Ok(Some(
			syn::parse_quote!(<#target as #root::model_info::InfoModel>::PrimaryKey),
		)),
		[Ty(_), Ty(key)] => Ok(Some(key.clone())),
		[
			Const(syn::Expr::Lit(syn::ExprLit {
				lit: syn::Lit::Str(target),
				..
			})),
			Ty(key),
		] => {
			let value = target.value();
			let valid = |part: &str| {
				let mut chars = part.chars();
				chars
					.next()
					.is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
					&& chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
			};
			let qualified = match value.split_once('.') {
				Some((app, model)) if valid(app) && valid(model) => value,
				None if valid(&value) => {
					let app = app.ok_or_else(|| {
						syn::Error::new(
							target.span(),
							"app_label is required for an unqualified relationship",
						)
					})?;
					format!("{app}.{value}")
				}
				_ => {
					return Err(syn::Error::new(
						target.span(),
						"expected a relationship target of the form Model or app_label.Model",
					));
				}
			};
			let key = key.clone();
			field
				.attrs
				.push(syn::parse_quote!(#[reinhardt_internal_rel_target(#qualified)]));
			args.args[0] = Ty(syn::parse_quote!(()));
			Ok(Some(key))
		}
		[Const(_)] => Err(syn::Error::new_spanned(
			args,
			"string relationship targets require an explicit key type",
		)),
		_ => Err(syn::Error::new_spanned(
			args,
			"expected Target, Target with a key type, or a model string with a key type",
		)),
	}
}

pub(crate) fn model_attribute_impl(
	args: TokenStream,
	mut input: ItemStruct,
) -> Result<TokenStream> {
	// Get dynamic crate paths for code generation
	let reinhardt = get_reinhardt_crate();
	let model_attributes = parse_model_attributes.parse2(args.clone())?;
	let named_contract_output = model_attributes
		.named_form
		.as_ref()
		.map(|config| generate_named_model_form_contract(&input, config))
		.transpose()?;

	// Check if #[derive(Model)] already exists (avoid double processing)
	// Parse derive tokens properly instead of fragile string matching
	let derive_model_idx = input.attrs.iter().position(|attr| {
		if attr.path().is_ident("derive")
			&& let syn::Meta::List(meta_list) = &attr.meta
		{
			// Parse the token stream as a punctuated list of paths
			if let Ok(paths) = meta_list.parse_args_with(
				syn::punctuated::Punctuated::<syn::Path, syn::Token![,]>::parse_terminated,
			) {
				return paths.iter().any(|path| {
					// Match exact "Model" or paths ending in "Model" (e.g., reinhardt::macros::Model)
					path.segments.last().is_some_and(|seg| seg.ident == "Model")
				});
			}
			return false;
		}
		false
	});

	// Earlier derives have already expanded. Those and handwritten implementations
	// opt out with `serde = false`. Preserve any derives still visible here.
	let automatic = model_attributes.serde.unwrap_or(true);
	let serialize = has_derive_trait(&input.attrs, "Serialize");
	let deserialize = has_derive_trait(&input.attrs, "Deserialize");
	let model_serde = automatic || serialize || deserialize;
	if automatic && (!serialize || !deserialize) {
		let serde = get_serde_crate();
		let mut derives = Vec::new();
		if !serialize {
			derives.push(quote!(#serde::Serialize));
		}
		if !deserialize {
			derives.push(quote!(#serde::Deserialize));
		}
		input
			.attrs
			.push(syn::parse_quote!(#[derive(#(#derives),*)]));
	}
	if model_serde
		&& !input.attrs.iter().any(|attr| {
			attr.path().is_ident("serde")
				&& attr
					.parse_args_with(
						syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
					)
					.is_ok_and(|items| items.iter().any(|m| m.path().is_ident("crate")))
		}) {
		let path = get_serde_crate().to_string();
		input.attrs.push(syn::parse_quote!(#[serde(crate = #path)]));
	}
	let config_attr: Attribute = syn::parse_quote! { #[model_config(#args)] };

	/// Check if a specific trait is already in `#[derive(...)]` attributes
	fn has_derive_trait(attrs: &[Attribute], trait_name: &str) -> bool {
		attrs.iter().any(|attr| {
			if attr.path().is_ident("derive")
				&& let syn::Meta::List(meta_list) = &attr.meta
			{
				// Parse the token stream as a punctuated list of paths
				if let Ok(paths) = meta_list.parse_args_with(
					syn::punctuated::Punctuated::<syn::Path, syn::Token![,]>::parse_terminated,
				) {
					return paths.iter().any(|path| {
						path.segments
							.last()
							.is_some_and(|seg| seg.ident == trait_name)
					});
				}
				return false;
			}
			false
		})
	}

	// Collect existing field names to avoid duplicates
	let existing_field_names: std::collections::HashSet<String> =
		if let syn::Fields::Named(ref fields) = input.fields {
			fields
				.named
				.iter()
				.filter_map(|f| f.ident.as_ref().map(|i| i.to_string()))
				.collect()
		} else {
			std::collections::HashSet::new()
		};

	let mut fk_id_fields: Vec<Field> = Vec::new();
	if let syn::Fields::Named(fields) = &mut input.fields {
		for field in &mut fields.named {
			let Some(attr) = field.attrs.iter().find(|a| a.path().is_ident("rel")) else {
				continue;
			};
			let rel = crate::rel::RelAttribute::from_attribute(attr)?;
			if !matches!(
				rel.rel_type,
				crate::rel::RelationType::ForeignKey | crate::rel::RelationType::OneToOne
			) {
				continue;
			}
			let Some(key) =
				normalize_reference(field, model_attributes.app_label.as_deref(), &reinhardt)?
			else {
				continue;
			};
			let Some(name) = &field.ident else {
				continue;
			};
			let id = quote::format_ident!("{}_id", name);
			if existing_field_names.contains(&id.to_string()) {
				return Err(syn::Error::new_spanned(
					&*field,
					format!(
						"Field '{id}' must not be manually defined. It will be auto-generated from the '{name}' relationship field."
					),
				));
			}
			let db_column = rel
				.db_column
				.map(|column| quote!(#[field(db_column = #column)]));
			let ty = if rel.null == Some(true) {
				quote!(::core::option::Option<#key>)
			} else {
				quote!(#key)
			};
			let default = model_serde.then(|| quote!(#[serde(default)]));
			let vis = &field.vis;
			fk_id_fields.push(syn::parse_quote! {
			 #[fk_id_field]
			 #default
			 #db_column
			 #vis #id: #ty
			});
		}
	}

	// Process struct fields to add #[serde(skip)] to ManyToMany and ForeignKey fields
	if let syn::Fields::Named(ref mut fields) = input.fields {
		for field in fields.named.iter_mut() {
			// Check if this field has #[rel(many_to_many, ...)] attribute
			let has_many_to_many = field.attrs.iter().any(|attr| {
				if attr.path().is_ident("rel") {
					// Parse the attribute to check for many_to_many
					if let syn::Meta::List(meta_list) = &attr.meta {
						let tokens_str = meta_list.tokens.to_string();
						return tokens_str.contains("many_to_many");
					}
				}
				false
			});

			// Check if this is a ForeignKey or OneToOne field
			let is_fk_field = matches!(&field.ty, Type::Path(p) if p.path.segments.last().is_some_and(|s| s.ident=="ForeignKeyField" || s.ident=="OneToOneField"));

			if model_serde && (has_many_to_many || is_fk_field) {
				// Check if #[serde(skip)] already exists
				let has_serde_skip = field.attrs.iter().any(|attr| {
					if attr.path().is_ident("serde")
						&& let syn::Meta::List(meta_list) = &attr.meta
					{
						let tokens_str = meta_list.tokens.to_string();
						return tokens_str.contains("skip");
					}
					false
				});

				// Add #[serde(skip)] if not already present
				if !has_serde_skip {
					let serde_skip_attr: Attribute = syn::parse_quote! { #[serde(skip)] };
					field.attrs.push(serde_skip_attr);
					let injected_skip_marker: Attribute =
						syn::parse_quote! { #[reinhardt_internal_relation_serde_skip] };
					field.attrs.push(injected_skip_marker);
				}
			}
		}

		// Add generated _id fields to the struct
		for fk_field in fk_id_fields {
			fields.named.push(fk_field);
		}
	}

	if let Some(derive_model_idx) = derive_model_idx {
		// Keep the existing #[derive(Model)] instead of injecting another one.
		// The active attribute is removed before the derive runs, so forward it
		// through the registered helper attribute after relation normalization.
		input.attrs.insert(derive_model_idx + 1, config_attr);
		return Ok(if let Some(contract) = named_contract_output {
			quote! {
				#contract
				#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
				#input
			}
		} else {
			quote! { #input }
		});
	}

	// Build derive attribute with Model derive macro
	// Model must be first for proper attribute processing
	// Use reinhardt::macros::Model for hierarchical imports
	// (reinhardt::Model refers to the trait, not the derive macro)
	let model_path = quote!(#reinhardt::macros::Model);

	// Check which common traits need to be added
	// Note: Eq and Hash are NOT included by default because:
	// - Not all types implement Eq/Hash (e.g., f64, f32)
	// - Most models don't need these traits for database operations
	let required_traits = ["Debug", "Clone", "PartialEq"];

	let mut additional_traits = Vec::new();
	for &trait_name in &required_traits {
		if !has_derive_trait(&input.attrs, trait_name) {
			additional_traits.push(trait_name);
		}
	}

	// Find existing derive attribute to merge with, or create a new one
	// This prevents duplicate trait errors when user already has #[derive(...)]
	let existing_derive_idx = input.attrs.iter().position(|attr| {
		attr.path().is_ident("derive") && matches!(&attr.meta, syn::Meta::List(_))
	});

	if let Some(idx) = existing_derive_idx {
		// Merge Model and additional traits into the existing derive attribute
		// Only add traits that are not already present in the existing derive
		if let syn::Meta::List(ref meta_list) = input.attrs[idx].meta {
			let existing_tokens = &meta_list.tokens;
			// Build the new derive attribute with Model first, then additional traits, then existing
			let new_derive_attr: Attribute = if additional_traits.is_empty() {
				// No additional traits needed, just add Model before existing
				syn::parse_quote! { #[derive(#model_path, #existing_tokens)] }
			} else {
				// Add Model first, then only the additional traits not already present
				let traits_str = additional_traits.join(", ");
				let tokens: TokenStream = traits_str
					.parse()
					.expect("Failed to parse derive traits - this is a bug");
				syn::parse_quote! { #[derive(#model_path, #tokens, #existing_tokens)] }
			};
			input.attrs[idx] = new_derive_attr;
		}
	} else {
		// No existing derive attribute, create a new one
		let derive_attr: Attribute = if additional_traits.is_empty() {
			syn::parse_quote! { #[derive(#model_path)] }
		} else {
			let traits_str = additional_traits.join(", ");
			let tokens: TokenStream = traits_str
				.parse()
				.expect("Failed to parse derive traits - this is a bug");
			syn::parse_quote! { #[derive(#model_path, #tokens)] }
		};
		// Insert at the beginning to ensure Model is processed first
		input.attrs.insert(0, derive_attr);
	}

	// Add the helper attribute AFTER the derive
	// Position depends on whether we merged into existing derive or created new one
	let config_insert_pos = if let Some(idx) = existing_derive_idx {
		// Merged into existing derive, insert after it
		idx + 1
	} else {
		// Created new derive at position 0, insert at position 1
		1
	};
	input.attrs.insert(config_insert_pos, config_attr);

	Ok(if let Some(contract) = named_contract_output {
		quote! {
			#contract
			#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
			#input
		}
	} else {
		quote! { #input }
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	#[rstest::rstest]
	#[case("")]
	#[case("a.")]
	#[case(".a")]
	#[case("a.b.c")]
	#[case("a. B")]
	#[case("a.1")]
	#[case("a-b")]
	fn malformed_target_is_rejected(#[case] target: &str) {
		let model = syn::parse_quote! {
		 struct Source {
		  #[rel(foreign_key)]
		  item: ForeignKeyField<#target, i32>
		 }
		};
		let error = model_attribute_impl(quote!(app_label = "test"), model).unwrap_err();
		assert!(error.to_string().contains("app_label.Model"));
	}

	#[rstest::rstest]
	#[case(quote!(#[rel(foreign_key)] item: ForeignKeyField<"a.B">), "explicit key type")]
	#[case(quote!(#[rel(one_to_one,to = Other)] item: OneToOneField<"a.B", i32>), "does not accept 'to'")]
	fn incomplete_or_conflicting_reference_is_rejected(
		#[case] field: TokenStream,
		#[case] message: &str,
	) {
		let model = syn::parse_quote! { struct Source { #field } };
		let error = model_attribute_impl(quote!(app_label = "test"), model).unwrap_err();
		assert!(error.to_string().contains(message), "{error}");
	}
}
