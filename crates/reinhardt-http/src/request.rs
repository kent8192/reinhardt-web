mod body;
mod methods;
mod params;

use crate::extensions::Extensions;
use crate::observability::TrustedUpstreams;
use crate::path_params::PathParams;
use bytes::Bytes;
use hyper::{HeaderMap, Method, Uri, Version};
pub use params::QueryParams;
#[cfg(feature = "parsers")]
use reinhardt_core::parsers::parser::{ParsedData, Parser};
use std::net::SocketAddr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Clone)]
struct ResolvedPathParams(PathParams);

const BODY_UNCONSUMED_INLINE: u8 = 0;
const BODY_CONSUMED_INLINE: u8 = 1;
const BODY_PROMOTING: u8 = 2;
const BODY_SHARED: u8 = 3;

/// Zero-allocation inline one-shot body consumption state that promotes lazily
/// to a shared `Arc<AtomicBool>` only when [`Request::clone_for_di`] is called.
///
/// Ordinary requests (`RequestBuilder::build`, `Request::from_hyper_parts`) and
/// bodyless exception snapshots (`Request::clone_for_exception`) perform zero
/// heap allocations for consumption tracking.
pub(crate) struct BodyConsumedState {
	state: AtomicU8,
	shared: OnceLock<Arc<AtomicBool>>,
}

impl BodyConsumedState {
	#[inline]
	pub(crate) const fn new() -> Self {
		Self {
			state: AtomicU8::new(BODY_UNCONSUMED_INLINE),
			shared: OnceLock::new(),
		}
	}

	/// Atomically marks the body consumed, returning `true` if it was already
	/// consumed prior to this call.
	pub(crate) fn mark_consumed(&self) -> bool {
		loop {
			match self.state.load(Ordering::Acquire) {
				BODY_UNCONSUMED_INLINE => {
					if self
						.state
						.compare_exchange(
							BODY_UNCONSUMED_INLINE,
							BODY_CONSUMED_INLINE,
							Ordering::AcqRel,
							Ordering::Acquire,
						)
						.is_ok()
					{
						return false;
					}
				}
				BODY_CONSUMED_INLINE => return true,
				BODY_SHARED => {
					let shared = self
						.shared
						.get()
						.expect("shared AtomicBool initialized before BODY_SHARED transition");
					return shared.swap(true, Ordering::AcqRel);
				}
				BODY_PROMOTING => std::hint::spin_loop(),
				_ => unreachable!("invalid BodyConsumedState tag"),
			}
		}
	}

	/// Non-consuming check of whether the body has already been consumed.
	pub(crate) fn is_consumed(&self) -> bool {
		loop {
			match self.state.load(Ordering::Acquire) {
				BODY_UNCONSUMED_INLINE => return false,
				BODY_CONSUMED_INLINE => return true,
				BODY_SHARED => {
					let shared = self
						.shared
						.get()
						.expect("shared AtomicBool initialized before BODY_SHARED transition");
					return shared.load(Ordering::Acquire);
				}
				BODY_PROMOTING => std::hint::spin_loop(),
				_ => unreachable!("invalid BodyConsumedState tag"),
			}
		}
	}

	/// Promotes inline state to a shared `Arc<AtomicBool>` (if not already
	/// shared) and returns a sibling handle referencing the same flag.
	fn clone_shared(&self) -> Self {
		let arc = loop {
			match self.state.load(Ordering::Acquire) {
				BODY_SHARED => {
					break Arc::clone(
						self.shared
							.get()
							.expect("shared AtomicBool initialized before BODY_SHARED transition"),
					);
				}
				cur @ (BODY_UNCONSUMED_INLINE | BODY_CONSUMED_INLINE) => {
					if self
						.state
						.compare_exchange(cur, BODY_PROMOTING, Ordering::AcqRel, Ordering::Acquire)
						.is_ok()
					{
						let initial = cur == BODY_CONSUMED_INLINE;
						let created = Arc::new(AtomicBool::new(initial));
						let _ = self.shared.set(Arc::clone(&created));
						self.state.store(BODY_SHARED, Ordering::Release);
						break created;
					}
				}
				BODY_PROMOTING => std::hint::spin_loop(),
				_ => unreachable!("invalid BodyConsumedState tag"),
			}
		};
		let shared = OnceLock::new();
		let _ = shared.set(arc);
		Self {
			state: AtomicU8::new(BODY_SHARED),
			shared,
		}
	}
}

/// HTTP Request representation
pub struct Request {
	/// The HTTP method (GET, POST, PUT, etc.).
	pub method: Method,
	/// The request URI (path and query string).
	pub uri: Uri,
	/// The HTTP protocol version.
	pub version: Version,
	/// The request headers.
	pub headers: HeaderMap,
	body: Bytes,
	/// Path parameters extracted from the URL pattern.
	///
	/// Stored in URL pattern declaration order (see [`PathParams`]).
	pub path_params: PathParams,
	/// Query string parameters parsed lazily from the URI.
	pub query_params: QueryParams,
	/// Indicates if this request came over HTTPS
	pub is_secure: bool,
	/// Remote address of the client (if available)
	pub remote_addr: Option<SocketAddr>,
	/// Parsers for request body
	#[cfg(feature = "parsers")]
	parsers: Vec<Box<dyn Parser>>,
	/// Cached parsed data (lazy parsing)
	#[cfg(feature = "parsers")]
	parsed_data: Mutex<Option<ParsedData>>,
	/// Whether the body has been consumed (inline and zero-alloc by default;
	/// promoted lazily to a shared atomic flag across `clone_for_di` views;
	/// independent and zero-alloc for `clone_for_exception` snapshots).
	body_consumed: BodyConsumedState,
	/// Extensions for storing arbitrary typed data
	pub extensions: Extensions,
	/// Whether routing should publish a shared path-parameter snapshot for an
	/// installed exception handler.
	exception_handler_installed: bool,
}

