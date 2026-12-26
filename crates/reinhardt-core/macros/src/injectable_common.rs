//! Common utilities for injectable macros
//!
//! This module contains shared logic for both function-based (`#[injectable]` on functions)
//! and struct-based (`#[injectable]` on structs) dependency injection.

use crate::crate_paths::{
	get_reinhardt_core_crate, get_reinhardt_di_crate, get_reinhardt_signals_crate,
};
use syn::{Expr, Token, punctuated::Punctuated};

/// Scope for dependency injection
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum InjectionScope {
	/// Request scope - dependencies are created per request (default)
	#[default]
	Request,
	/// Singleton scope - dependencies are created once and shared
	Singleton,
}

/// Parsed options from `#[inject(...)]` attribute
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InjectOptions {
	/// Whether to use caching for dependency resolution
	pub use_cache: bool,
	/// The scope for dependency injection
	pub scope: InjectionScope,
}

impl Default for InjectOptions {
	fn default() -> Self {
		Self {
			use_cache: true,
			scope: InjectionScope::Request,
		}
	}
}

/// Default value specification for `#[no_inject]` fields
#[derive(Debug, Clone)]
pub(crate) enum DefaultValue {
	/// Use Default::default()
	DefaultTrait,
	/// Use a specific expression
	Expression(Expr),
	/// No default value specified - field must be `Option<T>`
	None,
}

/// Parsed options from `#[no_inject(...)]` attribute
#[derive(Debug, Clone)]
pub(crate) struct NoInjectOptions {
	pub default: DefaultValue,
}

/// Check if an attribute is `#[inject]`
pub(crate) fn is_inject_attr(attr: &syn::Attribute) -> bool {
	attr.path().is_ident("inject")
}

/// Check if an attribute is `#[no_inject]`
pub(crate) fn is_no_inject_attr(attr: &syn::Attribute) -> bool {
	attr.path().is_ident("no_inject")
}

/// Known option names for `#[inject(...)]` where `scope` is supported
const KNOWN_FULL_INJECT_OPTIONS: &[&str] = &["cache", "scope"];

/// Known option names for `#[inject(...)]` where only `cache` is supported
const KNOWN_CACHE_ONLY_INJECT_OPTIONS: &[&str] = &["cache"];

fn format_valid_inject_options(options: &[&str]) -> String {
	options
		.iter()
		.map(|o| format!("`{o}`"))
		.collect::<Vec<_>>()
		.join(", ")
}

fn parse_inject_options_with_scope_support(
	attrs: &[syn::Attribute],
	allow_scope: bool,
) -> syn::Result<InjectOptions> {
	let mut options = InjectOptions::default();
	let mut last_inject_attr: Option<&syn::Attribute> = None;
	let known_options = if allow_scope {
		KNOWN_FULL_INJECT_OPTIONS
	} else {
		KNOWN_CACHE_ONLY_INJECT_OPTIONS
	};

	for attr in attrs {
		if !is_inject_attr(attr) {
			continue;
		}
		last_inject_attr = Some(attr);

		// #[inject] without arguments - use defaults
		if matches!(&attr.meta, syn::Meta::Path(_)) {
			continue;
		}

		// Parse as Meta::List: #[inject(cache = false)] or #[inject(scope = Singleton)]
		let syn::Meta::List(meta_list) = &attr.meta else {
			let expected = if allow_scope {
				"`#[inject]`, `#[inject(cache = false)]`, or `#[inject(scope = Singleton)]`"
			} else {
				"`#[inject]` or `#[inject(cache = false)]`"
			};
			return Err(syn::Error::new_spanned(
				&attr.meta,
				format!("invalid `#[inject]` syntax. Expected {expected}"),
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
						return Err(syn::Error::new_spanned(
							&nv.value,
							"`cache` option expects a boolean value (e.g., `cache = false`)",
						));
					}
				}
				other if other.path().is_ident("cache") => {
					return Err(syn::Error::new_spanned(
						other,
						"`cache` option expects a boolean value (e.g., `cache = false`)",
					));
				}
				syn::Meta::NameValue(nv) if allow_scope && nv.path.is_ident("scope") => {
					if let syn::Expr::Path(path_expr) = &nv.value {
						if path_expr.path.is_ident("Singleton") {
							options.scope = InjectionScope::Singleton;
						} else if path_expr.path.is_ident("Request") {
							options.scope = InjectionScope::Request;
						} else {
							return Err(syn::Error::new_spanned(
								&nv.value,
								"`scope` option expects `Singleton` or `Request` (e.g., `scope = Singleton`)",
							));
						}
					} else {
						return Err(syn::Error::new_spanned(
							&nv.value,
							"`scope` option expects `Singleton` or `Request` (e.g., `scope = Singleton`)",
						));
					}
				}
				other if allow_scope && other.path().is_ident("scope") => {
					return Err(syn::Error::new_spanned(
						other,
						"`scope` option expects `Singleton` or `Request` (e.g., `scope = Singleton`)",
					));
				}
				other => {
					let name = other
						.path()
						.get_ident()
						.map(ToString::to_string)
						.unwrap_or_else(|| "<unknown>".to_string());
					return Err(syn::Error::new_spanned(
						other.path(),
						format!(
							"unrecognized `inject` option `{name}`. Valid options: {}",
							format_valid_inject_options(known_options)
						),
					));
				}
			}
		}
	}

	if allow_scope
		&& !options.use_cache
		&& options.scope == InjectionScope::Singleton
		&& let Some(attr) = last_inject_attr
	{
		return Err(syn::Error::new_spanned(
			attr,
			"`cache = false` cannot be combined with `scope = Singleton`: singleton scope inherently caches a single shared instance across requests; omit `cache = false` or use `scope = Request`",
		));
	}

	Ok(options)
}

