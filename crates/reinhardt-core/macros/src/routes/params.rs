//! Operation parameters derived from handler extractors, and the
//! `#[param(...)]` attribute that documents single-valued ones.
//!
//! ```text
//! #[get("/threads/{id}/")]
//! pub async fn show(
//!     #[param(description = "Thread id", example = "1f0c…")] Path(id): Path<Uuid>,
//!     #[param(description = "Correlation id")] rid: HeaderNamed<XRequestId, String>,
//!     Query(page): Query<Page>,
//! ) -> ViewResult<Response>
//! ```

use proc_macro2::TokenStream;
use quote::{ToTokens, quote};
use syn::{
	Attribute, Error, Expr, ExprLit, FnArg, GenericArgument, Ident, ItemFn, Lit, LitBool, Meta,
	PathArguments, Result, Token, Type,
	parse::{ParseStream, Parser},
	punctuated::Punctuated,
};

use super::response_options::{json_tokens, parse_examples};
use crate::injectable_common::is_inject_attr;

const PARAM_KEYS: &[&str] = &[
	"description",
	"example",
	"examples",
	"deprecated",
	"include_in_schema",
];

/// The values of one `#[param(...)]` attribute.
#[derive(Clone)]
pub(in crate::routes) struct ParamAttr {
	/// Tokens of the attribute, spanning placement errors.
	tokens: TokenStream,
	description: Option<String>,
	example: Option<TokenStream>,
	examples: Vec<(String, TokenStream)>,
	deprecated: bool,
	include_in_schema: Option<LitBool>,
}

/// Remove the `#[param]` attributes from the handler arguments.
///
/// Returns the parsed attribute of each argument, by argument position, so
/// that the rest of the macro sees a signature without them.
pub(in crate::routes) fn take_param_attrs(input: &mut ItemFn) -> Result<Vec<Option<ParamAttr>>> {
	let mut attrs = Vec::with_capacity(input.sig.inputs.len());
	for argument in &mut input.sig.inputs {
		let FnArg::Typed(pat_type) = argument else {
			if let FnArg::Receiver(receiver) = argument
				&& let Some(attr) = receiver.attrs.iter().find(|attr| is_param_attr(attr))
			{
				return Err(Error::new_spanned(
					attr,
					"#[param] documents an extractor argument",
				));
			}
			attrs.push(None);
			continue;
		};
		let mut parsed = None;
		let mut error = None;
		pat_type.attrs.retain(|attr| {
			if !is_param_attr(attr) {
				return true;
			}
			let result = if parsed.is_some() {
				Err(Error::new_spanned(attr, "duplicate #[param] attribute"))
			} else {
				parse_param_attr(attr).map(|value| parsed = Some(value))
			};
			if let Err(err) = result {
				error.get_or_insert(err);
			}
			false
		});
		if let Some(error) = error {
			return Err(error);
		}
		if let Some(param) = &parsed {
			validate_placement(
				param,
				&pat_type.ty,
				pat_type.attrs.iter().any(is_inject_attr),
			)?;
		}
		attrs.push(parsed);
	}
	Ok(attrs)
}

fn is_param_attr(attr: &Attribute) -> bool {
	attr.path().is_ident("param")
}

