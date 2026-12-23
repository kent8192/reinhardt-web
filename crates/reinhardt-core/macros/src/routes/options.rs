//! Parser for HTTP method macro arguments.
//!
//! The arguments are an optional path literal followed by route options:
//!
//! ```text
//! #[get("/threads/{id}", name = "thread-detail", deprecated, tags = ["Threads"])]
//! ```
//!
//! Each option is `key`, `key = value`, or `key(...)`. Values are parsed
//! according to their key, so an option value may be a type or `json!` input
//! as well as an expression. Malformed input is always an error: unknown keys,
//! duplicate keys, keys that are not plain identifiers, and values of the wrong
//! kind are reported at the offending token.

use super::{RouteOptions, parse_auth_protection};
use proc_macro2::{Span, TokenStream, TokenTree};
use std::collections::HashSet;
use syn::{
	Error, Expr, ExprArray, ExprLit, Ident, Lit, LitBool, LitStr, Result, Token,
	parse::{Parse, ParseStream, Parser},
	spanned::Spanned,
};

/// Every route option key, in the order listed by error messages.
const ROUTE_OPTION_KEYS: &[&str] = &[
	"name",
	"use_inject",
	"pre_validate",
	"auth",
	"guard",
	"summary",
	"description",
	"tags",
	"deprecated",
	"operation_id",
	"include_in_schema",
	"external_docs",
	"extensions",
	"status_code",
	"response",
	"response_description",
	"responses",
	"security",
];

/// Route option keys that document the operation.
///
/// Declaring any of them together with `include_in_schema = false` emits a
/// warning, because the documentation is never published.
pub(super) const DOCUMENTATION_KEYS: &[&str] = &[
	"summary",
	"description",
	"tags",
	"deprecated",
	"operation_id",
	"external_docs",
	"extensions",
	"status_code",
	"response",
	"response_description",
	"responses",
	"security",
];

/// Parsed arguments of an HTTP method macro.
#[derive(Default)]
pub(super) struct RouteArgs {
	/// Route path and the span of its literal.
	pub(super) path: Option<(String, Span)>,
	/// Route options.
	pub(super) options: RouteOptions,
}

/// The external documentation declared by `external_docs(...)`.
#[derive(Clone)]
pub(super) struct ExternalDocsOption {
	pub(super) url: String,
	pub(super) description: Option<String>,
}

/// One `x-*` entry declared by `extensions(...)`.
#[derive(Clone)]
pub(super) struct ExtensionOption {
	/// Extension key, starting with `x-`.
	pub(super) key: String,
	/// `serde_json::json!` input for the value.
	pub(super) value: TokenStream,
}

impl Parse for RouteArgs {
	fn parse(input: ParseStream<'_>) -> Result<Self> {
		let mut args = RouteArgs::default();
		if input.peek(LitStr) {
			let literal: LitStr = input.parse()?;
			args.path = Some((literal.value(), literal.span()));
			if !input.is_empty() {
				input.parse::<Token![,]>()?;
			}
		}

		let mut seen = HashSet::new();
		while !input.is_empty() {
			let key = parse_option_key(input)?;
			let key_name = key.to_string();
			if !ROUTE_OPTION_KEYS.contains(&key_name.as_str()) {
				return Err(Error::new(
					key.span(),
					format!(
						"unknown route option `{key_name}`, expected one of {}",
						ROUTE_OPTION_KEYS
							.iter()
							.map(|key| format!("`{key}`"))
							.collect::<Vec<_>>()
							.join(", ")
					),
				));
			}
			if !seen.insert(key_name.clone()) {
				return Err(Error::new(
					key.span(),
					format!("duplicate route option `{key_name}`"),
				));
			}
			if DOCUMENTATION_KEYS.contains(&key_name.as_str()) {
				args.options.documentation_keys.push(key_name.clone());
			}
			parse_option_value(&mut args.options, &key, input)?;
			if !input.is_empty() {
				input.parse::<Token![,]>()?;
			}
		}
		validate_security(&args.options)?;
		super::response_options::validate_responses(
			args.options.status_code.unwrap_or(200),
			&args.options.responses,
		)?;
		Ok(args)
	}
}

/// Check that `security` is declared only where authentication is required
/// or optional.
///
/// `auth` decides whether authentication is required at all; `security` only
/// narrows which declared schemes apply.
fn validate_security(options: &RouteOptions) -> Result<()> {
	let Some((_, span)) = &options.security else {
		return Ok(());
	};
	match options.auth {
		Some(super::AuthProtectionKind::Protected | super::AuthProtectionKind::Optional) => Ok(()),
		Some(super::AuthProtectionKind::Public) => Err(Error::new(
			*span,
			"security cannot be declared with auth = \"public\"; a public operation requires no scheme",
		)),
		Some(super::AuthProtectionKind::None) | None => Err(Error::new(
			*span,
			"security requires auth = \"protected\" or auth = \"optional\"",
		)),
	}
}