/// Builder for constructing `Request` instances.
///
/// Provides a fluent API for building HTTP requests with optional parameters.
///
/// # Examples
///
/// ```
/// use reinhardt_http::Request;
/// use hyper::Method;
///
/// let request = Request::builder()
///     .method(Method::GET)
///     .uri("/api/users?page=1")
///     .build()
///     .unwrap();
///
/// assert_eq!(request.method, Method::GET);
/// assert_eq!(request.path(), "/api/users");
/// assert_eq!(request.query_params.get("page"), Some("1"));
/// ```
pub struct RequestBuilder {
	method: Method,
	uri: Option<Uri>,
	version: Version,
	headers: HeaderMap,
	body: Bytes,
	is_secure: bool,
	remote_addr: Option<SocketAddr>,
	path_params: PathParams,
	/// Captured error from invalid URI
	uri_error: Option<String>,
	/// Captured error from invalid header value
	header_error: Option<String>,
	#[cfg(feature = "parsers")]
	parsers: Vec<Box<dyn Parser>>,
}

impl Default for RequestBuilder {
	fn default() -> Self {
		Self {
			method: Method::GET,
			uri: None,
			version: Version::HTTP_11,
			headers: HeaderMap::new(),
			body: Bytes::new(),
			is_secure: false,
			remote_addr: None,
			path_params: PathParams::new(),
			uri_error: None,
			header_error: None,
			#[cfg(feature = "parsers")]
			parsers: Vec::new(),
		}
	}
}

impl RequestBuilder {
	/// Set the HTTP method.
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_http::Request;
	/// use hyper::Method;
	///
	/// let request = Request::builder()
	///     .method(Method::POST)
	///     .uri("/api/users")
	///     .build()
	///     .unwrap();
	///
	/// assert_eq!(request.method, Method::POST);
	/// ```
	pub fn method(mut self, method: Method) -> Self {
		self.method = method;
		self
	}

	/// Set the request URI.
	///
	/// Accepts either a `&str` or `Uri`. Query parameters are parsed on first access.
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_http::Request;
	/// use hyper::Method;
	///
	/// let request = Request::builder()
	///     .method(Method::GET)
	///     .uri("/api/users?page=1&limit=10")
	///     .build()
	///     .unwrap();
	///
	/// assert_eq!(request.path(), "/api/users");
	/// assert_eq!(request.query_params.get("page"), Some("1"));
	/// assert_eq!(request.query_params.get("limit"), Some("10"));
	/// ```
	pub fn uri<T>(mut self, uri: T) -> Self
	where
		T: TryInto<Uri>,
		T::Error: std::fmt::Display,
	{
		match uri.try_into() {
			Ok(uri) => {
				self.uri = Some(uri);
			}
			Err(e) => {
				self.uri_error = Some(format!("Invalid URI: {}", e));
			}
		}
		self
	}

	/// Set the HTTP version.
	///
	/// Defaults to HTTP/1.1 if not specified.
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_http::Request;
	/// use hyper::{Method, Version};
	///
	/// let request = Request::builder()
	///     .method(Method::GET)
	///     .uri("/api/users")
	///     .version(Version::HTTP_2)
	///     .build()
	///     .unwrap();
	///
	/// assert_eq!(request.version, Version::HTTP_2);
	/// ```
	pub fn version(mut self, version: Version) -> Self {
		self.version = version;
		self
	}

	/// Set the request headers.
	///
	/// Replaces all existing headers.
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_http::Request;
	/// use hyper::{Method, HeaderMap, header};
	///
	/// let mut headers = HeaderMap::new();
	/// headers.insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
	///
	/// let request = Request::builder()
	///     .method(Method::POST)
	///     .uri("/api/users")
	///     .headers(headers.clone())
	///     .build()
	///     .unwrap();
	///
	/// assert_eq!(request.headers.get(header::CONTENT_TYPE).unwrap(), "application/json");
	/// ```
	pub fn headers(mut self, headers: HeaderMap) -> Self {
		self.headers = headers;
		self
	}

	/// Add a single header to the request.
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_http::Request;
	/// use hyper::{Method, header};
	///
	/// let request = Request::builder()
	///     .method(Method::POST)
	///     .uri("/api/users")
	///     .header(header::CONTENT_TYPE, "application/json")
	///     .header(header::AUTHORIZATION, "Bearer token123")
	///     .build()
	///     .unwrap();
	///
	/// assert_eq!(request.headers.get(header::CONTENT_TYPE).unwrap(), "application/json");
	/// assert_eq!(request.headers.get(header::AUTHORIZATION).unwrap(), "Bearer token123");
	/// ```
	pub fn header<K, V>(mut self, key: K, value: V) -> Self
	where
		K: hyper::header::IntoHeaderName,
		V: TryInto<hyper::header::HeaderValue>,
		V::Error: std::fmt::Display,
	{
		match value.try_into() {
			Ok(val) => {
				self.headers.insert(key, val);
			}
			Err(e) => {
				self.header_error = Some(format!("Invalid header value: {}", e));
			}
		}
		self
	}

	/// Set the request body.
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_http::Request;
	/// use hyper::Method;
	/// use bytes::Bytes;
	///
	/// let body = Bytes::from(r#"{"name":"Alice"}"#);
	/// let request = Request::builder()
	///     .method(Method::POST)
	///     .uri("/api/users")
	///     .body(body.clone())
	///     .build()
	///     .unwrap();
	///
	/// assert_eq!(request.body(), &body);
	/// ```
	pub fn body(mut self, body: Bytes) -> Self {
		self.body = body;
		self
	}

	/// Set whether the request is secure (HTTPS).
	///
	/// Defaults to `false` if not specified.
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_http::Request;
	/// use hyper::Method;
	///
	/// let request = Request::builder()
	///     .method(Method::GET)
	///     .uri("/")
	///     .secure(true)
	///     .build()
	///     .unwrap();
	///
	/// assert!(request.is_secure());
	/// assert_eq!(request.scheme(), "https");
	/// ```
	pub fn secure(mut self, is_secure: bool) -> Self {
		self.is_secure = is_secure;
		self
	}

	/// Set the remote address of the client.
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_http::Request;
	/// use hyper::Method;
	/// use std::net::{SocketAddr, IpAddr, Ipv4Addr};
	///
	/// let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)), 8080);
	/// let request = Request::builder()
	///     .method(Method::GET)
	///     .uri("/")
	///     .remote_addr(addr)
	///     .build()
	///     .unwrap();
	///
	/// assert_eq!(request.remote_addr, Some(addr));
	/// ```
	pub fn remote_addr(mut self, addr: SocketAddr) -> Self {
		self.remote_addr = Some(addr);
		self
	}

