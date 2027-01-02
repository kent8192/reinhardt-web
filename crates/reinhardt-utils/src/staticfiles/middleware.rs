//! Static files middleware for serving WASM builds and static assets.
//!
//! This middleware intercepts requests and serves static files from a configured directory.
//! It supports SPA (Single Page Application) mode for WASM frontend applications.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use http::header::{HeaderMap, HeaderName, HeaderValue};
use reinhardt_core::exception::Result;
use reinhardt_http::{Handler, Middleware};
use reinhardt_http::{Request, Response};

use super::caching::{CacheControlConfig, CachePolicy};
use super::handler::{StaticError, StaticFileHandler};
use super::template_integration::TemplateStaticConfig;

/// Detected WASM entry point for auto-injection.
#[derive(Debug, Clone)]
struct WasmEntry {
	/// JS entry file relative to root_dir (e.g., "my_app.js")
	js_file: String,
	/// WASM binary file relative to root_dir (e.g., "my_app_bg.wasm")
	wasm_file: String,
}

/// Configuration for the static files middleware.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct StaticFilesConfig {
	/// Root directory for static files
	pub root_dir: PathBuf,
	/// URL path prefix (e.g., "/static/")
	pub url_prefix: String,
	/// Enable SPA mode - fallback to index.html for 404s
	pub spa_mode: bool,
	/// Index files to serve for directories
	pub index_files: Vec<String>,
	/// Explicit path to the SPA fallback index file.
	///
	/// Can be outside `root_dir` (e.g., project root). When set,
	/// takes priority over `index_files` for SPA fallback.
	pub index_file: Option<PathBuf>,
	/// File extensions to serve (empty = all)
	pub allowed_extensions: Vec<String>,
	/// Path prefixes to exclude from SPA fallback (e.g., ["/api/", "/docs"]).
	/// Matching is path-segment aware, so `/docs` matches `/docs` and
	/// `/docs/guide` but not `/docs-old`.
	pub excluded_prefixes: Vec<String>,
	/// Exact request paths to exclude from SPA fallback without excluding
	/// descendants (e.g., `["/docs", "/docs/openapi.json", "/redoc"]`).
	///
	/// Matching normalizes duplicate `/` separators, `.` segments, and an
	/// optional trailing `/`, so `/docs` matches `/docs` and `/docs/` while
	/// leaving client-side routes such as `/docs/guide` eligible for SPA
	/// fallback.
	pub excluded_exact_paths: Vec<String>,
	/// Path prefixes that bypass this middleware entirely.
	///
	/// Requests whose path starts with any of these prefixes are passed
	/// straight to the next handler — no file lookup in `root_dir`, no SPA
	/// fallback. This differs from `excluded_prefixes`, which only suppresses
	/// the SPA fallback but still attempts to serve files from `root_dir`.
	///
	/// Useful when stacking a project-static middleware in front of an
	/// application router that owns a nested mount such as `/static/admin/`:
	/// listing the nested mount here guarantees the inner route wins even if
	/// the outer `root_dir` accidentally contains a colliding file.
	///
	/// # Prefix format
	///
	/// Matching collapses duplicate `/` separators and ignores `.` path
	/// segments before comparing prefixes, so prefix shape is significant:
	///
	/// - **Always start with `/`** so the prefix is matched against an
	///   absolute path (the request URI path always begins with `/`).
	/// - **Usually end with `/`** to anchor on a path-segment boundary; for
	///   example, `/static/admin/` matches `/static/admin/foo.css` but not
	///   `/static/administrators`. Omit the trailing `/` only when you
	///   deliberately want segment-prefix matching.
	/// - **Never include an empty string** — it would silently bypass the
	///   middleware for every path. The [`StaticFilesConfig::passthrough_prefixes`]
	///   builder panics if asked to install an empty or relative prefix.
	pub passthrough_prefixes: Vec<String>,
	/// Cache control configuration for static file responses
	pub cache_config: CacheControlConfig,
	/// Enable automatic WASM script injection into SPA HTML responses
	pub auto_inject_wasm: bool,
	/// Explicit WASM entry point filename (e.g., "my_app.js") for fallback detection
	pub wasm_entry: Option<String>,
	/// Manifest mapping original filenames to hashed filenames
	pub wasm_manifest: Option<HashMap<String, String>>,
	/// Manifest aliases used to serve unhashed request paths from hashed files.
	pub manifest_aliases: HashMap<String, String>,
	/// Static URL resolver applied to `{{ static_url("...") }}` in SPA HTML responses.
	///
	/// This preserves source templates for production collection while allowing
	/// development SPA fallbacks to resolve framework-managed static assets.
	pub template_static_config: Option<TemplateStaticConfig>,
	/// Trusted HTML fragments appended to SPA HTML responses.
	///
	/// These fragments are not escaped. They are intended for framework-owned
	/// development scripts such as hot-reload clients, not user input.
	pub trusted_html_injections: Vec<String>,
	/// Response headers attached to every response this middleware serves.
	///
	/// The middleware answers file, directory index, and SPA fallback requests
	/// without calling the next handler, so router-level middleware never sees
	/// those responses. Use this map to attach security headers such as
	/// `Content-Security-Policy`, `X-Content-Type-Options`, `X-Frame-Options`,
	/// `Referrer-Policy`, or `Strict-Transport-Security` to the SPA shell and
	/// static assets. Requests forwarded to the next handler are left untouched.
	///
	/// Configured headers are applied last. A configured name replaces every
	/// value the middleware set for that name (for example `Cache-Control`);
	/// all other middleware headers such as `Content-Type` and `ETag` are kept.
	/// Do not configure framing headers such as `Content-Length`.
	///
	/// Empty by default.
	pub response_headers: HeaderMap,
}

impl Default for StaticFilesConfig {
	fn default() -> Self {
		Self {
			root_dir: PathBuf::from("dist"),
			url_prefix: "/".to_string(),
			spa_mode: true,
			index_files: vec!["index.html".to_string()],
			index_file: None,
			allowed_extensions: vec![],
			excluded_prefixes: vec!["/api/".to_string()],
			excluded_exact_paths: vec![],
			passthrough_prefixes: vec![],
			cache_config: CacheControlConfig::new(),
			auto_inject_wasm: true,
			wasm_entry: None,
			wasm_manifest: None,
			manifest_aliases: HashMap::new(),
			template_static_config: None,
			trusted_html_injections: Vec::new(),
			response_headers: HeaderMap::new(),
		}
	}
}

impl StaticFilesConfig {
	/// Create a new configuration with the given root directory.
	pub fn new(root_dir: impl Into<PathBuf>) -> Self {
		Self {
			root_dir: root_dir.into(),
			..Default::default()
		}
	}

	/// Set the URL prefix for static files.
	pub fn url_prefix(mut self, prefix: impl Into<String>) -> Self {
		self.url_prefix = prefix.into();
		self
	}

	/// Enable or disable SPA mode.
	pub fn spa_mode(mut self, enabled: bool) -> Self {
		self.spa_mode = enabled;
		self
	}

	/// Set custom index files.
	pub fn index_files(mut self, files: Vec<String>) -> Self {
		self.index_files = files;
		self
	}

	/// Set a specific index file path for SPA fallback.
	///
	/// This path can be outside `root_dir` (e.g., project root).
	/// When set, this takes priority over `index_files` for SPA fallback.
	pub fn index_file(mut self, path: impl Into<PathBuf>) -> Self {
		self.index_file = Some(path.into());
		self
	}

	/// Set allowed file extensions.
	pub fn allowed_extensions(mut self, extensions: Vec<String>) -> Self {
		self.allowed_extensions = extensions;
		self
	}

	/// Set path prefixes to exclude from SPA fallback.
	pub fn excluded_prefixes(mut self, prefixes: Vec<String>) -> Self {
		self.excluded_prefixes = prefixes;
		self
	}

	/// Set exact request paths to exclude from SPA fallback without excluding descendants.
	pub fn excluded_exact_paths(mut self, paths: Vec<String>) -> Self {
		self.excluded_exact_paths = paths;
		self
	}

	/// Set path prefixes that bypass this middleware entirely.
	///
	/// Requests whose path starts with any of these prefixes are forwarded
	/// to the next handler without attempting to serve from `root_dir` or
	/// fall back to the SPA index file. See the field-level documentation
	/// on [`StaticFilesConfig::passthrough_prefixes`] for the difference
	/// versus [`StaticFilesConfig::excluded_prefixes`] and the expected
	/// prefix format.
	///
	/// # Panics
	///
	/// Panics if any prefix is the empty string or does not start with `/`.
	/// An empty prefix would match every request path via `starts_with("")`,
	/// and a relative prefix would be ambiguous against absolute URI paths.
	/// Both are treated as configuration bugs and rejected at construction
	/// time rather than allowed to surface as confusing runtime symptoms.
	pub fn passthrough_prefixes(mut self, prefixes: Vec<String>) -> Self {
		for prefix in &prefixes {
			assert!(
				!prefix.is_empty(),
				"passthrough_prefixes must not contain an empty string \
				 (would bypass the middleware for every path and silently \
				 disable static serving)"
			);
			assert!(
				prefix.starts_with('/'),
				"passthrough_prefixes entries must start with `/` \
				 (request URI paths are absolute)"
			);
		}
		self.passthrough_prefixes = prefixes;
		self
	}

	/// Set cache control configuration.
	pub fn cache_config(mut self, config: CacheControlConfig) -> Self {
		self.cache_config = config;
		self
	}

	/// Enable or disable automatic WASM script injection.
	pub fn auto_inject_wasm(mut self, enabled: bool) -> Self {
		self.auto_inject_wasm = enabled;
		self
	}

	/// Set the explicit WASM entry point filename for fallback detection.
	///
	/// The entry must be a `.js` filename (e.g., `"my_app.js"` or `"pkg/my_app.js"`).
	/// The corresponding WASM file is inferred by stripping `.js` and appending `_bg.wasm`.
	///
	/// # Panics
	///
	/// Panics if `entry` contains invalid characters. Only alphanumeric characters,
	/// `-`, `_`, `.`, and `/` are allowed.
	///
	/// Panics if `entry` contains `..` path traversal sequences.
	///
	/// Panics if `entry` is empty.
	pub fn wasm_entry(mut self, entry: impl Into<String>) -> Self {
		let entry = entry.into();
		assert!(!entry.is_empty(), "wasm_entry must not be empty");
		assert!(
			!entry.contains(".."),
			"wasm_entry must not contain '..' path traversal sequences: {entry}"
		);
		if !entry
			.chars()
			.all(|c| c.is_alphanumeric() || c == '-' || c == '_' || c == '.' || c == '/')
		{
			panic!(
				"wasm_entry contains invalid characters: only alphanumeric, '-', '_', '.', '/' are allowed"
			);
		}
		self.wasm_entry = Some(entry);
		self
	}

	/// Set the WASM manifest for filename resolution (e.g., hashed filenames).
	pub fn wasm_manifest(mut self, manifest: HashMap<String, String>) -> Self {
		self.wasm_manifest = Some(manifest);
		self
	}

	/// Set manifest aliases used while resolving static file requests.
	pub fn manifest_aliases(mut self, aliases: HashMap<String, String>) -> Self {
		self.manifest_aliases = aliases;
		self
	}