/// Parse `#[inject]`, `#[inject(cache = false)]`, or `#[inject(scope = Singleton)]` attributes
///
/// Supports `cache` (boolean) and `scope` (`Singleton` | `Request`).
/// Used only by `#[injectable]` on structs and functions where `scope` is implemented.
/// Returns an error for non-list `#[inject = ...]` syntax, invalid values, or unrecognized options.
pub(crate) fn parse_inject_options(attrs: &[syn::Attribute]) -> syn::Result<InjectOptions> {
	parse_inject_options_with_scope_support(attrs, true)
}

/// Parse `#[inject]` or `#[inject(cache = false)]` attributes for cache-only macros
///
/// Supports `cache` (boolean) only; rejects `scope`, non-list `#[inject = ...]` syntax,
/// non-boolean `cache` values, and unrecognized options.
pub(crate) fn parse_cache_only_inject_options(
	attrs: &[syn::Attribute],
) -> syn::Result<InjectOptions> {
	parse_inject_options_with_scope_support(attrs, false)
}

/// Parse `#[no_inject]` or `#[no_inject(default = ...)]` attributes
///
/// Returns `Some(NoInjectOptions)` if `#[no_inject]` attribute is found, `None` otherwise.
pub(crate) fn parse_no_inject_options(attrs: &[syn::Attribute]) -> Option<NoInjectOptions> {
	for attr in attrs {
		if !is_no_inject_attr(attr) {
			continue;
		}

		// #[no_inject] without arguments -> None default
		if matches!(&attr.meta, syn::Meta::Path(_)) {
			return Some(NoInjectOptions {
				default: DefaultValue::None,
			});
		}

		// Try to parse as Meta::List: #[no_inject(default = ...)]
		if let syn::Meta::List(meta_list) = &attr.meta
			&& let Ok(nested) =
				meta_list.parse_args_with(Punctuated::<syn::Meta, Token![,]>::parse_terminated)
		{
			for meta in nested {
				if let syn::Meta::NameValue(nv) = meta
					&& nv.path.is_ident("default")
				{
					// Check if the value is the special "Default" keyword
					if let Expr::Path(path_expr) = &nv.value
						&& path_expr.path.is_ident("Default")
					{
						return Some(NoInjectOptions {
							default: DefaultValue::DefaultTrait,
						});
					} else {
						// Any other expression
						return Some(NoInjectOptions {
							default: DefaultValue::Expression(nv.value.clone()),
						});
					}
				}
			}
		}

		// If we found #[no_inject(...)] but couldn't parse it, return None default
		return Some(NoInjectOptions {
			default: DefaultValue::None,
		});
	}

	None
}

// ============================================================================
// Code Generation Utilities for DI
// ============================================================================

use proc_macro2::TokenStream;
pub(crate) fn generate_inject_resolver_expr(
	di_crate: &TokenStream,
	ty: &syn::Type,
	ctx: TokenStream,
	use_cache: bool,
) -> TokenStream {
	quote::quote! {
		{
			use #di_crate::{
				__InjectFallbackResolver as _,
				__InjectWrapperResolver as _,
			};
			#di_crate::__InjectResolver::<#ty>::new()
				.__resolve_inject_parameter(#ctx, #use_cache)
				.await
		}
	}
}

