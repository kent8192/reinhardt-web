//! HTTP method route macros

mod options;
mod params;
mod response_options;

use crate::crate_paths::{
	get_reinhardt_core_crate, get_reinhardt_di_crate, get_reinhardt_http_crate,
	get_reinhardt_params_crate,
};
use crate::injectable_common::{
	InjectOptions, generate_inject_resolver_expr, is_inject_attr, parse_cache_only_inject_options,
};
use crate::path_macro;
use proc_macro2::{Span, TokenStream};
use quote::quote;
use syn::{
	Error, Expr, ExprLit, FnArg, ItemFn, Lit, LitStr, Meta, Pat, PatType, Result, Token, Type,
	parse::Parser, punctuated::Punctuated,
};

/// Options for route macros
#[derive(Clone, Default)]
struct RouteOptions {
	/// Enable DI functionality with `use_inject = true`
	use_inject: bool,
	/// Route name for URL reversal
	name: Option<String>,
	/// Enable automatic validation with `pre_validate = true`
	///
	/// When enabled, extracted parameters implementing `reinhardt_core::validators::Validate`
	/// are automatically validated before the handler is called.
	/// Extractors used with this option must implement `Deref` to the inner type
	/// (e.g., `Json<T>` derefs to `T`), as validation is performed on the dereferenced value.
	/// Returns HTTP 400 with JSON error details on validation failure.
	pre_validate: bool,
	/// Explicit endpoint authentication metadata.
	auth: Option<AuthProtectionKind>,
	/// Explicit guard description for endpoint metadata.
	guard: Option<String>,
	/// Declared operation summary.
	summary: Option<String>,
	/// Declared operation description, replacing the doc comment.
	description: Option<String>,
	/// Declared operation tags.
	tags: Option<Vec<String>>,
	/// Whether the operation is documented as deprecated.
	deprecated: bool,
	/// Declared operation ID.
	operation_id: Option<String>,
	/// `include_in_schema = ...`, with its span for diagnostics.
	include_in_schema: Option<syn::LitBool>,
	/// Declared external documentation.
	external_docs: Option<options::ExternalDocsOption>,
	/// Declared `x-*` extensions.
	extensions: Vec<options::ExtensionOption>,
	/// Declared success status code.
	status_code: Option<u16>,
	/// Declared success response body type.
	response: Option<Type>,
	/// Declared success response description.
	response_description: Option<String>,
	/// Declared additional responses.
	responses: Vec<response_options::ResponseEntry>,
	/// Declared security scheme names and the span of the value.
	security: Option<(Vec<String>, Span)>,
	/// Documentation keys that were declared, in declaration order.
	documentation_keys: Vec<String>,
	/// `#[param(...)]` attribute of each handler argument, by position.
	parameter_attrs: Vec<Option<params::ParamAttr>>,
}

/// Information about parameter extractors
#[derive(Clone)]
struct ExtractorInfo {
	ty: Box<Type>,
	// Allow dead_code: production validation derives body classification from the extractor type;
	// the name remains available for focused extractor-detection regression tests.
	#[allow(dead_code)]
	extractor_name: String,
}

/// Information about `#[inject]` parameters
#[derive(Clone)]
pub(crate) struct InjectInfo {
	pub(crate) ty: Box<Type>,
	pub(crate) options: InjectOptions,
	pub(crate) resolved_ident: syn::Ident,
}

/// Validate a route path at compile time
fn validate_route_path(path: &str, span: Span) -> Result<()> {
	path_macro::parse_and_validate(path)
		.map(|_| ())
		.map_err(|e| Error::new(span, format!("Invalid route path: {}", e)))
}

/// Convert snake_case function name to PascalCase + View suffix
fn fn_name_to_view_type(fn_name: &str) -> String {
	let pascal_case: String = fn_name
		.split('_')
		.map(|word| {
			let mut chars = word.chars();
			match chars.next() {
				Some(first) => first.to_uppercase().chain(chars).collect::<String>(),
				None => String::new(),
			}
		})
		.collect();
	format!("{}View", pascal_case)
}

/// Detect whether parameters contain extractors
fn detect_extractors(inputs: &Punctuated<FnArg, Token![,]>) -> Vec<ExtractorInfo> {
	let mut extractors = Vec::new();

	for input in inputs {
		if let FnArg::Typed(pat_type) = input {
			if is_raw_request_parameter(pat_type) {
				continue;
			}
			// Skip parameters with #[inject] attribute
			if pat_type.attrs.iter().any(is_inject_attr) {
				continue;
			}

			if let Type::Path(type_path) = &*pat_type.ty
				&& let Some(segment) = type_path.path.segments.last()
			{
				let type_name = segment.ident.to_string();
				if is_supported_extractor_type_name(&type_name) {
					extractors.push(ExtractorInfo {
						ty: pat_type.ty.clone(),
						extractor_name: type_name,
					});
				}
			}
		}
	}

	extractors
}

fn is_supported_extractor_type_name(type_name: &str) -> bool {
	matches!(
		type_name,
		"Path"
			| "Json" | "Query"
			| "Header"
			| "HeaderStruct"
			| "Cookie"
			| "Form" | "Body"
			| "Multipart"
			| "HeaderNamed"
			| "CookieNamed"
			| "CookieStruct"
			| "SessionValue"
			| "OptionalSessionValue"
			| "SessionValueNamed"
			| "OptionalSessionValueNamed"
			| "PathStruct"
			| "Validated"
	)
}

/// Check whether a type is a raw HTTP `Request`.
fn is_request_type(ty: &Type) -> bool {
	let Type::Path(type_path) = ty else {
		return false;
	};

	type_path
		.path
		.segments
		.last()
		.is_some_and(|segment| segment.ident == "Request" && segment.arguments.is_none())
}

fn is_raw_request_parameter(pat_type: &syn::PatType) -> bool {
	if pat_type.attrs.iter().any(is_inject_attr) {
		return false;
	}

	if is_request_type(&pat_type.ty) {
		return true;
	}
	let Type::Path(type_path) = &*pat_type.ty else {
		return true;
	};
	let Some(segment) = type_path.path.segments.last() else {
		return true;
	};
	!is_supported_extractor_type_name(&segment.ident.to_string())
}

fn raw_request_parameter_ident(inputs: &Punctuated<FnArg, Token![,]>) -> Option<syn::Ident> {
	inputs.iter().find_map(|input| {
		let FnArg::Typed(pat_type) = input else {
			return None;
		};
		if !is_raw_request_parameter(pat_type) {
			return None;
		}
		let Pat::Ident(pat_ident) = &*pat_type.pat else {
			return None;
		};
		Some(pat_ident.ident.clone())
	})
}

fn wrapper_attribute(attr: &syn::Attribute) -> Option<syn::Attribute> {
	if attr.path().is_ident("cfg") || !attr.path().is_ident("cfg_attr") {
		return (!is_parameter_sensitive_attribute_path(attr.path())).then(|| attr.clone());
	}
	let Meta::List(list) = &attr.meta else {
		return None;
	};
	let Ok(attributes) =
		Punctuated::<Meta, Token![,]>::parse_terminated.parse2(list.tokens.clone())
	else {
		return None;
	};
	let condition = attributes.first()?;
	let wrapper_attributes: Vec<_> = attributes.iter().skip(1).filter_map(wrapper_meta).collect();
	if wrapper_attributes.is_empty() {
		return None;
	}
	let tokens = quote! {
		#[cfg_attr(#condition, #(#wrapper_attributes),*)]
	};
	syn::Attribute::parse_outer
		.parse2(tokens)
		.ok()?
		.into_iter()
		.next()
}