	/// Set the static URL resolver used while serving SPA HTML fallbacks.
	pub fn template_static_config(mut self, config: TemplateStaticConfig) -> Self {
		self.template_static_config = Some(config);
		self
	}

	/// Add a trusted HTML fragment to inject into SPA fallback responses.
	///
	/// The fragment is inserted before `</body>` when present, otherwise it is
	/// appended to the end of the HTML document.
	pub fn trusted_html_injection(mut self, fragment: impl Into<String>) -> Self {
		let fragment = fragment.into();
		assert!(
			!fragment.is_empty(),
			"trusted_html_injection must not be empty"
		);
		self.trusted_html_injections.push(fragment);
		self
	}

	/// Replace the response headers attached to every served response.
	///
	/// See the [`response_headers` field](StaticFilesConfig#structfield.response_headers)
	/// for which responses receive the headers and how they interact with
	/// headers set by the middleware.
	/// A [`HeaderMap`] holding several values for one name sends that header
	/// once per value.
	///
	/// # Examples
	///
	/// ```
	/// use http::header::{self, HeaderMap, HeaderValue};
	/// use reinhardt_utils::staticfiles::middleware::StaticFilesConfig;
	///
	/// let mut headers = HeaderMap::new();
	/// headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
	/// headers.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
	///
	/// let config = StaticFilesConfig::new("dist").response_headers(headers);
	///
	/// assert_eq!(config.response_headers[header::REFERRER_POLICY], "no-referrer");
	/// ```
	pub fn response_headers(mut self, headers: HeaderMap) -> Self {
		self.response_headers = headers;
		self
	}

	/// Add one response header attached to every served response.
	///
	/// Replaces any value previously configured for the same name. See the
	/// [`response_headers` field](StaticFilesConfig#structfield.response_headers)
	/// for which responses receive the header and how it interacts with headers
	/// set by the middleware.
	///
	/// # Examples
	///
	/// ```
	/// use http::header::{self, HeaderValue};
	/// use reinhardt_utils::staticfiles::middleware::StaticFilesConfig;
	///
	/// let config = StaticFilesConfig::new("dist")
	///     .response_header(
	///         header::CONTENT_SECURITY_POLICY,
	///         HeaderValue::from_static("default-src 'self'; frame-ancestors 'none'"),
	///     )
	///     .response_header(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
	///
	/// assert_eq!(config.response_headers[header::X_FRAME_OPTIONS], "DENY");
	/// ```
	pub fn response_header(mut self, name: HeaderName, value: HeaderValue) -> Self {
		self.response_headers.insert(name, value);
		self
	}
}

/// Middleware for serving static files.
///
/// This middleware intercepts requests matching the configured URL prefix
/// and serves files from the root directory. It's designed for serving
/// WASM frontend builds and static assets.
///
/// # Example
///
/// ```rust,no_run
/// use reinhardt_utils::staticfiles::middleware::{StaticFilesMiddleware, StaticFilesConfig};
/// use std::path::PathBuf;
///
/// let config = StaticFilesConfig::new("dist")
///     .url_prefix("/")
///     .spa_mode(true);
///
/// let middleware = StaticFilesMiddleware::new(config);
/// ```
pub struct StaticFilesMiddleware {
	config: StaticFilesConfig,
	handler: StaticFileHandler,
	wasm_entry: Option<WasmEntry>,
}

impl StaticFilesMiddleware {
	/// Create a new static files middleware with the given configuration.
	pub fn new(config: StaticFilesConfig) -> Self {
		let handler = StaticFileHandler::new(config.root_dir.clone())
			.with_index_files(config.index_files.clone());
		let wasm_entry = if config.auto_inject_wasm {
			Self::detect_wasm_entry(&config)
		} else {
			tracing::info!("WASM auto-injection is disabled");
			None
		};
		Self {
			config,
			handler,
			wasm_entry,
		}
	}

	/// Create a middleware with default configuration for the given directory.
	pub fn for_directory(root_dir: impl Into<PathBuf>) -> Self {
		Self::new(StaticFilesConfig::new(root_dir))
	}

	/// Detect WASM entry point by scanning `root_dir` for `{name}.js` + `{name}_bg.wasm` pairs.
	///
	/// Falls back to `config.wasm_entry` when zero or multiple pairs are found.
	fn detect_wasm_entry(config: &StaticFilesConfig) -> Option<WasmEntry> {
		let root = &config.root_dir;
		tracing::debug!("scanning {:?} for WASM entry points", root);

		// Scan top-level files in root_dir for {name}.js + {name}_bg.wasm pairs
		let mut pairs: Vec<(String, String)> = Vec::new();
		if let Ok(entries) = std::fs::read_dir(root) {
			let mut js_stems: Vec<String> = Vec::new();
			let mut wasm_stems: Vec<String> = Vec::new();

			for entry in entries.flatten() {
				let path = entry.path();
				if !path.is_file() {
					continue;
				}
				if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
					if let Some(stem) = name.strip_suffix(".js") {
						js_stems.push(stem.to_string());
					} else if let Some(stem) = name.strip_suffix("_bg.wasm") {
						wasm_stems.push(stem.to_string());
					}
				}
			}

			for stem in &js_stems {
				if wasm_stems.contains(stem) {
					pairs.push((format!("{stem}.js"), format!("{stem}_bg.wasm")));
				}
			}
		}