/// Parse the key of one route option, which must be a plain identifier.
fn parse_option_key(input: ParseStream<'_>) -> Result<Ident> {
	if input.peek(LitStr) {
		return Err(input.error(
			"the route path must be the first argument; route options are written as `key = value`",
		));
	}
	if !input.peek(Ident) {
		return Err(input.error("expected a route option name, such as `name = \"...\"`"));
	}
	let key: Ident = input.parse()?;
	if input.peek(Token![::]) || input.peek(Token![.]) {
		return Err(Error::new(
			key.span(),
			"route option names must be plain identifiers",
		));
	}
	Ok(key)
}

/// Parse the value of the route option `key` into `options`.
fn parse_option_value(
	options: &mut RouteOptions,
	key: &Ident,
	input: ParseStream<'_>,
) -> Result<()> {
	let key_name = key.to_string();
	match key_name.as_str() {
		"deprecated" => {
			options.deprecated = if input.peek(Token![=]) {
				input.parse::<Token![=]>()?;
				bool_value(&key_name, &input.parse()?)?.value
			} else {
				true
			};
		}
		"external_docs" => {
			let content = parenthesized_value(&key_name, key, input)?;
			options.external_docs = Some(parse_external_docs(key, &content)?);
		}
		"extensions" => {
			let content = parenthesized_value(&key_name, key, input)?;
			options.extensions = parse_extensions(&content)?;
		}
		"responses" => {
			let content = parenthesized_value(&key_name, key, input)?;
			options.responses = super::response_options::parse_responses(content)?;
		}
		"response" => {
			if !input.peek(Token![=]) {
				return Err(Error::new(
					key.span(),
					"route option `response` requires a type: `response = Type`",
				));
			}
			input.parse::<Token![=]>()?;
			options.response = Some(input.parse()?);
		}
		_ => {
			if !input.peek(Token![=]) {
				return Err(Error::new(
					key.span(),
					format!("route option `{key_name}` requires a value: `{key_name} = ...`"),
				));
			}
			input.parse::<Token![=]>()?;
			let value: Expr = input.parse()?;
			assign_expression_value(options, &key_name, &value)?;
		}
	}
	Ok(())
}

/// Store a `key = value` option whose value is an expression.
fn assign_expression_value(options: &mut RouteOptions, key: &str, value: &Expr) -> Result<()> {
	match key {
		"use_inject" => options.use_inject = bool_value(key, value)?.value,
		"pre_validate" => options.pre_validate = bool_value(key, value)?.value,
		"include_in_schema" => options.include_in_schema = Some(bool_value(key, value)?),
		"name" => options.name = Some(string_value(key, value)?.value()),
		"auth" => options.auth = Some(parse_auth_protection(&string_value(key, value)?)?),
		"guard" => options.guard = Some(string_value(key, value)?.value()),
		"summary" => options.summary = Some(non_empty_string_value(key, value)?),
		"description" => options.description = Some(string_value(key, value)?.value()),
		"operation_id" => options.operation_id = Some(non_empty_string_value(key, value)?),
		"tags" => options.tags = Some(string_array_value(key, value)?),
		"security" => {
			if matches!(value, Expr::Array(ExprArray { elems, .. }) if elems.is_empty()) {
				return Err(Error::new_spanned(
					value,
					"security must name at least one scheme; use auth = \"public\" to document an operation without authentication",
				));
			}
			options.security = Some((string_array_value(key, value)?, value.span()));
		}
		"status_code" => {
			options.status_code = Some(super::response_options::parse_status_code(value)?);
		}
		"response_description" => {
			options.response_description = Some(non_empty_string_value(key, value)?);
		}
		_ => unreachable!("route option `{key}` is listed in ROUTE_OPTION_KEYS"),
	}
	Ok(())
}