fn wrapper_meta(meta: &Meta) -> Option<Meta> {
	if is_parameter_sensitive_attribute_path(meta.path()) {
		return None;
	}
	let Meta::List(list) = meta else {
		return Some(meta.clone());
	};
	if !list.path.is_ident("cfg_attr") {
		return Some(meta.clone());
	}
	let attributes = Punctuated::<Meta, Token![,]>::parse_terminated
		.parse2(list.tokens.clone())
		.ok()?;
	let condition = attributes.first()?;
	let nested_attributes: Vec<_> = attributes.iter().skip(1).filter_map(wrapper_meta).collect();
	if nested_attributes.is_empty() {
		return None;
	}
	syn::parse2(quote! {
		cfg_attr(#condition, #(#nested_attributes),*)
	})
	.ok()
}

fn is_parameter_sensitive_attribute_path(path: &syn::Path) -> bool {
	path.segments
		.last()
		.is_some_and(|segment| segment.ident == "instrument")
}

/// Request body derived from a handler signature for the API document.
struct RequestBodyInfo {
	/// Payload type, or `None` for an extractor without a typed payload.
	payload: Option<Type>,
	/// Media type the extractor consumes.
	content_type: &'static str,
}

/// Extract request body information from function parameters
///
/// Detects body-consuming extractors (`Json<T>`, `Form<T>`, `Body<T>`,
/// `Multipart`) and returns the payload type `T` with the content type the
/// extractor consumes.
///
/// Returns None if no body-consuming extractor is found.
fn extract_request_body_info(inputs: &Punctuated<FnArg, Token![,]>) -> Option<RequestBodyInfo> {
	for input in inputs {
		if let FnArg::Typed(pat_type) = input {
			// Skip parameters with #[inject] attribute
			if pat_type.attrs.iter().any(is_inject_attr) {
				continue;
			}

			if let Some(body_info) = extract_body_info_from_type(&pat_type.ty) {
				return Some(body_info);
			}
		}
	}

	None
}

/// Derive body metadata from a body-consuming extractor type.
///
/// `Validated<T>` delegates extraction to `T`, so it preserves the body schema
/// and content type of wrapped `Json<T>`, `Form<T>`, or `Body<T>` extractors.
fn extract_body_info_from_type(ty: &Type) -> Option<RequestBodyInfo> {
	let Type::Path(type_path) = ty else {
		return None;
	};
	let segment = type_path.path.segments.last()?;
	if segment.ident == "Multipart" && matches!(segment.arguments, syn::PathArguments::None) {
		return Some(RequestBodyInfo {
			payload: None,
			content_type: "multipart/form-data",
		});
	}
	let syn::PathArguments::AngleBracketed(args) = &segment.arguments else {
		return None;
	};
	let inner_type = args.args.iter().find_map(|argument| match argument {
		syn::GenericArgument::Type(ty) => Some(ty),
		_ => None,
	})?;

	if segment.ident == "Validated" {
		return extract_body_info_from_type(inner_type);
	}

	let content_type = match segment.ident.to_string().as_str() {
		"Json" => "application/json",
		"Form" => "application/x-www-form-urlencoded",
		"Body" => "application/octet-stream",
		_ => return None,
	};

	Some(RequestBodyInfo {
		payload: Some(inner_type.clone()),
		content_type,
	})
}

/// Generate the `EndpointInfo::docs` implementation for a handler.
///
/// The documentation lives in a `static` so that route registration can carry
/// a `&'static EndpointDocs` into the router's route contract. It is built
/// with the `const` builder methods of `EndpointDocs`, so the generated code
/// keeps compiling when the type gains fields. Payload schemas expand through
/// `__reinhardt_endpoint_schema!`, which is resolved from the facade or
/// `reinhardt-rest` when available, so the schema lookup follows the OpenAPI
/// feature of the crate that owns it instead of the caller's.
fn endpoint_docs_method(
	input: &ItemFn,
	options: &RouteOptions,
	core_crate: &TokenStream,
) -> TokenStream {
	let endpoint = quote! { #core_crate::endpoint };
	let mut builder = quote! { #endpoint::EndpointDocs::EMPTY };

	if let Some(RequestBodyInfo {
		payload,
		content_type,
	}) = extract_request_body_info(&input.sig.inputs)
	{
		let schema = match payload {
			Some(payload) => {
				let schema_root = crate::crate_paths::get_endpoint_schema_macro_root();
				quote! { ::core::option::Option::Some(#schema_root::__reinhardt_endpoint_schema!(#payload)) }
			}
			None => quote! { ::core::option::Option::None },
		};
		builder.extend(quote! {
			.with_request_body(#endpoint::RequestBodyDocs::new(#content_type, #schema))
		});
	}
	if let Some(summary) = &options.summary {
		builder.extend(quote! { .with_summary(#summary) });
	}
	let description = options
		.description
		.clone()
		.or_else(|| doc_comment_description(&input.attrs));
	if let Some(description) = description {
		builder.extend(quote! { .with_description(#description) });
	}
	if let Some(tags) = &options.tags {
		builder.extend(quote! { .with_tags(&[#(#tags),*]) });
	}
	if options.deprecated {
		builder.extend(quote! { .with_deprecated(true) });
	}
	if let Some(operation_id) = &options.operation_id {
		builder.extend(quote! { .with_operation_id(#operation_id) });
	}
	if let Some(include) = &options.include_in_schema {
		let include = include.value;
		builder.extend(quote! { .with_include_in_schema(#include) });
	}
	if let Some(external_docs) = &options.external_docs {
		let url = &external_docs.url;
		let mut docs = quote! { #endpoint::ExternalDocs::new(#url) };
		if let Some(description) = &external_docs.description {
			docs.extend(quote! { .with_description(#description) });
		}
		builder.extend(quote! { .with_external_docs(#docs) });
	}

	let mut items = TokenStream::new();
	if !options.extensions.is_empty() {
		let serde_json = quote! { #endpoint::__private::serde_json };
		let entries = options.extensions.iter().map(|extension| {
			let key = &extension.key;
			let value = &extension.value;
			quote! { (#key, #serde_json::json!(#value)) }
		});
		items.extend(quote! {
			fn __reinhardt_route_extensions() -> ::std::vec::Vec<(&'static str, #serde_json::Value)> {
				::std::vec![#(#entries),*]
			}
		});
		builder.extend(quote! { .with_extensions(__reinhardt_route_extensions) });
	}
	params::extend_with_parameters(
		&mut builder,
		&mut items,
		&input.sig.inputs,
		&options.parameter_attrs,
		&endpoint,
	);
	extend_with_responses(&mut builder, &mut items, options, &endpoint);
	if let Some((security, _)) = &options.security {
		builder.extend(quote! { .with_security(&[#(#security),*]) });
	}

	quote! {
		fn docs() -> &'static #endpoint::EndpointDocs {
			#items
			static DOCS: #endpoint::EndpointDocs = #builder;
			&DOCS
		}
	}
}

/// Add the response route options to the `EndpointDocs` builder.
///
/// Declared body types expand through `__reinhardt_endpoint_schema!(@required ..)`,
/// which requires `ToSchema` when the OpenAPI feature is available, so a
/// type without a schema is a compile error. Response arrays and examples are
/// emitted as items next to the `DOCS` static.
fn extend_with_responses(
	builder: &mut TokenStream,
	items: &mut TokenStream,
	options: &RouteOptions,
	endpoint: &TokenStream,
) {
	let schema_root = crate::crate_paths::get_endpoint_schema_macro_root();
	if let Some(status_code) = options.status_code {
		builder.extend(quote! { .with_status_code(#status_code) });
	}
	if let Some(response) = &options.response {
		builder.extend(quote! {
			.with_response(#schema_root::__reinhardt_endpoint_schema!(@required #response))
		});
	}
	if let Some(description) = &options.response_description {
		builder.extend(quote! { .with_response_description(#description) });
	}
	if options.responses.is_empty() {
		return;
	}

	let serde_json = quote! { #endpoint::__private::serde_json };
	let mut responses = Vec::with_capacity(options.responses.len());
	for (index, entry) in options.responses.iter().enumerate() {
		let status = &entry.status;
		let mut response = quote! { #endpoint::ResponseDocs::new(#status) };
		if let Some((description, _)) = &entry.description {
			response.extend(quote! { .with_description(#description) });
		}
		if let Some((body, _)) = &entry.body {
			response.extend(quote! {
				.with_body(#schema_root::__reinhardt_endpoint_schema!(@required #body))
			});
		}
		if let Some(content_type) = &entry.content_type {
			response.extend(quote! { .with_content_type(#content_type) });
		}
		if !entry.headers.is_empty() {
			let headers_ident = quote::format_ident!("__REINHARDT_RESPONSE_HEADERS_{}", index);
			let count = entry.headers.len();
			let headers = entry.headers.iter().map(|(name, description)| {
				let description = description
					.as_ref()
					.map(|description| quote! { .with_description(#description) });
				quote! { #endpoint::HeaderDocs::new(#name) #description }
			});
			items.extend(quote! {
				static #headers_ident: [#endpoint::HeaderDocs; #count] = [#(#headers),*];
			});
			response.extend(quote! { .with_headers(&#headers_ident) });
		}
		if entry.has_examples() {
			let examples_ident = quote::format_ident!("__reinhardt_response_examples_{}", index);
			let values: Vec<TokenStream> = match &entry.example {
				Some(value) => {
					vec![quote! { (::core::option::Option::None, #serde_json::json!(#value)) }]
				}
				None => entry
					.examples
					.iter()
					.map(|(name, value)| {
						quote! { (::core::option::Option::Some(#name), #serde_json::json!(#value)) }
					})
					.collect(),
			};
			items.extend(quote! {
				fn #examples_ident() -> ::std::vec::Vec<(
					::core::option::Option<&'static str>,
					#serde_json::Value,
				)> {
					::std::vec![#(#values),*]
				}
			});
			response.extend(quote! { .with_examples(#examples_ident) });
		}
		responses.push(response);
	}
	let count = responses.len();
	items.extend(quote! {
		static __REINHARDT_RESPONSES: [#endpoint::ResponseDocs; #count] = [#(#responses),*];
	});
	builder.extend(quote! { .with_responses(&__REINHARDT_RESPONSES) });
}

/// Derive an operation description from a handler's doc comment.
///
/// Lines are unindented by their common leading whitespace. Text from a line
/// that contains only `\f` (or a form feed character) to the end is left out,
/// as in FastAPI, so internal notes can follow the public description.
/// Returns `None` when there is no doc comment or it is blank.
fn doc_comment_description(attrs: &[syn::Attribute]) -> Option<String> {
	let mut lines = Vec::new();
	for attr in attrs {
		if !attr.path().is_ident("doc") {
			continue;
		}
		let Meta::NameValue(name_value) = &attr.meta else {
			continue;
		};
		let Expr::Lit(ExprLit {
			lit: Lit::Str(text),
			..
		}) = &name_value.value
		else {
			continue;
		};
		// `split` keeps empty doc lines, which separate paragraphs.
		lines.extend(
			text.value()
				.split('\n')
				.map(|line| line.trim_end_matches('\r').to_string()),
		);
	}

	if let Some(cut) = lines.iter().position(|line| {
		line.trim() == "\\f" || (line.contains('\u{000C}') && line.trim().is_empty())
	}) {
		lines.truncate(cut);
	}
	let indent = lines
		.iter()
		.filter(|line| !line.trim().is_empty())
		.map(|line| line.chars().take_while(|c| c.is_whitespace()).count())
		.min()
		.unwrap_or(0);
	let unindented: Vec<&str> = lines
		.iter()
		.map(|line| {
			let rest = line
				.char_indices()
				.nth(indent)
				.map_or("", |(idx, _)| &line[idx..]);
			rest.trim_end()
		})
		.collect();
	let description = unindented.join("\n").trim_matches('\n').to_string();
	(!description.trim().is_empty()).then_some(description)
}

/// Emit a compile-time warning when `include_in_schema = false` hides an
/// operation that also declares documentation keys.
///
/// Hiding a documented route for a while is legitimate, so this is a warning
/// rather than an error. It uses the same `#[deprecated]` const marker as
/// [`emit_non_kebab_name_warning`].
fn emit_hidden_documentation_warning(fn_name: &syn::Ident, options: &RouteOptions) -> TokenStream {
	let hidden = options
		.include_in_schema
		.as_ref()
		.is_some_and(|include| !include.value);
	if !hidden || options.documentation_keys.is_empty() {
		return quote! {};
	}
	let keys = options
		.documentation_keys
		.iter()
		.map(|key| format!("`{key}`"))
		.collect::<Vec<_>>()
		.join(", ");
	let note = format!(
		"route `{fn_name}` sets `include_in_schema = false`, so its documentation ({keys}) \
		 is not published in the OpenAPI document"
	);
	let module_ident = syn::Ident::new(
		&format!("__hidden_documented_route_{fn_name}"),
		Span::call_site(),
	);
	quote! {
		#[doc(hidden)]
		#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
		#[allow(non_snake_case)]
		mod #module_ident {
			#[deprecated(note = #note)]
			pub const REASON: () = ();
			// Reading the `#[deprecated]` const is what fires the lint at the
			// route macro's call site.
			#[allow(deprecated_in_future, clippy::no_effect)]
			const _: () = REASON;
		}
	}
}

fn body_consuming_extractor_name(ty: &Type) -> Option<String> {
	let Type::Path(type_path) = ty else {
		return None;
	};
	let segment = type_path.path.segments.last()?;
	if segment.ident == "Validated" {
		let syn::PathArguments::AngleBracketed(args) = &segment.arguments else {
			return None;
		};
		let inner = args.args.iter().find_map(|argument| match argument {
			syn::GenericArgument::Type(ty) => Some(ty),
			_ => None,
		})?;
		return body_consuming_extractor_name(inner);
	}
	matches!(
		segment.ident.to_string().as_str(),
		"Json" | "Form" | "Body" | "Multipart"
	)
	.then(|| segment.ident.to_string())
}

/// Detect parameters with `#[inject]` attribute
pub(crate) fn detect_inject_params(
	inputs: &Punctuated<FnArg, Token![,]>,
) -> Result<Vec<InjectInfo>> {
	let mut inject_params = Vec::new();

	for input in inputs {
		if let FnArg::Typed(PatType { attrs, ty, .. }) = input {
			let has_inject = attrs.iter().any(is_inject_attr);

			if has_inject {
				let options = parse_cache_only_inject_options(attrs)?;
				let resolved_ident = syn::Ident::new(
					&format!("__reinhardt_injected_{}", inject_params.len()),
					Span::mixed_site(),
				);
				inject_params.push(InjectInfo {
					ty: ty.clone(),
					options,
					resolved_ident,
				});
			}
		}
	}

	Ok(inject_params)
}

/// Validate duplication of body-consuming extractors
fn validate_extractors(extractors: &[ExtractorInfo]) -> Result<()> {
	let body_extractors: Vec<_> = extractors
		.iter()
		.filter_map(|ext| body_consuming_extractor_name(&ext.ty))
		.collect();

	if body_extractors.len() > 1 {
		let names: Vec<_> = body_extractors.iter().map(String::as_str).collect();
		return Err(Error::new(
			Span::call_site(),
			format!(
				"Cannot use multiple body-consuming extractors: {}. Request body can only be read once.",
				names.join(", ")
			),
		));
	}

	Ok(())
}

/// Explicit authentication metadata for a handler.
struct AuthDetection {
	/// The declared protection level for the endpoint.
	protection: AuthProtectionKind,
	/// The declared guard expression for OpenAPI `x-guard`, if any.
	guard_description: Option<String>,
}

/// Protection level declared by route metadata.
///
/// This mirrors `reinhardt_core::endpoint::AuthProtection` but lives in the
/// macro crate so route metadata can be emitted without depending on the
/// authentication crate.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AuthProtectionKind {
	Protected,
	Optional,
	Public,
	None,
}

fn parse_auth_protection(value: &LitStr) -> Result<AuthProtectionKind> {
	match value.value().as_str() {
		"protected" => Ok(AuthProtectionKind::Protected),
		"optional" => Ok(AuthProtectionKind::Optional),
		"public" => Ok(AuthProtectionKind::Public),
		"none" => Ok(AuthProtectionKind::None),
		_ => Err(Error::new_spanned(
			value,
			"auth must be one of `protected`, `optional`, `public`, or `none`",
		)),
	}
}

fn auth_detection(options: &RouteOptions) -> AuthDetection {
	AuthDetection {
		protection: options.auth.unwrap_or(AuthProtectionKind::None),
		guard_description: options.guard.clone(),
	}
}

/// Convert `AuthDetection` into the `auth_protection` and `guard_description` token streams.
fn auth_detection_to_tokens(
	detection: &AuthDetection,
	core_crate: &TokenStream,
) -> (TokenStream, TokenStream) {
	let protection_ts = match detection.protection {
		AuthProtectionKind::Protected => {
			quote! { #core_crate::endpoint::AuthProtection::Protected }
		}
		AuthProtectionKind::Optional => quote! { #core_crate::endpoint::AuthProtection::Optional },
		AuthProtectionKind::Public => quote! { #core_crate::endpoint::AuthProtection::Public },
		AuthProtectionKind::None => quote! { #core_crate::endpoint::AuthProtection::None },
	};
	let guard_desc_ts = match &detection.guard_description {
		Some(s) => quote! { Some(#s) },
		None => quote! { None },
	};
	(protection_ts, guard_desc_ts)
}

/// Generate wrapper function with both extractors and inject params
fn generate_wrapper_with_both(
	original_fn: &ItemFn,
	extractors: &[ExtractorInfo],
	inject_params: &[InjectInfo],
	options: &RouteOptions,
) -> (TokenStream, TokenStream) {
	let di_crate = get_reinhardt_di_crate();
	let core_crate = get_reinhardt_core_crate();
	let params_crate = get_reinhardt_params_crate();

	let fn_name = &original_fn.sig.ident;
	let original_fn_name = quote::format_ident!("{}_original", fn_name);
	let request_binding = syn::Ident::new("__reinhardt_request", Span::mixed_site());
	let fn_attrs: Vec<_> = original_fn
		.attrs
		.iter()
		.filter(|attr| !attr.path().is_ident("inject"))
		.collect();
	let output = &original_fn.sig.output;
	let fn_block = &original_fn.block;
	let asyncness = &original_fn.sig.asyncness;

	// Build original function parameters (without #[inject] attributes)
	let original_inputs: Vec<_> = original_fn
		.sig
		.inputs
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
		.collect();

	// Generate DI context extraction
	let di_context_extraction = if !inject_params.is_empty() {
		quote! {
			let __shared_ctx = #request_binding.get_di_context::<::std::sync::Arc<#di_crate::InjectionContext>>()
				.ok_or_else(|| #core_crate::exception::Error::Internal(
					"DI context not set. Ensure the router is configured with .with_di_context()".to_string()
				))?;
			let __di_request = #request_binding.clone_for_di();
			let __di_ctx = ::std::sync::Arc::new((*__shared_ctx).fork_for_request(__di_request));
			let __resolve_ctx = #di_crate::resolve_context::ResolveContext {
				root: ::std::sync::Arc::clone(&__shared_ctx),
				current: ::std::sync::Arc::clone(&__di_ctx),
			};
		}
	} else {
		quote! {}
	};

	// Generate injection calls. Runtime trait dispatch resolves `InjectableType`
	// wrappers from the registry and falls back to normal `Injectable` values.
	let inject_temps: Vec<syn::Ident> = inject_params
		.iter()
		.enumerate()
		.map(|(index, _)| {
			syn::Ident::new(&format!("__reinhardt_inject_{index}"), Span::mixed_site())
		})
		.collect();
	let injection_calls: Vec<_> = inject_params
		.iter()
		.zip(inject_temps.iter())
		.map(|(param, temp)| {
			let ty = &param.ty;
			let use_cache = param.options.use_cache;
			let resolve_expr =
				generate_inject_resolver_expr(&di_crate, ty, quote! { &__di_ctx }, use_cache);

			quote! {
				let #temp: #ty = #resolve_expr
					.map_err(#core_crate::exception::Error::from)?;
			}
		})
		.collect();

	// Extract into hygienic temporaries so handler parameter patterns are evaluated
	// only by the renamed original function. This also permits mutable and
	// destructuring extractor patterns without interpolating patterns as expressions.
	let extractor_temps: Vec<syn::Ident> = extractors
		.iter()
		.enumerate()
		.map(|(index, _)| {
			syn::Ident::new(
				&format!("__reinhardt_extractor_{index}"),
				Span::mixed_site(),
			)
		})
		.collect();
	let (extractor_calls, validation_calls, extractor_args): (
		Vec<_>,
		proc_macro2::TokenStream,
		Vec<syn::Ident>,
	) = if options.pre_validate {
		let calls: Vec<_> = extractors
			.iter()
			.zip(extractor_temps.iter())
			.map(|(ext, temp)| {
				let ty = &ext.ty;
				// Route `ParamError` through `From<ParamError> for Error` so
				// variant-specific status mappings (e.g. `Authentication` -> 401)
				// reach the response, instead of being flattened into 400 via
				// `Error::Validation`. See #4446.
				quote! {
					let #temp = <#ty as #params_crate::FromRequest>::from_request(
						&#request_binding,
						__param_ctx,
					)
						.await
						.map_err(#core_crate::exception::Error::from)?;
				}
			})
			.collect();

		// Step 2: Validate using temp variables (Deref on the extractor type)
		let validate_calls: Vec<_> = extractors
			.iter()
			.zip(extractor_temps.iter())
			.filter(|(ext, _)| {
				ext.extractor_name != "Validated"
					&& ext.extractor_name != "Multipart"
					&& ext.extractor_name != "OptionalSessionValueNamed"
			})
			.map(|(_, temp)| {
				quote! {
					#core_crate::validators::Validate::validate(&*#temp)
						.map_err(|e| #core_crate::exception::Error::Validation(
							::serde_json::to_string(&e).unwrap_or_else(|_| format!("{}", e))
						))?;
				}
			})
			.collect();

		(calls, quote! { #(#validate_calls)* }, extractor_temps)
	} else {
		// Without pre_validate: extract directly into the hygienic temporary.
		// Route ParamError through `From<ParamError> for Error` so variant-specific
		// status mappings (e.g. `Authentication` -> 401) reach the response. #4446
		let calls: Vec<_> = extractors
			.iter()
			.zip(extractor_temps.iter())
			.map(|(ext, temp)| {
				let ty = &ext.ty;
				quote! {
					let #temp = <#ty as #params_crate::FromRequest>::from_request(
						&#request_binding,
						__param_ctx,
					)
						.await
						.map_err(#core_crate::exception::Error::from)?;
				}
			})
			.collect();

		(calls, quote! {}, extractor_temps)
	};

	// Forward raw requests, extractors, and injected values in declaration order.
	let mut inject_args = inject_temps.iter();
	let mut extractor_args = extractor_args.iter();
	let call_args: Vec<_> = original_fn
		.sig
		.inputs
		.iter()
		.filter_map(|arg| {
			let FnArg::Typed(pat_type) = arg else {
				return None;
			};
			if pat_type.attrs.iter().any(is_inject_attr) {
				let temp = inject_args
					.next()
					.expect("each injected argument must have a generated binding");
				Some(quote! { #temp })
			} else if is_raw_request_parameter(pat_type) {
				Some(quote! { #request_binding })
			} else {
				let temp = extractor_args
					.next()
					.expect("each route argument must have extractor metadata");
				Some(quote! { #temp })
			}
		})
		.collect();
	let handler_call = quote! { #original_fn_name(#(#call_args),*).await };

	// Generate the handler body (injection + extraction + call)
	let handler_body = quote! {
		// Resolve injected dependencies
		#(#injection_calls)*

		// Extract request parameters
		#(#extractor_calls)*

		// Validate extracted parameters (when pre_validate = true)
		#validation_calls

		// Call the original function
		#handler_call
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

	// Reuse the DI ParamContext when both DI and extractors are active so
	// request-scoped body reads share a single cache without allocating a
	// second ParamContext. Skip ParamContext entirely when no extractors exist.
	let param_context_setup = if extractors.is_empty() {
		quote! {}
	} else if !inject_params.is_empty() {
		quote! {
			let __param_ctx = __di_ctx
				.get_param_context()
				.ok_or_else(|| #core_crate::exception::Error::Internal(
					"DI ParamContext missing".to_string()
				))?;
		}
	} else {
		quote! {
			let __owned_param_ctx = #params_crate::ParamContext::with_path_params(
				#request_binding.path_params.clone(),
			);
			let __param_ctx = &__owned_param_ctx;
		}
	};

	// Generate code
	(
		quote! {
			// Original function (renamed, private)
			#(#fn_attrs)*
			#asyncness fn #original_fn_name(#(#original_inputs),*) #output {
				#fn_block
			}
		},
		quote! {
			// Extract DI context (if needed)
			#di_context_extraction

			// Bind ParamContext for extractors (reusing DI ParamContext when active)
			#param_context_setup

			// Execute handler within resolve context scope
			#scoped_handler_body
		},
	)
}

/// Generate a `Handler` implementation for a stateless macro-generated view.
///
/// Constructs and erases the `Send + 'static` future in a nested non-generic
/// helper taking the owned request so the coroutine body carries no
/// `'life0: 'async_trait` or `Self: 'async_trait` region-outlives constraints
/// in `caller_bounds`, and cannot collide with any user-defined method name on
/// `#view_type_name` (even if the route itself is named `__reinhardt_handle_future`).
fn generate_stateless_handler_impl(
	http_crate: &TokenStream,
	view_type_name: &syn::Ident,
	fn_name: &syn::Ident,
	request_binding: &syn::Ident,
) -> TokenStream {
	quote! {
		impl #http_crate::Handler for #view_type_name {
			#[allow(clippy::needless_lifetimes, clippy::type_complexity)] // Matches async_trait's expanded Handler::handle signature.
			fn handle<'life0, 'async_trait>(
				&'life0 self,
				#request_binding: #http_crate::Request,
			) -> ::core::pin::Pin<
				::std::boxed::Box<
					dyn ::core::future::Future<
						Output = #http_crate::Result<#http_crate::Response>,
					> + ::core::marker::Send + 'async_trait,
				>,
			>
			where
				'life0: 'async_trait,
				Self: 'async_trait,
			{
				#[allow(clippy::type_complexity)] // Non-generic inner helper isolates the coroutine from handle()'s lifetime bounds.
				fn __reinhardt_handle_future(
					#request_binding: #http_crate::Request,
				) -> ::core::pin::Pin<
					::std::boxed::Box<
						dyn ::core::future::Future<
							Output = #http_crate::Result<#http_crate::Response>,
						> + ::core::marker::Send + 'static,
					>,
				> {
					::std::boxed::Box::pin(async move {
						#view_type_name::#fn_name(#request_binding)
							.await
							.map(::core::convert::Into::into)
					})
				}
				__reinhardt_handle_future(#request_binding)
			}
		}
	}
}

/// Generate View type and factory function
fn generate_view_type(
	input: &ItemFn,
	method: &str,
	path: &str,
	extractors: &[ExtractorInfo],
	inject_params: &[InjectInfo],
	options: &RouteOptions,
) -> Result<TokenStream> {
	let reinhardt_crate = crate::crate_paths::get_reinhardt_crate();
	let core_crate = get_reinhardt_core_crate();
	let http_crate = get_reinhardt_http_crate();

	let fn_name = &input.sig.ident;
	let fn_vis = &input.vis;
	let fn_attrs: Vec<_> = input
		.attrs
		.iter()
		.filter(|attr| !attr.path().is_ident("inject"))
		.collect();
	let wrapper_attrs: Vec<_> = fn_attrs
		.iter()
		.filter_map(|attr| wrapper_attribute(attr))
		.collect();
	let output = &input.sig.output;
	let asyncness = &input.sig.asyncness;

	let view_type_name =
		syn::Ident::new(&fn_name_to_view_type(&fn_name.to_string()), fn_name.span());
	let request_binding = syn::Ident::new("__reinhardt_request", Span::mixed_site());
	let wrapper_request_param = raw_request_parameter_ident(&input.sig.inputs);
	let wrapper_request_binding = wrapper_request_param.as_ref().unwrap_or(&request_binding);
	let request_binding_initialization = wrapper_request_param.as_ref().map(|wrapper_param| {
		quote! {
			let #request_binding = #wrapper_param;
		}
	});
	let method_ident = syn::Ident::new(method, Span::call_site());

	// Generate wrapper parts
	let (original_fn, wrapper_body) =
		generate_wrapper_with_both(input, extractors, inject_params, options);
	let wrapper_body = quote! {
		#request_binding_initialization
		#wrapper_body
	};

	let route_doc = format!("Route: {} {}", method, path);

	// Resolve the reverse name (carries the `!` exemption sigil) and the clean
	// metadata name, and emit a compile-time kebab-case warning for an explicit
	// non-kebab name (Issue #4901).
	let (name_method_value, metadata_clean) = resolve_route_names(&options.name, fn_name);
	let kebab_name_warning = match &options.name {
		Some(name) => emit_non_kebab_name_warning(fn_name, name),
		None => quote! {},
	};

	// Generate inventory submission for endpoint metadata. Strip the `!`
	// exemption sigil from the metadata name (Issue #4901); unnamed handlers
	// keep their `None` metadata name (mirrors the simple-path logic so both
	// codegen paths produce identical EndpointMetadata.name behavior).
	let metadata_name = if options.name.is_some() {
		quote! { Some(#metadata_clean) }
	} else {
		quote! { None }
	};

	let docs_method = endpoint_docs_method(input, options, &core_crate);
	let hidden_documentation_warning = emit_hidden_documentation_warning(fn_name, options);

	// Authentication metadata must be declared explicitly; parameter type names
	// do not prove that runtime authentication is enforced.
	let auth_detection = auth_detection(options);
	let (auth_protection_ts, guard_description_ts) =
		auth_detection_to_tokens(&auth_detection, &core_crate);

	let inventory_crate = crate::crate_paths::get_inventory_crate();
	let metadata_submission = quote! {
		#inventory_crate::submit! {
			#[allow(non_upper_case_globals)]
			#core_crate::endpoint::EndpointMetadata {
				path: #path,
				method: #method,
				name: #metadata_name,
				function_name: stringify!(#fn_name),
				module_path: module_path!(),
				auth_protection: #auth_protection_ts,
				guard_description: #guard_description_ts,
			}
		}
	};

	let handler_impl =
		generate_stateless_handler_impl(&http_crate, &view_type_name, fn_name, &request_binding);

	Ok(quote! {
		// Submit endpoint metadata to global inventory
		#metadata_submission

		// Compile-time kebab-case warning marker (empty unless triggered).
		#kebab_name_warning

		// Compile-time warning marker for documentation hidden by
		// `include_in_schema = false` (empty unless triggered).
		#hidden_documentation_warning

		#original_fn

		/// View type for route registration
		#[doc = #route_doc]
		#fn_vis struct #view_type_name;

		impl #core_crate::endpoint::EndpointInfo for #view_type_name {
			fn path() -> &'static str {
				#path
			}

			fn method() -> #reinhardt_crate::Method {
				#reinhardt_crate::Method::#method_ident
			}

			fn name() -> &'static str {
				#name_method_value
			}

			fn handler_identity() -> &'static str {
				concat!(module_path!(), "::", stringify!(#fn_name))
			}

			fn auth_protection() -> #core_crate::endpoint::AuthProtection {
				#auth_protection_ts
			}

			fn guard_description() -> Option<&'static str> {
				#guard_description_ts
			}

			#docs_method
		}

		#handler_impl

		impl #view_type_name {
			/// Handler function for this view
			#(#wrapper_attrs)*
			#fn_vis #asyncness fn #fn_name(#wrapper_request_binding: #http_crate::Request) #output {
				#wrapper_body
			}
		}

		/// Factory function for endpoint registration
		///
		/// Returns the View type for use with `UnifiedRouter::endpoint()`
		#fn_vis fn #fn_name() -> #view_type_name {
			#view_type_name
		}
	})
}

/// Convert a snake_case route name to a PascalCase trait name with "Resolve" prefix.
///
/// `auth_login` → `ResolveAuthLogin`
/// `cluster_retrieve` → `ResolveClusterRetrieve`
///
/// Used by `#[websocket]` to generate per-route WebSocket URL resolver
/// traits. The HTTP-route counterpart was removed alongside the
/// deprecated flat per-route URL resolver codegen (refs #4520).
pub(crate) fn to_resolver_trait_name(route_name: &str) -> String {
	let mut result = String::from("Resolve");
	for segment in route_name.split('_') {
		let mut chars = segment.chars();
		if let Some(first) = chars.next() {
			result.push(first.to_ascii_uppercase());
			result.extend(chars);
		}
	}
	result
}

/// Extract parameter names from a URL path pattern.
///
/// Handles both simple params `{id}` and typed params `{<int:id>}`.
/// Skips wildcard `{*}` patterns.
pub(crate) fn extract_url_params(path: &str) -> Vec<String> {
	let mut params = Vec::new();
	let mut chars = path.chars().peekable();
	while let Some(ch) = chars.next() {
		if ch == '{' {
			let content: String = chars.by_ref().take_while(|&c| c != '}').collect();
			if content == "*" {
				continue;
			}
			// Handle typed params: `<type:name>` → extract `name`
			let param_name = if content.starts_with('<') {
				content
					.split(':')
					.nth(1)
					.map(|s| s.trim_end_matches('>'))
					.unwrap_or(&content)
			} else {
				&content
			};
			params.push(param_name.to_string());
		}
	}
	params
}

/// Returns `true` when `name` follows the kebab-case convention used by reverse
/// URL names: no underscores and no ASCII-uppercase letters. Mirrors the runtime
/// `is_kebab_case` helper in `reinhardt-urls` (a proc-macro crate cannot depend
/// on it, so the small check is duplicated). Refs Issue #4901.
fn is_kebab_route_name(name: &str) -> bool {
	!name.chars().any(|c| c == '_' || c.is_ascii_uppercase())
}

/// Convert a snake_case / camelCase / PascalCase `name` to kebab-case for the
/// non-kebab-case warning suggestion. Mirrors the runtime `to_kebab_case` helper
/// in `reinhardt-urls`. Refs Issue #4901.
fn suggest_kebab_route_name(name: &str) -> String {
	let mut out = String::with_capacity(name.len() + 4);
	// Treat the start as a boundary so we never emit a leading '-'.
	let mut prev_is_boundary = true;
	for c in name.chars() {
		if c == '_' || c == '-' {
			if !prev_is_boundary {
				out.push('-');
				prev_is_boundary = true;
			}
		} else if c.is_ascii_uppercase() {
			if !prev_is_boundary {
				out.push('-');
			}
			out.push(c.to_ascii_lowercase());
			prev_is_boundary = false;
		} else {
			out.push(c);
			prev_is_boundary = false;
		}
	}
	out
}

/// Whether the kebab-case URL-name warning is enabled at macro-expansion time.
///
/// Honors the same `REINHARDT_URL_NAME_WARNINGS` global toggle as the runtime
/// reverser (`0`/`false`/`off`/`no` disables it). Note: cargo may cache
/// proc-macro output, so toggling this env var might not re-trigger expansion —
/// the per-route `!` opt-out sigil is the robust, build-cache-independent
/// control. Refs Issue #4901.
fn url_name_warnings_enabled() -> bool {
	match std::env::var("REINHARDT_URL_NAME_WARNINGS") {
		Ok(v) => !matches!(
			v.trim().to_ascii_lowercase().as_str(),
			"0" | "false" | "off" | "no"
		),
		Err(_) => true,
	}
}

/// Resolve the route-name strings for a generated endpoint (Issue #4901).
///
/// Returns `(reverse_name, metadata_name)`:
/// - `reverse_name` is what `EndpointInfo::name()` returns and what the URL
///   reverser registers. It carries the `!` exemption sigil so the runtime
///   kebab-case warning is suppressed for auto-derived (fn-name) defaults — the
///   user did not choose those names — and for explicit opt-outs. The reverser
///   strips the sigil before storage, so reverse lookups use the clean name.
/// - `metadata_name` is the clean name (sigil stripped) used for endpoint
///   metadata such as OpenAPI.
fn resolve_route_names(explicit: &Option<String>, fn_name: &syn::Ident) -> (String, String) {
	match explicit {
		Some(name) => {
			let clean = name.strip_prefix('!').unwrap_or(name).to_string();
			(name.clone(), clean)
		}
		None => {
			let derived = fn_name.to_string();
			(format!("!{derived}"), derived)
		}
	}
}

/// Emit a compile-time `deprecated`-lint warning when an explicit route `name`
/// is not kebab-case (Issue #4901).
///
/// The marker reuses the const-read-of-`#[deprecated]` pattern from
/// `viewset_macro::emit_basename_fallback_deprecation` (Issue #4549) — the only
/// stable way to surface a non-error warning from a proc-macro. A leading `!`
/// opts out (and is consumed by the runtime reverser). Returns empty tokens when
/// the name is exempt, already kebab-case, or warnings are globally disabled.
fn emit_non_kebab_name_warning(fn_name: &syn::Ident, name: &str) -> TokenStream {
	if name.starts_with('!') || is_kebab_route_name(name) || !url_name_warnings_enabled() {
		return quote! {};
	}
	let suggestion = suggest_kebab_route_name(name);
	let note = format!(
		"URL name \"{name}\" is not kebab-case; prefer \"{suggestion}\" to match \
		 ViewSet-generated names (e.g. \"users-list\"). Prefix the name with '!' \
		 (name = \"!{name}\") to opt out, or set REINHARDT_URL_NAME_WARNINGS=0."
	);
	let module_ident = syn::Ident::new(
		&format!("__non_kebab_url_name_{fn_name}"),
		Span::call_site(),
	);
	quote! {
		#[doc(hidden)]
		#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
		#[allow(non_snake_case)]
		mod #module_ident {
			#[deprecated(note = #note)]
			pub const REASON: () = ();
			// Reading the `#[deprecated]` const is what fires the lint at the
			// route macro's call site.
			#[allow(deprecated_in_future, clippy::no_effect)]
			const _: () = REASON;
		}
	}
}

fn route_impl(method: &str, args: TokenStream, mut input: ItemFn) -> Result<TokenStream> {
	let reinhardt_crate = crate::crate_paths::get_reinhardt_crate();
	let core_crate = get_reinhardt_core_crate();
	let http_crate = get_reinhardt_http_crate();

	let options::RouteArgs { path, mut options } = syn::parse2(args)?;
	options.parameter_attrs = params::take_param_attrs(&mut input)?;
	if let Some((path_str, span)) = &path {
		validate_route_path(path_str, *span)?;
	}

	// Detect extractors
	let extractors = detect_extractors(&input.sig.inputs);

	// Detect inject params (always detect for error checking)
	let all_inject_params = detect_inject_params(&input.sig.inputs)?;

	// Auto-enable injection when #[inject] attributes are present
	if !options.use_inject && !all_inject_params.is_empty() {
		options.use_inject = true;
	}

	// Use inject params only when use_inject = true
	let inject_params = if options.use_inject {
		all_inject_params
	} else {
		Vec::new()
	};

	// Validate extractors
	if !extractors.is_empty() {
		validate_extractors(&extractors)?;
	}

	// If we have extractors or inject params, generate View type
	if !extractors.is_empty() || !inject_params.is_empty() {
		let path_str = path
			.as_ref()
			.map(|(p, _)| p.clone())
			.unwrap_or_else(|| "/".to_string());
		return generate_view_type(
			&input,
			method,
			&path_str,
			&extractors,
			&inject_params,
			&options,
		);
	}

	// Simple case: no extractors, no inject - generate View type with EndpointInfo + Handler
	let fn_name = &input.sig.ident;
	let fn_block = &input.block;
	let fn_inputs = &input.sig.inputs;
	let fn_output = &input.sig.output;
	let fn_vis = &input.vis;
	let fn_attrs = &input.attrs;
	let asyncness = &input.sig.asyncness;
	let generics = &input.sig.generics;
	let where_clause = &input.sig.generics.where_clause;

	let path_str = path
		.as_ref()
		.map(|(p, _)| p.clone())
		.unwrap_or_else(|| "/".to_string());
	// Resolve the reverse name (carries the `!` exemption sigil) and the clean
	// metadata name, and emit a compile-time kebab-case warning for an explicit
	// non-kebab name (Issue #4901).
	let (name_method_value, metadata_clean) = resolve_route_names(&options.name, fn_name);
	let kebab_name_warning = match &options.name {
		Some(name) => emit_non_kebab_name_warning(fn_name, name),
		None => quote! {},
	};
	let view_type_name =
		syn::Ident::new(&fn_name_to_view_type(&fn_name.to_string()), fn_name.span());
	let method_ident = syn::Ident::new(method, Span::call_site());
	let original_fn_name = quote::format_ident!("{}_original", fn_name);

	let route_doc = format!("Route: {} {}", method, path_str);

	// Determine if the original function takes a Request parameter
	let has_request_param = !fn_inputs.is_empty();

	// Wrapper function signature and body based on whether original takes request
	let (wrapper_sig, wrapper_body) = if has_request_param {
		(
			quote! { req: #http_crate::Request },
			quote! { #original_fn_name(req).await },
		)
	} else {
		(
			quote! { _req: #http_crate::Request },
			quote! { #original_fn_name().await },
		)
	};

	// Generate inventory submission for endpoint metadata. Strip the `!`
	// exemption sigil from the metadata name (Issue #4901); unnamed handlers
	// keep their `None` metadata name.
	let metadata_name = if options.name.is_some() {
		quote! { Some(#metadata_clean) }
	} else {
		quote! { None }
	};

	let docs_method = endpoint_docs_method(&input, &options, &core_crate);
	let hidden_documentation_warning = emit_hidden_documentation_warning(fn_name, &options);

	// Authentication metadata must be declared explicitly; parameter type names
	// do not prove that runtime authentication is enforced.
	let auth_detection = auth_detection(&options);
	let (auth_protection_ts, guard_description_ts) =
		auth_detection_to_tokens(&auth_detection, &core_crate);

	let inventory_crate = crate::crate_paths::get_inventory_crate();
	let metadata_submission = quote! {
		#inventory_crate::submit! {
			#[allow(non_upper_case_globals)]
			#core_crate::endpoint::EndpointMetadata {
				path: #path_str,
				method: #method,
				name: #metadata_name,
				function_name: stringify!(#fn_name),
				module_path: module_path!(),
				auth_protection: #auth_protection_ts,
				guard_description: #guard_description_ts,
			}
		}
	};

	let simple_request_binding = syn::Ident::new("req", Span::mixed_site());
	let handler_impl = generate_stateless_handler_impl(
		&http_crate,
		&view_type_name,
		fn_name,
		&simple_request_binding,
	);

	Ok(quote! {
		// Submit endpoint metadata to global inventory
		#metadata_submission

		// Compile-time kebab-case warning marker (empty unless triggered).
		#kebab_name_warning

		// Compile-time warning marker for documentation hidden by
		// `include_in_schema = false` (empty unless triggered).
		#hidden_documentation_warning

		// Original function (renamed, private)
		#(#fn_attrs)*
		#asyncness fn #original_fn_name #generics (#fn_inputs) #fn_output #where_clause {
			#fn_block
		}

		/// View type for route registration
		#[doc = #route_doc]
		#fn_vis struct #view_type_name;

		impl #core_crate::endpoint::EndpointInfo for #view_type_name {
			fn path() -> &'static str {
				#path_str
			}

			fn method() -> #reinhardt_crate::Method {
				#reinhardt_crate::Method::#method_ident
			}

			fn name() -> &'static str {
				#name_method_value
			}

			fn handler_identity() -> &'static str {
				concat!(module_path!(), "::", stringify!(#fn_name))
			}

			fn auth_protection() -> #core_crate::endpoint::AuthProtection {
				#auth_protection_ts
			}

			fn guard_description() -> Option<&'static str> {
				#guard_description_ts
			}

			#docs_method
		}

		#handler_impl

		impl #view_type_name {
			/// Handler function for this view
			#(#fn_attrs)*
			#fn_vis #asyncness fn #fn_name(#wrapper_sig) #fn_output {
				#wrapper_body
			}
		}

		/// Factory function for endpoint registration
		///
		/// Returns the View type for use with `UnifiedRouter::endpoint()`
		#fn_vis fn #fn_name() -> #view_type_name {
			#view_type_name
		}
	})
}

/// Implementation of GET route macro
pub(crate) fn get_impl(args: TokenStream, input: ItemFn) -> Result<TokenStream> {
	route_impl("GET", args, input)
}

/// Implementation of POST route macro
pub(crate) fn post_impl(args: TokenStream, input: ItemFn) -> Result<TokenStream> {
	route_impl("POST", args, input)
}

/// Implementation of PUT route macro
pub(crate) fn put_impl(args: TokenStream, input: ItemFn) -> Result<TokenStream> {
	route_impl("PUT", args, input)
}

/// Implementation of PATCH route macro
pub(crate) fn patch_impl(args: TokenStream, input: ItemFn) -> Result<TokenStream> {
	route_impl("PATCH", args, input)
}

/// Implementation of DELETE route macro
pub(crate) fn delete_impl(args: TokenStream, input: ItemFn) -> Result<TokenStream> {
	route_impl("DELETE", args, input)
}

#[cfg(test)]
mod url_resolver_tests {
	use super::*;
	use rstest::rstest;

	#[test]
	fn extract_path_params_none() {
		assert_eq!(extract_url_params("/login/"), Vec::<String>::new());
	}

	#[test]
	fn extract_path_params_single() {
		assert_eq!(extract_url_params("/{id}/"), vec!["id"]);
	}

	#[test]
	fn extract_path_params_multiple() {
		assert_eq!(
			extract_url_params("/{user_id}/posts/{post_id}/"),
			vec!["user_id", "post_id"]
		);
	}

	#[test]
	fn extract_path_params_with_type_specifier() {
		assert_eq!(extract_url_params("/{<int:id>}/"), vec!["id"]);
		assert_eq!(extract_url_params("/{<uuid:item_id>}/"), vec!["item_id"]);
	}

	#[test]
	fn extract_path_params_wildcard_skipped() {
		assert_eq!(extract_url_params("/static/{*}"), Vec::<String>::new());
	}

	#[test]
	fn resolver_trait_name_format() {
		assert_eq!(to_resolver_trait_name("auth_login"), "ResolveAuthLogin");
		assert_eq!(
			to_resolver_trait_name("cluster_retrieve"),
			"ResolveClusterRetrieve"
		);
		assert_eq!(to_resolver_trait_name("home"), "ResolveHome");
		assert_eq!(
			to_resolver_trait_name("deployment_logs"),
			"ResolveDeploymentLogs"
		);
	}

	// --- Kebab-case URL name convention (Issue #4901) ---

	fn ident(name: &str) -> syn::Ident {
		syn::Ident::new(name, Span::call_site())
	}

	#[test]
	fn is_kebab_route_name_classifies_names() {
		assert!(is_kebab_route_name("users-list"));
		assert!(is_kebab_route_name("detail"));
		assert!(is_kebab_route_name("v2"));
		assert!(!is_kebab_route_name("user_detail"));
		assert!(!is_kebab_route_name("userDetail"));
		assert!(!is_kebab_route_name("UserDetail"));
	}

	#[test]
	fn suggest_kebab_route_name_converts_names() {
		assert_eq!(suggest_kebab_route_name("user_detail"), "user-detail");
		assert_eq!(suggest_kebab_route_name("userDetail"), "user-detail");
		assert_eq!(suggest_kebab_route_name("UserDetail"), "user-detail");
		assert_eq!(suggest_kebab_route_name("users-list"), "users-list");
	}

	#[test]
	fn resolve_route_names_marks_fallback_and_strips_optout() {
		// Explicit name: reverse name kept verbatim, metadata identical.
		assert_eq!(
			resolve_route_names(&Some("users-list".to_string()), &ident("list_users")),
			("users-list".to_string(), "users-list".to_string())
		);
		// Explicit opt-out: `!` kept on the reverse name, stripped for metadata.
		assert_eq!(
			resolve_route_names(&Some("!user_detail".to_string()), &ident("get_user")),
			("!user_detail".to_string(), "user_detail".to_string())
		);
		// Fallback to fn name: reverse name is exempt (`!`-prefixed), metadata clean.
		assert_eq!(
			resolve_route_names(&None, &ident("get_user")),
			("!get_user".to_string(), "get_user".to_string())
		);
	}

	#[test]
	fn emit_non_kebab_name_warning_is_empty_for_exempt_names() {
		// Already kebab-case: no marker regardless of the global toggle.
		assert!(
			emit_non_kebab_name_warning(&ident("list_users"), "users-list")
				.to_string()
				.is_empty()
		);
		// Explicit opt-out: no marker.
		assert!(
			emit_non_kebab_name_warning(&ident("get_user"), "!user_detail")
				.to_string()
				.is_empty()
		);
	}

	#[test]
	fn emit_non_kebab_name_warning_emits_marker_for_snake_case() {
		// The marker only fires when warnings are enabled (default unless the
		// REINHARDT_URL_NAME_WARNINGS toggle disables them in this environment).
		if url_name_warnings_enabled() {
			let marker = emit_non_kebab_name_warning(&ident("get_user"), "user_detail").to_string();
			assert!(marker.contains("deprecated"));
			assert!(marker.contains("user-detail"));
		}
	}

	#[test]
	fn detect_extractors_includes_cookie_struct() {
		use syn::parse_quote;

		let inputs: syn::punctuated::Punctuated<FnArg, Token![,]> = parse_quote! {
			CookieStruct(cookies): CookieStruct<MyCookies>,
			Query(query): Query<SearchParams>
		};

		let extractors = detect_extractors(&inputs);
		let names: Vec<_> = extractors
			.iter()
			.map(|extractor| extractor.extractor_name.as_str())
			.collect();

		assert_eq!(names, vec!["CookieStruct", "Query"]);
	}

	#[rstest]
	fn detect_extractors_includes_supported_structured_extractors() {
		use syn::parse_quote;

		let inputs: syn::punctuated::Punctuated<FnArg, Token![,]> = parse_quote! {
			Validated(value): Validated<Payload>,
			PathStruct(path): PathStruct<PathData>,
			HeaderStruct(headers): HeaderStruct<HeaderData>,
			multipart: Multipart
		};

		let extractors = detect_extractors(&inputs);
		let names: Vec<_> = extractors
			.iter()
			.map(|extractor| extractor.extractor_name.as_str())
			.collect();

		assert_eq!(
			names,
			vec!["Validated", "PathStruct", "HeaderStruct", "Multipart"]
		);
	}

	#[rstest]
	fn detect_extractors_includes_optional_named_session_value() {
		let inputs: syn::punctuated::Punctuated<FnArg, Token![,]> = syn::parse_quote! {
			session: OptionalSessionValueNamed<SessionKey, UserId>
		};

		let extractors = detect_extractors(&inputs);
		assert_eq!(extractors.len(), 1);
		assert_eq!(extractors[0].extractor_name, "OptionalSessionValueNamed");
	}

	#[rstest]
	fn route_call_passes_reinhardt_request_with_extractors_in_original_order() {
		let input: ItemFn = syn::parse_quote! {
			async fn handler(request: reinhardt_http::Request, Path(req): Path<String>, Json(body): Json<Payload>) -> String { String::new() }
		};
		let extractors = detect_extractors(&input.sig.inputs);
		let inject_params = detect_inject_params(&input.sig.inputs).unwrap();
		let (_, wrapper) = generate_wrapper_with_both(
			&input,
			&extractors,
			&inject_params,
			&RouteOptions::default(),
		);
		let generated = wrapper.to_string();
		let call_start = generated
			.find("handler_original")
			.expect("generated wrapper should call the renamed handler");
		let call = &generated[call_start..];
		let call_end = call
			.find(") . await")
			.expect("generated handler call should be awaited")
			+ ") . await".len();
		assert_eq!(
			&call[..call_end],
			"handler_original (__reinhardt_request , __reinhardt_extractor_0 , __reinhardt_extractor_1) . await"
		);
	}

	#[rstest]
	fn route_call_extracts_body_when_the_binding_name_contains_request() {
		let input: ItemFn = syn::parse_quote! {
			async fn handler(request_body: Body, Json(payload): Json<Payload>) -> String { String::new() }
		};
		let extractors = detect_extractors(&input.sig.inputs);
		let inject_params = detect_inject_params(&input.sig.inputs).unwrap();

		assert_eq!(extractors.len(), 2);
		let (_, wrapper) = generate_wrapper_with_both(
			&input,
			&extractors,
			&inject_params,
			&RouteOptions::default(),
		);
		let generated = wrapper.to_string();
		let call_start = generated
			.find("handler_original")
			.expect("generated wrapper should call the renamed handler");
		let call = &generated[call_start..];
		let call_end = call
			.find(") . await")
			.expect("generated handler call should be awaited")
			+ ") . await".len();
		assert_eq!(
			&call[..call_end],
			"handler_original (__reinhardt_extractor_0 , __reinhardt_extractor_1) . await"
		);
	}

	#[rstest]
	fn route_call_extracts_body_when_its_binding_is_request() {
		let input: ItemFn = syn::parse_quote! {
			async fn handler(request: Body, Json(payload): Json<Payload>) -> String { String::new() }
		};
		let extractors = detect_extractors(&input.sig.inputs);
		let inject_params = detect_inject_params(&input.sig.inputs).unwrap();

		assert_eq!(extractors.len(), 2);
		let (_, wrapper) = generate_wrapper_with_both(
			&input,
			&extractors,
			&inject_params,
			&RouteOptions::default(),
		);
		let generated = wrapper.to_string();
		let call_start = generated
			.find("handler_original")
			.expect("generated wrapper should call the renamed handler");
		let call = &generated[call_start..];
		let call_end = call
			.find(") . await")
			.expect("generated handler call should be awaited")
			+ ") . await".len();
		assert_eq!(
			&call[..call_end],
			"handler_original (__reinhardt_extractor_0 , __reinhardt_extractor_1) . await"
		);
	}

	#[rstest]
	fn route_call_extracts_body_named_req() {
		let input: ItemFn = syn::parse_quote! {
			async fn handler(req: Body, Json(payload): Json<Payload>) -> String { String::new() }
		};
		let extractors = detect_extractors(&input.sig.inputs);
		let inject_params = detect_inject_params(&input.sig.inputs).unwrap();

		assert_eq!(extractors.len(), 2);
		let (_, wrapper) = generate_wrapper_with_both(
			&input,
			&extractors,
			&inject_params,
			&RouteOptions::default(),
		);
		let generated = wrapper.to_string();
		let call_start = generated
			.find("handler_original")
			.expect("generated wrapper should call the renamed handler");
		let call = &generated[call_start..];
		let call_end = call
			.find(") . await")
			.expect("generated handler call should be awaited")
			+ ") . await".len();
		assert_eq!(
			&call[..call_end],
			"handler_original (__reinhardt_extractor_0 , __reinhardt_extractor_1) . await"
		);
	}

	#[rstest]
	fn route_wrapper_does_not_copy_parameter_sensitive_attributes() {
		let input: ItemFn = syn::parse_quote! {
			#[tracing::instrument(skip(payload))]
			async fn handler(req: reinhardt_http::Request, Json(payload): Json<Payload>) -> String { String::new() }
		};
		let extractors = detect_extractors(&input.sig.inputs);
		let inject_params = detect_inject_params(&input.sig.inputs).unwrap();
		let generated = generate_view_type(
			&input,
			"GET",
			"/handler",
			&extractors,
			&inject_params,
			&RouteOptions::default(),
		)
		.expect("route generation should succeed")
		.to_string();

		assert_eq!(generated.matches("tracing :: instrument").count(), 1);
	}

	#[rstest]
	fn wrapper_attributes_copy_safe_attributes_and_filter_instrumentation() {
		let cfg: syn::Attribute = syn::parse_quote!(#[cfg(feature = "trace")]);
		let deprecated: syn::Attribute = syn::parse_quote!(#[deprecated]);
		let must_use: syn::Attribute = syn::parse_quote!(#[must_use]);
		let doc: syn::Attribute = syn::parse_quote!(#[doc = "public route"]);
		let conditional_cfg: syn::Attribute =
			syn::parse_quote!(#[cfg_attr(feature = "wasm", cfg(wasm))]);
		let conditional_tracing: syn::Attribute =
			syn::parse_quote!(#[cfg_attr(feature = "trace", tracing::instrument)]);

		assert!(wrapper_attribute(&cfg).is_some());
		assert!(wrapper_attribute(&deprecated).is_some());
		assert!(wrapper_attribute(&must_use).is_some());
		assert!(wrapper_attribute(&doc).is_some());
		assert!(wrapper_attribute(&conditional_cfg).is_some());
		assert!(wrapper_attribute(&conditional_tracing).is_none());
	}

	#[rstest]
	fn wrapper_attributes_preserve_cfg_from_mixed_cfg_attr() {
		let mixed: syn::Attribute = syn::parse_quote!(
			#[cfg_attr(feature = "trace", cfg(unix), tracing::instrument)]
		);

		let wrapper =
			wrapper_attribute(&mixed).expect("a mixed cfg_attr should retain its nested cfg gate");
		assert_eq!(
			quote!(#wrapper).to_string(),
			"# [cfg_attr (feature = \"trace\" , cfg (unix))]"
		);
	}

	#[rstest]
	fn wrapper_attributes_filter_nested_conditional_instrumentation() {
		let nested: syn::Attribute = syn::parse_quote!(
			#[cfg_attr(feature = "outer", cfg_attr(feature = "trace", tracing::instrument(skip(payload))))]
		);

		assert!(wrapper_attribute(&nested).is_none());
	}

	#[rstest]
	fn route_wrapper_preserves_safe_builtin_attributes() {
		let input: ItemFn = syn::parse_quote! {
			#[deprecated]
			#[must_use]
			#[doc = "public route"]
			async fn handler(Json(payload): Json<Payload>) -> String { String::new() }
		};
		let extractors = detect_extractors(&input.sig.inputs);
		let generated = generate_view_type(
			&input,
			"GET",
			"/handler",
			&extractors,
			&[],
			&RouteOptions::default(),
		)
		.expect("route generation should succeed")
		.to_string();

		assert_eq!(generated.matches("deprecated").count(), 2);
		assert_eq!(generated.matches("must_use").count(), 2);
		// The original function, the wrapper, and the operation description.
		assert_eq!(generated.matches("public route").count(), 3);
	}

	#[rstest]
	fn route_pre_validation_skips_multipart() {
		let input: ItemFn = syn::parse_quote! {
			async fn handler(multipart: Multipart) -> String { String::new() }
		};
		let extractors = detect_extractors(&input.sig.inputs);
		let (_, wrapper) = generate_wrapper_with_both(
			&input,
			&extractors,
			&[],
			&RouteOptions {
				pre_validate: true,
				..RouteOptions::default()
			},
		);

		assert!(!wrapper.to_string().contains("Validate :: validate"));
	}

	#[rstest]
	fn route_call_forwards_mutable_injected_parameter_as_a_value() {
		let input: ItemFn = syn::parse_quote! {
			async fn handler(request: reinhardt_http::Request, #[inject] mut service: Service) -> String { String::new() }
		};
		let extractors = detect_extractors(&input.sig.inputs);
		let inject_params = detect_inject_params(&input.sig.inputs).unwrap();
		let (_, wrapper) = generate_wrapper_with_both(
			&input,
			&extractors,
			&inject_params,
			&RouteOptions::default(),
		);
		let generated = wrapper.to_string();
		let call_start = generated
			.find("handler_original")
			.expect("generated wrapper should call the renamed handler");
		let call = &generated[call_start..];
		let call_end = call
			.find(") . await")
			.expect("generated handler call should be awaited")
			+ ") . await".len();
		assert_eq!(
			&call[..call_end],
			"handler_original (__reinhardt_request , __reinhardt_inject_0) . await"
		);
	}

	#[rstest]
	fn validate_extractors_rejects_multipart_with_another_body_extractor() {
		let inputs: syn::punctuated::Punctuated<FnArg, Token![,]> = syn::parse_quote! {
			multipart: Multipart,
			body: Body
		};

		let error = validate_extractors(&detect_extractors(&inputs))
			.expect_err("Multipart and Body must not be extracted from one request");

		assert_eq!(
			error.to_string(),
			"Cannot use multiple body-consuming extractors: Multipart, Body. Request body can only be read once."
		);
	}

	#[rstest]
	fn validate_extractors_rejects_validated_body_extractor_with_body() {
		let inputs: syn::punctuated::Punctuated<FnArg, Token![,]> = syn::parse_quote! {
			payload: Validated<Json<LoginRequest>>,
			body: Body
		};

		let error = validate_extractors(&detect_extractors(&inputs))
			.expect_err("Validated<Json<_>> and Body must not share a request body");

		assert_eq!(
			error.to_string(),
			"Cannot use multiple body-consuming extractors: Json, Body. Request body can only be read once."
		);
	}

	#[rstest]
	fn extract_request_body_info_preserves_validated_form_metadata() {
		let inputs: syn::punctuated::Punctuated<FnArg, Token![,]> = syn::parse_quote! {
			Validated(payload): Validated<Form<LoginRequest>>
		};

		let info = extract_request_body_info(&inputs).expect("Validated<Form<_>> carries a body");

		assert_eq!(info.content_type, "application/x-www-form-urlencoded");
		assert_eq!(
			info.payload.map(|payload| quote!(#payload).to_string()),
			Some("LoginRequest".to_string())
		);
	}

	#[rstest]
	fn extract_request_body_info_records_multipart_metadata() {
		let inputs: syn::punctuated::Punctuated<FnArg, Token![,]> = syn::parse_quote! {
			multipart: Multipart
		};

		let info = extract_request_body_info(&inputs).expect("Multipart carries a body");

		assert_eq!(info.content_type, "multipart/form-data");
		assert!(info.payload.is_none());
	}

	#[rstest]
	fn route_call_forwards_mutable_extractor_as_a_value() {
		let input: ItemFn = syn::parse_quote! {
			async fn handler(request: reinhardt_http::Request, mut multipart: Multipart) -> String { String::new() }
		};
		let extractors = detect_extractors(&input.sig.inputs);
		let inject_params = detect_inject_params(&input.sig.inputs).unwrap();
		let (_, wrapper) = generate_wrapper_with_both(
			&input,
			&extractors,
			&inject_params,
			&RouteOptions::default(),
		);
		let generated = wrapper.to_string();
		let call_start = generated
			.find("handler_original")
			.expect("generated wrapper should call the renamed handler");
		let call = &generated[call_start..];
		let call_end = call
			.find(") . await")
			.expect("generated handler call should be awaited")
			+ ") . await".len();
		assert_eq!(
			&call[..call_end],
			"handler_original (__reinhardt_request , __reinhardt_extractor_0) . await"
		);
	}

	#[test]
	fn route_call_preserves_interleaved_argument_order() {
		let input: ItemFn = syn::parse_quote! {
			async fn handler(Json(first): Json<String>, #[inject] mut left: Service, Query(last): Query<usize>, #[inject] mut right: Service) -> String { String::new() }
		};
		let extractors = detect_extractors(&input.sig.inputs);
		let inject_params = detect_inject_params(&input.sig.inputs).unwrap();
		let (_, wrapper) = generate_wrapper_with_both(
			&input,
			&extractors,
			&inject_params,
			&RouteOptions::default(),
		);
		let generated = wrapper.to_string();
		assert!(generated.contains("handler_original (__reinhardt_extractor_0 , __reinhardt_inject_0 , __reinhardt_extractor_1 , __reinhardt_inject_1)"), "{generated}");
	}

	#[test]
	fn route_call_passes_raw_request_with_extractors_in_original_order() {
		let input: ItemFn = syn::parse_quote! {
			async fn handler(request: HttpRequest, Path(id): Path<String>, Json(body): Json<Payload>) -> String { String::new() }
		};
		let extractors = detect_extractors(&input.sig.inputs);
		let inject_params = detect_inject_params(&input.sig.inputs).unwrap();
		let (_, wrapper) = generate_wrapper_with_both(
			&input,
			&extractors,
			&inject_params,
			&RouteOptions::default(),
		);
		let generated = wrapper.to_string();
		assert!(
			generated.contains(
				"handler_original (__reinhardt_request , __reinhardt_extractor_0 , __reinhardt_extractor_1)"
			),
			"{generated}"
		);
	}

	#[test]
	fn auth_metadata_defaults_to_none_and_accepts_explicit_declarations() {
		let default_detection = auth_detection(&RouteOptions::default());
		assert!(matches!(
			default_detection.protection,
			AuthProtectionKind::None
		));

		let options = RouteOptions {
			auth: Some(AuthProtectionKind::Protected),
			guard: Some("role=admin".to_string()),
			..RouteOptions::default()
		};
		let detection = auth_detection(&options);

		assert!(matches!(
			detection.protection,
			AuthProtectionKind::Protected
		));
		assert_eq!(detection.guard_description.as_deref(), Some("role=admin"));
	}

	#[test]
	fn route_options_parse_explicit_auth_metadata() {
		let input: ItemFn = syn::parse_quote! {
			async fn protected() -> String { String::new() }
		};
		let generated = route_impl(
			"GET",
			quote! { "/protected", auth = "protected", guard = "role=admin" },
			input,
		)
		.expect("explicit authentication route options should parse")
		.to_string();

		assert!(
			generated.contains("AuthProtection :: Protected"),
			"{generated}"
		);
		assert!(generated.contains("Some (\"role=admin\")"), "{generated}");
	}

	#[rstest]
	fn generated_handler_omits_async_trait_and_uses_nested_static_helper() {
		// Simple path (no extractors, no #[inject])
		let simple_input: ItemFn = syn::parse_quote! {
			async fn list_items() -> String { String::new() }
		};
		let simple_generated = route_impl("GET", quote! { "/items" }, simple_input)
			.expect("simple route should expand")
			.to_string();
		assert!(
			!simple_generated.contains("async_trait :: async_trait"),
			"{simple_generated}"
		);
		assert!(
			simple_generated.contains("fn __reinhardt_handle_future"),
			"{simple_generated}"
		);
		assert!(
			simple_generated.contains("+ :: core :: marker :: Send + 'static"),
			"{simple_generated}"
		);

		// DI + extractor path
		let di_input: ItemFn = syn::parse_quote! {
			async fn get_item(#[inject] svc: MyService, Path(id): Path<String>) -> String {
				let _ = (svc, id);
				String::new()
			}
		};
		let di_generated = route_impl("GET", quote! { "/items/{id}" }, di_input)
			.expect("DI + extractor route should expand")
			.to_string();
		assert!(
			!di_generated.contains("async_trait :: async_trait"),
			"{di_generated}"
		);
		assert!(
			di_generated.contains("fn __reinhardt_handle_future"),
			"{di_generated}"
		);
		assert!(
			di_generated.contains("+ :: core :: marker :: Send + 'static"),
			"{di_generated}"
		);
	}

	#[rstest]
	fn route_named_like_internal_helper_does_not_collide_with_view_method() {
		let input: ItemFn = syn::parse_quote! {
			async fn __reinhardt_handle_future() -> String { String::new() }
		};
		let generated = route_impl("GET", quote! { "/collision" }, input)
			.expect("route named __reinhardt_handle_future should expand cleanly")
			.to_string();

		// The helper is nested inside Handler::handle, never an inherent method on the view struct.
		assert!(
			generated.contains("impl :: reinhardt_http :: Handler for ReinhardtHandleFutureView"),
			"{generated}"
		);
		assert!(
			generated.contains("ReinhardtHandleFutureView :: __reinhardt_handle_future"),
			"{generated}"
		);
	}

	#[rstest]
	#[case::wrong_cache_type(
		syn::parse_quote! {
			async fn handler(#[inject(cache = "yes")] service: Service) -> String { String::new() }
		},
		"`cache` option expects a boolean value"
	)]
	#[case::unknown_option(
		syn::parse_quote! {
			async fn handler(#[inject(foo = true)] service: Service) -> String { String::new() }
		},
		"unrecognized `inject` option `foo`. Valid options: `cache`"
	)]
	#[case::non_list_syntax(
		syn::parse_quote! {
			async fn handler(#[inject = true] service: Service) -> String { String::new() }
		},
		"invalid `#[inject]` syntax"
	)]
	#[case::unsupported_scope(
		syn::parse_quote! {
			async fn handler(#[inject(scope = Singleton)] service: Service) -> String { String::new() }
		},
		"unrecognized `inject` option `scope`. Valid options: `cache`"
	)]
	fn route_rejects_invalid_inject_options(#[case] input: ItemFn, #[case] expected: &str) {
		// Act
		let err = route_impl("GET", quote! { "/handler" }, input)
			.expect_err("invalid #[inject] option must fail route expansion");

		// Assert
		assert!(
			err.to_string().contains(expected),
			"expected `{expected}`, got `{err}`"
		);
	}

	#[rstest]
	fn route_wrapper_omits_param_context_for_inject_only_handler() {
		// Arrange
		let input: ItemFn = syn::parse_quote! {
			async fn handler(#[inject] service: Service) -> String { String::new() }
		};

		// Act
		let generated = route_impl("POST", quote! { "/inject-only" }, input)
			.expect("inject-only route should expand")
			.to_string();

		// Assert
		assert!(!generated.contains("ParamContext"), "{generated}");
		assert!(!generated.contains("get_param_context"), "{generated}");
	}

	#[rstest]
	fn route_wrapper_allocates_param_context_for_extractor_only_handler() {
		// Arrange
		let input: ItemFn = syn::parse_quote! {
			async fn handler(Json(payload): Json<Payload>) -> String { String::new() }
		};

		// Act
		let generated = route_impl("POST", quote! { "/extractor-only" }, input)
			.expect("extractor-only route should expand")
			.to_string();

		// Assert
		assert!(
			generated.contains("ParamContext :: with_path_params"),
			"{generated}"
		);
		assert!(!generated.contains("get_param_context"), "{generated}");
	}

	#[rstest]
	fn route_wrapper_reuses_di_param_context_when_combining_inject_and_extractors() {
		// Arrange
		let input: ItemFn = syn::parse_quote! {
			async fn handler(#[inject] audit: Json<Audit>, Json(payload): Json<Payload>) -> String { String::new() }
		};

		// Act
		let generated = route_impl("POST", quote! { "/combined" }, input)
			.expect("combined inject and extractor route should expand")
			.to_string();

		// Assert
		assert!(
			generated.contains("__di_ctx . get_param_context ()"),
			"{generated}"
		);
		assert!(
			!generated.contains("ParamContext :: with_path_params"),
			"{generated}"
		);
	}
}

#[cfg(test)]
mod route_option_tests {
	use super::*;
	use rstest::rstest;

	fn parse_options(args: TokenStream) -> Result<RouteOptions> {
		syn::parse2::<options::RouteArgs>(args).map(|args| args.options)
	}

	fn doc_attrs(lines: &[&str]) -> Vec<syn::Attribute> {
		lines
			.iter()
			.map(|line| syn::parse_quote! { #[doc = #line] })
			.collect()
	}

	#[rstest]
	fn every_documentation_option_is_parsed() {
		// Arrange
		let args = quote! {
			"/threads/",
			summary = "List threads",
			description = "Every thread",
			tags = ["Threads", "Reading"],
			deprecated,
			operation_id = "listThreads",
			include_in_schema = true,
			external_docs(url = "https://docs.example.com", description = "Guide"),
			extensions("x-idempotent" = true, "x-limits" = { "page": 50 })
		};

		// Act
		let options = parse_options(args).expect("route options parse");

		// Assert
		assert_eq!(options.summary.as_deref(), Some("List threads"));
		assert_eq!(options.description.as_deref(), Some("Every thread"));
		assert_eq!(
			options.tags,
			Some(vec!["Threads".to_string(), "Reading".to_string()])
		);
		assert!(options.deprecated);
		assert_eq!(options.operation_id.as_deref(), Some("listThreads"));
		assert!(
			options
				.include_in_schema
				.as_ref()
				.is_some_and(|include| include.value)
		);
		let external_docs = options.external_docs.expect("external docs");
		assert_eq!(external_docs.url, "https://docs.example.com");
		assert_eq!(external_docs.description.as_deref(), Some("Guide"));
		let extensions = options
			.extensions
			.iter()
			.map(|extension| (extension.key.as_str(), extension.value.to_string()))
			.collect::<Vec<_>>();
		assert_eq!(
			extensions,
			vec![
				("x-idempotent", "true".to_string()),
				("x-limits", "{ \"page\" : 50 }".to_string()),
			]
		);
		assert_eq!(
			options.documentation_keys,
			vec![
				"summary",
				"description",
				"tags",
				"deprecated",
				"operation_id",
				"external_docs",
				"extensions"
			]
		);
	}

	#[rstest]
	#[case::unknown(quote! { "/t", summery = "x" }, "unknown route option `summery`")]
	#[case::duplicate(quote! { "/t", summary = "a", summary = "b" }, "duplicate route option `summary`")]
	#[case::path_key(quote! { "/t", docs::summary = "a" }, "route option names must be plain identifiers")]
	#[case::literal_key(quote! { "/t", "summary" = "a" }, "the route path must be the first argument")]
	#[case::wrong_kind(quote! { "/t", tags = "Threads" }, "tags must be an array of string literals")]
	#[case::empty_tags(quote! { "/t", tags = [] }, "tags must not be empty")]
	#[case::missing_value(quote! { "/t", summary }, "route option `summary` requires a value")]
	#[case::list_expected(quote! { "/t", external_docs = "x" }, "route option `external_docs` takes a list")]
	#[case::missing_url(quote! { "/t", external_docs(description = "x") }, "external_docs requires `url")]
	#[case::extension_prefix(quote! { "/t", extensions("idempotent" = true) }, "must start with `x-`")]
	#[case::extension_guard(quote! { "/t", extensions("x-guard" = "a") }, "\"x-guard\" is reserved")]
	#[case::extension_duplicate(quote! { "/t", extensions("x-a" = 1, "x-a" = 2) }, "duplicate extension key \"x-a\"")]
	#[case::extension_value(quote! { "/t", extensions("x-a" =) }, "requires a value")]
	fn malformed_route_options_are_rejected(#[case] args: TokenStream, #[case] expected: &str) {
		// Act
		let error = parse_options(args)
			.err()
			.expect("route options are rejected");

		// Assert
		assert!(
			error.to_string().contains(expected),
			"`{error}` does not contain `{expected}`"
		);
	}

	#[rstest]
	#[case::plain(&[" Create a thread."], Some("Create a thread."))]
	#[case::paragraphs(
		&[" Create a thread.", "", " The caller owns it."],
		Some("Create a thread.\n\nThe caller owns it.")
	)]
	#[case::form_feed_cut(&[" Public.", " \\f", " Internal."], Some("Public."))]
	#[case::form_feed_character(&[" Public.", "\u{000C}", " Internal."], Some("Public."))]
	#[case::indented_code(&[" Example:", "", "     let x = 1;"], Some("Example:\n\n    let x = 1;"))]
	#[case::unicode_whitespace(&["  Summary", "\u{3000}Details"], Some(" Summary\nDetails"))]
	#[case::nbsp_whitespace(&[" Summary", "\u{00A0}Details"], Some("Summary\nDetails"))]
	#[case::blank(&["", " "], None)]
	#[case::none(&[], None)]
	fn doc_comment_description_follows_fastapi_rules(
		#[case] lines: &[&str],
		#[case] expected: Option<&str>,
	) {
		// Arrange
		let attrs = doc_attrs(lines);

		// Act
		let description = doc_comment_description(&attrs);

		// Assert
		assert_eq!(description.as_deref(), expected);
	}

	#[rstest]
	fn hidden_documented_route_emits_warning_marker() {
		// Arrange
		let options = parse_options(quote! { "/t", include_in_schema = false, summary = "Hidden" })
			.expect("route options parse");
		let fn_name: syn::Ident = syn::parse_quote!(hidden_handler);

		// Act
		let marker = emit_hidden_documentation_warning(&fn_name, &options).to_string();

		// Assert
		assert!(
			marker.contains("__hidden_documented_route_hidden_handler"),
			"{marker}"
		);
		assert!(marker.contains("deprecated"), "{marker}");
		assert!(marker.contains("`summary`"), "{marker}");
	}

	#[rstest]
	#[case::hidden_without_documentation(quote! { "/t", include_in_schema = false })]
	#[case::documented_and_published(quote! { "/t", include_in_schema = true, summary = "Shown" })]
	#[case::documented_by_default(quote! { "/t", summary = "Shown" })]
	fn warning_marker_is_empty_unless_documentation_is_hidden(#[case] args: TokenStream) {
		// Arrange
		let options = parse_options(args).expect("route options parse");
		let fn_name: syn::Ident = syn::parse_quote!(handler);

		// Act
		let marker = emit_hidden_documentation_warning(&fn_name, &options);

		// Assert
		assert!(marker.is_empty(), "{marker}");
	}

	#[rstest]
	fn generated_docs_use_const_builders() {
		// Arrange
		let input: ItemFn = syn::parse_quote! {
			/// Lists threads.
			async fn thread_list() -> String { String::new() }
		};

		// Act
		let generated = route_impl(
			"GET",
			quote! { "/threads/", tags = ["Threads"], extensions("x-a" = 1) },
			input,
		)
		.expect("route expands")
		.to_string();

		// Assert
		assert!(
			generated.contains(". with_description (\"Lists threads.\")"),
			"{generated}"
		);
		assert!(
			generated.contains(". with_tags (& [\"Threads\"])"),
			"{generated}"
		);
		assert!(
			generated.contains(". with_extensions (__reinhardt_route_extensions)"),
			"{generated}"
		);
		assert!(!generated.contains("with_summary"), "{generated}");
	}

	#[rstest]
	fn response_options_are_parsed() {
		// Arrange
		let args = quote! {
			"/messages/",
			status_code = 201,
			response = Vec<Message>,
			response_description = "Stored message",
			responses(
				(status = 404, description = "Thread not found"),
				(status = "4XX", description = "Client error", body = Problem,
				 content_type = "application/problem+json", example = { "title": "Bad" }),
				(status = "default", description = "Unexpected", examples(("empty", {}), ("full", [1, 2]))),
				(status = 201, headers(("Location", description = "URL of the message"), ("ETag"))),
			)
		};

		// Act
		let options = parse_options(args).expect("response options parse");

		// Assert
		assert_eq!(options.status_code, Some(201));
		let response = options.response.as_ref().expect("response type");
		assert_eq!(quote!(#response).to_string(), "Vec < Message >");
		assert_eq!(
			options.response_description.as_deref(),
			Some("Stored message")
		);
		let statuses = options
			.responses
			.iter()
			.map(|entry| entry.status.as_str())
			.collect::<Vec<_>>();
		assert_eq!(statuses, vec!["404", "4XX", "default", "201"]);
		assert_eq!(
			options.responses[1].content_type.as_deref(),
			Some("application/problem+json")
		);
		assert_eq!(
			options.responses[1]
				.example
				.as_ref()
				.map(ToString::to_string),
			Some("{ \"title\" : \"Bad\" }".to_string())
		);
		let examples = options.responses[2]
			.examples
			.iter()
			.map(|(name, value)| (name.as_str(), value.to_string()))
			.collect::<Vec<_>>();
		assert_eq!(
			examples,
			vec![
				("empty", "{ }".to_string()),
				("full", "[1 , 2]".to_string())
			]
		);
		assert_eq!(
			options.responses[3].headers,
			vec![
				(
					"Location".to_string(),
					Some("URL of the message".to_string())
				),
				("ETag".to_string(), None),
			]
		);
	}

	#[rstest]
	#[case::status_code_range(quote! { "/t", status_code = 600 }, "status_code must be an integer from 100 to 599")]
	#[case::status_code_kind(quote! { "/t", status_code = "201" }, "status_code must be an integer")]
	#[case::invalid_status(quote! { "/t", responses((status = "4xx", description = "x")) }, "status must be an integer from 100 to 599")]
	#[case::invalid_status_code(quote! { "/t", responses((status = 700, description = "x")) }, "status must be an integer from 100 to 599")]
	#[case::missing_status(quote! { "/t", responses((description = "x")) }, "requires `status = ...`")]
	#[case::duplicate_status(quote! { "/t", responses((status = 404, description = "a"), (status = 404, description = "b")) }, "duplicate response status \"404\"")]
	#[case::missing_description(quote! { "/t", responses((status = 404)) }, "requires `description = \"...\"`")]
	#[case::merged_description(quote! { "/t", responses((status = 200, description = "OK")) }, "declare its description with `response_description`")]
	#[case::merged_body(quote! { "/t", status_code = 201, responses((status = 201, body = Item)) }, "declare its body with `response`")]
	#[case::unknown_entry_key(quote! { "/t", responses((status = 404, descripton = "x")) }, "unknown responses entry key `descripton`")]
	#[case::duplicate_entry_key(quote! { "/t", responses((status = 404, description = "a", description = "b")) }, "duplicate responses entry key `description`")]
	#[case::example_and_examples(quote! { "/t", responses((status = 404, description = "a", example = 1, examples(("b", 2)))) }, "either `example` or `examples`")]
	#[case::duplicate_header(quote! { "/t", responses((status = 404, description = "a", headers(("X-A"), ("x-a")))) }, "duplicate header \"x-a\"")]
	#[case::empty_headers(quote! { "/t", responses((status = 404, description = "a", headers())) }, "headers must declare at least one header")]
	#[case::entry_not_parenthesized(quote! { "/t", responses(status = 404) }, "each responses entry is a parenthesized list")]
	#[case::empty_responses(quote! { "/t", responses() }, "responses must declare at least one entry")]
	#[case::response_without_type(quote! { "/t", response }, "route option `response` requires a type")]
	fn malformed_response_options_are_rejected(#[case] args: TokenStream, #[case] expected: &str) {
		// Act
		let error = parse_options(args)
			.err()
			.expect("response options are rejected");

		// Assert
		assert!(
			error.to_string().contains(expected),
			"`{error}` does not contain `{expected}`"
		);
	}

	#[rstest]
	fn header_entry_allows_trailing_comma_without_description() {
		// Act
		let options = parse_options(quote! {
			"/t",
			responses((status = 200, headers(("ETag",))))
		})
		.expect("trailing comma on header entry parses");

		// Assert
		assert_eq!(
			options.responses[0].headers,
			vec![("ETag".to_string(), None)]
		);
	}

	#[rstest]
	fn response_options_emit_required_schemas_and_static_arrays() {
		// Arrange
		let input: ItemFn = syn::parse_quote! {
			async fn message_create() -> String { String::new() }
		};

		// Act
		let generated = route_impl(
			"POST",
			quote! {
				"/messages/",
				status_code = 201,
				response = Message,
				responses((status = 429, description = "Slow down", headers(("Retry-After"))))
			},
			input,
		)
		.expect("route expands")
		.to_string();

		// Assert
		assert!(
			generated.contains(". with_status_code (201u16)"),
			"{generated}"
		);
		assert!(
			generated.contains("__reinhardt_endpoint_schema ! (@ required Message)"),
			"{generated}"
		);
		assert!(
			generated.contains("static __REINHARDT_RESPONSE_HEADERS_0"),
			"{generated}"
		);
		assert!(
			generated.contains(". with_responses (& __REINHARDT_RESPONSES)"),
			"{generated}"
		);
	}

	#[rstest]
	#[case::protected(quote! { "/t", auth = "protected", security = ["bearer_auth", "api_key"] })]
	#[case::optional(quote! { "/t", auth = "optional", security = ["bearer_auth"] })]
	fn security_is_accepted_with_required_or_optional_auth(#[case] args: TokenStream) {
		// Act
		let options = parse_options(args).expect("security option parses");

		// Assert
		assert!(options.security.is_some_and(|(names, _)| !names.is_empty()));
	}

	#[rstest]
	#[case::public(quote! { "/t", auth = "public", security = ["a"] }, "security cannot be declared with auth = \"public\"")]
	#[case::none(quote! { "/t", auth = "none", security = ["a"] }, "security requires auth = \"protected\" or auth = \"optional\"")]
	#[case::absent(quote! { "/t", security = ["a"] }, "security requires auth = \"protected\" or auth = \"optional\"")]
	#[case::empty(quote! { "/t", auth = "protected", security = [] }, "security must name at least one scheme")]
	#[case::duplicate(quote! { "/t", auth = "protected", security = ["a", "a"] }, "duplicate entry \"a\" in security")]
	fn security_rules_follow_auth(#[case] args: TokenStream, #[case] expected: &str) {
		// Act
		let error = parse_options(args)
			.err()
			.expect("security option is rejected");

		// Assert
		assert!(
			error.to_string().contains(expected),
			"`{error}` does not contain `{expected}`"
		);
	}
}
