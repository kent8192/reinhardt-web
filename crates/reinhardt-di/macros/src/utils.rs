//! Common utilities for DI macros

use crate::crate_paths::get_reinhardt_di_crate;
use proc_macro2::TokenStream;
use quote::quote;
use syn::{Attribute, MetaNameValue, Result, Token, parse::Parse, punctuated::Punctuated};

/// Dependency scope
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Scope {
	#[default]
	Singleton,
	Request,
	Transient,
}

impl Scope {
	/// Convert to TokenStream for code generation
	pub(crate) fn into_tokens(self) -> TokenStream {
		let di_crate = get_reinhardt_di_crate();
		match self {
			Scope::Singleton => quote! { #di_crate::DependencyScope::Singleton },
			Scope::Request => quote! { #di_crate::DependencyScope::Request },
			Scope::Transient => quote! { #di_crate::DependencyScope::Transient },
		}
	}
}

/// Check if an attribute is `#[inject]`
pub(crate) fn is_inject_attr(attr: &Attribute) -> bool {
	attr.path().is_ident("inject")
}

/// Options for `#[inject]` attribute on provider function parameters
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InjectOptions {
	/// Whether to use caching for dependency resolution (default: `true`)
	pub use_cache: bool,
}

impl Default for InjectOptions {
	fn default() -> Self {
		Self { use_cache: true }
	}
}

/// Known option names for `#[inject(...)]`
const KNOWN_INJECT_OPTIONS: &[&str] = &["cache"];

/// Parse `#[inject]` or `#[inject(cache = false)]` attributes
///
/// Returns an error for non-list `#[inject = ...]` syntax, non-boolean `cache`
/// values, or unrecognized options.
pub(crate) fn parse_inject_options(attrs: &[Attribute]) -> Result<InjectOptions> {
	let mut options = InjectOptions::default();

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
			return Err(syn::Error::new_spanned(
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
				other => {
					let name = other
						.path()
						.get_ident()
						.map(ToString::to_string)
						.unwrap_or_else(|| "<unknown>".to_string());
					return Err(syn::Error::new_spanned(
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

/// Macro arguments structure
pub(crate) struct MacroArgs {
	pub scope: Option<Scope>,
}

/// Known argument names for DI macros
const KNOWN_ARGS: &[&str] = &["scope"];

impl Parse for MacroArgs {
	fn parse(input: syn::parse::ParseStream) -> Result<Self> {
		let mut scope = None;

		// Parse key-value pairs separated by commas
		let parsed = Punctuated::<MetaNameValue, Token![,]>::parse_terminated(input)?;

		for pair in parsed {
			if pair.path.is_ident("scope") {
				if let syn::Expr::Lit(syn::ExprLit {
					lit: syn::Lit::Str(lit_str),
					..
				}) = &pair.value
				{
					let value = lit_str.value();
					scope = Some(match value.as_str() {
						"singleton" => Scope::Singleton,
						"request" => Scope::Request,
						"transient" => Scope::Transient,
						_ => {
							return Err(syn::Error::new_spanned(
								lit_str,
								"Invalid scope. Expected 'singleton', 'request', or 'transient'",
							));
						}
					});
				} else {
					return Err(syn::Error::new_spanned(
						&pair.value,
						"Expected string literal for scope",
					));
				}
			} else {
				// Reject unknown arguments
				let known_list = KNOWN_ARGS.join(", ");
				return Err(syn::Error::new_spanned(
					&pair.path,
					format!(
						"unknown argument `{}`. Valid arguments are: {}",
						pair.path
							.get_ident()
							.map(|i| i.to_string())
							.unwrap_or_else(|| "?".to_string()),
						known_list,
					),
				));
			}
		}

		Ok(MacroArgs { scope })
	}
}

/// Extract scope from macro arguments
pub(crate) fn extract_scope_from_args(args: TokenStream) -> Result<Scope> {
	if args.is_empty() {
		return Ok(Scope::default());
	}

	let parsed: MacroArgs = syn::parse2(args)?;
	Ok(parsed.scope.unwrap_or_default())
}

#[cfg(test)]
mod tests {
	use super::*;
	use rstest::rstest;
	use syn::parse_quote;

	#[rstest]
	fn parse_inject_options_defaults_to_cached() {
		// Arrange
		let attr: Attribute = parse_quote!(#[inject]);

		// Act
		let options = parse_inject_options(&[attr]).unwrap();

		// Assert
		assert_eq!(options, InjectOptions { use_cache: true });
	}

	#[rstest]
	fn parse_inject_options_accepts_boolean_cache() {
		// Arrange
		let disabled: Attribute = parse_quote!(#[inject(cache = false)]);
		let enabled: Attribute = parse_quote!(#[inject(cache = true)]);

		// Act
		let disabled_opts = parse_inject_options(&[disabled]).unwrap();
		let enabled_opts = parse_inject_options(&[enabled]).unwrap();

		// Assert
		assert!(!disabled_opts.use_cache);
		assert!(enabled_opts.use_cache);
	}

	#[rstest]
	#[case::wrong_cache_type(
		parse_quote!(#[inject(cache = "yes")]),
		"`cache` option expects a boolean value"
	)]
	#[case::bare_cache_flag(
		parse_quote!(#[inject(cache)]),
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
	#[case::unsupported_scope(
		parse_quote!(#[inject(scope = Singleton)]),
		"unrecognized `inject` option `scope`. Valid options: `cache`"
	)]
	fn parse_inject_options_rejects_invalid_and_unsupported_options(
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
}