		match pairs.len() {
			1 => {
				let (js_file, wasm_file) = pairs.into_iter().next().unwrap();
				tracing::info!(
					"auto-detected WASM entry: js={}, wasm={}",
					js_file,
					wasm_file
				);
				Some(WasmEntry { js_file, wasm_file })
			}
			0 => {
				tracing::debug!("no WASM pairs found in {:?}, trying fallback", root);
				Self::try_wasm_entry_fallback(config)
			}
			n => {
				tracing::warn!(
					"found {} WASM pairs in {:?}, cannot auto-detect; trying fallback",
					n,
					root
				);
				Self::try_wasm_entry_fallback(config)
			}
		}
	}

	/// Try to resolve WASM entry from `config.wasm_entry` fallback.
	///
	/// Accepts a `.js` filename (e.g., `"my_app.js"`) and infers the WASM file
	/// by stripping `.js` and appending `_bg.wasm`.
	fn try_wasm_entry_fallback(config: &StaticFilesConfig) -> Option<WasmEntry> {
		let entry_name = config.wasm_entry.as_ref()?;
		let js_file = entry_name.clone();
		let stem = js_file.strip_suffix(".js").unwrap_or(&js_file);
		let wasm_file = format!("{stem}_bg.wasm");

		let js_path = config.root_dir.join(&js_file);
		let wasm_path = config.root_dir.join(&wasm_file);

		if !js_path.exists() {
			tracing::warn!("fallback WASM JS file not found: {:?}", js_path);
			return None;
		}
		if !wasm_path.exists() {
			tracing::warn!("fallback WASM binary not found: {:?}", wasm_path);
			return None;
		}

		tracing::info!(
			"using fallback WASM entry: js={}, wasm={}",
			js_file,
			wasm_file
		);
		Some(WasmEntry { js_file, wasm_file })
	}

	/// Resolve the URL for a WASM-related file, applying manifest lookup if available.
	///
	/// Manifest values are validated to contain only safe characters (alphanumeric,
	/// `-`, `_`, `.`, `/`). Unsafe values are rejected and the original filename is
	/// used as a fallback to prevent HTML injection.
	fn resolve_wasm_url(
		filename: &str,
		url_prefix: &str,
		manifest: Option<&HashMap<String, String>>,
	) -> String {
		let resolved = manifest
			.and_then(|m| m.get(filename))
			.filter(|v| {
				v.chars()
					.all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
			})
			.map(|s| s.as_str())
			.unwrap_or(filename);
		format!("{url_prefix}{resolved}")
	}

	/// Resolve static URL template expressions in an SPA HTML response.
	fn render_static_url_templates(html: &str, config: &TemplateStaticConfig) -> String {
		static STATIC_URL_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
			regex::Regex::new(r#"\{\{\s*static_url\("([^"]+)"\)\s*\}\}"#).unwrap()
		});
		STATIC_URL_RE
			.replace_all(html, |captures: &regex::Captures| {
				config.resolve_url(&captures[1])
			})
			.into_owned()
	}

	/// Inject a WASM auto-loader script into HTML content before `</body>`.
	///
	/// If no `</body>` tag is found (case-insensitive), the script is appended to the end.
	fn inject_wasm_script(
		html: &str,
		entry: &WasmEntry,
		url_prefix: &str,
		manifest: Option<&HashMap<String, String>>,
	) -> String {
		let js_url = Self::resolve_wasm_url(&entry.js_file, url_prefix, manifest);
		let wasm_url = Self::resolve_wasm_url(&entry.wasm_file, url_prefix, manifest);

		// Pass the wasm URL via the `module_or_path` object form. wasm-bindgen
		// emits a deprecation warning when the legacy positional URL argument
		// is used (since wasm-bindgen 0.2.100). See:
		// https://rustwasm.github.io/wasm-bindgen/reference/deployment.html#initialization
		let script = format!(
			"\n<!-- Reinhardt WASM Auto-Loader -->\n\
			 <script type=\"module\">\n\
			 const {{ default: init }} = await import('{js_url}');\n\
			 await init({{ module_or_path: '{wasm_url}' }});\n\
			 </script>\n"
		);

		if let Some(pos) = Self::find_body_close_tag_pos(html) {
			let mut result = String::with_capacity(html.len() + script.len());
			result.push_str(&html[..pos]);
			result.push_str(&script);
			result.push_str(&html[pos..]);
			result
		} else {
			let mut result = String::with_capacity(html.len() + script.len());
			result.push_str(html);
			result.push_str(&script);
			result
		}
	}

	fn find_body_close_tag_pos(html: &str) -> Option<usize> {
		let needle = b"</body>";
		html.as_bytes()
			.windows(needle.len())
			.rposition(|window| window.eq_ignore_ascii_case(needle))
	}

	/// Inject a trusted HTML fragment before `</body>`, or append when absent.
	fn inject_trusted_html_fragment(html: &str, fragment: &str) -> String {
		if let Some(pos) = Self::find_body_close_tag_pos(html) {
			let mut result = String::with_capacity(html.len() + fragment.len());
			result.push_str(&html[..pos]);
			result.push_str(fragment);
			result.push_str(&html[pos..]);
			result
		} else {
			let mut result = String::with_capacity(html.len() + fragment.len());
			result.push_str(html);
			result.push_str(fragment);
			result
		}
	}

	/// Normalize request paths for prefix comparisons that must match the
	/// filesystem resolver's treatment of duplicate separators and `.` segments.
	fn normalize_prefix_match_path(path: &str) -> String {
		let mut normalized = String::with_capacity(path.len());
		normalized.push('/');
		let keep_trailing_separator = path.ends_with('/')
			|| path
				.rsplit('/')
				.find(|segment| !segment.is_empty())
				.is_some_and(|segment| segment == ".");

		let mut first = true;
		for segment in path
			.split('/')
			.filter(|segment| !segment.is_empty() && *segment != ".")
		{
			if !first {
				normalized.push('/');
			}
			normalized.push_str(segment);
			first = false;
		}

		if keep_trailing_separator && !normalized.ends_with('/') {
			normalized.push('/');
		}

		normalized
	}

	/// Check if a request path matches a passthrough prefix after applying
	/// the same normalization that can affect static file resolution.
	fn matches_passthrough_prefix(&self, path: &str) -> bool {
		let normalized_path = Self::normalize_prefix_match_path(path);
		self.config.passthrough_prefixes.iter().any(|prefix| {
			let normalized_prefix = Self::normalize_prefix_match_path(prefix);
			normalized_path.starts_with(&normalized_prefix)
		})
	}

	/// Check if a path matches an excluded prefix on a path-segment boundary.
	fn matches_excluded_prefix(path: &str, prefix: &str) -> bool {
		let normalized_path = Self::normalize_prefix_match_path(path);
		let normalized_prefix = Self::normalize_prefix_match_path(prefix);
		if normalized_prefix.contains('{') {
			let path_segments = normalized_path.trim_matches('/').split('/');
			let prefix_segments = normalized_prefix.trim_matches('/').split('/');
			let path_segments = path_segments.collect::<Vec<_>>();
			let prefix_segments = prefix_segments.collect::<Vec<_>>();
			return path_segments.len() == prefix_segments.len()
				&& prefix_segments
					.iter()
					.zip(path_segments)
					.all(|(expected, actual)| {
						if expected.starts_with('{') && expected.ends_with('}') {
							let parameter = expected
								.trim_start_matches('{')
								.trim_end_matches('}')
								.trim_start_matches('<')
								.trim_end_matches('>');
							match parameter.split_once(':').map(|(kind, _)| kind) {
								Some("int") => actual.parse::<i64>().is_ok(),
								Some(_) => false,
								None => true,
							}
						} else {
							*expected == actual
						}
					});
		}
		if normalized_prefix.ends_with('/') {
			return normalized_path.starts_with(&normalized_prefix);
		}
		let boundary = normalized_prefix.trim_end_matches('/');
		normalized_path == boundary || normalized_path.starts_with(&format!("{boundary}/"))
	}

	/// Check if a path matches an exact SPA exclusion path (including trailing `/` normalization).
	fn matches_excluded_exact_path(path: &str, exact_path: &str) -> bool {
		let normalized_path = Self::normalize_prefix_match_path(path);
		let normalized_exact = Self::normalize_prefix_match_path(exact_path);
		let canonical_path = if normalized_path != "/" {
			normalized_path.trim_end_matches('/')
		} else {
			normalized_path.as_str()
		};
		let canonical_exact = if normalized_exact != "/" {
			normalized_exact.trim_end_matches('/')
		} else {
			normalized_exact.as_str()
		};
		canonical_path == canonical_exact
	}

	/// Check if the request path matches the URL prefix.
	fn matches_prefix(&self, path: &str) -> bool {
		if self.config.url_prefix == "/" {
			true
		} else {
			path.starts_with(&self.config.url_prefix)
		}
	}

	/// Get the file path relative to the root directory.
	fn get_file_path(&self, request_path: &str) -> String {
		if self.config.url_prefix == "/" {
			request_path.to_string()
		} else {
			request_path
				.strip_prefix(&self.config.url_prefix)
				.unwrap_or(request_path)
				.to_string()
		}
	}

	/// Check if the file extension is allowed.
	fn is_extension_allowed(&self, path: &str) -> bool {
		if self.config.allowed_extensions.is_empty() {
			return true;
		}

		let extension = path
			.rsplit('.')
			.next()
			.map(|s| s.to_lowercase())
			.unwrap_or_default();

		self.config
			.allowed_extensions
			.iter()
			.any(|ext| ext.eq_ignore_ascii_case(&extension))
	}

	/// Try to serve a static file.
	async fn try_serve(&self, path: &str) -> Option<Response> {
		let manifest_alias = self
			.config
			.manifest_aliases
			.get(path.trim_start_matches('/'));
		let resolved_path = manifest_alias.map_or(path, String::as_str);
		match self.handler.serve(resolved_path).await {
			Ok(file) => {
				// Refs #5186: directory index responses must receive the same
				// WASM bootstrap as SPA fallback responses.
				if file
					.path
					.file_name()
					.and_then(|n| n.to_str())
					.is_some_and(|name| name == "index.html")
				{
					return self.build_spa_response(file.content, &file.path);
				}

				let mut response = Response::ok()
					.with_header("Content-Type", &file.mime_type)
					.with_header("ETag", &file.etag());

				// Only set cache headers when caching is enabled
				if self.config.cache_config.enabled {
					let (cache_value, vary) = if manifest_alias.is_some() {
						let policy = CachePolicy::short_term();
						(policy.to_header_value(), policy.vary)
					} else {
						let policy = self.config.cache_config.get_policy(path);
						(policy.to_header_value(), policy.vary.clone())
					};
					response = response.with_header("Cache-Control", &cache_value);

					// Apply Vary header if specified in the policy
					if let Some(vary) = vary {
						response = response.with_header("Vary", &vary);
					}
				}

				response = response.with_body(file.content);
				Some(response)
			}
			Err(StaticError::NotFound(_)) => None,
			Err(_) => None,
		}
	}

	/// Serve the SPA fallback (index.html), optionally injecting WASM auto-loader script.
	///
	/// Priority:
	/// 1. `index_file` — explicit path (can be outside `root_dir`)
	/// 2. `index_files` — searched within `root_dir`, confined to it
	async fn serve_spa_fallback(&self) -> Option<Response> {
		// Priority 1: Explicit index file path (can be outside root_dir)
		if let Some(ref index_path) = self.config.index_file {
			let content = tokio::fs::read(index_path).await.ok()?;
			return self.build_spa_response(content, index_path);
		}

		// Priority 2: The root directory index. The handler was built with
		// `index_files` and rejects an index that resolves outside root_dir.
		let file = self.handler.serve("/").await.ok()?;
		self.build_spa_response(file.content, &file.path)
	}

	/// Build a SPA response from raw file content, injecting WASM script if applicable.
	///
	/// Computes ETag from the final (post-injection) content to ensure cache correctness.
	fn build_spa_response(&self, content: Vec<u8>, path: &Path) -> Option<Response> {
		let mime = mime_guess::from_path(path)
			.first_or_octet_stream()
			.to_string();

		let filename = path
			.file_name()
			.and_then(|n| n.to_str())
			.unwrap_or("index.html");

		// Apply static URL resolution, WASM, and trusted development-script injections if needed.
		let final_content = if self.wasm_entry.is_some()
			|| self.config.template_static_config.is_some()
			|| !self.config.trusted_html_injections.is_empty()
		{
			match String::from_utf8(content) {
				Ok(html) => {
					let mut injected = html;
					if let Some(template_static_config) = &self.config.template_static_config {
						injected =
							Self::render_static_url_templates(&injected, template_static_config);
					}
					if let Some(ref entry) = self.wasm_entry {
						injected = Self::inject_wasm_script(
							&injected,
							entry,
							&self.config.url_prefix,
							self.config.wasm_manifest.as_ref(),
						);
						tracing::debug!("injected WASM auto-loader into SPA response");
					}
					for fragment in &self.config.trusted_html_injections {
						injected = Self::inject_trusted_html_fragment(&injected, fragment);
					}
					injected.into_bytes()
				}
				Err(e) => {
					tracing::warn!(
						"SPA fallback is not valid UTF-8, serving raw content: {}",
						e
					);
					e.into_bytes()
				}
			}
		} else {
			content
		};

		// Generate ETag from final content (post-injection)
		let etag = {
			use std::collections::hash_map::DefaultHasher;
			use std::hash::{Hash, Hasher};
			let mut hasher = DefaultHasher::new();
			final_content.hash(&mut hasher);
			format!("\"{}\"", hasher.finish())
		};

		let mut response = Response::ok()
			.with_header("Content-Type", &mime)
			.with_header("ETag", &etag);

		if self.config.cache_config.enabled {
			let policy = self.config.cache_config.get_policy(filename);
			let cache_value = policy.to_header_value();
			response = response.with_header("Cache-Control", &cache_value);

			if let Some(vary) = &policy.vary {
				response = response.with_header("Vary", vary);
			}
		}

		response = response.with_body(final_content);
		Some(response)
	}

	/// Attach the configured response headers to a response served by this
	/// middleware.
	fn apply_response_headers(&self, mut response: Response) -> Response {
		if !self.config.response_headers.is_empty() {
			// `HeaderMap::extend` replaces every existing value of each
			// configured name and keeps repeated configured values intact.
			response
				.headers
				.extend(self.config.response_headers.clone());
		}
		response
	}

	/// Serve a file directly from a configured filesystem path (bypasses `root_dir` security check).
	///
	/// The path may be absolute or relative, depending on how it was configured (e.g. via CLI
	/// or configuration file); relative paths are resolved by the OS at runtime.
	/// This is safe because the path is a fixed, user-specified value — not derived
	/// from the request URL.
	///
	/// Generates ETag and Cache-Control headers consistent with `try_serve`.
	// Used by tests to verify header generation independently of SPA injection flow
	#[cfg(test)]
	async fn serve_direct_file(&self, path: &Path) -> Option<Response> {
		let content = tokio::fs::read(path).await.ok()?;
		let mime = mime_guess::from_path(path)
			.first_or_octet_stream()
			.to_string();

		// Generate ETag from content hash (consistent with StaticFileHandler::etag)
		let etag = {
			use std::collections::hash_map::DefaultHasher;
			use std::hash::{Hash, Hasher};
			let mut hasher = DefaultHasher::new();
			content.hash(&mut hasher);
			format!("\"{}\"", hasher.finish())
		};

		let filename = path
			.file_name()
			.and_then(|n| n.to_str())
			.unwrap_or("index.html");

		let mut response = Response::ok()
			.with_header("Content-Type", &mime)
			.with_header("ETag", &etag);

		if self.config.cache_config.enabled {
			let policy = self.config.cache_config.get_policy(filename);
			let cache_value = policy.to_header_value();
			response = response.with_header("Cache-Control", &cache_value);

			if let Some(vary) = &policy.vary {
				response = response.with_header("Vary", vary);
			}
		}

		response = response.with_body(content);
		Some(response)
	}
}

#[async_trait]
impl Middleware for StaticFilesMiddleware {
	async fn process(&self, request: Request, next: Arc<dyn Handler>) -> Result<Response> {
		let path = request.uri.path();

		// Passthrough prefixes bypass this middleware entirely so that nested
		// mounts owned by the application router (e.g. `/static/admin/`) win
		// over a colliding file under `root_dir`.
		if self.matches_passthrough_prefix(path) {
			return next.handle(request).await;
		}

		// Check if this request matches our prefix
		if !self.matches_prefix(path) {
			return next.handle(request).await;
		}

		let file_path = self.get_file_path(path);

		// Check extension allowlist
		if !self.is_extension_allowed(&file_path) {
			return next.handle(request).await;
		}

		// Try to serve the static file
		if let Some(response) = self.try_serve(&file_path).await {
			return Ok(self.apply_response_headers(response));
		}

		// In SPA mode, try to serve index.html for routes not in excluded_prefixes or excluded_exact_paths
		if self.config.spa_mode
			&& !self
				.config
				.excluded_prefixes
				.iter()
				.any(|prefix| Self::matches_excluded_prefix(path, prefix))
			&& !self
				.config
				.excluded_exact_paths
				.iter()
				.any(|exact| Self::matches_excluded_exact_path(path, exact))
			&& let Some(response) = self.serve_spa_fallback().await
		{
			return Ok(self.apply_response_headers(response));
		}

		// Fall through to the next handler
		next.handle(request).await
	}