/// Information about `#[inject]` parameters (for code generation)
///
/// This struct is part of the DI code generation infrastructure and will be used
/// by macro extensions like `#[action]` and `#[receiver]` with use_inject support.
#[derive(Clone)]
pub(crate) struct InjectParamInfo {
	/// Parameter type
	pub ty: Box<syn::Type>,
	/// Inject options (cache, scope)
	pub options: InjectOptions,
	/// Expression-safe identifier for the resolved dependency
	pub resolved_ident: syn::Ident,
}

/// Detects parameters with `#[inject]` attribute from function arguments.
///
/// This function is part of the DI code generation infrastructure and is used
/// by macro extensions like `#[action]` and `#[receiver]` with use_inject support.
///
/// # Integration
///
/// - `#[action]` macro: Controller action methods with automatic DI
/// - `#[receiver]` macro: Signal receiver functions with injected dependencies
/// - use_inject flag: Enable DI for custom macros
pub(crate) fn detect_inject_params(
	inputs: &syn::punctuated::Punctuated<syn::FnArg, Token![,]>,
) -> syn::Result<Vec<InjectParamInfo>> {
	let mut inject_params = Vec::new();

	for input in inputs {
		if let syn::FnArg::Typed(syn::PatType { attrs, ty, .. }) = input {
			let has_inject = attrs.iter().any(is_inject_attr);

			if has_inject {
				let options = parse_cache_only_inject_options(attrs)?;
				let resolved_ident = syn::Ident::new(
					&format!("__reinhardt_injected_{}", inject_params.len()),
					proc_macro2::Span::mixed_site(),
				);
				inject_params.push(InjectParamInfo {
					ty: ty.clone(),
					options,
					resolved_ident,
				});
			}
		}
	}

	Ok(inject_params)
}

/// Generates DI context extraction code from a Request.
///
/// This function is used by `#[action]` and `#[receiver]` macros to extract
/// the DI context from request objects for dependency resolution.
/// Also sets up `__resolve_ctx` for use with `RESOLVE_CTX.scope()`.
pub(crate) fn generate_di_context_extraction(request_ident: &syn::Ident) -> TokenStream {
	let di_crate = get_reinhardt_di_crate();
	let core_crate = get_reinhardt_core_crate();

	quote::quote! {
		let __shared_ctx = #request_ident.get_di_context::<::std::sync::Arc<#di_crate::InjectionContext>>()
			.ok_or_else(|| #core_crate::exception::Error::Internal(
				"DI context not set. Ensure the router is configured with .with_di_context()".to_string()
			))?;
		let __di_request = #request_ident.clone_for_di();
		let __di_ctx = ::std::sync::Arc::new((*__shared_ctx).fork_for_request(__di_request));
		let __resolve_ctx = #di_crate::resolve_context::ResolveContext {
			root: ::std::sync::Arc::clone(&__shared_ctx),
			current: ::std::sync::Arc::clone(&__di_ctx),
		};
	}
}

/// Generates DI context extraction code from an optional `Arc<InjectionContext>`.
///
/// Used for Signal receivers where DI context is passed as an Option.
/// This function enables `#[receiver]` macros to handle optional DI contexts
/// in signal dispatch scenarios.
pub(crate) fn generate_di_context_extraction_from_option(ctx_ident: &syn::Ident) -> TokenStream {
	let signals_crate = get_reinhardt_signals_crate();

	quote::quote! {
		let __di_ctx = #ctx_ident
			.as_ref()
			.ok_or_else(|| #signals_crate::SignalError::new(
				"DI context not available. Use signal.send_with_di_context() to enable injection"
			))?;
	}
}