	/// Add a parser to the request.
	///
	/// Parsers are used to parse the request body into specific formats.
	/// The parser will be boxed internally.
	///
	/// # Examples
	///
	/// ```ignore
	/// use reinhardt_http::Request;
	/// use hyper::Method;
	///
	/// let request = Request::builder()
	///     .method(Method::POST)
	///     .uri("/api/users")
	///     .parser(JsonParser::new())
	///     .build()
	///     .unwrap();
	/// ```
	#[cfg(feature = "parsers")]
	pub fn parser<P: Parser + 'static>(mut self, parser: P) -> Self {
		self.parsers.push(Box::new(parser));
		self
	}

	/// Set path parameters (used for testing views without router).
	///
	/// This is primarily useful in test environments where you need to simulate
	/// path parameters that would normally be extracted by the router. Accepts
	/// any value that can be converted into [`PathParams`], including a
	/// `HashMap<String, String>` (note: converting from a `HashMap` does not
	/// preserve ordering — pass a `Vec<(String, String)>` or [`PathParams`]
	/// directly when ordering matters).
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_http::Request;
	/// use hyper::Method;
	/// use std::collections::HashMap;
	///
	/// let mut params = HashMap::new();
	/// params.insert("id".to_string(), "42".to_string());
	///
	/// let request = Request::builder()
	///     .method(Method::GET)
	///     .uri("/api/users/42")
	///     .path_params(params)
	///     .build()
	///     .unwrap();
	///
	/// assert_eq!(request.path_params.get("id"), Some("42"));
	/// ```
	pub fn path_params(mut self, params: impl Into<PathParams>) -> Self {
		self.path_params = params.into();
		self
	}

	/// Build the final `Request` instance.
	///
	/// Returns an error if the URI is missing.
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_http::Request;
	/// use hyper::Method;
	///
	/// let request = Request::builder()
	///     .method(Method::GET)
	///     .uri("/api/users")
	///     .build()
	///     .unwrap();
	///
	/// assert_eq!(request.method, Method::GET);
	/// assert_eq!(request.path(), "/api/users");
	/// ```
	pub fn build(self) -> Result<Request, String> {
		// Report captured errors from builder methods
		if let Some(err) = self.uri_error {
			return Err(err);
		}
		if let Some(err) = self.header_error {
			return Err(err);
		}
		let uri = self.uri.ok_or_else(|| "URI is required".to_string())?;
		let query_params = QueryParams::from_uri(&uri);

		Ok(Request {
			method: self.method,
			uri,
			version: self.version,
			headers: self.headers,
			body: self.body,
			path_params: self.path_params,
			query_params,
			is_secure: self.is_secure,
			remote_addr: self.remote_addr,
			#[cfg(feature = "parsers")]
			parsers: self.parsers,
			#[cfg(feature = "parsers")]
			parsed_data: Mutex::new(None),
			body_consumed: BodyConsumedState::new(),
			extensions: Extensions::new(),
			exception_handler_installed: false,
		})
	}
}

impl Request {
	/// Create a new `RequestBuilder`.
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_http::Request;
	/// use hyper::Method;
	///
	/// let request = Request::builder()
	///     .method(Method::GET)
	///     .uri("/api/users")
	///     .build()
	///     .unwrap();
	///
	/// assert_eq!(request.method, Method::GET);
	/// ```
	pub fn builder() -> RequestBuilder {
		RequestBuilder::default()
	}

	/// Create a request from already-validated HTTP parser parts.
	///
	/// This constructor is intended for server adapters that receive typed
	/// Hyper request parts. Use [`Request::builder()`] when constructing a
	/// request from user-provided string inputs that still need validation.
	pub fn from_hyper_parts(
		method: Method,
		uri: Uri,
		version: Version,
		headers: HeaderMap,
		body: Bytes,
		is_secure: bool,
		remote_addr: Option<SocketAddr>,
	) -> Self {
		let query_params = QueryParams::from_uri(&uri);

		Self {
			method,
			uri,
			version,
			headers,
			body,
			path_params: PathParams::new(),
			query_params,
			is_secure,
			remote_addr,
			#[cfg(feature = "parsers")]
			parsers: Vec::new(),
			#[cfg(feature = "parsers")]
			parsed_data: Mutex::new(None),
			body_consumed: BodyConsumedState::new(),
			extensions: Extensions::new(),
			exception_handler_installed: false,
		}
	}

