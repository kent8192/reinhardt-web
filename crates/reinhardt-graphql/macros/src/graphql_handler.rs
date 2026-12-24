//! GraphQL handler macro implementation
//!
//! Provides the `#[graphql_handler]` attribute macro for GraphQL resolvers
//! that use dependency injection.

use crate::crate_paths::{get_reinhardt_di_crate, get_reinhardt_graphql_crate};
use proc_macro2::{Span, TokenStream};
use quote::quote;
use syn::{Error, FnArg, ItemFn, Pat, PatType, Result, Token, Type, punctuated::Punctuated};

/// Information about parameter extractors
#[derive(Clone)]
struct ParamInfo {
	pat: Box<Pat>,
	ty: Box<Type>,
}

/// Information about `#[inject]` parameters
#[derive(Clone)]
struct InjectInfo {
	ty: Box<Type>,
	use_cache: bool,
}

/// Options for `#[inject]` attribute
#[derive(Clone, Default)]
struct InjectOptions {
	use_cache: bool,
}

/// Check if an attribute is `#[inject]`
fn is_inject_attr(attr: &syn::Attribute) -> bool {
	attr.path().is_ident("inject")
}

/// Known option names for `#[inject(...)]`
const KNOWN_INJECT_OPTIONS: &[&str] = &["cache"];

/// Parse `#[inject]` or `#[inject(cache = false)]` attributes
///
/// Returns an error for non-list `#[inject = ...]` syntax, non-boolean `cache`
/// values, or unrecognized options.
fn parse_inject_options(attrs: &[syn::Attribute]) -> Result<InjectOptions> {
	let mut options = InjectOptions {
		use_cache: true, // Default to caching enabled
	};

	for attr in attrs {
		if !is_inject_attr(attr) {
			continue;
		}

		// #[inject] without arguments - use defaults
		if matches!(&attr.meta, syn::Meta::Path(_)) {
			continue;
		}

		// Parse as Meta::List: #[inject(cache = false)]
		let syn::Meta::List(meta_list) = &attr.meta else {
			return Err(Error::new_spanned(
				&attr.meta,
				"invalid `#[inject]` syntax. Expected `#[inject]` or `#[inject(cache = false)]`",
			));
		};

		let nested =
			meta_list.parse_args_with(Punctuated::<syn::Meta, Token![,]>::parse_terminated)?;

		for meta in &nested {
			match meta {
				syn::Meta::NameValue(nv) if nv.path.is_ident("cache") => {
					if let syn::Expr::Lit(syn::ExprLit {
						lit: syn::Lit::Bool(lit_bool),
						..
					}) = &nv.value
					{
						options.use_cache = lit_bool.value;
					} else {
						return Err(Error::new_spanned(
							&nv.value,
							"`cache` option expects a boolean value (e.g., `cache = false`)",
						));
					}
				}
				other if other.path().is_ident("cache") => {
					return Err(Error::new_spanned(
						other,
						"`cache` option expects a boolean value (e.g., `cache = false`)",
					));
				}
				other => {
					let name = other
						.path()
						.get_ident()
						.map(ToString::to_string)
						.unwrap_or_else(|| "<unknown>".to_string());
					return Err(Error::new_spanned(
						other.path(),
						format!(
							"unrecognized `inject` option `{name}`. \
							 Valid options: {}",
							KNOWN_INJECT_OPTIONS
								.iter()
								.map(|o| format!("`{o}`"))
								.collect::<Vec<_>>()
								.join(", ")
						),
					));
				}
			}
		}
	}

	Ok(options)
}

/// Detect parameters with `#[inject]` attribute
fn detect_inject_params(inputs: &Punctuated<FnArg, Token![,]>) -> Result<Vec<InjectInfo>> {
	let mut inject_params = Vec::new();

	for input in inputs {
		if let FnArg::Typed(PatType { attrs, ty, .. }) = input {
			let has_inject = attrs.iter().any(is_inject_attr);

			if has_inject {
				let options = parse_inject_options(attrs)?;
				inject_params.push(InjectInfo {
					ty: ty.clone(),
					use_cache: options.use_cache,
				});
			}
		}
	}

	Ok(inject_params)
}

/// Detect non-inject parameters (regular parameters)
fn detect_regular_params(inputs: &Punctuated<FnArg, Token![,]>) -> Vec<ParamInfo> {
	let mut params = Vec::new();

	for input in inputs {
		if let FnArg::Typed(pat_type) = input {
			// Skip parameters with #[inject] attribute
			if pat_type.attrs.iter().any(is_inject_attr) {
				continue;
			}

			params.push(ParamInfo {
				pat: pat_type.pat.clone(),
				ty: pat_type.ty.clone(),
			});
		} else if let FnArg::Receiver(_) = input {
			// Include &self parameters
			params.push(ParamInfo {
				pat: Box::new(Pat::Verbatim(quote! { self })),
				ty: Box::new(Type::Verbatim(quote! { &Self })),
			});
		}
	}

	params
}

