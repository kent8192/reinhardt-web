//! Use inject macro for automatic dependency injection
//!
//! Provides FastAPI-style dependency injection via function parameter attributes.
//!
//! # Router Compatibility
//!
//! The generated wrapper function has signature `Fn(Request) -> Fut` to be compatible
//! with `UnifiedRouter::function()`. The `InjectionContext` is extracted from
//! `Request.get_di_context()` which is set by the router before dispatching.

use crate::crate_paths::{
	get_reinhardt_core_crate, get_reinhardt_di_crate, get_reinhardt_http_crate,
};
use crate::injectable_common::{
	generate_inject_resolver_expr, is_inject_attr, parse_cache_only_inject_options,
};
use proc_macro2::TokenStream;
use quote::quote;
use syn::{FnArg, ItemFn, Pat, PatType, Result, Type};

fn pattern_ident(pat: &Pat) -> Option<&syn::Ident> {
	if let Pat::Ident(pat_ident) = pat {
		Some(&pat_ident.ident)
	} else {
		None
	}
}

/// Process a function argument and determine if it needs injection
#[derive(Clone)]
struct ProcessedArg {
	/// Original pattern (variable name)
	pat: Pat,
	/// Type of the argument
	ty: Type,
	/// Whether this argument should be injected
	inject: bool,
	/// Whether to use cache (default: true)
	use_cache: bool,
	/// Expression-safe identifier used after dependency resolution
	resolved_ident: Option<syn::Ident>,
}