	fn should_continue(&self, request: &Request) -> bool {
		// Only process GET and HEAD requests
		let method = request.method.as_str();
		method == "GET" || method == "HEAD"
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::staticfiles::caching::{CacheControlConfig, CachePolicy};
	use rstest::{fixture, rstest};

	#[test]
	fn test_config_defaults() {
		let config = StaticFilesConfig::default();
		assert_eq!(config.root_dir, PathBuf::from("dist"));
		assert_eq!(config.url_prefix, "/");
		assert!(config.spa_mode);
		assert_eq!(config.index_files, vec!["index.html".to_string()]);
		assert!(config.trusted_html_injections.is_empty());
		assert!(config.response_headers.is_empty());
	}

	#[test]
	fn test_config_builder() {
		let config = StaticFilesConfig::new("public")
			.url_prefix("/static/")
			.spa_mode(false)
			.index_files(vec!["index.html".to_string(), "default.html".to_string()]);

		assert_eq!(config.root_dir, PathBuf::from("public"));
		assert_eq!(config.url_prefix, "/static/");
		assert!(!config.spa_mode);
		assert_eq!(config.index_files.len(), 2);
	}

	#[rstest]
	#[case("static/admin/")]
	#[case(".")]
	#[should_panic(expected = "must start with `/`")]
	fn test_passthrough_prefixes_reject_relative_prefixes(#[case] prefix: &str) {
		// Arrange & Act & Assert
		StaticFilesConfig::new("dist").passthrough_prefixes(vec![prefix.to_string()]);
	}

	#[test]
	fn test_matches_prefix() {
		let config = StaticFilesConfig::new("dist").url_prefix("/static/");
		let middleware = StaticFilesMiddleware::new(config);

		assert!(middleware.matches_prefix("/static/app.js"));
		assert!(middleware.matches_prefix("/static/"));
		assert!(!middleware.matches_prefix("/api/users"));
	}

	#[test]
	fn test_matches_prefix_root() {
		let config = StaticFilesConfig::new("dist").url_prefix("/");
		let middleware = StaticFilesMiddleware::new(config);

		assert!(middleware.matches_prefix("/app.js"));
		assert!(middleware.matches_prefix("/api/users"));
	}

	#[test]
	fn test_excluded_prefix_matches_segment_boundary() {
		assert!(StaticFilesMiddleware::matches_excluded_prefix(
			"/ws/chat", "/ws/chat"
		));
		assert!(StaticFilesMiddleware::matches_excluded_prefix(
			"/ws/chat/42",
			"/ws/chat"
		));
		assert!(!StaticFilesMiddleware::matches_excluded_prefix(
			"/ws/chat-history",
			"/ws/chat"
		));
		assert!(!StaticFilesMiddleware::matches_excluded_prefix(
			"/events", "/events/"
		));
		assert!(StaticFilesMiddleware::matches_excluded_prefix(
			"/events/42",
			"/events/"
		));
		assert!(StaticFilesMiddleware::matches_excluded_prefix(
			"/events/42",
			"/events/{event_id}"
		));
		assert!(!StaticFilesMiddleware::matches_excluded_prefix(
			"/events/42/details",
			"/events/{event_id}"
		));
		assert!(StaticFilesMiddleware::matches_excluded_prefix(
			"/events/42",
			"/events/{<int:event_id>}"
		));
		assert!(!StaticFilesMiddleware::matches_excluded_prefix(
			"/events/not-an-int",
			"/events/{<int:event_id>}"
		));
	}

	#[test]
	fn test_get_file_path() {
		let config = StaticFilesConfig::new("dist").url_prefix("/static/");
		let middleware = StaticFilesMiddleware::new(config);

		assert_eq!(middleware.get_file_path("/static/app.js"), "app.js");
		assert_eq!(
			middleware.get_file_path("/static/css/style.css"),
			"css/style.css"
		);
	}

	#[rstest]
	#[case("/static//admin/foo.css", "/static/admin/foo.css")]
	#[case("/static/./admin/foo.css", "/static/admin/foo.css")]
	#[case("/static/admin/.", "/static/admin/")]
	#[case("/static/admin//.", "/static/admin/")]
	fn test_normalize_prefix_match_path(#[case] path: &str, #[case] expected: &str) {
		// Arrange & Act
		let normalized = StaticFilesMiddleware::normalize_prefix_match_path(path);

		// Assert
		assert_eq!(normalized, expected);
	}

	#[test]
	fn test_is_extension_allowed_empty() {
		let config = StaticFilesConfig::new("dist");
		let middleware = StaticFilesMiddleware::new(config);

		assert!(middleware.is_extension_allowed("app.js"));
		assert!(middleware.is_extension_allowed("style.css"));
		assert!(middleware.is_extension_allowed("file.wasm"));
	}

	#[test]
	fn test_is_extension_allowed_restricted() {
		let config = StaticFilesConfig::new("dist").allowed_extensions(vec![
			"js".to_string(),
			"css".to_string(),
			"wasm".to_string(),
		]);
		let middleware = StaticFilesMiddleware::new(config);

		assert!(middleware.is_extension_allowed("app.js"));
		assert!(middleware.is_extension_allowed("style.css"));
		assert!(middleware.is_extension_allowed("app.wasm"));
		assert!(!middleware.is_extension_allowed("secret.json"));
	}

	#[rstest]
	fn test_config_default_has_cache_config() {
		// Arrange
		let config = StaticFilesConfig::default();

		// Act
		let html_policy = config.cache_config.get_policy("index.html");
		let js_policy = config.cache_config.get_policy("app.js");

		// Assert
		assert_eq!(
			html_policy.to_header_value(),
			"public, must-revalidate, max-age=300"
		);
		assert_eq!(
			js_policy.to_header_value(),
			"public, immutable, max-age=31536000"
		);
	}

	#[rstest]
	#[case("style.css", "public, immutable, max-age=31536000")]
	#[case("app.js", "public, immutable, max-age=31536000")]
	#[case("app.wasm", "public, immutable, max-age=31536000")]
	#[case("font.woff2", "public, immutable, max-age=31536000")]
	fn test_config_cache_long_term_extensions(#[case] path: &str, #[case] expected: &str) {
		// Arrange
		let config = StaticFilesConfig::default();

		// Act
		let policy = config.cache_config.get_policy(path);

		// Assert
		assert_eq!(policy.to_header_value(), expected);
	}

	#[rstest]
	#[case("index.html", "public, must-revalidate, max-age=300")]
	#[case("file.unknown", "public, must-revalidate, max-age=300")]
	fn test_config_cache_short_term_extensions(#[case] path: &str, #[case] expected: &str) {
		// Arrange
		let config = StaticFilesConfig::default();

		// Act
		let policy = config.cache_config.get_policy(path);

		// Assert
		assert_eq!(policy.to_header_value(), expected);
	}

	#[rstest]
	fn test_config_custom_cache_config() {
		// Arrange
		let custom_cache =
			CacheControlConfig::new().with_type_policy("html".to_string(), CachePolicy::no_cache());

		// Act
		let config = StaticFilesConfig::new("dist").cache_config(custom_cache);
		let html_policy = config.cache_config.get_policy("index.html");

		// Assert
		assert_eq!(
			html_policy.to_header_value(),
			"no-cache, no-store, must-revalidate"
		);
	}

	#[rstest]
	fn test_config_index_file_default_is_none() {
		// Arrange & Act
		let config = StaticFilesConfig::default();

		// Assert
		assert!(config.index_file.is_none());
	}

	#[rstest]
	fn test_config_index_file_builder_sets_path() {
		// Arrange & Act
		let config = StaticFilesConfig::new("dist").index_file("./index.html");

		// Assert
		assert_eq!(config.index_file, Some(PathBuf::from("./index.html")));
	}

	#[rstest]
	fn test_config_index_file_absolute_path_preserved() {
		// Arrange & Act
		let config = StaticFilesConfig::new("dist").index_file("/absolute/path/index.html");

		// Assert
		assert_eq!(
			config.index_file,
			Some(PathBuf::from("/absolute/path/index.html"))
		);
	}

	#[rstest]
	#[tokio::test]
	async fn test_serve_direct_file_existing_html() {
		// Arrange
		let dir = tempfile::tempdir().unwrap();
		let index_path = dir.path().join("index.html");
		std::fs::write(&index_path, "<html>hello</html>").unwrap();

		let config = StaticFilesConfig::new(dir.path().join("dist")).index_file(&index_path);
		let middleware = StaticFilesMiddleware::new(config);

		// Act
		let response = middleware.serve_direct_file(&index_path).await;

		// Assert
		let response = response.expect("should return Some");
		assert_eq!(response.headers.get("Content-Type").unwrap(), "text/html");
		assert!(response.headers.contains_key("ETag"));
		assert!(response.headers.contains_key("Cache-Control"));
	}

	#[rstest]
	#[tokio::test]
	async fn test_serve_direct_file_nonexistent_returns_none() {
		// Arrange
		let dir = tempfile::tempdir().unwrap();
		let config = StaticFilesConfig::new("dist");
		let middleware = StaticFilesMiddleware::new(config);
		let nonexistent = dir.path().join("nonexistent_index_2869.html");

		// Act
		let response = middleware.serve_direct_file(&nonexistent).await;

		// Assert
		assert!(response.is_none());
	}

	#[rstest]
	fn test_config_index_file_with_spa_mode_false() {
		// Arrange & Act
		let config = StaticFilesConfig::new("dist")
			.index_file("./index.html")
			.spa_mode(false);

		// Assert
		assert_eq!(config.index_file, Some(PathBuf::from("./index.html")));
		assert!(!config.spa_mode);
	}

	#[rstest]
	#[tokio::test]
	async fn test_serve_spa_fallback_with_index_file_serves_direct_path() {
		// Arrange
		let dir = tempfile::tempdir().unwrap();
		let index_path = dir.path().join("index.html");
		std::fs::write(&index_path, "<html>direct</html>").unwrap();

		// Create dist/ with a DIFFERENT index.html to verify priority
		let dist = dir.path().join("dist");
		std::fs::create_dir_all(&dist).unwrap();
		std::fs::write(dist.join("index.html"), "<html>dist</html>").unwrap();

		let config = StaticFilesConfig::new(&dist).index_file(&index_path);
		let middleware = StaticFilesMiddleware::new(config);

		// Act
		let response = middleware.serve_spa_fallback().await;

		// Assert
		let response = response.expect("should return Some");
		let body = std::str::from_utf8(&response.body).unwrap();
		assert_eq!(body, "<html>direct</html>");
	}

	#[rstest]
	#[tokio::test]
	async fn test_serve_spa_fallback_without_index_file_searches_root_dir() {
		// Arrange
		let dir = tempfile::tempdir().unwrap();
		let dist = dir.path().join("dist");
		std::fs::create_dir_all(&dist).unwrap();
		std::fs::write(dist.join("index.html"), "<html>dist fallback</html>").unwrap();

		let config = StaticFilesConfig::new(&dist);
		let middleware = StaticFilesMiddleware::new(config);

		// Act
		let response = middleware.serve_spa_fallback().await;

		// Assert
		let response = response.expect("should return Some");
		let body = std::str::from_utf8(&response.body).unwrap();
		assert_eq!(body, "<html>dist fallback</html>");
	}

	#[rstest]
	#[tokio::test]
	async fn test_etag_matches_static_file_handler_format() {
		// Arrange
		let dir = tempfile::tempdir().unwrap();
		let index_path = dir.path().join("index.html");
		std::fs::write(&index_path, "<html>etag test</html>").unwrap();

		let config = StaticFilesConfig::new(dir.path().join("dist")).index_file(&index_path);
		let middleware = StaticFilesMiddleware::new(config);

		// Act
		let response = middleware.serve_direct_file(&index_path).await.unwrap();
		let etag = response.headers.get("ETag").unwrap().to_str().unwrap();

		// Assert — ETag must be quoted and contain a numeric hash
		assert!(etag.starts_with('"'));
		assert!(etag.ends_with('"'));
		assert!(etag.len() > 2);
	}

	#[rstest]
	#[tokio::test]
	async fn test_etag_consistent_between_serve_direct_and_try_serve() {
		// Arrange — same file accessible via both paths
		let dir = tempfile::tempdir().unwrap();
		let index_path = dir.path().join("index.html");
		std::fs::write(&index_path, "<html>consistency</html>").unwrap();

		let config = StaticFilesConfig::new(dir.path()).index_file(&index_path);
		let middleware = StaticFilesMiddleware::new(config);

		// Act
		let direct_response = middleware.serve_direct_file(&index_path).await.unwrap();
		let try_response = middleware.try_serve("index.html").await.unwrap();

		// Assert
		let direct_etag = direct_response.headers.get("ETag").unwrap();
		let try_etag = try_response.headers.get("ETag").unwrap();
		assert_eq!(direct_etag, try_etag);
	}

	#[rstest]
	#[tokio::test]
	async fn test_backward_compat_no_index_file_uses_root_dir() {
		// Arrange
		let dir = tempfile::tempdir().unwrap();
		std::fs::write(dir.path().join("index.html"), "<html>compat</html>").unwrap();

		let config = StaticFilesConfig::new(dir.path());
		let middleware = StaticFilesMiddleware::new(config);

		// Act
		let response = middleware.serve_spa_fallback().await;

		// Assert
		let response = response.expect("should serve from root_dir");
		let body = std::str::from_utf8(&response.body).unwrap();
		assert_eq!(body, "<html>compat</html>");
	}

	#[rstest]
	#[tokio::test]
	async fn test_backward_compat_custom_index_files() {
		// Arrange
		let dir = tempfile::tempdir().unwrap();
		std::fs::write(dir.path().join("default.html"), "<html>custom</html>").unwrap();

		let config =
			StaticFilesConfig::new(dir.path()).index_files(vec!["default.html".to_string()]);
		let middleware = StaticFilesMiddleware::new(config);

		// Act
		let response = middleware.serve_spa_fallback().await;

		// Assert
		let response = response.expect("should serve custom index file");
		let body = std::str::from_utf8(&response.body).unwrap();
		assert_eq!(body, "<html>custom</html>");
	}

	#[rstest]
	#[tokio::test]
	async fn test_serve_direct_file_request_path_independent() {
		// Arrange
		let dir = tempfile::tempdir().unwrap();
		let index_path = dir.path().join("index.html");
		std::fs::write(&index_path, "<html>safe</html>").unwrap();

		let config = StaticFilesConfig::new(dir.path().join("dist"))
			.index_file(&index_path)
			.spa_mode(true);
		let middleware = StaticFilesMiddleware::new(config);

		// Act
		let response1 = middleware.serve_direct_file(&index_path).await;
		let response2 = middleware.serve_direct_file(&index_path).await;

		// Assert
		let body1 = std::str::from_utf8(&response1.unwrap().body)
			.unwrap()
			.to_string();
		let body2 = std::str::from_utf8(&response2.unwrap().body)
			.unwrap()
			.to_string();
		assert_eq!(body1, body2);
		assert_eq!(body1, "<html>safe</html>");
	}

	#[rstest]
	#[tokio::test]
	async fn test_serve_direct_file_cache_disabled_no_cache_header() {
		// Arrange
		let dir = tempfile::tempdir().unwrap();
		let index_path = dir.path().join("index.html");
		std::fs::write(&index_path, "<html>hello</html>").unwrap();

		let mut cache_config = CacheControlConfig::new();
		cache_config.enabled = false;

		let config = StaticFilesConfig::new(dir.path().join("dist"))
			.index_file(&index_path)
			.cache_config(cache_config);
		let middleware = StaticFilesMiddleware::new(config);

		// Act
		let response = middleware.serve_direct_file(&index_path).await;

		// Assert
		let response = response.expect("should return Some");
		assert!(response.headers.contains_key("ETag"));
		assert!(!response.headers.contains_key("Cache-Control"));
	}

	#[tokio::test]
	async fn test_try_serve_wasm_with_disabled_cache_omits_cache_control() {
		// Regression test for issue #4383: in dev (debug) builds the
		// runserver disables long-lived caching so that browsers re-validate
		// freshly-built `.wasm` / `.js` bundles. Verify that when the
		// resolved cache config is `disabled`, the `try_serve` path (used
		// for bundle assets) does NOT attach `Cache-Control: ... immutable`.

		// Arrange
		let dir = tempfile::tempdir().unwrap();
		let wasm_path = dir.path().join("app_bg.wasm");
		std::fs::write(&wasm_path, b"\0asm\x01\x00\x00\x00").unwrap();
		let js_path = dir.path().join("app.js");
		std::fs::write(&js_path, b"export default 0;").unwrap();

		let config =
			StaticFilesConfig::new(dir.path()).cache_config(CacheControlConfig::disabled());
		let middleware = StaticFilesMiddleware::new(config);

		// Act
		let wasm_response = middleware
			.try_serve("app_bg.wasm")
			.await
			.expect("wasm served");
		let js_response = middleware.try_serve("app.js").await.expect("js served");

		// Assert — neither asset should carry an immutable Cache-Control header.
		assert!(
			!wasm_response.headers.contains_key("Cache-Control"),
			"wasm response should not carry Cache-Control when cache is disabled",
		);
		assert!(
			!js_response.headers.contains_key("Cache-Control"),
			"js response should not carry Cache-Control when cache is disabled",
		);
	}

	#[tokio::test]
	async fn test_manifest_alias_uses_revalidating_cache_policy() {
		// Arrange
		let dir = tempfile::tempdir().unwrap();
		std::fs::write(
			dir.path().join("app.12345678.js"),
			b"export const version = 1;",
		)
		.unwrap();
		let config = StaticFilesConfig::new(dir.path()).manifest_aliases(HashMap::from([(
			"app.js".to_string(),
			"app.12345678.js".to_string(),
		)]));
		let middleware = StaticFilesMiddleware::new(config);

		// Act
		let response = middleware
			.try_serve("app.js")
			.await
			.expect("manifest alias should be served");

		// Assert
		assert_eq!(
			response
				.headers
				.get("Cache-Control")
				.and_then(|value| value.to_str().ok()),
			Some("public, must-revalidate, max-age=300")
		);
	}

	#[rstest]
	fn test_config_auto_inject_wasm_default_true() {
		// Arrange & Act
		let config = StaticFilesConfig::default();

		// Assert
		assert!(config.auto_inject_wasm);
	}

	#[rstest]
	fn test_config_auto_inject_wasm_builder() {
		// Arrange & Act
		let config = StaticFilesConfig::new("dist").auto_inject_wasm(false);

		// Assert
		assert!(!config.auto_inject_wasm);
	}

	#[rstest]
	fn test_config_wasm_entry_default_none() {
		// Arrange & Act
		let config = StaticFilesConfig::default();

		// Assert
		assert!(config.wasm_entry.is_none());
	}

	#[rstest]
	fn test_config_wasm_entry_builder() {
		// Arrange & Act
		let config = StaticFilesConfig::new("dist").wasm_entry("my_app.js");

		// Assert
		assert_eq!(config.wasm_entry, Some("my_app.js".to_string()));
	}

	#[rstest]
	fn test_config_wasm_manifest_default_none() {
		// Arrange & Act
		let config = StaticFilesConfig::default();

		// Assert
		assert!(config.wasm_manifest.is_none());
	}

	#[rstest]
	fn test_config_wasm_manifest_builder() {
		// Arrange
		let mut manifest = HashMap::new();
		manifest.insert("app.js".to_string(), "app.abc123.js".to_string());

		// Act
		let config = StaticFilesConfig::new("dist").wasm_manifest(manifest.clone());

		// Assert
		assert_eq!(config.wasm_manifest, Some(manifest));
	}

	#[rstest]
	#[should_panic(expected = "invalid characters")]
	fn test_config_wasm_entry_rejects_unsafe_chars() {
		// Arrange & Act & Assert
		StaticFilesConfig::new("dist").wasm_entry("my app;rm -rf.js");
	}

	#[rstest]
	fn test_config_wasm_entry_allows_path_separators() {
		// Arrange & Act
		let config = StaticFilesConfig::new("dist").wasm_entry("sub/my_app.js");

		// Assert
		assert_eq!(config.wasm_entry, Some("sub/my_app.js".to_string()));
	}

	#[rstest]
	fn test_detect_wasm_entry_single_pair() {
		// Arrange
		let dir = tempfile::tempdir().unwrap();
		std::fs::write(dir.path().join("my_app.js"), "// js").unwrap();
		std::fs::write(dir.path().join("my_app_bg.wasm"), [0u8; 4]).unwrap();
		let config = StaticFilesConfig::new(dir.path());

		// Act
		let entry = StaticFilesMiddleware::detect_wasm_entry(&config);

		// Assert
		let entry = entry.expect("should detect single pair");
		assert_eq!(entry.js_file, "my_app.js");
		assert_eq!(entry.wasm_file, "my_app_bg.wasm");
	}

	#[rstest]
	fn test_detect_wasm_entry_no_pair() {
		// Arrange
		let dir = tempfile::tempdir().unwrap();
		std::fs::write(dir.path().join("app.js"), "// js").unwrap();
		// No matching _bg.wasm file
		let config = StaticFilesConfig::new(dir.path());

		// Act
		let entry = StaticFilesMiddleware::detect_wasm_entry(&config);

		// Assert
		assert!(entry.is_none());
	}

	#[rstest]
	fn test_detect_wasm_entry_multiple_pairs_falls_back_to_wasm_entry() {
		// Arrange
		let dir = tempfile::tempdir().unwrap();
		std::fs::write(dir.path().join("app_a.js"), "// js a").unwrap();
		std::fs::write(dir.path().join("app_a_bg.wasm"), [0u8; 4]).unwrap();
		std::fs::write(dir.path().join("app_b.js"), "// js b").unwrap();
		std::fs::write(dir.path().join("app_b_bg.wasm"), [0u8; 4]).unwrap();
		let config = StaticFilesConfig::new(dir.path()).wasm_entry("app_a.js");

		// Act
		let entry = StaticFilesMiddleware::detect_wasm_entry(&config);

		// Assert
		let entry = entry.expect("should fall back to wasm_entry");
		assert_eq!(entry.js_file, "app_a.js");
		assert_eq!(entry.wasm_file, "app_a_bg.wasm");
	}

	#[rstest]
	fn test_detect_wasm_entry_fallback_missing_file() {
		// Arrange
		let dir = tempfile::tempdir().unwrap();
		// Only create js, not the wasm file
		std::fs::write(dir.path().join("missing_app.js"), "// js").unwrap();
		let config = StaticFilesConfig::new(dir.path()).wasm_entry("missing_app.js");

		// Act
		let entry = StaticFilesMiddleware::detect_wasm_entry(&config);

		// Assert
		assert!(entry.is_none());
	}

	#[rstest]
	fn test_detect_wasm_entry_disabled() {
		// Arrange
		let dir = tempfile::tempdir().unwrap();
		std::fs::write(dir.path().join("my_app.js"), "// js").unwrap();
		std::fs::write(dir.path().join("my_app_bg.wasm"), [0u8; 4]).unwrap();
		let config = StaticFilesConfig::new(dir.path()).auto_inject_wasm(false);

		// Act
		let middleware = StaticFilesMiddleware::new(config);

		// Assert
		assert!(middleware.wasm_entry.is_none());
	}

	#[rstest]
	fn test_detect_wasm_entry_ignores_non_wasm_js_files() {
		// Arrange
		let dir = tempfile::tempdir().unwrap();
		std::fs::write(dir.path().join("utils.js"), "// utility").unwrap();
		std::fs::write(dir.path().join("style.css"), "body{}").unwrap();
		std::fs::write(dir.path().join("data.json"), "{}").unwrap();
		let config = StaticFilesConfig::new(dir.path());

		// Act
		let entry = StaticFilesMiddleware::detect_wasm_entry(&config);

		// Assert
		assert!(entry.is_none());
	}

	#[rstest]
	fn test_resolve_wasm_url_no_manifest() {
		// Arrange & Act
		let url = StaticFilesMiddleware::resolve_wasm_url("app.js", "/static/", None);

		// Assert
		assert_eq!(url, "/static/app.js");
	}

	#[rstest]
	fn test_resolve_wasm_url_with_manifest_match() {
		// Arrange
		let mut manifest = HashMap::new();
		manifest.insert("app.js".to_string(), "app.abc123.js".to_string());

		// Act
		let url = StaticFilesMiddleware::resolve_wasm_url("app.js", "/static/", Some(&manifest));

		// Assert
		assert_eq!(url, "/static/app.abc123.js");
	}

	#[rstest]
	fn test_resolve_wasm_url_with_manifest_no_match() {
		// Arrange
		let mut manifest = HashMap::new();
		manifest.insert("other.js".to_string(), "other.xyz.js".to_string());

		// Act
		let url = StaticFilesMiddleware::resolve_wasm_url("app.js", "/static/", Some(&manifest));

		// Assert
		assert_eq!(url, "/static/app.js");
	}

	#[rstest]
	fn test_inject_wasm_script_before_body() {
		// Arrange
		let html = "<html><body><h1>Hello</h1></body></html>";
		let entry = WasmEntry {
			js_file: "app.js".to_string(),
			wasm_file: "app_bg.wasm".to_string(),
		};

		// Act
		let result = StaticFilesMiddleware::inject_wasm_script(html, &entry, "/", None);

		// Assert — generated HTML with dynamic URLs
		assert!(result.contains("<!-- Reinhardt WASM Auto-Loader -->"));
		assert!(result.contains("await import('/app.js')"));
		assert!(result.contains("await init({ module_or_path: '/app_bg.wasm' })"));
		assert!(result.contains("</body></html>"));
	}

	#[rstest]
	fn test_inject_wasm_script_case_insensitive_body() {
		// Arrange
		let html = "<html><body><h1>Hello</h1></BODY></html>";
		let entry = WasmEntry {
			js_file: "app.js".to_string(),
			wasm_file: "app_bg.wasm".to_string(),
		};

		// Act
		let result = StaticFilesMiddleware::inject_wasm_script(html, &entry, "/", None);

		// Assert — generated HTML with dynamic URLs
		assert!(result.contains("<!-- Reinhardt WASM Auto-Loader -->"));
		assert!(result.contains("</BODY></html>"));
	}

	#[rstest]
	fn test_inject_wasm_script_unicode_before_uppercase_body() {
		// Arrange
		let html = "<html><body><h1>İstanbul</h1></BODY></html>";
		let entry = WasmEntry {
			js_file: "app.js".to_string(),
			wasm_file: "app_bg.wasm".to_string(),
		};

		// Act
		let result = StaticFilesMiddleware::inject_wasm_script(html, &entry, "/", None);

		// Assert
		let expected = "<html><body><h1>İstanbul</h1>\n<!-- Reinhardt WASM Auto-Loader -->\n<script type=\"module\">\nconst { default: init } = await import('/app.js');\nawait init({ module_or_path: '/app_bg.wasm' });\n</script>\n</BODY></html>";
		assert_eq!(result, expected);
	}

	#[rstest]
	fn test_inject_wasm_script_no_body_tag_appends() {
		// Arrange
		let html = "<html><h1>No body tag</h1></html>";
		let entry = WasmEntry {
			js_file: "app.js".to_string(),
			wasm_file: "app_bg.wasm".to_string(),
		};

		// Act
		let result = StaticFilesMiddleware::inject_wasm_script(html, &entry, "/", None);

		// Assert — generated HTML with dynamic URLs
		assert!(result.ends_with("</script>\n"));
		assert!(result.contains("<!-- Reinhardt WASM Auto-Loader -->"));
	}

	#[rstest]
	fn test_inject_trusted_html_fragment_before_body() {
		// Arrange
		let html = "<html><body><h1>Hello</h1></body></html>";
		let fragment = "\n<script>window.__hmr = true;</script>\n";

		// Act
		let result = StaticFilesMiddleware::inject_trusted_html_fragment(html, fragment);

		// Assert
		assert_eq!(
			result,
			"<html><body><h1>Hello</h1>\n<script>window.__hmr = true;</script>\n</body></html>"
		);
	}

	#[rstest]
	fn test_inject_trusted_html_fragment_unicode_before_uppercase_body() {
		// Arrange
		let html = "<html><body><h1>İstanbul</h1></BODY></html>";
		let fragment = "\n<script>window.__hmr = true;</script>\n";

		// Act
		let result = StaticFilesMiddleware::inject_trusted_html_fragment(html, fragment);

		// Assert
		assert_eq!(
			result,
			"<html><body><h1>İstanbul</h1>\n<script>window.__hmr = true;</script>\n</BODY></html>"
		);
	}

	#[rstest]
	fn test_inject_trusted_html_fragment_appends_without_body() {
		// Arrange
		let html = "<html><h1>Hello</h1></html>";
		let fragment = "\n<script>window.__hmr = true;</script>\n";

		// Act
		let result = StaticFilesMiddleware::inject_trusted_html_fragment(html, fragment);

		// Assert
		assert_eq!(
			result,
			"<html><h1>Hello</h1></html>\n<script>window.__hmr = true;</script>\n"
		);
	}

	#[rstest]
	fn test_inject_wasm_script_with_manifest() {
		// Arrange
		let html = "<html><body></body></html>";
		let entry = WasmEntry {
			js_file: "app.js".to_string(),
			wasm_file: "app_bg.wasm".to_string(),
		};
		let mut manifest = HashMap::new();
		manifest.insert("app.js".to_string(), "app.h4sh.js".to_string());
		manifest.insert("app_bg.wasm".to_string(), "app_bg.h4sh.wasm".to_string());

		// Act
		let result = StaticFilesMiddleware::inject_wasm_script(html, &entry, "/", Some(&manifest));

		// Assert — generated HTML with dynamic URLs
		assert!(result.contains("await import('/app.h4sh.js')"));
		assert!(result.contains("await init({ module_or_path: '/app_bg.h4sh.wasm' })"));
	}

	#[rstest]
	fn test_inject_wasm_script_with_url_prefix() {
		// Arrange
		let html = "<html><body></body></html>";
		let entry = WasmEntry {
			js_file: "app.js".to_string(),
			wasm_file: "app_bg.wasm".to_string(),
		};

		// Act
		let result = StaticFilesMiddleware::inject_wasm_script(html, &entry, "/static/", None);

		// Assert — generated HTML with dynamic URLs
		assert!(result.contains("await import('/static/app.js')"));
		assert!(result.contains("await init({ module_or_path: '/static/app_bg.wasm' })"));
	}

	#[rstest]
	fn test_detect_wasm_entry_fallback_with_path_separator() {
		// Arrange
		let dir = tempfile::tempdir().unwrap();
		let sub = dir.path().join("pkg");
		std::fs::create_dir_all(&sub).unwrap();
		std::fs::write(sub.join("my_app.js"), "// js").unwrap();
		std::fs::write(sub.join("my_app_bg.wasm"), [0u8; 4]).unwrap();
		let config = StaticFilesConfig::new(dir.path()).wasm_entry("pkg/my_app.js");

		// Act
		let entry = StaticFilesMiddleware::detect_wasm_entry(&config);

		// Assert
		let entry = entry.expect("should resolve path with separator");
		assert_eq!(entry.js_file, "pkg/my_app.js");
		assert_eq!(entry.wasm_file, "pkg/my_app_bg.wasm");
	}

	#[rstest]
	#[should_panic(expected = "path traversal")]
	fn test_config_wasm_entry_rejects_path_traversal() {
		// Arrange & Act & Assert
		StaticFilesConfig::new("dist").wasm_entry("../../etc/passwd.js");
	}

	#[rstest]
	#[should_panic(expected = "must not be empty")]
	fn test_config_wasm_entry_rejects_empty_string() {
		// Arrange & Act & Assert
		StaticFilesConfig::new("dist").wasm_entry("");
	}

	#[rstest]
	fn test_resolve_wasm_url_rejects_unsafe_manifest_values() {
		// Arrange
		let mut manifest = HashMap::new();
		manifest.insert("app.js".to_string(), "');alert('xss".to_string());

		// Act
		let url = StaticFilesMiddleware::resolve_wasm_url("app.js", "/", Some(&manifest));

		// Assert — falls back to original filename due to unsafe manifest value
		assert_eq!(url, "/app.js");
	}

	#[rstest]
	#[tokio::test]
	async fn test_serve_spa_fallback_auto_injects_wasm() {
		// Arrange
		let dir = tempfile::tempdir().unwrap();
		std::fs::write(
			dir.path().join("index.html"),
			"<html><body><h1>App</h1></body></html>",
		)
		.unwrap();
		std::fs::write(dir.path().join("my_app.js"), "// js").unwrap();
		std::fs::write(dir.path().join("my_app_bg.wasm"), [0u8; 4]).unwrap();

		let config = StaticFilesConfig::new(dir.path());
		let middleware = StaticFilesMiddleware::new(config);

		// Act
		let response = middleware.serve_spa_fallback().await;

		// Assert — generated HTML with dynamic URLs
		let response = response.expect("should return Some");
		let body = std::str::from_utf8(&response.body).unwrap();
		assert!(body.contains("<!-- Reinhardt WASM Auto-Loader -->"));
		assert!(body.contains("await import('/my_app.js')"));
		assert!(body.contains("await init({ module_or_path: '/my_app_bg.wasm' })"));
		assert!(body.contains("</body></html>"));
	}

	#[rstest]
	#[tokio::test]
	async fn test_serve_spa_fallback_resolves_static_url_templates() {
		// Arrange
		let directory = tempfile::tempdir().unwrap();
		std::fs::write(
			directory.path().join("index.html"),
			"<html><head><link rel=\"stylesheet\" href=\"{{ static_url(\"__reinhardt__/components.css\") }}\"></head><body></body></html>",
		)
		.unwrap();
		let config = StaticFilesConfig::new(directory.path())
			.auto_inject_wasm(false)
			.template_static_config(crate::staticfiles::TemplateStaticConfig::new(
				"/assets/".to_string(),
			));
		let middleware = StaticFilesMiddleware::new(config);

		// Act
		let response = middleware.serve_spa_fallback().await.unwrap();

		// Assert
		let body = std::str::from_utf8(&response.body).unwrap();
		assert_eq!(
			body,
			"<html><head><link rel=\"stylesheet\" href=\"/assets/__reinhardt__/components.css\"></head><body></body></html>"
		);
	}

	#[rstest]
	#[tokio::test]
	async fn test_try_serve_directory_index_auto_injects_wasm() {
		// Arrange
		let dir = tempfile::tempdir().unwrap();
		std::fs::write(
			dir.path().join("index.html"),
			"<html><body><h1>App</h1></body></html>",
		)
		.unwrap();
		std::fs::write(dir.path().join("my_app.js"), "// js").unwrap();
		std::fs::write(dir.path().join("my_app_bg.wasm"), [0u8; 4]).unwrap();

		let config = StaticFilesConfig::new(dir.path());
		let middleware = StaticFilesMiddleware::new(config);

		// Act
		let response = middleware.try_serve("/").await;

		// Assert
		let response = response.expect("directory index should be served");
		let body = std::str::from_utf8(&response.body).unwrap();
		assert!(body.contains("<!-- Reinhardt WASM Auto-Loader -->"));
		assert!(body.contains("await import('/my_app.js')"));
		assert!(body.contains("await init({ module_or_path: '/my_app_bg.wasm' })"));
	}

	#[rstest]
	#[tokio::test]
	async fn test_try_serve_directory_index_auto_injects_wasm_without_spa_mode() {
		// Arrange
		let dir = tempfile::tempdir().unwrap();
		let html = "<html><body><h1>App</h1></body></html>";
		std::fs::write(dir.path().join("index.html"), html).unwrap();
		std::fs::write(dir.path().join("my_app.js"), "// js").unwrap();
		std::fs::write(dir.path().join("my_app_bg.wasm"), [0u8; 4]).unwrap();

		let config = StaticFilesConfig::new(dir.path()).spa_mode(false);
		let middleware = StaticFilesMiddleware::new(config);

		// Act
		let response = middleware.try_serve("/").await;

		// Assert
		let response = response.expect("directory index should be served");
		let body = std::str::from_utf8(&response.body).unwrap();
		assert!(body.contains("<!-- Reinhardt WASM Auto-Loader -->"));
		assert!(body.contains("await import('/my_app.js')"));
		assert!(body.contains("await init({ module_or_path: '/my_app_bg.wasm' })"));
		assert!(body.contains("<h1>App</h1>"));
		assert!(body.contains("</body></html>"));
	}

	#[rstest]
	#[tokio::test]
	async fn test_serve_spa_fallback_no_inject_when_disabled() {
		// Arrange
		let dir = tempfile::tempdir().unwrap();
		std::fs::write(
			dir.path().join("index.html"),
			"<html><body><h1>App</h1></body></html>",
		)
		.unwrap();
		std::fs::write(dir.path().join("my_app.js"), "// js").unwrap();
		std::fs::write(dir.path().join("my_app_bg.wasm"), [0u8; 4]).unwrap();

		let config = StaticFilesConfig::new(dir.path()).auto_inject_wasm(false);
		let middleware = StaticFilesMiddleware::new(config);

		// Act
		let response = middleware.serve_spa_fallback().await;

		// Assert
		let response = response.expect("should return Some");
		let body = std::str::from_utf8(&response.body).unwrap();
		assert!(!body.contains("Reinhardt WASM Auto-Loader"));
		assert_eq!(body, "<html><body><h1>App</h1></body></html>");
	}

	#[rstest]
	#[tokio::test]
	async fn test_serve_spa_fallback_etag_reflects_injected_content() {
		// Arrange
		let dir = tempfile::tempdir().unwrap();
		std::fs::write(dir.path().join("index.html"), "<html><body></body></html>").unwrap();
		std::fs::write(dir.path().join("my_app.js"), "// js").unwrap();
		std::fs::write(dir.path().join("my_app_bg.wasm"), [0u8; 4]).unwrap();

		let config_with = StaticFilesConfig::new(dir.path());
		let mw_with = StaticFilesMiddleware::new(config_with);

		let config_without = StaticFilesConfig::new(dir.path()).auto_inject_wasm(false);
		let mw_without = StaticFilesMiddleware::new(config_without);

		// Act
		let resp_with = mw_with.serve_spa_fallback().await.unwrap();
		let resp_without = mw_without.serve_spa_fallback().await.unwrap();

		// Assert — ETags must differ because content differs after injection
		let etag_with = resp_with.headers.get("ETag").unwrap();
		let etag_without = resp_without.headers.get("ETag").unwrap();
		assert_ne!(etag_with, etag_without);
	}

	#[rstest]
	#[tokio::test]
	async fn test_serve_spa_fallback_no_inject_when_spa_mode_false() {
		// Arrange — spa_mode gate is in process(), not serve_spa_fallback()
		// This test verifies that serve_spa_fallback still works independently
		let dir = tempfile::tempdir().unwrap();
		std::fs::write(dir.path().join("index.html"), "<html><body></body></html>").unwrap();

		let config = StaticFilesConfig::new(dir.path()).spa_mode(false);
		let middleware = StaticFilesMiddleware::new(config);

		// Act — calling serve_spa_fallback directly bypasses the spa_mode check in process()
		let response = middleware.serve_spa_fallback().await;

		// Assert — response is still produced (spa_mode gating is in process())
		assert!(response.is_some());
	}

	#[rstest]
	#[tokio::test]
	async fn test_serve_spa_fallback_invalid_utf8_serves_raw() {
		// Arrange
		let dir = tempfile::tempdir().unwrap();
		// Write invalid UTF-8 content as an index file
		let invalid_bytes: Vec<u8> = vec![0xFF, 0xFE, 0x00, 0x3C, 0x68, 0x74, 0x6D, 0x6C];
		std::fs::write(dir.path().join("index.html"), &invalid_bytes).unwrap();
		std::fs::write(dir.path().join("my_app.js"), "// js").unwrap();
		std::fs::write(dir.path().join("my_app_bg.wasm"), [0u8; 4]).unwrap();

		let config = StaticFilesConfig::new(dir.path());
		let middleware = StaticFilesMiddleware::new(config);

		// Act
		let response = middleware.serve_spa_fallback().await;

		// Assert — should serve raw content without injection
		let response = response.expect("should return Some");
		assert_eq!(response.body, invalid_bytes);
	}

	#[rstest]
	#[tokio::test]
	async fn test_serve_spa_fallback_preserves_content_type_and_cache_headers() {
		// Arrange
		let dir = tempfile::tempdir().unwrap();
		std::fs::write(dir.path().join("index.html"), "<html><body></body></html>").unwrap();
		std::fs::write(dir.path().join("my_app.js"), "// js").unwrap();
		std::fs::write(dir.path().join("my_app_bg.wasm"), [0u8; 4]).unwrap();

		let config = StaticFilesConfig::new(dir.path());
		let middleware = StaticFilesMiddleware::new(config);

		// Act
		let response = middleware.serve_spa_fallback().await;

		// Assert
		let response = response.expect("should return Some");
		assert_eq!(response.headers.get("Content-Type").unwrap(), "text/html");
		assert!(response.headers.contains_key("ETag"));
		assert!(response.headers.contains_key("Cache-Control"));
	}

	// Mock handler used by passthrough tests to detect fall-through. Returns
	// a fixed body so the test can distinguish a served-by-middleware response
	// from a forwarded-to-next response.
	struct PassthroughProbeHandler;

	#[async_trait]
	impl Handler for PassthroughProbeHandler {
		async fn handle(&self, _request: Request) -> Result<Response> {
			Ok(Response::ok().with_body("from-next-handler"))
		}
	}

	fn build_request(path: &str) -> Request {
		use bytes::Bytes;
		use hyper::{HeaderMap, Method, Version};
		Request::builder()
			.method(Method::GET)
			.uri(path)
			.version(Version::HTTP_11)
			.headers(HeaderMap::new())
			.body(Bytes::new())
			.build()
			.unwrap()
	}

	#[tokio::test]
	async fn test_passthrough_prefix_falls_through_to_next_handler() {
		// Arrange
		let dir = tempfile::tempdir().unwrap();
		// Place a colliding file under the middleware's root_dir to prove the
		// passthrough rule wins over an existing on-disk match.
		std::fs::create_dir_all(dir.path().join("admin")).unwrap();
		std::fs::write(dir.path().join("admin/foo.css"), "body { color: red }").unwrap();

		let config = StaticFilesConfig::new(dir.path())
			.url_prefix("/static/")
			.spa_mode(false)
			.passthrough_prefixes(vec!["/static/admin/".to_string()]);
		let middleware = StaticFilesMiddleware::new(config);
		let next: Arc<dyn Handler> = Arc::new(PassthroughProbeHandler);

		// Act
		let response = middleware
			.process(build_request("/static/admin/foo.css"), next)
			.await
			.unwrap();

		// Assert
		let body = String::from_utf8(response.body.to_vec()).unwrap();
		assert_eq!(
			body, "from-next-handler",
			"passthrough prefix must bypass the middleware even when a colliding file exists"
		);
	}

	#[rstest]
	#[case("/static//admin/foo.css")]
	#[case("/static/./admin/foo.css")]
	#[tokio::test]
	async fn test_passthrough_prefix_normalized_variants_fall_through(#[case] request_path: &str) {
		// Arrange
		let dir = tempfile::tempdir().unwrap();
		std::fs::create_dir_all(dir.path().join("admin")).unwrap();
		std::fs::write(dir.path().join("admin/foo.css"), "outer-collision").unwrap();

		let config = StaticFilesConfig::new(dir.path())
			.url_prefix("/static/")
			.spa_mode(false)
			.passthrough_prefixes(vec!["/static/admin/".to_string()]);
		let middleware = StaticFilesMiddleware::new(config);
		let next: Arc<dyn Handler> = Arc::new(PassthroughProbeHandler);

		// Act
		let response = middleware
			.process(build_request(request_path), next)
			.await
			.unwrap();

		// Assert
		let body = String::from_utf8(response.body.to_vec()).unwrap();
		assert_eq!(
			body, "from-next-handler",
			"normalized passthrough variants must bypass colliding root_dir files"
		);
	}

	#[rstest]
	#[case("/static/admin/.")]
	#[case("/static/admin//.")]
	#[tokio::test]
	async fn test_passthrough_prefix_trailing_dot_variants_fall_through(
		#[case] request_path: &str,
	) {
		// Arrange
		let dir = tempfile::tempdir().unwrap();
		std::fs::create_dir_all(dir.path().join("admin")).unwrap();
		std::fs::write(dir.path().join("admin/index.html"), "outer-index-collision").unwrap();

		let config = StaticFilesConfig::new(dir.path())
			.url_prefix("/static/")
			.spa_mode(false)
			.passthrough_prefixes(vec!["/static/admin/".to_string()]);
		let middleware = StaticFilesMiddleware::new(config);
		let next: Arc<dyn Handler> = Arc::new(PassthroughProbeHandler);

		// Act
		let response = middleware
			.process(build_request(request_path), next)
			.await
			.unwrap();

		// Assert
		let body = String::from_utf8(response.body.to_vec()).unwrap();
		assert_eq!(
			body, "from-next-handler",
			"trailing dot passthrough variants must bypass colliding directory indexes"
		);
	}

	#[tokio::test]
	async fn test_passthrough_prefix_does_not_affect_non_matching_path() {
		// Arrange
		let dir = tempfile::tempdir().unwrap();
		std::fs::create_dir_all(dir.path().join("css")).unwrap();
		std::fs::write(dir.path().join("css/style.css"), "body { color: blue }").unwrap();

		let config = StaticFilesConfig::new(dir.path())
			.url_prefix("/static/")
			.spa_mode(false)
			.passthrough_prefixes(vec!["/static/admin/".to_string()]);
		let middleware = StaticFilesMiddleware::new(config);
		let next: Arc<dyn Handler> = Arc::new(PassthroughProbeHandler);

		// Act
		let response = middleware
			.process(build_request("/static/css/style.css"), next)
			.await
			.unwrap();

		// Assert
		let body = String::from_utf8(response.body.to_vec()).unwrap();
		assert_eq!(
			body, "body { color: blue }",
			"non-passthrough paths must still be served from root_dir"
		);
		assert_eq!(response.headers.get("Content-Type").unwrap(), "text/css");
	}

	#[tokio::test]
	async fn test_passthrough_prefix_empty_means_no_bypass() {
		// Arrange
		let dir = tempfile::tempdir().unwrap();
		std::fs::create_dir_all(dir.path().join("admin")).unwrap();
		std::fs::write(dir.path().join("admin/foo.css"), "/* served */").unwrap();

		let config = StaticFilesConfig::new(dir.path())
			.url_prefix("/static/")
			.spa_mode(false);
		// passthrough_prefixes defaults to vec![]
		let middleware = StaticFilesMiddleware::new(config);
		let next: Arc<dyn Handler> = Arc::new(PassthroughProbeHandler);

		// Act
		let response = middleware
			.process(build_request("/static/admin/foo.css"), next)
			.await
			.unwrap();

		// Assert
		let body = String::from_utf8(response.body.to_vec()).unwrap();
		assert_eq!(
			body, "/* served */",
			"with empty passthrough_prefixes the file under root_dir wins"
		);
	}

	const TEST_CSP: &str = "default-src 'self'; frame-ancestors 'none'";

	/// Static root with a hashed-free asset and an `index.html` shell, used by
	/// the response header tests.
	#[fixture]
	fn spa_root() -> tempfile::TempDir {
		let dir = tempfile::tempdir().unwrap();
		std::fs::write(
			dir.path().join("index.html"),
			"<html><body>shell</body></html>",
		)
		.unwrap();
		std::fs::write(dir.path().join("app.css"), "body { color: red }").unwrap();
		dir
	}

	fn response_header_names(response: &Response) -> Vec<String> {
		let mut names: Vec<String> = response
			.headers
			.keys()
			.map(|name| name.as_str().to_owned())
			.collect();
		names.sort();
		names
	}

	#[rstest]
	fn test_response_header_builders_insert_and_replace() {
		// Arrange
		let mut replacement = HeaderMap::new();
		replacement.insert(
			http::header::REFERRER_POLICY,
			HeaderValue::from_static("no-referrer"),
		);

		// Act
		let single = StaticFilesConfig::new("dist")
			.response_header(
				http::header::X_FRAME_OPTIONS,
				HeaderValue::from_static("SAMEORIGIN"),
			)
			.response_header(
				http::header::X_FRAME_OPTIONS,
				HeaderValue::from_static("DENY"),
			);
		let replaced = single.clone().response_headers(replacement.clone());

		// Assert
		assert_eq!(single.response_headers.len(), 1);
		assert_eq!(
			single.response_headers[http::header::X_FRAME_OPTIONS],
			"DENY"
		);
		assert_eq!(replaced.response_headers, replacement);
	}

	#[rstest]
	#[case::file("/app.css", "body { color: red }")]
	#[case::directory_index("/", "<html><body>shell</body></html>")]
	#[case::spa_fallback("/dashboard/settings", "<html><body>shell</body></html>")]
	#[tokio::test]
	async fn test_response_headers_applied_to_served_responses(
		spa_root: tempfile::TempDir,
		#[case] request_path: &str,
		#[case] expected_body: &str,
	) {
		// Arrange
		let config = StaticFilesConfig::new(spa_root.path())
			.auto_inject_wasm(false)
			.response_header(
				http::header::CONTENT_SECURITY_POLICY,
				HeaderValue::from_static(TEST_CSP),
			)
			.response_header(
				http::header::X_CONTENT_TYPE_OPTIONS,
				HeaderValue::from_static("nosniff"),
			);
		let middleware = StaticFilesMiddleware::new(config);
		let next: Arc<dyn Handler> = Arc::new(PassthroughProbeHandler);

		// Act
		let response = middleware
			.process(build_request(request_path), next)
			.await
			.unwrap();

		// Assert
		assert_eq!(
			String::from_utf8(response.body.to_vec()).unwrap(),
			expected_body
		);
		assert_eq!(
			response.headers[http::header::CONTENT_SECURITY_POLICY],
			TEST_CSP
		);
		assert_eq!(
			response.headers[http::header::X_CONTENT_TYPE_OPTIONS],
			"nosniff"
		);
		assert!(response.headers.contains_key(http::header::ETAG));
	}

	#[rstest]
	#[tokio::test]
	async fn test_response_headers_not_applied_to_forwarded_responses(spa_root: tempfile::TempDir) {
		// Arrange
		let config = StaticFilesConfig::new(spa_root.path())
			.spa_mode(false)
			.response_header(
				http::header::CONTENT_SECURITY_POLICY,
				HeaderValue::from_static(TEST_CSP),
			);
		let middleware = StaticFilesMiddleware::new(config);
		let next: Arc<dyn Handler> = Arc::new(PassthroughProbeHandler);

		// Act
		let response = middleware
			.process(build_request("/api/items"), next)
			.await
			.unwrap();

		// Assert
		assert_eq!(
			String::from_utf8(response.body.to_vec()).unwrap(),
			"from-next-handler"
		);
		assert!(response.headers.is_empty());
	}

	#[rstest]
	#[tokio::test]
	async fn test_empty_response_headers_add_nothing(spa_root: tempfile::TempDir) {
		// Arrange
		let config = StaticFilesConfig::new(spa_root.path())
			.auto_inject_wasm(false)
			.cache_config(CacheControlConfig::disabled());
		let middleware = StaticFilesMiddleware::new(config);
		let next: Arc<dyn Handler> = Arc::new(PassthroughProbeHandler);

		// Act
		let asset = middleware
			.process(build_request("/app.css"), next.clone())
			.await
			.unwrap();
		let shell = middleware
			.process(build_request("/dashboard"), next)
			.await
			.unwrap();

		// Assert
		assert_eq!(response_header_names(&asset), ["content-type", "etag"]);
		assert_eq!(response_header_names(&shell), ["content-type", "etag"]);
	}

	#[rstest]
	#[tokio::test]
	async fn test_configured_response_header_overrides_middleware_header(
		spa_root: tempfile::TempDir,
	) {
		// Arrange
		let config = StaticFilesConfig::new(spa_root.path())
			.auto_inject_wasm(false)
			.cache_config(CacheControlConfig::new())
			.response_header(
				http::header::CACHE_CONTROL,
				HeaderValue::from_static("no-store"),
			);
		let middleware = StaticFilesMiddleware::new(config);
		let next: Arc<dyn Handler> = Arc::new(PassthroughProbeHandler);

		// Act
		let response = middleware
			.process(build_request("/app.css"), next)
			.await
			.unwrap();

		// Assert
		let cache_control: Vec<_> = response
			.headers
			.get_all(http::header::CACHE_CONTROL)
			.iter()
			.collect();
		assert_eq!(cache_control, [HeaderValue::from_static("no-store")]);
		assert_eq!(response.headers[http::header::CONTENT_TYPE], "text/css");
	}

	/// Builds a default (SPA mode) middleware whose root and nested `docs/`
	/// directory indexes are symlinks to a file outside `root_dir`.
	#[cfg(unix)]
	fn middleware_with_escaping_index_symlinks() -> (tempfile::TempDir, StaticFilesMiddleware) {
		let dir = tempfile::tempdir().unwrap();
		let outside = dir.path().join("outside.txt");
		std::fs::write(&outside, "outside secret").unwrap();
		let dist = dir.path().join("dist");
		std::fs::create_dir_all(dist.join("docs")).unwrap();
		std::os::unix::fs::symlink(&outside, dist.join("index.html")).unwrap();
		std::os::unix::fs::symlink(&outside, dist.join("docs/index.html")).unwrap();
		let middleware = StaticFilesMiddleware::new(StaticFilesConfig::new(&dist));
		(dir, middleware)
	}

	#[cfg(unix)]
	#[tokio::test]
	async fn test_serve_spa_fallback_rejects_index_symlink_outside_root() {
		// Arrange
		let (_dir, middleware) = middleware_with_escaping_index_symlinks();

		// Act
		let response = middleware.serve_spa_fallback().await;

		// Assert
		assert!(
			response.is_none(),
			"SPA fallback must not serve an index symlink that resolves outside root_dir"
		);
	}

	#[cfg(unix)]
	#[rstest]
	#[case::root_directory("/")]
	#[case::nested_directory("/docs/")]
	#[case::spa_route("/dashboard")]
	#[tokio::test]
	async fn test_process_never_serves_index_symlink_outside_root(#[case] request_path: &str) {
		// Arrange
		let (_dir, middleware) = middleware_with_escaping_index_symlinks();
		let next: Arc<dyn Handler> = Arc::new(PassthroughProbeHandler);

		// Act
		let response = middleware
			.process(build_request(request_path), next)
			.await
			.unwrap();

		// Assert
		let body = String::from_utf8(response.body.to_vec()).unwrap();
		assert_eq!(
			body, "from-next-handler",
			"an index symlink escaping root_dir must fall through instead of being served"
		);
	}

	#[rstest]
	#[case::exact("/docs", "/docs", true)]
	#[case::trailing_slash("/docs/", "/docs", true)]
	#[case::duplicate_slashes_and_dot("//docs/./", "/docs", true)]
	#[case::descendant_route("/docs/guide", "/docs", false)]
	#[case::sibling_prefix("/docs-v2", "/docs", false)]
	fn test_matches_excluded_exact_path(
		#[case] request_path: &str,
		#[case] exact_path: &str,
		#[case] expected: bool,
	) {
		assert_eq!(
			StaticFilesMiddleware::matches_excluded_exact_path(request_path, exact_path),
			expected
		);
	}
}
