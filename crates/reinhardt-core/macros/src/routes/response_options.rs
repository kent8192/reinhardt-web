//! Parser for the response route options of HTTP method macros.
//!
//! ```text
//! #[post(
//!     "/messages/",
//!     status_code = 201,
//!     response = Message,
//!     responses(
//!         (status = 404, description = "Thread not found"),
//!         (status = 429, description = "Message limit reached",
//!          headers(("Retry-After", description = "Seconds to wait"))),
//!         (status = 201, headers(("Location", description = "URL of the message"))),
//!     ),
//! )]
//! ```

use proc_macro2::{Span, TokenStream, TokenTree};
use syn::{
	Error, Expr, ExprLit, Ident, Lit, LitStr, Result, Token, Type,
	parse::{ParseStream, Parser},
	spanned::Spanned,
};

/// One entry of `responses(...)`.
#[derive(Clone)]
pub(in crate::routes) struct ResponseEntry {
	/// Normalized status key: `"404"`, `"4XX"`, or `"default"`.
	pub(in crate::routes) status: String,
	/// Span of the status value.
	pub(in crate::routes) status_span: Span,
	/// Response description and the span of its key.
	pub(in crate::routes) description: Option<(String, Span)>,
	/// Body type and the span of its key.
	pub(in crate::routes) body: Option<(Type, Span)>,
	/// Media type of the body.
	pub(in crate::routes) content_type: Option<String>,
	/// Response headers: name and description.
	pub(in crate::routes) headers: Vec<(String, Option<String>)>,
	/// `example = <json>` input.
	pub(in crate::routes) example: Option<TokenStream>,
	/// `examples(("name", <json>), ...)` input.
	pub(in crate::routes) examples: Vec<(String, TokenStream)>,
}

impl ResponseEntry {
	/// Whether the entry declares examples in either form.
	pub(in crate::routes) fn has_examples(&self) -> bool {
		self.example.is_some() || !self.examples.is_empty()
	}
}

const RESPONSE_ENTRY_KEYS: &[&str] = &[
	"status",
	"description",
	"body",
	"content_type",
	"headers",
	"example",
	"examples",
];

/// Parse `status_code = <integer>`.
pub(in crate::routes) fn parse_status_code(value: &Expr) -> Result<u16> {
	match value {
		Expr::Lit(ExprLit {
			lit: Lit::Int(literal),
			..
		}) => {
			let status = literal.base10_parse::<u16>().ok();
			match status {
				Some(status @ 100..=599) => Ok(status),
				_ => Err(Error::new_spanned(
					literal,
					"status_code must be an integer from 100 to 599",
				)),
			}
		}
		_ => Err(Error::new_spanned(
			value,
			"status_code must be an integer from 100 to 599",
		)),
	}
}

/// Parse the content of `responses(...)`.
pub(in crate::routes) fn parse_responses(content: TokenStream) -> Result<Vec<ResponseEntry>> {
	let entries = (|input: ParseStream<'_>| {
		let mut entries: Vec<ResponseEntry> = Vec::new();
		while !input.is_empty() {
			if !input.peek(syn::token::Paren) {
				return Err(input.error(
					"each responses entry is a parenthesized list, such as (status = 404, description = \"Not found\")",
				));
			}
			let entry;
			let parens = syn::parenthesized!(entry in input);
			let entry = parse_response_entry(&entry, parens.span.join())?;
			if entries.iter().any(|previous| previous.status == entry.status) {
				return Err(Error::new(
					entry.status_span,
					format!("duplicate response status \"{}\" in responses", entry.status),
				));
			}
			entries.push(entry);
			if !input.is_empty() {
				input.parse::<Token![,]>()?;
			}
		}
		Ok(entries)
	})
	.parse2(content.clone())?;
	if entries.is_empty() {
		return Err(Error::new(
			content.span(),
			"responses must declare at least one entry",
		));
	}
	Ok(entries)
}