	/// Set the DI context for this request (used by routers with dependency injection)
	///
	/// This method stores the DI context in the request's extensions,
	/// allowing handlers to access dependency injection services.
	///
	/// The context will be wrapped in an Arc internally for efficient sharing.
	/// The DI context type is generic to avoid circular dependencies.
	///
	/// # Examples
	///
	/// ```rust,no_run
	/// use reinhardt_http::Request;
	/// use hyper::Method;
	///
	/// # struct DummyDiContext;
	/// let mut request = Request::builder()
	///     .method(Method::GET)
	///     .uri("/")
	///     .build()
	///     .unwrap();
	///
	/// let di_ctx = DummyDiContext;
	/// request.set_di_context(di_ctx);
	/// ```
	pub fn set_di_context<T: Send + Sync + 'static>(&mut self, ctx: T) {
		self.extensions.insert(Arc::new(ctx));
	}

	/// Installs an exception handler and enables routing-context snapshots.
	#[doc(hidden)]
	pub fn install_exception_handler(&mut self, handler: Arc<dyn crate::ExceptionHandler>) {
		self.extensions.insert(handler);
		self.exception_handler_installed = true;
	}

	/// Replaces the path parameters after a router resolves a request.
	///
	/// When an exception handler is installed, the resolved values are also kept
	/// in the shared extensions store so a context captured before routing can
	/// refresh its copied fields.
	#[doc(hidden)]
	pub fn set_path_params(&mut self, params: PathParams) {
		self.path_params = params;
		if self.exception_handler_installed {
			self.extensions
				.insert(ResolvedPathParams(self.path_params.clone()));
		}
	}

	/// Refreshes copied path parameters from the shared routing context.
	///
	/// Exception handlers call this after an inner router has consumed the
	/// original request and populated its resolved parameters.
	#[doc(hidden)]
	pub fn sync_path_params_from_shared_state(&mut self) {
		if let Some(params) = self.extensions.get::<ResolvedPathParams>() {
			self.path_params = params.0;
		}
	}

	/// Get the DI context from this request
	///
	/// Returns `None` if no DI context was set.
	///
	/// The DI context type is generic to avoid circular dependencies.
	/// Returns a reference to the context.
	///
	/// # Examples
	///
	/// ```rust,no_run
	/// use reinhardt_http::Request;
	/// use hyper::Method;
	///
	/// # struct DummyDiContext;
	/// let mut request = Request::builder()
	///     .method(Method::GET)
	///     .uri("/")
	///     .build()
	///     .unwrap();
	///
	/// let di_ctx = DummyDiContext;
	/// request.set_di_context(di_ctx);
	///
	/// let ctx = request.get_di_context::<DummyDiContext>();
	/// assert!(ctx.is_some());
	/// ```
	pub fn get_di_context<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
		self.extensions.get::<Arc<T>>()
	}

	/// Extract Bearer token from Authorization header
	///
	/// Extracts JWT or other bearer tokens from the Authorization header.
	/// Returns `None` if the header is missing or not in "Bearer `<token>`" format.
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_http::Request;
	/// use hyper::{Method, Version, HeaderMap, header};
	/// use bytes::Bytes;
	///
	/// let mut headers = HeaderMap::new();
	/// headers.insert(
	///     header::AUTHORIZATION,
	///     "Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9".parse().unwrap()
	/// );
	///
	/// let request = Request::builder()
	///     .method(Method::GET)
	///     .uri("/")
	///     .version(Version::HTTP_11)
	///     .headers(headers)
	///     .body(Bytes::new())
	///     .build()
	///     .unwrap();
	///
	/// let token = request.extract_bearer_token();
	/// assert_eq!(token, Some("eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9".to_string()));
	/// ```
	///
	/// # Missing or invalid header
	///
	/// ```
	/// use reinhardt_http::Request;
	/// use hyper::{Method, Version, HeaderMap};
	/// use bytes::Bytes;
	///
	/// let request = Request::builder()
	///     .method(Method::GET)
	///     .uri("/")
	///     .version(Version::HTTP_11)
	///     .headers(HeaderMap::new())
	///     .body(Bytes::new())
	///     .build()
	///     .unwrap();
	///
	/// let token = request.extract_bearer_token();
	/// assert_eq!(token, None);
	/// ```
	pub fn extract_bearer_token(&self) -> Option<String> {
		self.headers
			.get(hyper::header::AUTHORIZATION)
			.and_then(|value| value.to_str().ok())
			.and_then(|auth_str| auth_str.strip_prefix("Bearer ").map(|s| s.to_string()))
	}

	/// Get a specific header value from the request
	///
	/// Returns `None` if the header is missing or cannot be converted to a string.
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_http::Request;
	/// use hyper::{Method, Version, HeaderMap, header};
	/// use bytes::Bytes;
	///
	/// let mut headers = HeaderMap::new();
	/// headers.insert(
	///     header::USER_AGENT,
	///     "Mozilla/5.0".parse().unwrap()
	/// );
	///
	/// let request = Request::builder()
	///     .method(Method::GET)
	///     .uri("/")
	///     .version(Version::HTTP_11)
	///     .headers(headers)
	///     .body(Bytes::new())
	///     .build()
	///     .unwrap();
	///
	/// let user_agent = request.get_header("user-agent");
	/// assert_eq!(user_agent, Some("Mozilla/5.0".to_string()));
	/// ```
	///
	/// # Missing header
	///
	/// ```
	/// use reinhardt_http::Request;
	/// use hyper::{Method, Version, HeaderMap};
	/// use bytes::Bytes;
	///
	/// let request = Request::builder()
	///     .method(Method::GET)
	///     .uri("/")
	///     .version(Version::HTTP_11)
	///     .headers(HeaderMap::new())
	///     .body(Bytes::new())
	///     .build()
	///     .unwrap();
	///
	/// let header = request.get_header("x-custom-header");
	/// assert_eq!(header, None);
	/// ```
	pub fn get_header(&self, name: &str) -> Option<String> {
		self.headers
			.get(name)
			.and_then(|value| value.to_str().ok())
			.map(|s| s.to_string())
	}

	/// Extract client IP address from the request
	///
	/// Only trusts proxy headers (X-Forwarded-For, X-Real-IP) when the request
	/// originates from a configured trusted upstream. Without trusted upstreams,
	/// falls back to the actual connection address.
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_http::{Request, TrustedUpstreams};
	/// use hyper::{Method, Version, HeaderMap, header};
	/// use bytes::Bytes;
	/// use std::net::{SocketAddr, IpAddr, Ipv4Addr};
	///
	/// let proxy_ip = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
	/// let mut headers = HeaderMap::new();
	/// headers.insert(
	///     header::HeaderName::from_static("x-forwarded-for"),
	///     "203.0.113.1, 198.51.100.1".parse().unwrap()
	/// );
	///
	/// let request = Request::builder()
	///     .method(Method::GET)
	///     .uri("/")
	///     .version(Version::HTTP_11)
	///     .headers(headers)
	///     .remote_addr(SocketAddr::new(proxy_ip, 8080))
	///     .body(Bytes::new())
	///     .build()
	///     .unwrap();
	///
	/// // Trust the proxy to honor X-Forwarded-For
	/// request.set_trusted_upstreams(TrustedUpstreams::new(vec![proxy_ip]));
	///
	/// let ip = request.get_client_ip();
	/// assert_eq!(ip, Some("203.0.113.1".parse().unwrap()));
	/// ```
	///
	/// # No trusted upstream, fallback to remote_addr
	///
	/// ```
	/// use reinhardt_http::Request;
	/// use hyper::{Method, Version, HeaderMap};
	/// use bytes::Bytes;
	/// use std::net::{SocketAddr, IpAddr, Ipv4Addr};
	///
	/// let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)), 8080);
	/// let request = Request::builder()
	///     .method(Method::GET)
	///     .uri("/")
	///     .version(Version::HTTP_11)
	///     .headers(HeaderMap::new())
	///     .remote_addr(addr)
	///     .body(Bytes::new())
	///     .build()
	///     .unwrap();
	///
	/// let ip = request.get_client_ip();
	/// assert_eq!(ip, Some(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1))));
	/// ```
	pub fn get_client_ip(&self) -> Option<std::net::IpAddr> {
		// Only trust proxy headers if the request comes from a configured trusted upstream
		if self.is_from_trusted_upstream() {
			// Try X-Forwarded-For header first (common in proxy setups)
			if let Some(forwarded) = self.get_header("x-forwarded-for") {
				// X-Forwarded-For can contain multiple IPs, take the first one
				if let Some(first_ip) = forwarded.split(',').next()
					&& let Ok(ip) = first_ip.trim().parse()
				{
					return Some(ip);
				}
			}

			// Try X-Real-IP header
			if let Some(real_ip) = self.get_header("x-real-ip")
				&& let Ok(ip) = real_ip.parse()
			{
				return Some(ip);
			}
		}

		// Fallback to remote_addr (actual connection info)
		self.remote_addr.map(|addr| addr.ip())
	}

	/// Check if the request originates from a trusted upstream.
	///
	/// Returns `true` only if [`TrustedUpstreams`] are configured (via
	/// [`set_trusted_upstreams`](Self::set_trusted_upstreams)) **and** the
	/// remote address of the connection is contained in the trusted set.
	///
	/// # Security
	///
	/// This method gates whether proxy-forwarded headers (e.g.
	/// `X-Forwarded-For`, `X-Forwarded-Proto`) should be honoured.
	/// Trusting headers from a non-proxy source allows clients to spoof
	/// their IP address or protocol, which can bypass IP-based access
	/// controls and HTTPS enforcement.
	///
	/// **Callers must ensure that [`TrustedUpstreams`] is configured only
	/// with IP addresses of reverse proxies actually deployed in front
	/// of the application.** Misconfiguration (e.g. trusting `0.0.0.0/0`)
	/// re-introduces header-spoofing vulnerabilities.
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_http::Request;
	/// use reinhardt_http::TrustedUpstreams;
	/// use bytes::Bytes;
	/// use std::net::{IpAddr, Ipv4Addr, SocketAddr};
	/// use hyper::Method;
	///
	/// let proxy_ip: IpAddr = Ipv4Addr::new(10, 0, 0, 1).into();
	/// let request = Request::builder()
	///     .method(Method::GET)
	///     .uri("/")
	///     .remote_addr(SocketAddr::new(proxy_ip, 8080))
	///     .body(Bytes::new())
	///     .build()
	///     .unwrap();
	/// request.set_trusted_upstreams(TrustedUpstreams::new(vec![proxy_ip]));
	///
	/// assert!(request.is_from_trusted_upstream());
	/// ```
	pub fn is_from_trusted_upstream(&self) -> bool {
		if let Some(trusted) = self.extensions.get::<TrustedUpstreams>()
			&& let Some(addr) = self.remote_addr
		{
			return trusted.is_trusted(&addr.ip());
		}
		false
	}

	/// Set the trusted upstreams for this request.
	///
	/// Servers call this for every request with their configured
	/// [`TrustedUpstreams`].
	pub fn set_trusted_upstreams(&self, upstreams: TrustedUpstreams) {
		self.extensions.insert(upstreams);
	}

	/// The request id the server assigned to this request.
	///
	/// `None` when the request did not pass through a server entry step, for
	/// example when a handler is called directly in a test.
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_http::{Request, RequestId};
	///
	/// let request = Request::builder().uri("/").build().unwrap();
	/// assert_eq!(request.request_id(), None);
	///
	/// let id = RequestId::generate();
	/// request.extensions.insert(id.clone());
	/// assert_eq!(request.request_id(), Some(id));
	/// ```
	pub fn request_id(&self) -> Option<crate::RequestId> {
		self.extensions.get::<crate::RequestId>()
	}

	/// The `http.request` span the server opened for this request.
	///
	/// `None` for requests that did not pass through a server entry step,
	/// such as requests built directly in tests.
	pub fn request_span(&self) -> Option<tracing::Span> {
		self.extensions
			.get::<crate::observability::RequestSpan>()
			.map(|request_span| request_span.0)
	}

	/// Record the route template the request matched for the request span and
	/// access log event.
	///
	/// Sets `http.route` to `template` and `otel.name` to
	/// `"{method} {template}"`, for example `GET /users/{id}`. Routers call
	/// this on a match; the template keeps span names, access logs, and metrics
	/// low-cardinality where the concrete path would not. Preserves `http.route`
	/// for the access log event even when the [request span](Self::request_span)
	/// is filtered out.
	pub fn record_route(&self, template: &str) {
		if let Some(matched) = self.extensions.get::<crate::observability::MatchedRoute>() {
			*matched.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::from(template));
		}
		let Some(span) = self.request_span() else {
			return;
		};
		if span.is_disabled() {
			return;
		}
		span.record("http.route", template);
		span.record("otel.name", format!("{} {template}", self.method).as_str());
	}

	/// Clone the shared matched-route slot attached by
	/// [`EnteredRequest::attach`](crate::EnteredRequest::attach).
	#[doc(hidden)]
	pub fn matched_route_handle(&self) -> Option<Arc<Mutex<Option<Arc<str>>>>> {
		self.extensions
			.get::<crate::observability::MatchedRoute>()
			.map(|matched| Arc::clone(&matched.0))
	}

	/// Validate Content-Type header
	///
	/// Checks if the Content-Type header matches the expected value.
	/// Returns an error if the header is missing or doesn't match.
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_http::Request;
	/// use hyper::{Method, Version, HeaderMap, header};
	/// use bytes::Bytes;
	///
	/// let mut headers = HeaderMap::new();
	/// headers.insert(
	///     header::CONTENT_TYPE,
	///     "application/json".parse().unwrap()
	/// );
	///
	/// let request = Request::builder()
	///     .method(Method::POST)
	///     .uri("/")
	///     .version(Version::HTTP_11)
	///     .headers(headers)
	///     .body(Bytes::new())
	///     .build()
	///     .unwrap();
	///
	/// assert!(request.validate_content_type("application/json").is_ok());
	/// ```
	///
	/// # Content-Type mismatch
	///
	/// ```
	/// use reinhardt_http::Request;
	/// use hyper::{Method, Version, HeaderMap, header};
	/// use bytes::Bytes;
	///
	/// let mut headers = HeaderMap::new();
	/// headers.insert(
	///     header::CONTENT_TYPE,
	///     "text/plain".parse().unwrap()
	/// );
	///
	/// let request = Request::builder()
	///     .method(Method::POST)
	///     .uri("/")
	///     .version(Version::HTTP_11)
	///     .headers(headers)
	///     .body(Bytes::new())
	///     .build()
	///     .unwrap();
	///
	/// let result = request.validate_content_type("application/json");
	/// assert!(result.is_err());
	/// ```
	///
	/// # Missing Content-Type header
	///
	/// ```
	/// use reinhardt_http::Request;
	/// use hyper::{Method, Version, HeaderMap};
	/// use bytes::Bytes;
	///
	/// let request = Request::builder()
	///     .method(Method::POST)
	///     .uri("/")
	///     .version(Version::HTTP_11)
	///     .headers(HeaderMap::new())
	///     .body(Bytes::new())
	///     .build()
	///     .unwrap();
	///
	/// let result = request.validate_content_type("application/json");
	/// assert!(result.is_err());
	/// ```
	pub fn validate_content_type(&self, expected: &str) -> crate::Result<()> {
		match self.get_header("content-type") {
			Some(content_type) if content_type.starts_with(expected) => Ok(()),
			Some(content_type) => Err(crate::Error::Http(format!(
				"Invalid Content-Type: expected '{}', got '{}'",
				expected, content_type
			))),
			None => Err(crate::Error::Http(
				"Missing Content-Type header".to_string(),
			)),
		}
	}

	/// Parse query parameters into typed struct
	///
	/// Deserializes query string parameters into the specified type `T`.
	/// Returns an error if deserialization fails.
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_http::Request;
	/// use hyper::{Method, Version, HeaderMap};
	/// use bytes::Bytes;
	/// use serde::Deserialize;
	///
	/// #[derive(Deserialize, Debug, PartialEq)]
	/// struct Pagination {
	///     page: u32,
	///     limit: u32,
	/// }
	///
	/// let request = Request::builder()
	///     .method(Method::GET)
	///     .uri("/api/users?page=2&limit=10")
	///     .version(Version::HTTP_11)
	///     .headers(HeaderMap::new())
	///     .body(Bytes::new())
	///     .build()
	///     .unwrap();
	///
	/// let params: Pagination = request.query_as().unwrap();
	/// assert_eq!(params, Pagination { page: 2, limit: 10 });
	/// ```
	///
	/// # Type mismatch error
	///
	/// ```
	/// use reinhardt_http::Request;
	/// use hyper::{Method, Version, HeaderMap};
	/// use bytes::Bytes;
	/// use serde::Deserialize;
	///
	/// #[derive(Deserialize)]
	/// struct Pagination {
	///     page: u32,
	///     limit: u32,
	/// }
	///
	/// let request = Request::builder()
	///     .method(Method::GET)
	///     .uri("/api/users?page=invalid")
	///     .version(Version::HTTP_11)
	///     .headers(HeaderMap::new())
	///     .body(Bytes::new())
	///     .build()
	///     .unwrap();
	///
	/// let result: Result<Pagination, _> = request.query_as();
	/// assert!(result.is_err());
	/// ```
	pub fn query_as<T: serde::de::DeserializeOwned>(&self) -> crate::Result<T> {
		// Convert query parameters to pairs for serde_urlencoded.
		let params: Vec<(String, String)> = self
			.query_params
			.iter()
			.map(|(k, v)| (k.clone(), v.clone()))
			.collect();

		let encoded = serde_urlencoded::to_string(&params)
			.map_err(|e| crate::Error::Http(format!("Failed to encode query parameters: {}", e)))?;
		serde_urlencoded::from_str(&encoded)
			.map_err(|e| crate::Error::Http(format!("Failed to parse query parameters: {}", e)))
	}

	/// Shared helper for creating lightweight request copies with a chosen body.
	fn clone_with_body(&self, body: Bytes, share_body_consumed: bool) -> Self {
		let body_consumed = if share_body_consumed {
			self.body_consumed.clone_shared()
		} else {
			BodyConsumedState::new()
		};
		Request {
			method: self.method.clone(),
			uri: self.uri.clone(),
			version: self.version,
			headers: self.headers.clone(),
			body,
			path_params: self.path_params.clone(),
			query_params: self.query_params.clone(),
			is_secure: self.is_secure,
			remote_addr: self.remote_addr,
			#[cfg(feature = "parsers")]
			parsers: Vec::new(),
			#[cfg(feature = "parsers")]
			parsed_data: Mutex::new(None),
			body_consumed,
			extensions: self.extensions.clone_if_initialized(),
			exception_handler_installed: self.exception_handler_installed,
		}
	}

	/// Creates a lightweight DI request view preserving metadata, shared
	/// initialized extensions, shared one-shot body consumption state, and a
	/// zero-copy handle to the inbound body.
	///
	/// The view clones the body via O(1) zero-copy [`Bytes::clone`] so
	/// body-reading `Injectable` types (such as `Json<T>` and `ServerFnBody`)
	/// observe the real request payload. It shares the same initialized
	/// extensions store (via internal `Arc`) and the same atomic
	/// `body_consumed` flag with the original request, so a direct
	/// [`Request::read_body`] on either view marks the inbound body consumed for
	/// both, while repeated cached extraction flows exclusively through the
	/// shared `ParamContext`. Empty extension stores stay uninitialized until
	/// either request writes an extension. Parsers are not copied because parser
	/// implementations are not clonable.
	pub fn clone_for_di(&self) -> Self {
		self.clone_with_body(self.body.clone(), true)
	}

	/// Creates a bodyless snapshot of this request for exception handling.
	///
	/// Preserves metadata, path and query parameters, and any initialized
	/// extensions store (via internal `Arc`), while replacing the body with an
	/// empty [`Bytes`] and an independent consumption flag so error paths
	/// (`ExceptionHandler`, `MiddlewareChain`, `ServerRouter`) do not retain
	/// large request payloads or interfere with the original request's body
	/// state. Empty extension stores stay uninitialized until either request
	/// writes an extension.
	pub fn clone_for_exception(&self) -> Self {
		self.clone_with_body(Bytes::new(), false)
	}

	/// Clone the request state needed by response middleware.
	///
	/// The body and extensions are preserved, while parser state is reset because
	/// parser implementations are not clonable. The returned request is a
	/// read-only snapshot for hooks that run after the handler consumes the
	/// original request.
	pub fn clone_for_response(&self) -> crate::Result<Self> {
		let mut snapshot = Self::builder()
			.method(self.method.clone())
			.uri(self.uri.clone())
			.version(self.version)
			.headers(self.headers.clone())
			.body(self.body.clone())
			.secure(self.is_secure)
			.path_params(self.path_params.clone())
			.build()
			.map_err(crate::Error::Http)?;
		snapshot.remote_addr = self.remote_addr;
		snapshot.extensions = self.extensions.clone();
		Ok(snapshot)
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use bytes::Bytes;
	use hyper::{HeaderMap, Method, Version, header};
	use rstest::rstest;

	#[test]
	fn from_hyper_parts_initializes_runtime_request_fields() {
		let mut headers = HeaderMap::new();
		headers.insert(header::USER_AGENT, "TestClient/1.0".parse().unwrap());
		let remote_addr = "127.0.0.1:3000".parse().unwrap();

		let request = Request::from_hyper_parts(
			Method::POST,
			"/search?q=rust&page=2".parse().unwrap(),
			Version::HTTP_11,
			headers,
			Bytes::from_static(b"body"),
			true,
			Some(remote_addr),
		);

		assert_eq!(request.method, Method::POST);
		assert_eq!(request.path(), "/search");
		assert_eq!(request.query_params.get("q"), Some("rust"));
		assert_eq!(request.query_params.get("page"), Some("2"));
		assert_eq!(request.body(), &Bytes::from_static(b"body"));
		assert!(request.is_secure());
		assert_eq!(request.scheme(), "https");
		assert_eq!(request.remote_addr, Some(remote_addr));
		assert!(request.path_params.is_empty());
	}

	#[rstest]
	fn test_extract_bearer_token() {
		let mut headers = HeaderMap::new();
		headers.insert(
			header::AUTHORIZATION,
			"Bearer test_token_123".parse().unwrap(),
		);

		let request = Request::builder()
			.method(Method::GET)
			.uri("/")
			.version(Version::HTTP_11)
			.headers(headers)
			.body(Bytes::new())
			.build()
			.unwrap();

		let token = request.extract_bearer_token();
		assert_eq!(token, Some("test_token_123".to_string()));
	}

	#[rstest]
	fn test_extract_bearer_token_missing() {
		let request = Request::builder()
			.method(Method::GET)
			.uri("/")
			.version(Version::HTTP_11)
			.headers(HeaderMap::new())
			.body(Bytes::new())
			.build()
			.unwrap();

		let token = request.extract_bearer_token();
		assert_eq!(token, None);
	}

	#[rstest]
	fn test_get_header() {
		let mut headers = HeaderMap::new();
		headers.insert(header::USER_AGENT, "TestClient/1.0".parse().unwrap());

		let request = Request::builder()
			.method(Method::GET)
			.uri("/")
			.version(Version::HTTP_11)
			.headers(headers)
			.body(Bytes::new())
			.build()
			.unwrap();

		let user_agent = request.get_header("user-agent");
		assert_eq!(user_agent, Some("TestClient/1.0".to_string()));
	}

	#[rstest]
	fn test_get_header_missing() {
		let request = Request::builder()
			.method(Method::GET)
			.uri("/")
			.version(Version::HTTP_11)
			.headers(HeaderMap::new())
			.body(Bytes::new())
			.build()
			.unwrap();

		let header = request.get_header("x-custom-header");
		assert_eq!(header, None);
	}

	#[rstest]
	fn test_get_client_ip_forwarded_for_with_trusted_proxy() {
		// Arrange
		let proxy_ip: std::net::IpAddr = "10.0.0.254".parse().unwrap();
		let mut headers = HeaderMap::new();
		headers.insert(
			header::HeaderName::from_static("x-forwarded-for"),
			"192.168.1.1, 10.0.0.1".parse().unwrap(),
		);

		let request = Request::builder()
			.method(Method::GET)
			.uri("/")
			.version(Version::HTTP_11)
			.headers(headers)
			.body(Bytes::new())
			.remote_addr(std::net::SocketAddr::new(proxy_ip, 8080))
			.build()
			.unwrap();

		// Configure trusted proxies
		request.set_trusted_upstreams(TrustedUpstreams::new(vec![proxy_ip]));

		// Act & Assert
		let ip = request.get_client_ip();
		assert_eq!(ip, Some("192.168.1.1".parse().unwrap()));
	}

	#[rstest]
	fn test_get_client_ip_forwarded_for_without_trusted_proxy() {
		// Arrange - proxy headers present but no trusted proxy configured
		let mut headers = HeaderMap::new();
		headers.insert(
			header::HeaderName::from_static("x-forwarded-for"),
			"192.168.1.1, 10.0.0.1".parse().unwrap(),
		);

		let remote_ip: std::net::IpAddr = "10.0.0.254".parse().unwrap();
		let request = Request::builder()
			.method(Method::GET)
			.uri("/")
			.version(Version::HTTP_11)
			.headers(headers)
			.body(Bytes::new())
			.remote_addr(std::net::SocketAddr::new(remote_ip, 8080))
			.build()
			.unwrap();

		// Act - no trusted proxies, should use remote_addr
		let ip = request.get_client_ip();
		assert_eq!(ip, Some(remote_ip));
	}

	#[rstest]
	fn test_get_client_ip_real_ip_with_trusted_proxy() {
		// Arrange
		let proxy_ip: std::net::IpAddr = "10.0.0.254".parse().unwrap();
		let mut headers = HeaderMap::new();
		headers.insert(
			header::HeaderName::from_static("x-real-ip"),
			"203.0.113.5".parse().unwrap(),
		);

		let request = Request::builder()
			.method(Method::GET)
			.uri("/")
			.version(Version::HTTP_11)
			.headers(headers)
			.body(Bytes::new())
			.remote_addr(std::net::SocketAddr::new(proxy_ip, 8080))
			.build()
			.unwrap();

		request.set_trusted_upstreams(TrustedUpstreams::new(vec![proxy_ip]));

		// Act & Assert
		let ip = request.get_client_ip();
		assert_eq!(ip, Some("203.0.113.5".parse().unwrap()));
	}

	#[rstest]
	fn test_get_client_ip_none() {
		let request = Request::builder()
			.method(Method::GET)
			.uri("/")
			.version(Version::HTTP_11)
			.headers(HeaderMap::new())
			.body(Bytes::new())
			.build()
			.unwrap();

		let ip = request.get_client_ip();
		assert_eq!(ip, None);
	}

	#[rstest]
	fn test_validate_content_type_valid() {
		let mut headers = HeaderMap::new();
		headers.insert(header::CONTENT_TYPE, "application/json".parse().unwrap());

		let request = Request::builder()
			.method(Method::POST)
			.uri("/")
			.version(Version::HTTP_11)
			.headers(headers)
			.body(Bytes::new())
			.build()
			.unwrap();

		assert!(request.validate_content_type("application/json").is_ok());
	}

	#[rstest]
	fn test_validate_content_type_invalid() {
		let mut headers = HeaderMap::new();
		headers.insert(header::CONTENT_TYPE, "text/plain".parse().unwrap());

		let request = Request::builder()
			.method(Method::POST)
			.uri("/")
			.version(Version::HTTP_11)
			.headers(headers)
			.body(Bytes::new())
			.build()
			.unwrap();

		assert!(request.validate_content_type("application/json").is_err());
	}

	#[rstest]
	fn test_validate_content_type_missing() {
		let request = Request::builder()
			.method(Method::POST)
			.uri("/")
			.version(Version::HTTP_11)
			.headers(HeaderMap::new())
			.body(Bytes::new())
			.build()
			.unwrap();

		assert!(request.validate_content_type("application/json").is_err());
	}

	#[rstest]
	fn test_clone_for_di_shares_extensions() {
		// Arrange
		let request = Request::builder()
			.method(Method::POST)
			.uri("/api/users/42?page=1")
			.version(Version::HTTP_11)
			.header(header::CONTENT_TYPE, "application/json")
			.path_params(PathParams::from_iter([(
				String::from("id"),
				String::from("42"),
			)]))
			.body(Bytes::from("request body"))
			.build()
			.unwrap();

		request.extensions.insert(42u32);

		// Act
		let cloned = request.clone_for_di();

		// Assert - extensions are shared (same Arc backing store)
		assert_eq!(cloned.extensions.get::<u32>(), Some(42));

		// Verify metadata is preserved
		assert_eq!(cloned.method, Method::POST);
		assert_eq!(cloned.uri.path(), "/api/users/42");
		assert_eq!(cloned.version, Version::HTTP_11);
		assert!(cloned.headers.contains_key(header::CONTENT_TYPE));
		assert_eq!(cloned.path_params.get("id"), Some("42"));
		assert_eq!(cloned.query_params.get("page"), Some("1"));

		// Body is preserved via zero-copy Bytes::clone() for body-reading DI providers
		assert_eq!(cloned.body(), &Bytes::from("request body"));
		assert_eq!(
			cloned
				.read_body()
				.expect("DI request view body should be readable"),
			Bytes::from("request body")
		);
	}

	#[rstest]
	fn test_clone_for_di_keeps_empty_extensions_independent_until_used() {
		// Arrange
		let request = Request::builder()
			.method(Method::GET)
			.uri("/")
			.build()
			.unwrap();

		let cloned = request.clone_for_di();

		// Act - insert into cloned extensions
		cloned.extensions.insert("from_clone".to_string());

		// Assert - empty stores are not initialized solely by clone_for_di
		assert_eq!(request.extensions.get::<String>(), None);
		assert_eq!(
			cloned.extensions.get::<String>(),
			Some("from_clone".to_string())
		);
	}

	#[rstest]
	fn test_clone_for_exception_omits_body_and_shares_extensions() {
		// Arrange
		let request = Request::builder()
			.method(Method::POST)
			.uri("/api/users/42?page=1")
			.version(Version::HTTP_11)
			.header(header::CONTENT_TYPE, "application/json")
			.path_params(PathParams::from_iter([(
				String::from("id"),
				String::from("42"),
			)]))
			.body(Bytes::from("sensitive request body"))
			.build()
			.unwrap();

		request.extensions.insert(42u32);

		// Act
		let snapshot = request.clone_for_exception();

		// Assert - extensions are shared (same Arc backing store)
		assert_eq!(snapshot.extensions.get::<u32>(), Some(42));

		// Verify metadata, path params, and query params are preserved
		assert_eq!(snapshot.method, Method::POST);
		assert_eq!(snapshot.uri.path(), "/api/users/42");
		assert_eq!(snapshot.version, Version::HTTP_11);
		assert!(snapshot.headers.contains_key(header::CONTENT_TYPE));
		assert_eq!(snapshot.path_params.get("id"), Some("42"));
		assert_eq!(snapshot.query_params.get("page"), Some("1"));

		// Exception snapshot omits body while leaving the original request body intact
		assert!(snapshot.body().is_empty());
		assert_eq!(
			snapshot
				.read_body()
				.expect("empty exception snapshot body should be readable"),
			Bytes::new()
		);
		assert_eq!(request.body(), &Bytes::from("sensitive request body"));
	}

	#[rstest]
	fn test_clone_for_exception_keeps_empty_extensions_independent() {
		// Arrange
		let request = Request::builder()
			.method(Method::GET)
			.uri("/")
			.build()
			.unwrap();

		let snapshot = request.clone_for_exception();

		// Act - insert into snapshot extensions
		snapshot.extensions.insert("from_snapshot".to_string());

		// Assert - empty stores are not initialized solely by clone_for_exception
		assert_eq!(request.extensions.get::<String>(), None);
		assert_eq!(
			snapshot.extensions.get::<String>(),
			Some("from_snapshot".to_string())
		);
	}

	#[rstest]
	fn test_set_path_params_skips_shared_snapshot_without_exception_handler() {
		// Arrange
		let mut request = Request::builder()
			.method(Method::GET)
			.uri("/items/42")
			.build()
			.unwrap();
		let params = PathParams::from_iter([(String::from("id"), String::from("42"))]);

		// Act
		request.set_path_params(params);

		// Assert
		assert_eq!(request.path_params.get("id"), Some("42"));
		assert!(request.extensions.get::<ResolvedPathParams>().is_none());
	}
}