/// Generates injection resolution calls for a list of inject parameters.
///
/// This function is used by `#[action]` and `#[receiver]` macros to generate
/// dependency injection code for parameters marked with `#[inject]`.
pub(crate) fn generate_injection_calls(inject_params: &[InjectParamInfo]) -> Vec<TokenStream> {
	let di_crate = get_reinhardt_di_crate();
	let core_crate = get_reinhardt_core_crate();

	inject_params
		.iter()
		.map(|param| {
			let resolved_ident = &param.resolved_ident;
			let ty = &param.ty;
			let use_cache = param.options.use_cache;
			let resolve_expr = generate_inject_resolver_expr(
				&di_crate,
				ty,
				quote::quote! { &__di_ctx },
				use_cache,
			);

			quote::quote! {
				let #resolved_ident: #ty = #resolve_expr
					.map_err(|e| #core_crate::exception::Error::Internal(
						format!("Dependency injection failed for {}: {:?}", stringify!(#ty), e)
					))?;
			}
		})
		.collect()
}

/// Generates injection resolution calls with a custom error type.
///
/// Used for WebSocket handlers and Signal receivers that use different error types.
/// This function enables `#[action]` and `#[receiver]` macros to generate error
/// handling code compatible with their specific error types.
pub(crate) fn generate_injection_calls_with_error<F>(
	inject_params: &[InjectParamInfo],
	error_mapper: F,
) -> Vec<TokenStream>
where
	F: Fn(&syn::Type) -> TokenStream,
{
	let di_crate = get_reinhardt_di_crate();

	inject_params
		.iter()
		.map(|param| {
			let resolved_ident = &param.resolved_ident;
			let ty = &param.ty;
			let use_cache = param.options.use_cache;
			let error_conversion = error_mapper(ty);
			let resolve_expr = generate_inject_resolver_expr(
				&di_crate,
				ty,
				quote::quote! { &__di_ctx },
				use_cache,
			);

			quote::quote! {
				let #resolved_ident: #ty = #resolve_expr
					.map_err(|e| #error_conversion)?;
			}
		})
		.collect()
}

/// Generates expression-safe call arguments in their original source order.
pub(crate) fn generate_injected_call_args<'a>(
	inputs: impl IntoIterator<Item = &'a syn::FnArg>,
	inject_params: &[InjectParamInfo],
) -> Vec<TokenStream> {
	let mut inject_params = inject_params.iter();

	inputs
		.into_iter()
		.filter_map(|arg| {
			let syn::FnArg::Typed(pat_type) = arg else {
				return None;
			};

			if pat_type.attrs.iter().any(is_inject_attr) {
				let resolved_ident = &inject_params
					.next()
					.expect("each injected argument must have detected metadata")
					.resolved_ident;
				Some(quote::quote! { #resolved_ident })
			} else {
				let pat = &pat_type.pat;
				Some(quote::quote! { #pat })
			}
		})
		.collect()
}

/// Removes `#[inject]` attributes from function arguments.
///
/// Returns a new list of FnArg with `#[inject]` attributes stripped.
/// This function is used by `#[action]` and `#[receiver]` macros to clean up
/// function signatures after processing `#[inject]` attributes for code generation.
pub(crate) fn strip_inject_attrs(
	inputs: &syn::punctuated::Punctuated<syn::FnArg, Token![,]>,
) -> Vec<syn::FnArg> {
	inputs
		.iter()
		.map(|arg| {
			if let syn::FnArg::Typed(pat_type) = arg {
				let mut pat_type = pat_type.clone();
				pat_type.attrs.retain(|attr| !is_inject_attr(attr));
				syn::FnArg::Typed(pat_type)
			} else {
				arg.clone()
			}
		})
		.collect()
}

#[cfg(test)]
mod tests {
	use super::*;
	use rstest::rstest;
	use syn::{Attribute, FnArg, parse_quote, punctuated::Punctuated};

	#[test]
	fn mutable_inject_patterns_use_expression_safe_resolved_identifiers() {
		// Arrange
		let inputs: Punctuated<FnArg, Token![,]> = parse_quote! {
			#[inject] mut db: Database,
			#[inject] Wrapper(mut value): Wrapper<Data>
		};

		// Act
		let params = detect_inject_params(&inputs).unwrap();

		// Assert
		assert_eq!(params[0].resolved_ident, "__reinhardt_injected_0");
		assert_eq!(params[1].resolved_ident, "__reinhardt_injected_1");
	}

	#[rstest]
	#[case::default(parse_quote!(#[inject]), true, InjectionScope::Request)]
	#[case::cache_false(parse_quote!(#[inject(cache = false)]), false, InjectionScope::Request)]
	#[case::scope_singleton(
		parse_quote!(#[inject(scope = Singleton)]),
		true,
		InjectionScope::Singleton
	)]
	#[case::scope_request(
		parse_quote!(#[inject(scope = Request)]),
		true,
		InjectionScope::Request
	)]
	#[case::cache_false_and_scope_request(
		parse_quote!(#[inject(cache = false, scope = Request)]),
		false,
		InjectionScope::Request
	)]
	#[case::cache_true_and_scope_singleton(
		parse_quote!(#[inject(cache = true, scope = Singleton)]),
		true,
		InjectionScope::Singleton
	)]
	fn parse_inject_options_accepts_valid_cache_and_scope(
		#[case] attr: Attribute,
		#[case] expected_cache: bool,
		#[case] expected_scope: InjectionScope,
	) {
		// Act
		let options = parse_inject_options(&[attr]).unwrap();

		// Assert
		assert_eq!(
			options,
			InjectOptions {
				use_cache: expected_cache,
				scope: expected_scope,
			}
		);
	}

	#[rstest]
	#[case::invalid_scope_ident(
		parse_quote!(#[inject(scope = Invalid)]),
		"`scope` option expects `Singleton` or `Request`"
	)]
	#[case::invalid_scope_literal(
		parse_quote!(#[inject(scope = "Singleton")]),
		"`scope` option expects `Singleton` or `Request`"
	)]
	#[case::wrong_cache_type(
		parse_quote!(#[inject(cache = "yes")]),
		"`cache` option expects a boolean value"
	)]
	#[case::unknown_option(
		parse_quote!(#[inject(foo = true)]),
		"unrecognized `inject` option `foo`. Valid options: `cache`, `scope`"
	)]
	#[case::non_list_syntax(
		parse_quote!(#[inject = true]),
		"invalid `#[inject]` syntax"
	)]
	#[case::contradictory_cache_false_singleton(
		parse_quote!(#[inject(cache = false, scope = Singleton)]),
		"`cache = false` cannot be combined with `scope = Singleton`"
	)]
	fn parse_inject_options_rejects_invalid_attributes(
		#[case] attr: Attribute,
		#[case] expected: &str,
	) {
		// Act
		let err = parse_inject_options(&[attr])
			.expect_err("invalid #[inject] attribute must be rejected");

		// Assert
		assert!(
			err.to_string().contains(expected),
			"expected `{expected}`, got `{err}`"
		);
	}

	#[rstest]
	#[case::default(parse_quote!(#[inject]), true)]
	#[case::cache_false(parse_quote!(#[inject(cache = false)]), false)]
	#[case::cache_true(parse_quote!(#[inject(cache = true)]), true)]
	fn parse_cache_only_inject_options_accepts_valid_cache(
		#[case] attr: Attribute,
		#[case] expected_cache: bool,
	) {
		// Act
		let options = parse_cache_only_inject_options(&[attr]).unwrap();

		// Assert
		assert_eq!(options.use_cache, expected_cache);
	}

	#[rstest]
	#[case::unsupported_scope(
		parse_quote!(#[inject(scope = Singleton)]),
		"unrecognized `inject` option `scope`. Valid options: `cache`"
	)]
	#[case::wrong_cache_type(
		parse_quote!(#[inject(cache = "yes")]),
		"`cache` option expects a boolean value"
	)]
	#[case::unknown_option(
		parse_quote!(#[inject(foo = true)]),
		"unrecognized `inject` option `foo`. Valid options: `cache`"
	)]
	#[case::non_list_syntax(
		parse_quote!(#[inject = true]),
		"invalid `#[inject]` syntax"
	)]
	fn parse_cache_only_inject_options_rejects_invalid_and_scope(
		#[case] attr: Attribute,
		#[case] expected: &str,
	) {
		// Act
		let err = parse_cache_only_inject_options(&[attr])
			.expect_err("invalid cache-only #[inject] attribute must be rejected");

		// Assert
		assert!(
			err.to_string().contains(expected),
			"expected `{expected}`, got `{err}`"
		);
	}

	#[rstest]
	#[case::unsupported_scope(
		parse_quote! { #[inject(scope = Singleton)] db: Database },
		"unrecognized `inject` option `scope`. Valid options: `cache`"
	)]
	#[case::wrong_cache_type(
		parse_quote! { #[inject(cache = "yes")] db: Database },
		"`cache` option expects a boolean value"
	)]
	#[case::unknown_option(
		parse_quote! { #[inject(foo = true)] db: Database },
		"unrecognized `inject` option `foo`. Valid options: `cache`"
	)]
	#[case::non_list_syntax(
		parse_quote! { #[inject = true] db: Database },
		"invalid `#[inject]` syntax"
	)]
	fn detect_inject_params_rejects_invalid_options(
		#[case] inputs: Punctuated<FnArg, Token![,]>,
		#[case] expected: &str,
	) {
		// Act
		let err = detect_inject_params(&inputs)
			.err()
			.expect("invalid #[inject] parameter must be rejected");

		// Assert
		assert!(
			err.to_string().contains(expected),
			"expected `{expected}`, got `{err}`"
		);
	}
}