fn parse_response_entry(input: ParseStream<'_>, entry_span: Span) -> Result<ResponseEntry> {
	let mut status = None;
	let mut entry = ResponseEntry {
		status: String::new(),
		status_span: entry_span,
		description: None,
		body: None,
		content_type: None,
		headers: Vec::new(),
		example: None,
		examples: Vec::new(),
	};
	let mut seen: Vec<String> = Vec::new();
	while !input.is_empty() {
		if !input.peek(Ident) {
			return Err(input.error("expected a responses entry key, such as `status = 404`"));
		}
		let key: Ident = input.parse()?;
		let name = key.to_string();
		if !RESPONSE_ENTRY_KEYS.contains(&name.as_str()) {
			return Err(Error::new(
				key.span(),
				format!(
					"unknown responses entry key `{name}`, expected one of {}",
					RESPONSE_ENTRY_KEYS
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
				format!("duplicate responses entry key `{name}`"),
			));
		}
		seen.push(name.clone());
		match name.as_str() {
			"headers" => {
				let content = parenthesized(&key, input)?;
				entry.headers = parse_headers.parse2(content)?;
			}
			"examples" => {
				let content = parenthesized(&key, input)?;
				entry.examples = parse_examples.parse2(content)?;
			}
			_ => {
				if !input.peek(Token![=]) {
					return Err(Error::new(
						key.span(),
						format!("responses entry key `{name}` requires a value: `{name} = ...`"),
					));
				}
				input.parse::<Token![=]>()?;
				match name.as_str() {
					"status" => {
						let value: Expr = input.parse()?;
						entry.status_span = value.span();
						status = Some(parse_status(&value)?);
					}
					"description" => {
						let value = non_empty_string(input, "description")?;
						entry.description = Some((value, key.span()));
					}
					"body" => entry.body = Some((input.parse()?, key.span())),
					"content_type" => {
						entry.content_type = Some(non_empty_string(input, "content_type")?);
					}
					"example" => entry.example = Some(json_tokens(input, key.span())?),
					_ => unreachable!("responses entry key `{name}` is listed"),
				}
			}
		}
		if !input.is_empty() {
			input.parse::<Token![,]>()?;
		}
	}
	let Some(status) = status else {
		return Err(Error::new(
			entry_span,
			"responses entry requires `status = ...`",
		));
	};
	entry.status = status;
	if entry.example.is_some() && !entry.examples.is_empty() {
		return Err(Error::new(
			entry.status_span,
			"a responses entry declares either `example` or `examples`, not both",
		));
	}
	Ok(entry)
}

/// Parse a response status: an integer, a `"1XX"`–`"5XX"` range, or
/// `"default"`.
fn parse_status(value: &Expr) -> Result<String> {
	const MESSAGE: &str = "status must be an integer from 100 to 599, a range from \"1XX\" to \"5XX\", or \"default\"";
	match value {
		Expr::Lit(ExprLit {
			lit: Lit::Int(_), ..
		}) => parse_status_code(value)
			.map(|status| status.to_string())
			.map_err(|_| Error::new_spanned(value, MESSAGE)),
		Expr::Lit(ExprLit {
			lit: Lit::Str(literal),
			..
		}) => {
			let status = literal.value();
			let valid =
				status == "default" || matches!(status.as_bytes(), [b'1'..=b'5', b'X', b'X']);
			if valid {
				Ok(status)
			} else {
				Err(Error::new_spanned(literal, MESSAGE))
			}
		}
		_ => Err(Error::new_spanned(value, MESSAGE)),
	}
}

/// Parse `headers(("Name", description = "..."), ...)`.
fn parse_headers(input: ParseStream<'_>) -> Result<Vec<(String, Option<String>)>> {
	let mut headers: Vec<(String, Option<String>)> = Vec::new();
	while !input.is_empty() {
		if !input.peek(syn::token::Paren) {
			return Err(input.error(
				"each header is a parenthesized list, such as (\"Retry-After\", description = \"Seconds to wait\")",
			));
		}
		let header;
		syn::parenthesized!(header in input);
		let name: LitStr = header.parse()?;
		if name.value().trim().is_empty() {
			return Err(Error::new_spanned(&name, "header name must not be empty"));
		}
		let mut description = None;
		if !header.is_empty() {
			header.parse::<Token![,]>()?;
			if !header.is_empty() {
				let key: Ident = header.parse()?;
				if key != "description" {
					return Err(Error::new(
						key.span(),
						format!("unknown header key `{key}`, expected `description`"),
					));
				}
				header.parse::<Token![=]>()?;
				description = Some(non_empty_string(&header, "header description")?);
				if !header.is_empty() {
					header.parse::<Token![,]>()?;
				}
				if !header.is_empty() {
					return Err(header.error("unexpected input after the header description"));
				}
			}
		}
		if headers
			.iter()
			.any(|(existing, _)| existing.eq_ignore_ascii_case(&name.value()))
		{
			return Err(Error::new_spanned(
				&name,
				format!("duplicate header \"{}\"", name.value()),
			));
		}
		headers.push((name.value(), description));
		if !input.is_empty() {
			input.parse::<Token![,]>()?;
		}
	}
	if headers.is_empty() {
		return Err(input.error("headers must declare at least one header"));
	}
	Ok(headers)
}

/// Parse `examples(("name", <json>), ...)`.
pub(in crate::routes) fn parse_examples(
	input: ParseStream<'_>,
) -> Result<Vec<(String, TokenStream)>> {
	let mut examples: Vec<(String, TokenStream)> = Vec::new();
	while !input.is_empty() {
		if !input.peek(syn::token::Paren) {
			return Err(
				input.error("each example is a parenthesized pair, such as (\"empty\", [])")
			);
		}
		let example;
		syn::parenthesized!(example in input);
		let name: LitStr = example.parse()?;
		if examples
			.iter()
			.any(|(existing, _)| *existing == name.value())
		{
			return Err(Error::new_spanned(
				&name,
				format!("duplicate example \"{}\"", name.value()),
			));
		}
		example.parse::<Token![,]>()?;
		let value = json_tokens(&example, name.span())?;
		if !example.is_empty() {
			example.parse::<Token![,]>()?;
		}
		if !example.is_empty() {
			return Err(example.error("unexpected input after the example value"));
		}
		examples.push((name.value(), value));
		if !input.is_empty() {
			input.parse::<Token![,]>()?;
		}
	}
	if examples.is_empty() {
		return Err(input.error("examples must declare at least one example"));
	}
	Ok(examples)
}

/// Collect `serde_json::json!` input up to the next comma outside any group.
pub(in crate::routes) fn json_tokens(
	input: ParseStream<'_>,
	key_span: Span,
) -> Result<TokenStream> {
	let mut value = TokenStream::new();
	while !input.is_empty() && !input.peek(Token![,]) {
		value.extend(std::iter::once(input.parse::<TokenTree>()?));
	}
	if value.is_empty() {
		return Err(Error::new(key_span, "expected a value"));
	}
	Ok(value)
}

fn parenthesized(key: &Ident, input: ParseStream<'_>) -> Result<TokenStream> {
	if !input.peek(syn::token::Paren) {
		return Err(Error::new(
			key.span(),
			format!("responses entry key `{key}` takes a list: `{key}(...)`"),
		));
	}
	let content;
	syn::parenthesized!(content in input);
	content.parse()
}

fn non_empty_string(input: ParseStream<'_>, label: &str) -> Result<String> {
	let value: Expr = input.parse()?;
	match &value {
		Expr::Lit(ExprLit {
			lit: Lit::Str(literal),
			..
		}) if !literal.value().trim().is_empty() => Ok(literal.value()),
		_ => Err(Error::new_spanned(
			value,
			format!("{label} must be a non-empty string literal"),
		)),
	}
}

/// Check `responses` against the success response options.
///
/// An entry whose status equals `status_code` (default `200`) merges into the
/// success response, so its description and body would conflict with
/// `response_description` and `response`. Every other entry needs a
/// description.
pub(in crate::routes) fn validate_responses(
	status_code: u16,
	entries: &[ResponseEntry],
) -> Result<()> {
	let success = status_code.to_string();
	for entry in entries {
		if entry.status == success {
			if let Some((_, span)) = &entry.description {
				return Err(Error::new(
					*span,
					format!(
						"the responses entry for status {success} merges into the success response; \
						 declare its description with `response_description`"
					),
				));
			}
			if let Some((_, span)) = &entry.body {
				return Err(Error::new(
					*span,
					format!(
						"the responses entry for status {success} merges into the success response; \
						 declare its body with `response`"
					),
				));
			}
		} else if entry.description.is_none() {
			return Err(Error::new(
				entry.status_span,
				format!(
					"the responses entry for status \"{}\" requires `description = \"...\"`",
					entry.status
				),
			));
		}
	}
	Ok(())
}