fn parse_param_attr(attr: &Attribute) -> Result<ParamAttr> {
	let Meta::List(list) = &attr.meta else {
		return Err(Error::new_spanned(
			attr,
			"expected #[param(...)], such as #[param(description = \"Thread id\")]",
		));
	};
	let mut param = ParamAttr {
		tokens: attr.to_token_stream(),
		description: None,
		example: None,
		examples: Vec::new(),
		deprecated: false,
		include_in_schema: None,
	};
	let mut seen: Vec<String> = Vec::new();
	(|input: ParseStream<'_>| {
		if input.is_empty() {
			return Err(input.error("#[param] requires at least one key"));
		}
		while !input.is_empty() {
			let key: Ident = input.parse().map_err(|err| {
				Error::new(err.span(), "expected a #[param] key, such as `description`")
			})?;
			let name = key.to_string();
			if !PARAM_KEYS.contains(&name.as_str()) {
				return Err(Error::new(
					key.span(),
					format!(
						"unknown #[param] key `{name}`, expected one of {}",
						PARAM_KEYS
							.iter()
							.map(|key| format!("`{key}`"))
							.collect::<Vec<_>>()
							.join(", ")
					),
				));
			}
			if seen.contains(&name) {
				return Err(Error::new(
					key.span(),
					format!("duplicate #[param] key `{name}`"),
				));
			}
			seen.push(name.clone());
			match name.as_str() {
				"deprecated" => {
					param.deprecated = if input.peek(Token![=]) {
						input.parse::<Token![=]>()?;
						bool_value(&name, &input.parse()?)?.value
					} else {
						true
					};
				}
				"examples" => {
					if !input.peek(syn::token::Paren) {
						return Err(Error::new(
							key.span(),
							"#[param] key `examples` takes a list: `examples((\"name\", value), ...)`",
						));
					}
					let content;
					syn::parenthesized!(content in input);
					param.examples = parse_examples(&content)?;
				}
				_ => {
					if !input.peek(Token![=]) {
						return Err(Error::new(
							key.span(),
							format!("#[param] key `{name}` requires a value: `{name} = ...`"),
						));
					}
					input.parse::<Token![=]>()?;
					match name.as_str() {
						"description" => param.description = Some(description_value(input)?),
						"example" => param.example = Some(json_tokens(input, key.span())?),
						"include_in_schema" => {
							param.include_in_schema = Some(bool_value(&name, &input.parse()?)?);
						}
						_ => unreachable!("#[param] key `{name}` is listed"),
					}
				}
			}
			if !input.is_empty() {
				input.parse::<Token![,]>()?;
			}
		}
		Ok(())
	})
	.parse2(list.tokens.clone())?;
	if param.example.is_some() && !param.examples.is_empty() {
		return Err(Error::new_spanned(
			&param.tokens,
			"#[param] declares either `example` or `examples`, not both",
		));
	}
	Ok(param)
}

fn bool_value(key: &str, value: &Expr) -> Result<LitBool> {
	match value {
		Expr::Lit(ExprLit {
			lit: Lit::Bool(literal),
			..
		}) => Ok(literal.clone()),
		_ => Err(Error::new_spanned(
			value,
			format!("{key} must be a boolean (true or false)"),
		)),
	}
}

fn description_value(input: ParseStream<'_>) -> Result<String> {
	let value: Expr = input.parse()?;
	match &value {
		Expr::Lit(ExprLit {
			lit: Lit::Str(literal),
			..
		}) if !literal.value().trim().is_empty() => Ok(literal.value()),
		_ => Err(Error::new_spanned(
			value,
			"description must be a non-empty string literal",
		)),
	}
}

/// Check that `#[param]` sits on a single-valued extractor.
fn validate_placement(param: &ParamAttr, ty: &Type, injected: bool) -> Result<()> {
	const SINGLE_VALUED: &str =
		"#[param] documents a `Path<T>`, `HeaderNamed<N, T>`, or `CookieNamed<N, T>` argument";
	if injected {
		return Err(Error::new_spanned(&param.tokens, SINGLE_VALUED));
	}
	let Some((extractor, source)) = classify(ty) else {
		let name = extractor_name(ty);
		return Err(match name.as_deref() {
			Some(name @ ("Header" | "Cookie")) => Error::new_spanned(
				&param.tokens,
				format!(
					"#[param] cannot describe `{name}<T>`: its wire name is not part of the handler \
					 signature, so it is not documented; use `{name}Named<N, T>` instead"
				),
			),
			_ => Error::new_spanned(&param.tokens, SINGLE_VALUED),
		});
	};
	match source {
		ParameterSource::PathValue(_) => {
			if param
				.include_in_schema
				.as_ref()
				.is_some_and(|include| !include.value)
			{
				return Err(Error::new_spanned(
					param.include_in_schema.as_ref(),
					"a path parameter cannot be left out of the document: the path template names it",
				));
			}
			Ok(())
		}
		ParameterSource::Named { .. } => Ok(()),
		ParameterSource::PathTuple(_) => Err(Error::new_spanned(
			&param.tokens,
			"#[param] cannot describe `Path<(..)>`, which reads several path parameters; \
			 read them with `PathStruct<T>` and document each field with `#[derive(Schema)]` \
			 field attributes instead",
		)),
		ParameterSource::Fields { .. } => Err(Error::new_spanned(
			&param.tokens,
			format!(
				"#[param] cannot describe `{extractor}`, which reads several parameters; \
				 document each field with `#[derive(Schema)]` field attributes on its type instead"
			),
		)),
	}
}