impl ProcessedArg {
	fn from_fn_arg(arg: &FnArg) -> Result<Option<Self>> {
		match arg {
			FnArg::Typed(PatType { attrs, pat, ty, .. }) => {
				let inject = attrs.iter().any(is_inject_attr);
				let use_cache = if inject {
					parse_cache_only_inject_options(attrs)?.use_cache
				} else {
					true
				};

				Ok(Some(ProcessedArg {
					pat: (**pat).clone(),
					ty: (**ty).clone(),
					inject,
					use_cache,
					resolved_ident: None,
				}))
			}
			_ => Ok(None),
		}
	}
}
/// Implementation of the `use_inject` procedural macro
///
/// This function is used internally by the `#[use_inject]` attribute macro.
/// Users should not call this function directly.
///
/// Generates a wrapper function that:
/// 1. Has signature `Fn(Request) -> impl Future<Output = Result>` (router-compatible)
/// 2. Extracts `InjectionContext` from `Request.get_di_context()`
/// 3. Resolves `#[inject]` dependencies from the context
/// 4. Calls the original function
///
/// For methods (with &self), the wrapper also takes &self and calls self.original_fn.
///
/// # Request Parameter
///
/// The Request parameter is optional:
/// - If present: DI context is extracted from that request
/// - If not present: A Request parameter is automatically added to the wrapper
pub(crate) fn use_inject_impl(_args: TokenStream, input: ItemFn) -> Result<TokenStream> {
	let di_crate = get_reinhardt_di_crate();
	let core_crate = get_reinhardt_core_crate();
	let http_crate = get_reinhardt_http_crate();

	let ItemFn {
		attrs,
		vis,
		sig,
		block,
	} = input;

	let fn_name = &sig.ident;
	let asyncness = &sig.asyncness;
	let output = &sig.output;
	let generics = &sig.generics;
	let where_clause = &sig.generics.where_clause;

	// Validate that function is async
	if asyncness.is_none() {
		return Err(syn::Error::new_spanned(
			&sig,
			"#[use_inject] can only be used on async functions",
		));
	}

	// Validate return type exists
	if matches!(sig.output, syn::ReturnType::Default) {
		return Err(syn::Error::new_spanned(
			&sig,
			"#[use_inject] functions must have an explicit return type",
		));
	}

	// Process all function arguments
	let mut processed_args = Vec::new();
	let mut self_param: Option<FnArg> = None;
	let mut inject_params = Vec::new();
	let mut request_param = None;
	let mut other_params = Vec::new(); // Non-Request, non-inject parameters

	for arg in &sig.inputs {
		if let Some(processed) = ProcessedArg::from_fn_arg(arg)? {
			if !processed.inject && pattern_ident(&processed.pat).is_none() {
				return Err(syn::Error::new_spanned(
					&processed.pat,
					"#[use_inject] requires named non-injected parameters",
				));
			}
			if processed.inject {
				let mut processed = processed;
				processed.resolved_ident = Some(syn::Ident::new(
					&format!("__reinhardt_injected_{}", inject_params.len()),
					proc_macro2::Span::mixed_site(),
				));
				inject_params.push(processed);
			} else {
				// Check if this is the Request parameter
				let is_request = if let Type::Path(type_path) = &processed.ty {
					type_path
						.path
						.segments
						.last()
						.is_some_and(|s| s.ident == "Request")
				} else {
					false
				};

				if is_request {
					request_param = pattern_ident(&processed.pat).cloned();
				} else {
					// This is a regular parameter (not Request, not inject)
					other_params.push(processed.clone());
				}
				processed_args.push(processed);
			}
		} else {
			// This is a self parameter
			self_param = Some(arg.clone());
		}
	}

	// Determine if Request parameter exists
	let has_request = request_param.is_some();

	// Use existing request pat or create a new one
	let request_ident = request_param.unwrap_or_else(|| {
		syn::parse_quote! { __req }
	});

	// Build original function name
	let original_fn_name = syn::Ident::new(&format!("{}_original", fn_name), fn_name.span());

	// Build the original function signature (all parameters including #[inject])
	let original_params: Vec<FnArg> = sig
		.inputs
		.iter()
		.map(|arg| {
			let mut arg = arg.clone();
			if let FnArg::Typed(pat_type) = &mut arg {
				pat_type.attrs.retain(|attr| !is_inject_attr(attr));
			}
			arg
		})
		.collect();

	// Generate DI context extraction (from Request)
	// Fork a per-request context from the shared router context so that
	// the HTTP request is available for parameter extraction (e.g. AuthInfo).
	let di_context_extraction = if !inject_params.is_empty() {
		quote! {
			let __shared_ctx = match #request_ident.get_di_context::<::std::sync::Arc<#di_crate::InjectionContext>>() {
				Some(ctx) => ctx,
				None => {
					::tracing::warn!(
						"DI context not set on router. Creating empty fallback context. \
						 Hint: Configure the router with .with_di_context() for proper dependency injection."
					);
					::std::sync::Arc::new(::std::sync::Arc::new(
						#di_crate::InjectionContext::builder(#di_crate::SingletonScope::new()).build()
					))
				}
			};
			let __di_request = #request_ident.clone_for_di();
			let __di_ctx = ::std::sync::Arc::new((*__shared_ctx).fork_for_request(__di_request));
			let __resolve_ctx = #di_crate::resolve_context::ResolveContext {
				root: ::std::sync::Arc::clone(&__shared_ctx),
				current: ::std::sync::Arc::clone(&__di_ctx),
			};
		}
	} else {
		quote! {}
	};

	// Generate injection code for wrapper
	let mut injection_stmts = Vec::new();
	for arg in &inject_params {
		let resolved_ident = arg
			.resolved_ident
			.as_ref()
			.expect("injected parameters must have resolved identifiers");
		let ty = &arg.ty;
		let resolve_expr =
			generate_inject_resolver_expr(&di_crate, ty, quote! { &__di_ctx }, arg.use_cache);

		let injection_code = quote! {
			let #resolved_ident: #ty = #resolve_expr
				.map_err(#core_crate::exception::Error::from)?;
		};

		injection_stmts.push(injection_code);
	}

	// Extract argument patterns for the original function call
	// Only include processed_args (non-inject) for the call, inject_params are resolved separately
	let mut inject_args = inject_params.iter();
	let call_args: Vec<_> = sig
		.inputs
		.iter()
		.filter_map(|arg| {
			let FnArg::Typed(pat_type) = arg else {
				return None;
			};
			if pat_type.attrs.iter().any(is_inject_attr) {
				let ident = inject_args
					.next()
					.and_then(|arg| arg.resolved_ident.as_ref())
					.expect("each injected argument must have a resolved identifier");
				Some(quote! { #ident })
			} else {
				let pat = &pat_type.pat;
				let ident = pattern_ident(pat).expect("non-injected patterns are validated");
				Some(quote! { #ident })
			}
		})
		.collect();

	// Determine if this is a method (has self parameter)
	let is_method = self_param.is_some();

	// Generate the call to the original function
	let original_call = if is_method {
		quote! { self.#original_fn_name(#(#call_args),*).await }
	} else {
		quote! { #original_fn_name(#(#call_args),*).await }
	};

	// Build other_params tokens for wrapper function
	let other_param_tokens: Vec<_> = other_params
		.iter()
		.map(|arg| {
			let pat = &arg.pat;
			let ty = &arg.ty;
			quote! { #pat: #ty }
		})
		.collect();

	// Build wrapper function parameters
	// Signature: (&self,)? request: Request (router-compatible, no DI context parameter)
	// Note: DI context is extracted from Request.di_context() inside the wrapper
	// If original function had Request, it's included; otherwise we add it for DI extraction
	let wrapper_params = if is_method {
		let self_p = self_param.as_ref().unwrap();
		if has_request {
			// Request was in original signature
			if other_param_tokens.is_empty() {
				quote! { #self_p, #request_ident: #http_crate::Request }
			} else {
				quote! { #self_p, #request_ident: #http_crate::Request, #(#other_param_tokens),* }
			}
		} else {
			// Request not in original, add it for DI
			if other_param_tokens.is_empty() {
				quote! { #self_p, #request_ident: #http_crate::Request }
			} else {
				quote! { #self_p, #request_ident: #http_crate::Request, #(#other_param_tokens),* }
			}
		}
	} else if has_request {
		// Request was in original signature
		if other_param_tokens.is_empty() {
			quote! { #request_ident: #http_crate::Request }
		} else {
			quote! { #request_ident: #http_crate::Request, #(#other_param_tokens),* }
		}
	} else {
		// Request not in original, add it for DI
		if other_param_tokens.is_empty() {
			quote! { #request_ident: #http_crate::Request }
		} else {
			quote! { #request_ident: #http_crate::Request, #(#other_param_tokens),* }
		}
	};

	// Generate the handler body (injection resolution + original call)
	let handler_body = quote! {
		// Resolve #[inject] dependencies
		#(#injection_stmts)*

		// Call the original function
		#original_call
	};

	// Wrap handler body in RESOLVE_CTX.scope() when DI is active
	let scoped_handler_body = if !inject_params.is_empty() {
		quote! {
			#di_crate::resolve_context::RESOLVE_CTX.scope(__resolve_ctx, async {
				#handler_body
			}).await
		}
	} else {
		handler_body
	};

	// Generate the expanded code with both original and wrapper functions
	let expanded = quote! {
		// Original function (renamed, private)
		#asyncness fn #original_fn_name #generics (#(#original_params),*) #output #where_clause {
			#block
		}

		// Public wrapper function with signature Fn(Request) -> Future (router-compatible)
		#(#attrs)*
		#vis #asyncness fn #fn_name #generics (#wrapper_params) #output #where_clause {
			// Extract DI context from Request (set by router before dispatching)
			#di_context_extraction

			// Execute handler within resolve context scope
			#scoped_handler_body
		}
	};

	Ok(expanded)
}

#[cfg(test)]
mod tests {
	use super::*;
	use rstest::rstest;
	use syn::parse_quote;

	#[test]
	fn preserves_interleaved_argument_order() {
		let input: ItemFn = parse_quote! {
			async fn handler(first: String, #[inject] mut left: Service, last: usize, #[inject] mut right: Service) -> Result<(), Error> { Ok(()) }
		};
		let generated = use_inject_impl(TokenStream::new(), input)
			.unwrap()
			.to_string();
		assert!(
			generated.contains(
				"handler_original (first , __reinhardt_injected_0 , last , __reinhardt_injected_1)"
			),
			"{generated}"
		);
	}

	#[test]
	fn forwards_mutable_non_injected_parameters_by_identifier() {
		let input: ItemFn = parse_quote! {
			async fn handler(mut request: Request, mut value: String, #[inject] service: Service) -> Result<(), Error> { Ok(()) }
		};
		let generated = use_inject_impl(TokenStream::new(), input)
			.unwrap()
			.to_string();

		assert!(
			generated.contains("request . get_di_context"),
			"{generated}"
		);
		assert!(
			generated.contains("handler_original (request , value , __reinhardt_injected_0)"),
			"{generated}"
		);
		assert!(
			!generated.contains("mut request . get_di_context"),
			"{generated}"
		);
	}

	#[rstest]
	fn use_inject_cache_false_emits_false_in_resolver_call() {
		// Arrange
		let input: ItemFn = parse_quote! {
			async fn handler(#[inject(cache = false)] service: Service) -> Result<(), Error> {
				let _ = service;
				Ok(())
			}
		};

		// Act
		let generated = use_inject_impl(TokenStream::new(), input)
			.unwrap()
			.to_string();

		// Assert
		assert_eq!(
			generated
				.matches("__resolve_inject_parameter (& __di_ctx , false)")
				.count(),
			1,
			"{generated}"
		);
		assert_eq!(
			generated
				.matches("__resolve_inject_parameter (& __di_ctx , true)")
				.count(),
			0,
			"{generated}"
		);
	}

	#[rstest]
	#[case::wrong_cache_type(
		parse_quote! {
			async fn handler(#[inject(cache = "yes")] service: Service) -> Result<(), Error> {
				let _ = service;
				Ok(())
			}
		},
		"`cache` option expects a boolean value"
	)]
	#[case::unknown_option(
		parse_quote! {
			async fn handler(#[inject(foo = true)] service: Service) -> Result<(), Error> {
				let _ = service;
				Ok(())
			}
		},
		"unrecognized `inject` option `foo`. Valid options: `cache`"
	)]
	#[case::non_list_syntax(
		parse_quote! {
			async fn handler(#[inject = true] service: Service) -> Result<(), Error> {
				let _ = service;
				Ok(())
			}
		},
		"invalid `#[inject]` syntax"
	)]
	#[case::unsupported_scope(
		parse_quote! {
			async fn handler(#[inject(scope = Singleton)] service: Service) -> Result<(), Error> {
				let _ = service;
				Ok(())
			}
		},
		"unrecognized `inject` option `scope`. Valid options: `cache`"
	)]
	fn use_inject_rejects_invalid_inject_options(#[case] input: ItemFn, #[case] expected: &str) {
		// Act
		let err = use_inject_impl(TokenStream::new(), input)
			.expect_err("invalid #[inject] option must fail expansion");

		// Assert
		assert!(
			err.to_string().contains(expected),
			"expected `{expected}`, got `{err}`"
		);
	}
}