/// Parse the parenthesized content of a `key(...)` option.
fn parenthesized_value(key_name: &str, key: &Ident, input: ParseStream<'_>) -> Result<TokenStream> {
	if !input.peek(syn::token::Paren) {
		return Err(Error::new(
			key.span(),
			format!("route option `{key_name}` takes a list: `{key_name}(...)`"),
		));
	}
	let content;
	syn::parenthesized!(content in input);
	content.parse()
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

fn string_value(key: &str, value: &Expr) -> Result<LitStr> {
	match value {
		Expr::Lit(ExprLit {
			lit: Lit::Str(literal),
			..
		}) => Ok(literal.clone()),
		_ => Err(Error::new_spanned(
			value,
			format!("{key} must be a string literal"),
		)),
	}
}

fn non_empty_string_value(key: &str, value: &Expr) -> Result<String> {
	let literal = string_value(key, value)?;
	if literal.value().trim().is_empty() {
		return Err(Error::new_spanned(
			literal,
			format!("{key} must not be empty"),
		));
	}
	Ok(literal.value())
}

fn string_array_value(key: &str, value: &Expr) -> Result<Vec<String>> {
	let Expr::Array(ExprArray { elems, .. }) = value else {
		return Err(Error::new_spanned(
			value,
			format!("{key} must be an array of string literals, such as {key} = [\"Threads\"]"),
		));
	};
	if elems.is_empty() {
		return Err(Error::new_spanned(
			value,
			format!("{key} must not be empty"),
		));
	}
	let mut values = Vec::with_capacity(elems.len());
	for element in elems {
		let value = non_empty_string_value(key, element)?;
		if values.contains(&value) {
			return Err(Error::new_spanned(
				element,
				format!("duplicate entry \"{value}\" in {key}"),
			));
		}
		values.push(value);
	}
	Ok(values)
}

/// Parse `external_docs(url = "...", description = "...")`.
fn parse_external_docs(key: &Ident, content: &TokenStream) -> Result<ExternalDocsOption> {
	let entries = syn::punctuated::Punctuated::<syn::MetaNameValue, Token![,]>::parse_terminated
		.parse2(content.clone())?;
	let mut url = None;
	let mut description = None;
	for entry in entries {
		let Some(name) = entry.path.get_ident().map(ToString::to_string) else {
			return Err(Error::new_spanned(
				&entry.path,
				"external_docs keys must be plain identifiers",
			));
		};
		let slot = match name.as_str() {
			"url" => &mut url,
			"description" => &mut description,
			_ => {
				return Err(Error::new_spanned(
					&entry.path,
					format!("unknown external_docs key `{name}`, expected `url` or `description`"),
				));
			}
		};
		if slot.is_some() {
			return Err(Error::new_spanned(
				&entry.path,
				format!("duplicate external_docs key `{name}`"),
			));
		}
		let key_label = format!("external_docs {name}");
		*slot = Some(non_empty_string_value(&key_label, &entry.value)?);
	}
	let Some(url) = url else {
		return Err(Error::new(
			key.span(),
			"external_docs requires `url = \"...\"`",
		));
	};
	Ok(ExternalDocsOption { url, description })
}

/// Parse `extensions("x-key" = <json! input>, ...)`.
///
/// Each value runs up to the next comma outside any group, which is also how
/// `serde_json::json!` separates values.
fn parse_extensions(content: &TokenStream) -> Result<Vec<ExtensionOption>> {
	let mut extensions: Vec<ExtensionOption> = Vec::new();
	let mut tokens = content.clone().into_iter().peekable();
	while tokens.peek().is_some() {
		let key_token = tokens.next().expect("peeked token exists");
		let key = match syn::parse2::<LitStr>(TokenStream::from(key_token.clone())) {
			Ok(key) => key,
			Err(_) => {
				return Err(Error::new(
					key_token.span(),
					"extension keys must be string literals, such as \"x-idempotent\" = true",
				));
			}
		};
		let name = key.value();
		if !name.starts_with("x-") {
			return Err(Error::new(
				key.span(),
				format!("extension key \"{name}\" must start with `x-`"),
			));
		}
		if name == "x-guard" {
			return Err(Error::new(
				key.span(),
				"extension key \"x-guard\" is reserved; declare it with `guard = \"...\"`",
			));
		}
		if extensions.iter().any(|extension| extension.key == name) {
			return Err(Error::new(
				key.span(),
				format!("duplicate extension key \"{name}\""),
			));
		}
		match tokens.next() {
			Some(TokenTree::Punct(punct)) if punct.as_char() == '=' => {}
			other => {
				let span = other.map_or_else(|| key.span(), |token| token.span());
				return Err(Error::new(
					span,
					format!("expected `=` and a value after extension key \"{name}\""),
				));
			}
		}
		let mut value = TokenStream::new();
		while let Some(token) = tokens.peek() {
			if matches!(token, TokenTree::Punct(punct) if punct.as_char() == ',') {
				tokens.next();
				break;
			}
			value.extend(std::iter::once(tokens.next().expect("peeked token exists")));
		}
		if value.is_empty() {
			return Err(Error::new(
				key.span(),
				format!("extension key \"{name}\" requires a value"),
			));
		}
		extensions.push(ExtensionOption { key: name, value });
	}
	if extensions.is_empty() {
		return Err(Error::new(
			content.span(),
			"extensions must declare at least one \"x-...\" entry",
		));
	}
	Ok(extensions)
}