/// The parameters one extractor argument reads.
enum ParameterSource {
	/// Scalar `Path<T>`.
	PathValue(Type),
	/// Tuple `Path<(A, B)>`.
	PathTuple(Vec<Type>),
	/// `Query<T>`, `PathStruct<T>`, `HeaderStruct<T>`, or `CookieStruct<T>`.
	Fields { location: Location, ty: Type },
	/// `HeaderNamed<N, T>` or `CookieNamed<N, T>`.
	Named {
		location: Location,
		marker: Box<Type>,
		value: Box<Type>,
		required: bool,
	},
}

#[derive(Clone, Copy)]
enum Location {
	Path,
	Query,
	Header,
	Cookie,
}

impl Location {
	fn tokens(self, endpoint: &TokenStream) -> TokenStream {
		match self {
			Self::Path => quote! { #endpoint::ParameterLocation::Path },
			Self::Query => quote! { #endpoint::ParameterLocation::Query },
			Self::Header => quote! { #endpoint::ParameterLocation::Header },
			Self::Cookie => quote! { #endpoint::ParameterLocation::Cookie },
		}
	}
}

/// Last path segment name of a type, such as `Query` for `params::Query<T>`.
fn extractor_name(ty: &Type) -> Option<String> {
	let Type::Path(type_path) = ty else {
		return None;
	};
	type_path
		.path
		.segments
		.last()
		.map(|segment| segment.ident.to_string())
}

fn type_arguments(ty: &Type) -> Vec<&Type> {
	let Type::Path(type_path) = ty else {
		return Vec::new();
	};
	let Some(segment) = type_path.path.segments.last() else {
		return Vec::new();
	};
	let PathArguments::AngleBracketed(args) = &segment.arguments else {
		return Vec::new();
	};
	args.args
		.iter()
		.filter_map(|argument| match argument {
			GenericArgument::Type(ty) => Some(ty),
			_ => None,
		})
		.collect()
}

/// Classify an extractor type, returning its display name and parameters.
///
/// `Validated<T>` delegates extraction to `T` and is looked through.
fn classify(ty: &Type) -> Option<(String, ParameterSource)> {
	let name = extractor_name(ty)?;
	let arguments = type_arguments(ty);
	let source = match (name.as_str(), arguments.as_slice()) {
		("Validated", [inner]) => return classify(inner),
		("Path", [Type::Tuple(tuple)]) => {
			ParameterSource::PathTuple(tuple.elems.iter().cloned().collect())
		}
		("Path", [inner]) => ParameterSource::PathValue((*inner).clone()),
		("PathStruct", [inner]) => fields(Location::Path, inner),
		("Query", [inner]) => fields(Location::Query, inner),
		("HeaderStruct", [inner]) => fields(Location::Header, inner),
		("CookieStruct", [inner]) => fields(Location::Cookie, inner),
		("HeaderNamed", [marker, value]) => named(Location::Header, marker, value),
		("CookieNamed", [marker, value]) => named(Location::Cookie, marker, value),
		_ => return None,
	};
	let display = match &source {
		ParameterSource::PathTuple(_) => "Path<(..)>".to_string(),
		_ => format!("{name}<T>"),
	};
	Some((display, source))
}

fn fields(location: Location, ty: &Type) -> ParameterSource {
	ParameterSource::Fields {
		location,
		ty: ty.clone(),
	}
}

fn named(location: Location, marker: &Type, value: &Type) -> ParameterSource {
	let (value, required) = match (
		extractor_name(value).as_deref(),
		type_arguments(value).as_slice(),
	) {
		(Some("Option"), [inner]) => ((*inner).clone(), false),
		_ => (value.clone(), true),
	};
	ParameterSource::Named {
		location,
		marker: Box::new(marker.clone()),
		value: Box::new(value),
		required,
	}
}

/// Add the operation parameters of the handler to the `EndpointDocs` builder.
///
/// Schemas expand through `__reinhardt_endpoint_schema!`, so a type without
/// `ToSchema` is reported when the document is generated instead of failing
/// compilation. Tuple schemas and examples are emitted as items next to the
/// `DOCS` static.
pub(in crate::routes) fn extend_with_parameters(
	builder: &mut TokenStream,
	items: &mut TokenStream,
	inputs: &Punctuated<FnArg, Token![,]>,
	param_attrs: &[Option<ParamAttr>],
	endpoint: &TokenStream,
) {
	let schema_root = crate::crate_paths::get_endpoint_schema_macro_root();
	let params_crate = crate::crate_paths::get_reinhardt_params_crate();
	let schema = |ty: &Type| quote! { #schema_root::__reinhardt_endpoint_schema!(#ty) };
	let serde_json = quote! { #endpoint::__private::serde_json };

	let mut parameters = Vec::new();
	for (index, argument) in inputs.iter().enumerate() {
		let FnArg::Typed(pat_type) = argument else {
			continue;
		};
		if pat_type.attrs.iter().any(is_inject_attr) {
			continue;
		}
		let Some((_, source)) = classify(&pat_type.ty) else {
			continue;
		};
		let mut parameter = match source {
			ParameterSource::PathValue(ty) => {
				let schema = schema(&ty);
				quote! { #endpoint::ParameterDocs::path(#schema) }
			}
			ParameterSource::PathTuple(types) => {
				let ident = quote::format_ident!("__REINHARDT_PATH_SCHEMAS_{}", index);
				let count = types.len();
				let schemas = types.iter().map(schema);
				items.extend(quote! {
					static #ident: [#endpoint::TypeSchema; #count] = [#(#schemas),*];
				});
				quote! { #endpoint::ParameterDocs::path_tuple(&#ident) }
			}
			ParameterSource::Fields { location, ty } => {
				let location = location.tokens(endpoint);
				let schema = schema(&ty);
				quote! { #endpoint::ParameterDocs::fields(#location, #schema) }
			}
			ParameterSource::Named {
				location,
				marker,
				value,
				required,
			} => {
				let name_trait = match location {
					Location::Cookie => quote! { #params_crate::CookieName },
					_ => quote! { #params_crate::HeaderName },
				};
				let location = location.tokens(endpoint);
				let schema = schema(&value);
				let optional = (!required).then(|| quote! { .optional() });
				quote! {
					#endpoint::ParameterDocs::named(
						#location,
						<#marker as #name_trait>::NAME,
						#schema,
					) #optional
				}
			}
		};
		if let Some(Some(param)) = param_attrs.get(index) {
			if let Some(description) = &param.description {
				parameter.extend(quote! { .with_description(#description) });
			}
			if param.deprecated {
				parameter.extend(quote! { .with_deprecated(true) });
			}
			if let Some(include) = &param.include_in_schema {
				let include = include.value;
				parameter.extend(quote! { .with_include_in_schema(#include) });
			}
			if param.example.is_some() || !param.examples.is_empty() {
				let ident = quote::format_ident!("__reinhardt_parameter_examples_{}", index);
				let values: Vec<TokenStream> = match &param.example {
					Some(value) => {
						vec![quote! { (::core::option::Option::None, #serde_json::json!(#value)) }]
					}
					None => param
						.examples
						.iter()
						.map(|(name, value)| {
							quote! { (::core::option::Option::Some(#name), #serde_json::json!(#value)) }
						})
						.collect(),
				};
				items.extend(quote! {
					fn #ident() -> ::std::vec::Vec<(
						::core::option::Option<&'static str>,
						#serde_json::Value,
					)> {
						::std::vec![#(#values),*]
					}
				});
				parameter.extend(quote! { .with_examples(#ident) });
			}
		}
		parameters.push(parameter);
	}
	if parameters.is_empty() {
		return;
	}
	let count = parameters.len();
	items.extend(quote! {
		static __REINHARDT_PARAMETERS: [#endpoint::ParameterDocs; #count] = [#(#parameters),*];
	});
	builder.extend(quote! { .with_parameters(&__REINHARDT_PARAMETERS) });
}

#[cfg(test)]
mod tests {
	use super::*;
	use rstest::rstest;

	fn take(input: TokenStream) -> Result<(ItemFn, Vec<Option<ParamAttr>>)> {
		let mut function: ItemFn = syn::parse2(input).expect("handler parses");
		let attrs = take_param_attrs(&mut function)?;
		Ok((function, attrs))
	}

	fn expand(args: TokenStream, input: TokenStream) -> String {
		super::super::route_impl("GET", args, syn::parse2(input).expect("handler parses"))
			.expect("route expands")
			.to_string()
	}

	#[rstest]
	#[case::path(quote! { Path(id): Path<u64> })]
	#[case::validated_path(quote! { Validated(id): Validated<Path<u64>> })]
	#[case::header_named(quote! { rid: HeaderNamed<XRequestId, String> })]
	#[case::cookie_named(quote! { sid: CookieNamed<SessionId, Option<String>> })]
	fn param_is_accepted_on_single_valued_extractors(#[case] argument: TokenStream) {
		// Arrange
		let input = quote! {
			async fn show(#[param(description = "Value", example = 1, deprecated)] #argument) {}
		};

		// Act
		let (function, attrs) = take(input).expect("#[param] is accepted");

		// Assert
		let FnArg::Typed(pat_type) = &function.sig.inputs[0] else {
			panic!("typed argument");
		};
		assert!(pat_type.attrs.is_empty(), "#[param] is removed");
		let param = attrs[0].as_ref().expect("attribute is parsed");
		assert_eq!(param.description.as_deref(), Some("Value"));
		assert!(param.deprecated);
		assert!(param.example.is_some());
	}

	#[rstest]
	#[case::query(quote! { Query(page): Query<Page> }, "cannot describe `Query<T>`, which reads several parameters")]
	#[case::path_struct(quote! { PathStruct(p): PathStruct<P> }, "cannot describe `PathStruct<T>`")]
	#[case::header_struct(quote! { HeaderStruct(h): HeaderStruct<H> }, "cannot describe `HeaderStruct<T>`")]
	#[case::cookie_struct(quote! { CookieStruct(c): CookieStruct<C> }, "cannot describe `CookieStruct<T>`")]
	#[case::path_tuple(quote! { Path((a, b)): Path<(u64, u64)> }, "cannot describe `Path<(..)>`, which reads several path parameters")]
	#[case::header(quote! { h: Header<String> }, "use `HeaderNamed<N, T>` instead")]
	#[case::cookie(quote! { c: Cookie<String> }, "use `CookieNamed<N, T>` instead")]
	#[case::json(quote! { Json(body): Json<Body> }, "#[param] documents a `Path<T>`")]
	fn param_is_rejected_elsewhere(#[case] argument: TokenStream, #[case] expected: &str) {
		// Arrange
		let input = quote! { async fn show(#[param(description = "Value")] #argument) {} };

		// Act
		let error = take(input).err().expect("#[param] is rejected");

		// Assert
		assert!(
			error.to_string().contains(expected),
			"`{error}` does not contain `{expected}`"
		);
	}

	#[rstest]
	#[case::unknown(quote! { #[param(alias = "x")] }, "unknown #[param] key `alias`")]
	#[case::duplicate_key(quote! { #[param(description = "a", description = "b")] }, "duplicate #[param] key `description`")]
	#[case::duplicate_attr(quote! { #[param(deprecated)] #[param(deprecated)] }, "duplicate #[param] attribute")]
	#[case::wrong_kind(quote! { #[param(deprecated = "yes")] }, "deprecated must be a boolean")]
	#[case::empty_description(quote! { #[param(description = "")] }, "description must be a non-empty string literal")]
	#[case::empty(quote! { #[param()] }, "#[param] requires at least one key")]
	#[case::bare(quote! { #[param] }, "expected #[param(...)]")]
	#[case::both_examples(quote! { #[param(example = 1, examples(("a", 2)))] }, "either `example` or `examples`")]
	#[case::hidden_path(quote! { #[param(include_in_schema = false)] }, "a path parameter cannot be left out")]
	fn invalid_param_attributes_are_rejected(#[case] attrs: TokenStream, #[case] expected: &str) {
		// Arrange
		let input = quote! { async fn show(#attrs Path(id): Path<u64>) {} };

		// Act
		let error = take(input).err().expect("#[param] is rejected");

		// Assert
		assert!(
			error.to_string().contains(expected),
			"`{error}` does not contain `{expected}`"
		);
	}

	#[rstest]
	fn extractors_expand_to_parameter_docs() {
		// Act
		let generated = expand(
			quote! { "/threads/{id}/" },
			quote! {
				async fn show(
					#[param(description = "Thread id", examples(("first", 1)))] Path(id): Path<u64>,
					#[param(include_in_schema = false)] rid: HeaderNamed<XRequestId, Option<String>>,
					sid: CookieNamed<SessionId, String>,
					Query(page): Query<Page>,
					#[inject] service: Service,
				) -> String { String::new() }
			},
		);

		// Assert
		assert!(!generated.contains("# [param"), "{generated}");
		for expected in [
			"ParameterDocs :: path (",
			". with_description (\"Thread id\")",
			". with_examples (__reinhardt_parameter_examples_0)",
			"ParameterLocation :: Header , < XRequestId as",
			"HeaderName > :: NAME",
			". optional ()",
			". with_include_in_schema (false)",
			"CookieName > :: NAME",
			"ParameterDocs :: fields (",
			"ParameterLocation :: Query",
			"static __REINHARDT_PARAMETERS : [",
			"; 4usize]",
			". with_parameters (& __REINHARDT_PARAMETERS)",
		] {
			assert!(
				generated.contains(expected),
				"missing `{expected}` in {generated}"
			);
		}
	}

	#[rstest]
	fn tuple_path_schemas_are_emitted_as_a_static() {
		// Act
		let generated = expand(
			quote! { "/orgs/{org}/threads/{id}/" },
			quote! { async fn show(Path((org, id)): Path<(String, u64)>) -> String { String::new() } },
		);

		// Assert
		assert!(
			generated.contains("static __REINHARDT_PATH_SCHEMAS_0 : ["),
			"{generated}"
		);
		assert!(
			generated.contains("ParameterDocs :: path_tuple (& __REINHARDT_PATH_SCHEMAS_0)"),
			"{generated}"
		);
	}

	#[rstest]
	fn handler_without_extractors_has_no_parameters() {
		// Act
		let generated = expand(
			quote! { "/threads/" },
			quote! { async fn list() -> String { String::new() } },
		);

		// Assert
		assert!(!generated.contains("with_parameters"), "{generated}");
	}
}