/// Strip `#[inject]` attributes from function parameters
fn strip_inject_attrs(inputs: &Punctuated<FnArg, Token![,]>) -> Vec<FnArg> {
	inputs
		.iter()
		.map(|arg| {
			if let FnArg::Typed(pat_type) = arg {
				let mut pat_type = pat_type.clone();
				pat_type.attrs.retain(|attr| !is_inject_attr(attr));
				FnArg::Typed(pat_type)
			} else {
				arg.clone()
			}
		})
		.collect()
}

/// Generate wrapper function with DI support
pub(crate) fn expand_graphql_handler(input: ItemFn) -> Result<TokenStream> {
	let inject_params = detect_inject_params(&input.sig.inputs)?;

	// If no #[inject] parameters, return the function as-is
	if inject_params.is_empty() {
		return Ok(quote! { #input });
	}

	let regular_params = detect_regular_params(&input.sig.inputs);

	// Original function name
	let original_fn_name = &input.sig.ident;

	// Create new name for the original function
	let impl_fn_name = syn::Ident::new(&format!("{}_impl", original_fn_name), Span::call_site());

	// Function visibility, attributes (excluding #[graphql_handler]), return type, etc.
	let vis = &input.vis;
	let fn_attrs: Vec<_> = input
		.attrs
		.iter()
		.filter(|attr| !attr.path().is_ident("graphql_handler"))
		.collect();
	let return_type = &input.sig.output;
	let asyncness = &input.sig.asyncness;
	let generics = &input.sig.generics;

	// Original function body
	let body = &input.block;

	// Strip #[inject] attributes from parameters for the impl function
	let impl_inputs = strip_inject_attrs(&input.sig.inputs);
	let impl_inputs = Punctuated::<FnArg, Token![,]>::from_iter(impl_inputs);

	// Generate DI context extraction
	// We need to detect which parameter is async_graphql::Context<'_>
	let context_param = regular_params
		.iter()
		.find(|p| {
			if let Type::Reference(type_ref) = &*p.ty
				&& let Type::Path(type_path) = &*type_ref.elem
			{
				return type_path
					.path
					.segments
					.last()
					.map(|seg| seg.ident == "Context")
					.unwrap_or(false);
			}
			false
		})
		.ok_or_else(|| {
			Error::new(
				Span::call_site(),
				"#[graphql_handler] requires an async_graphql::Context parameter",
			)
		})?;

	let context_pat = &context_param.pat;

	// Get dynamic crate paths
	let di_crate = get_reinhardt_di_crate()?;
	let graphql_crate = get_reinhardt_graphql_crate()?;

	// Generate DI extraction code
	let di_context_extraction = quote! {
		let __di_ctx = {
			let __shared_ctx = #context_pat
				.get_di_context()
				.map_err(|e| ::async_graphql::Error::new(format!(
					"DI context not set. Ensure the schema was built with .data(injection_ctx): {:?}", e
				)))?;
			::std::sync::Arc::new((*__shared_ctx).fork())
		};
	};

	// Generate injection calls
	let inject_bindings: Vec<_> = (0..inject_params.len())
		.map(|index| syn::Ident::new(&format!("__reinhardt_injected_{index}"), Span::mixed_site()))
		.collect();
	let injection_calls: Vec<_> = inject_params
		.iter()
		.zip(&inject_bindings)
		.map(|(param, binding)| {
			let ty = &param.ty;
			let use_cache = param.use_cache;

			quote! {
				let #binding: #ty = {
					use #di_crate::{
						__InjectFallbackResolver as _,
						__InjectWrapperResolver as _,
					};
					#di_crate::__InjectResolver::<#ty>::new()
						.__resolve_inject_parameter(&__di_ctx, #use_cache)
				}
					.await
					.map_err(|e| ::async_graphql::Error::new(
						format!("Dependency injection failed for {}: {:?}", stringify!(#ty), e)
					))?;
			}
		})
		.collect();

	// Preserve source parameter order while replacing injected patterns with values.
	let mut inject_index = 0;
	let call_args: Vec<_> = input
		.sig
		.inputs
		.iter()
		.filter_map(|arg| match arg {
			FnArg::Receiver(_) => None,
			FnArg::Typed(pat_type) if pat_type.attrs.iter().any(is_inject_attr) => {
				let binding = &inject_bindings[inject_index];
				inject_index += 1;
				Some(quote! { #binding })
			}
			FnArg::Typed(pat_type) => {
				let pat = &pat_type.pat;
				Some(quote! { #pat })
			}
		})
		.collect();

	// Wrapper function inputs (only regular parameters, without #[inject])
	let wrapper_inputs: Vec<_> = regular_params
		.iter()
		.enumerate()
		.map(|(i, p)| {
			let pat = &p.pat;
			let ty = &p.ty;
			if i == 0 && matches!(**pat, Pat::Verbatim(_)) {
				// &self parameter
				quote! { &self }
			} else {
				quote! { #pat: #ty }
			}
		})
		.collect();
	let wrapper_inputs = Punctuated::<TokenStream, Token![,]>::from_iter(wrapper_inputs);

	// Generate the wrapper function
	let expanded = quote! {
		// Original function (renamed to {name}_impl)
		#(#fn_attrs)*
		#asyncness fn #impl_fn_name #generics(#impl_inputs) #return_type #body

		// Wrapper function (keeps the original name)
		#(#fn_attrs)*
		#vis #asyncness fn #original_fn_name #generics(#wrapper_inputs) #return_type {
			use #graphql_crate::GraphQLContextExt;

			// Extract DI context
			#di_context_extraction

			// Resolve dependencies
			#(#injection_calls)*

			// Call original function
			#impl_fn_name(#(#call_args),*).await
		}
	};

	Ok(expanded)
}

#[cfg(test)]
mod tests {
	use super::*;
	use syn::parse_quote;

	#[test]
	fn parse_inject_options_handles_default_and_boolean_cache() {
		// Arrange
		let bare: syn::Attribute = parse_quote!(#[inject]);
		let disabled: syn::Attribute = parse_quote!(#[inject(cache = false)]);
		let enabled: syn::Attribute = parse_quote!(#[inject(cache = true)]);

		// Act
		let bare_opts = parse_inject_options(&[bare]).unwrap();
		let disabled_opts = parse_inject_options(&[disabled]).unwrap();
		let enabled_opts = parse_inject_options(&[enabled]).unwrap();

		// Assert
		assert!(bare_opts.use_cache);
		assert!(!disabled_opts.use_cache);
		assert!(enabled_opts.use_cache);
	}

	#[test]
	fn detect_inject_params_preserves_cache_false() {
		// Arrange
		let input: ItemFn = parse_quote! {
			async fn resolve(
				ctx: &async_graphql::Context<'_>,
				#[inject(cache = false)] db: Database,
				#[inject] cache: Cache,
			) -> async_graphql::Result<String> {
				let _ = (ctx, db, cache);
				Ok(String::new())
			}
		};

		// Act
		let params = detect_inject_params(&input.sig.inputs).unwrap();

		// Assert
		assert_eq!(params.len(), 2);
		assert!(!params[0].use_cache);
		assert!(params[1].use_cache);
	}

	#[test]
	fn graphql_handler_rejects_invalid_inject_options() {
		// Arrange
		let cases: [(ItemFn, &str); 4] = [
			(
				parse_quote! {
					async fn resolve(
						ctx: &async_graphql::Context<'_>,
						#[inject(cache = "yes")] db: Database,
					) -> async_graphql::Result<String> {
						let _ = (ctx, db);
						Ok(String::new())
					}
				},
				"`cache` option expects a boolean value",
			),
			(
				parse_quote! {
					async fn resolve(
						ctx: &async_graphql::Context<'_>,
						#[inject(foo = true)] db: Database,
					) -> async_graphql::Result<String> {
						let _ = (ctx, db);
						Ok(String::new())
					}
				},
				"unrecognized `inject` option `foo`. Valid options: `cache`",
			),
			(
				parse_quote! {
					async fn resolve(
						ctx: &async_graphql::Context<'_>,
						#[inject = true] db: Database,
					) -> async_graphql::Result<String> {
						let _ = (ctx, db);
						Ok(String::new())
					}
				},
				"invalid `#[inject]` syntax",
			),
			(
				parse_quote! {
					async fn resolve(
						ctx: &async_graphql::Context<'_>,
						#[inject(scope = Singleton)] db: Database,
					) -> async_graphql::Result<String> {
						let _ = (ctx, db);
						Ok(String::new())
					}
				},
				"unrecognized `inject` option `scope`. Valid options: `cache`",
			),
		];

		for (input, expected) in cases {
			// Act
			let err = expand_graphql_handler(input)
				.expect_err("invalid #[inject] option must fail expansion");

			// Assert
			assert!(
				err.to_string().contains(expected),
				"expected `{expected}`, got `{err}`"
			);
		}
	}
}
