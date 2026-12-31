//! # Reinhardt Procedural Macros
//!
//! Provides Django-style decorators as Rust procedural macros.
//!
//! ## Macros
//!
//! - `#[routes]` - Register URL pattern function for automatic discovery
//! - `#[url_patterns]` - Share URL declarations by erasing native-only HTTP builders
//! - `#[api_view]` - Convert function to API view
//! - `#[action]` - Define custom ViewSet action
//! - `#[get]`, `#[post]`, etc. - HTTP method decorators
//! - `#[permission_required]` - Permission decorator
//!

#![warn(missing_docs)]

use proc_macro::TokenStream;
use syn::{ItemFn, ItemStruct, parse_macro_input};

mod action;
mod admin;
mod api_view;
mod app_config_attribute;
mod app_config_derive;
mod apply_update_attribute;
mod apply_update_derive;
mod collect_migrations;
mod crate_paths;
mod dto;
mod flatten_imports;
mod hook;
mod http_error_derive;
mod identifier_case;
mod injectable_common;
mod injectable_fn;
mod injectable_struct;
mod installed_apps;
mod macro_state;
mod model_attribute;
mod model_derive;
mod model_enum_derive;
mod orm_reflectable_derive;
mod pascal_case;
mod path_macro;
mod permission_macro;
mod permissions;
mod pk_shape;
mod query_fields;
mod receiver;
mod rel;
mod routes;
mod routes_registration;
mod schema;
mod settings_compose;
mod settings_fragment;
pub(crate) mod settings_parser;
mod settings_schema;
mod streaming;
mod streaming_patterns;
mod url_patterns;
mod use_inject;
mod user_attribute;
mod user_field_mapping;
mod validate_derive;

use action::action_impl;
use admin::admin_impl;
use api_view::api_view_impl;
use app_config_attribute::app_config_attribute_impl;
use apply_update_attribute::apply_update_attribute_impl;
use apply_update_derive::apply_update_derive_impl;
use http_error_derive::derive_http_error_impl;
use injectable_fn::injectable_fn_impl;
use injectable_struct::injectable_struct_impl;
use installed_apps::installed_apps_impl;
use model_attribute::model_attribute_impl;
use model_derive::model_derive_impl;
use orm_reflectable_derive::orm_reflectable_derive_impl;
use path_macro::path_impl;
use permissions::permission_required_impl;
use query_fields::derive_query_fields_impl;
use receiver::receiver_impl;
use routes::{delete_impl, get_impl, patch_impl, post_impl, put_impl};
use routes_registration::routes_impl;
mod viewset_macro;
mod websocket;
use schema::derive_schema_impl;
use url_patterns::url_patterns_impl;
use use_inject::use_inject_impl;
use user_attribute::user_attribute_impl;

/// Declares shared URL patterns with native-only HTTP registration.
///
/// **Parity: P1 (symbol parity).** The attribute is available on native and
/// browser-WASM builds. Native builds retain the `.server(...)` configuration;
/// browser-WASM builds erase it before resolving native-only handler paths.
///
/// The complete `.server(...)` argument is retained only when the caller has
/// `cfg(server)` enabled and the target is not browser WASM
/// (`all(target_family = "wasm", target_os = "unknown")`). Other builds erase
/// that argument before resolving handler paths or checking their types.
/// Prefixes, namespaces, client configuration, mounts, and merges keep their
/// existing target-specific behavior.
///
/// Unlike [`routes`](macro@routes), this attribute does not register a router in inventory.
/// Multiple app functions can use it; keep one project-level `#[routes]` entry
/// point. Both attributes can be stacked in either order on that root function.
///
/// # Supported syntax
///
/// The attribute accepts no arguments. Apply it to a safe, synchronous,
/// parameterless, non-generic function returning `UnifiedRouter` (qualified
/// paths are supported), without `const` or `extern` qualifiers.
/// Its body must be one tail expression starting with
/// `UnifiedRouter::new()` or `UnifiedRouter::default()`, followed by `server`,
/// `client`, `with_prefix`, `with_namespace`, `mount_unified`, or `merge` calls.
/// Parentheses are supported. A server call takes exactly one expression and
/// no explicit generic arguments. Inline nested server builders in preserved
/// arguments must be extracted into separately annotated functions.
/// This includes explicitly typed router locals, closure parameters, and nested
/// function parameters, as well as aliases in destructuring assignments and
/// `if`/`while` let-chain conditions. Helper
/// call results are conservatively treated as potential routers; an explicit
/// unrelated local type disambiguates a different type's `server` method and
/// remains effective across assignments.
///
/// Native imports and capture construction belong inside the server argument
/// or a cfg-gated module. The attribute cannot erase external imports or
/// target-independent Cargo dependencies.
///
/// # Example
///
/// This facade example is exercised by the `url_patterns_target_parity`
/// consumer fixture in the integration test suite.
///
/// ```rust,ignore
/// use reinhardt::url_patterns;
/// use reinhardt::urls::prelude::UnifiedRouter;
///
/// #[url_patterns]
/// pub fn url_patterns() -> UnifiedRouter {
///     UnifiedRouter::new()
///         .server(|server| {
///             server
///                 .endpoint(crate::native_handlers::health)
///                 .endpoint(crate::native_handlers::protected)
///         })
///         .with_namespace("demo")
/// }
/// ```
///
/// # Caller configuration
///
/// Declare `server` in the application's `build.rs`, even when unset, and
/// enable it for server builds. For a local `server = []` Cargo feature, place
/// the following inside the build script's `main` function:
///
/// ```rust,no_run
/// println!("cargo::rustc-check-cfg=cfg(server)");
/// if std::env::var_os("CARGO_FEATURE_SERVER").is_some() {
///     println!("cargo::rustc-cfg=server");
/// }
/// ```
///
/// Browser consumers need the facade's `client-router` feature. Setting
/// `cfg(server)` on browser WASM still leaves native references erased.
#[proc_macro_attribute]
pub fn url_patterns(args: TokenStream, input: TokenStream) -> TokenStream {
	let input = parse_macro_input!(input as ItemFn);
	url_patterns_impl(args.into(), input)
		.unwrap_or_else(|error| error.to_compile_error())
		.into()
}

/// Decorator for function-based API views
#[proc_macro_attribute]
pub fn api_view(args: TokenStream, input: TokenStream) -> TokenStream {
	let input = parse_macro_input!(input as ItemFn);

	api_view_impl(args.into(), input)
		.unwrap_or_else(|e| e.to_compile_error())
		.into()
}

/// Decorator for ViewSet custom actions
///
/// `methods` and `detail` are required; `url_path` and `url_name` default to
/// the function's name. Inside a `#[viewset(basename = "...")]` impl block, the
/// action is also registered and served; see [`macro@viewset`].
#[proc_macro_attribute]
pub fn action(args: TokenStream, input: TokenStream) -> TokenStream {
	let input = parse_macro_input!(input as ItemFn);

	action_impl(args.into(), input)
		.unwrap_or_else(|e| e.to_compile_error())
		.into()
}

/// GET method decorator.
///
/// # Route name (`name = "..."`)
///
/// The optional `name` selects the identifier used for URL reversal
/// (`reverse(...)`). Prefer kebab-case (e.g. `name = "users-list"`) to match
/// ViewSet-generated names; a non-kebab name (snake_case / camelCase) emits a
/// warning at compile time and again when routes are registered. Prefix the
/// name with `!` (e.g. `name = "!legacy_name"`) to opt out — the sigil is
/// stripped before storage, so reverse lookups use the clean name — or set
/// `REINHARDT_URL_NAME_WARNINGS=0` to silence all such warnings. When omitted,
/// the route name defaults to the function name and is exempt from the warning.
/// The same convention applies to `#[post]`, `#[put]`, `#[patch]`, and
/// `#[delete]`. Refs Issue #4901.
///
/// Authentication metadata is opt-in and must be declared explicitly with
/// `auth = "protected"`, `auth = "optional"`, `auth = "public"`, or
/// `auth = "none"`. Use `guard = "..."` to attach a guard description.
/// Parameter type names are not inspected because they do not prove that
/// runtime authentication is enforced.
///
/// # OpenAPI route options
///
/// These options document the operation in the OpenAPI document generated
/// from the mounted routes. They are *declared values*: they never change how
/// the handler runs. All five HTTP method macros accept them.
///
/// | Route option | OpenAPI field | FastAPI | When absent |
/// |---|---|---|---|
/// | `summary = "…"` | `summary` | `summary` | Title Case of the route name or function name |
/// | `description = "…"` | `description` | `description` / docstring | The handler's doc comment, cut at a line containing only `\f`; none without a doc comment |
/// | `tags = ["Threads", …]` | `tags` | `tags` | Inferred from the module path |
/// | `deprecated` / `deprecated = true` | `deprecated` | `deprecated` | `false` |
/// | `operation_id = "…"` | `operationId` | `operation_id` | The namespace-qualified route name or function name |
/// | `include_in_schema = false` | operation omitted | `include_in_schema` | `true` |
/// | `external_docs(url = "…", description = "…")` | `externalDocs` | — | none |
/// | `extensions("x-idempotent" = true, …)` | `x-*` keys | `openapi_extra` | none |
///
/// - `operation_id` collisions are reported when the document is generated.
/// - `include_in_schema = false` hides the operation but still serves the
///   route. Combined with any other documentation option it emits a
///   compile-time warning, because that documentation is never published.
/// - `external_docs` requires `url`.
/// - Each `extensions` value accepts any `serde_json::json!` input, either a
///   literal or a `Serialize` expression, and is evaluated when the document
///   is generated. Keys must start with `x-`; `x-guard` is reserved for
///   `guard`.
///
/// ## Responses
///
/// | Route option | OpenAPI | FastAPI | When absent |
/// |---|---|---|---|
/// | `status_code = 201` | Success response key | `status_code` | `200` |
/// | `response = Type` | Success response schema | `response_model` | No schema |
/// | `response_description = "…"` | Success response `description` | `response_description` | `"Successful response"` |
/// | `responses((status = 404, description = "…"), …)` | Additional responses | `responses` | none |
///
/// Unlike FastAPI's `status_code` and `response_model`, these values are
/// **documentation only**: they never change the status or body the handler
/// returns.
///
/// Each `responses` entry takes:
///
/// - `status` (required): an integer from 100 to 599, a range from `"1XX"`
///   to `"5XX"`, or `"default"`. Statuses must be unique.
/// - `description`: required, except on the entry that merges into the
///   success response (below).
/// - `body = Type`: the body schema.
/// - `content_type`: defaults to `application/json`.
/// - `headers(("Retry-After", description = "…"), …)`: headers of this
///   response only.
/// - `example = <value>` or `examples(("name", <value>), …)`: any
///   `serde_json::json!` input, evaluated when the document is generated.
///
/// An entry whose `status` equals `status_code` merges into the success
/// response and adds its headers, examples, and content type; declare its
/// description and body with `response_description` and `response` instead.
///
/// `response = Type` and `body = Type` require
/// `Type: reinhardt::rest::openapi::ToSchema`; a type without a schema is a
/// compile error.
///
/// ## Security
///
/// `auth` decides whether authentication is required; `security = ["…"]`
/// only narrows which security schemes, declared with
/// `OpenApiDocument::security_scheme` on the root router, apply. Any one of
/// the listed schemes satisfies the operation.
///
/// | `auth` | Without `security` | `security = ["a", "b"]` |
/// |---|---|---|
/// | `"protected"` | One requirement per declared scheme | One requirement for `a`, one for `b` |
/// | `"optional"` | As protected, plus `{}` | As protected, plus `{}` |
/// | `"public"` | `security: [{}]` | Compile error |
/// | `"none"` / absent | No `security` field | Compile error |
///
/// `security = []` is a compile error; use `auth = "public"` to document an
/// operation without authentication. A name that is not declared fails
/// document generation. Without declared schemes, protected and optional
/// operations have no `security` field.
///
/// ## Parameters
///
/// The operation's parameters come from the handler's extractors:
///
/// | Extractor | Documented parameters |
/// |---|---|
/// | none | One path parameter per placeholder of the mounted path, `{id}` or `{<int:id>}`, typed by its converter |
/// | `Path<T>` | The last placeholder, with `T`'s schema |
/// | `Path<(A, B)>` | The placeholders in order, with the element schemas |
/// | `PathStruct<T>` | The placeholders named after `T`'s fields, with the field schemas |
/// | `Query<T>` | One query parameter per field of `T`; `Option` fields are not required |
/// | `HeaderStruct<T>` / `CookieStruct<T>` | One header or cookie per field of `T`, named by its serde name |
/// | `HeaderNamed<N, T>` / `CookieNamed<N, T>` | One header or cookie named `N::NAME`; `Option<T>` is not required |
/// | `Header<T>` / `Cookie<T>` | none: the wire name is not part of the signature |
///
/// Schemas come from `ToSchema`, which `#[derive(Schema)]` implements. Field
/// doc comments and `#[derive(Schema)]` constraints carry over. A type
/// without a schema documents no parameters, or a string for a path
/// placeholder, and is listed in the generation warning, or fails
/// generation when the document requires schemas.
///
/// `#[param(...)]` on a `Path<T>`, `HeaderNamed<N, T>`, or `CookieNamed<N, T>`
/// argument documents that single parameter:
///
/// | Key | OpenAPI | FastAPI |
/// |---|---|---|
/// | `description = "…"` | `description` | `description` |
/// | `example = <value>` | `example` | `example` |
/// | `examples(("name", <value>), …)` | `examples` | `openapi_examples` |
/// | `deprecated` or `deprecated = true` | `deprecated` | `deprecated` |
/// | `include_in_schema = false` | Leaves the parameter out | `include_in_schema` |
///
/// Values accept any `serde_json::json!` input. There is no `name` or
/// `alias` key: the wire name always comes from the extractor type. A path
/// parameter cannot be left out, because the path template names it.
/// `#[param]` on an extractor that reads several parameters, such as
/// `Query<T>`, is a compile error; document each field with
/// `#[derive(Schema)]` field attributes instead.
///
/// ```rust,ignore
/// #[get("/threads/{id}/")]
/// async fn thread_detail(
///     #[param(description = "Thread id", example = 42)] Path(id): Path<u64>,
///     #[param(description = "Correlation id")] request_id: HeaderNamed<XRequestId, String>,
///     Query(page): Query<Page>,
/// ) -> ViewResult<Response> {
///     Ok(Response::ok())
/// }
/// ```
///
/// Unknown options, duplicate options, option names that are not plain
/// identifiers, and values of the wrong kind are compile errors.
///
/// ```rust,ignore
/// /// List the threads the caller can read.
/// ///
/// /// Threads are ordered by their last message.
/// /// \f
/// /// Not published: the query is served from the read replica.
/// #[get(
///     "/threads/",
///     name = "thread-list",
///     tags = ["Threads"],
///     external_docs(url = "https://docs.example.com/threads"),
///     extensions("x-idempotent" = true),
/// )]
/// async fn thread_list() -> ViewResult<Response> {
///     Ok(Response::ok())
/// }
/// ```
#[proc_macro_attribute]
pub fn get(args: TokenStream, input: TokenStream) -> TokenStream {
	let input = parse_macro_input!(input as ItemFn);

	get_impl(args.into(), input)
		.unwrap_or_else(|e| e.to_compile_error())
		.into()
}

/// POST method decorator.
///
/// Accepts the same route name, authentication, and OpenAPI route options as
/// [`macro@get`].
#[proc_macro_attribute]
pub fn post(args: TokenStream, input: TokenStream) -> TokenStream {
	let input = parse_macro_input!(input as ItemFn);

	post_impl(args.into(), input)
		.unwrap_or_else(|e| e.to_compile_error())
		.into()
}

/// PUT method decorator.
///
/// Accepts the same route name, authentication, and OpenAPI route options as
/// [`macro@get`].
#[proc_macro_attribute]
pub fn put(args: TokenStream, input: TokenStream) -> TokenStream {
	let input = parse_macro_input!(input as ItemFn);

	put_impl(args.into(), input)
		.unwrap_or_else(|e| e.to_compile_error())
		.into()
}

/// PATCH method decorator.
///
/// Accepts the same route name, authentication, and OpenAPI route options as
/// [`macro@get`].
#[proc_macro_attribute]
pub fn patch(args: TokenStream, input: TokenStream) -> TokenStream {
	let input = parse_macro_input!(input as ItemFn);

	patch_impl(args.into(), input)
		.unwrap_or_else(|e| e.to_compile_error())
		.into()
}

/// DELETE method decorator.
///
/// Accepts the same route name, authentication, and OpenAPI route options as
/// [`macro@get`].
#[proc_macro_attribute]
pub fn delete(args: TokenStream, input: TokenStream) -> TokenStream {
	let input = parse_macro_input!(input as ItemFn);

	delete_impl(args.into(), input)
		.unwrap_or_else(|e| e.to_compile_error())
		.into()
}

/// Producer handler decorator — auto-publishes return value to a Kafka topic.
///
/// # Arguments
///
/// - `topic` — Kafka topic to publish to
/// - `name` — handler identifier for topic resolution via `resolve_streaming_topic()`
///
/// # Example
///
/// ```rust,ignore
/// #[producer(topic = "orders", name = "create_order")]
/// pub async fn create_order(cmd: CreateOrderCommand) -> Result<Order, StreamingError> {
///     Ok(Order::from(cmd))
/// }
/// ```
#[proc_macro_attribute]
pub fn producer(args: TokenStream, input: TokenStream) -> TokenStream {
	let input = parse_macro_input!(input as ItemFn);
	streaming::producer_impl(args.into(), input)
		.unwrap_or_else(|e| e.to_compile_error())
		.into()
}

/// Consumer handler decorator — receives messages from a Kafka topic.
///
/// # Arguments
///
/// - `topic` — Kafka topic to consume from
/// - `group` — Consumer group id
/// - `name` — handler identifier for topic resolution via `resolve_streaming_topic()`
///
/// # Example
///
/// ```rust,ignore
/// #[consumer(topic = "orders", group = "order-processor", name = "handle_order")]
/// pub async fn handle_order(msg: Message<Order>) -> Result<(), StreamingError> {
///     Ok(())
/// }
/// ```
#[proc_macro_attribute]
pub fn consumer(args: TokenStream, input: TokenStream) -> TokenStream {
	let input = parse_macro_input!(input as ItemFn);
	streaming::consumer_impl(args.into(), input)
		.unwrap_or_else(|e| e.to_compile_error())
		.into()
}

/// Streaming patterns attribute — generates per-app streaming topic resolver structs.
///
/// Apply to the function that builds and returns the app's `StreamingRouter`.
/// The function body must contain `streaming_routes![handler1, handler2, ...]`.
///
/// # Arguments
///
/// - First positional arg: `InstalledApp::<Variant>` — the app's label (or any path/ident)
///
/// # Example
///
/// ```rust,ignore
/// #[streaming_patterns(InstalledApp::Orders)]
/// pub fn streaming_routes() -> reinhardt_streaming::StreamingRouter {
///     streaming_routes![create_order, handle_order]
/// }
/// ```
///
/// After this macro expands:
/// - `OrdersStreamingUrls` struct is generated with `.create_order()` and `.handle_order()` methods
/// - Each method returns the Kafka topic name as `&'static str`
#[proc_macro_attribute]
pub fn streaming_patterns(args: TokenStream, input: TokenStream) -> TokenStream {
	streaming_patterns::streaming_patterns_impl(args.into(), input.into())
		.unwrap_or_else(|e| e.to_compile_error())
		.into()
}

/// Permission required decorator
#[proc_macro_attribute]
pub fn permission_required(args: TokenStream, input: TokenStream) -> TokenStream {
	let input = parse_macro_input!(input as ItemFn);

	permission_required_impl(args.into(), input)
		.unwrap_or_else(|e| e.to_compile_error())
		.into()
}

/// Defines installed applications with compile-time validation.
///
/// Generates an `InstalledApp` enum with variants for each application,
/// along with `Display`, `FromStr` traits and helper methods.
///
/// **Important**: This macro is for **user applications only**. Built-in framework features
/// (auth, sessions, admin, etc.) are enabled via Cargo feature flags, not through `installed_apps!`.
///
/// # Generated Code
///
/// The macro generates:
///
/// - `enum InstalledApp { ... }` - Type-safe app references with variants for each app
/// - `impl Display` - Convert enum variants to path strings
/// - `impl FromStr` - Parse path strings to enum variants
/// - `fn all_apps() -> Vec<String>` - List all app paths as strings
/// - `fn path(&self) -> &'static str` - Get app path without allocation
///
/// # Example
///
/// ```rust,ignore
/// use reinhardt::installed_apps;
///
/// installed_apps! {
///     users: "users",
///     posts: "posts",
/// }
///
/// // Use generated enum
/// let app = InstalledApp::users;
/// println!("{}", app);  // Output: "users"
///
/// // Get all apps
/// let all = InstalledApp::all_apps();
/// assert_eq!(all, vec!["users".to_string(), "posts".to_string()]);
///
/// // Parse from string
/// use std::str::FromStr;
/// let app = InstalledApp::from_str("users")?;
/// assert_eq!(app, InstalledApp::users);
///
/// // Get path without allocation
/// assert_eq!(app.path(), "users");
/// ```
///
/// # Compile-time Validation
///
/// Framework modules (starting with `reinhardt.`) are validated at compile time.
/// Non-existent modules will cause compilation errors:
///
/// ```rust,ignore
/// installed_apps! {
///     nonexistent: "reinhardt.contrib.nonexistent",
/// }
/// // Compile error: cannot find module `nonexistent` in `contrib`
/// ```
///
/// User apps (not starting with `reinhardt.`) skip compile-time validation,
/// allowing flexible user-defined application names.
///
/// # Framework Features
///
/// **Do NOT use this macro for built-in framework features.** Instead, enable them
/// via Cargo feature flags:
///
/// ```toml
/// [dependencies]
/// reinhardt = { version = "0.1.0-alpha.1", features = ["auth", "sessions", "admin"] }
/// ```
///
/// Then import them directly:
///
/// ```rust,ignore
/// use reinhardt::auth::*;
/// use reinhardt::auth::sessions::*;
/// use reinhardt::admin::*;
/// ```
///
/// # See Also
///
/// - Module documentation in `installed_apps.rs` for detailed information about
///   generated code structure, trait implementations, and advanced usage
/// - `crates/reinhardt-apps/README.md` for comprehensive usage guide
/// - Tutorial: `docs/tutorials/en/basis/1-project-setup.md`
///
#[proc_macro]
pub fn installed_apps(input: TokenStream) -> TokenStream {
	installed_apps_impl(input.into())
		.unwrap_or_else(|e| e.to_compile_error())
		.into()
}

/// Register URL patterns for automatic discovery by the framework
///
/// This attribute macro automatically registers a function as the URL pattern
/// provider for the framework. The function will be discovered and used when
/// running management commands like `runserver`.
///
/// # Important: Single Usage Only
///
/// **Only one function per project can be annotated with `#[routes]`.**
/// If multiple `#[routes]` attributes are used, the linker will fail with a
/// "duplicate symbol" error for `__reinhardt_routes_registration_marker`.
///
/// To organize routes across multiple files, use the `.mount()` method:
///
/// ```rust,ignore
/// // In src/config/urls.rs - Only ONE #[routes] in the entire project
/// #[routes]
/// pub fn routes() -> UnifiedRouter {
///     UnifiedRouter::new()
///         .mount("/api/", api::routes())   // api::routes() returns UnifiedRouter
///         .mount("/admin/", admin::routes())  // WITHOUT #[routes] attribute
/// }
///
/// // In src/apps/api/urls.rs - NO #[routes] attribute
/// pub fn routes() -> UnifiedRouter {
///     UnifiedRouter::new()
///         .endpoint(views::list)
///         .endpoint(views::create)
/// }
/// ```
///
/// # Supported Function Signatures
///
/// ## 1. Sync function (standard)
///
/// ```rust,ignore
/// #[routes]
/// pub fn routes() -> UnifiedRouter {
///     UnifiedRouter::new()
///         .endpoint(views::index)
///         .mount("/api/", api::routes())
/// }
/// ```
///
/// ## 2. Async function (no DI)
///
/// ```rust,ignore
/// #[routes]
/// pub async fn routes() -> UnifiedRouter {
///     UnifiedRouter::new()
///         .mount("/api/", api::routes())
/// }
/// ```
///
/// ## 3. Async function with `#[inject]` (DI-aware)
///
/// ```rust,ignore
/// #[routes]
/// pub async fn routes(#[inject] router: UnifiedRouter) -> UnifiedRouter {
///     router
/// }
/// ```
///
/// When `#[inject]` parameters are present, the macro automatically creates
/// a DI context (`SingletonScope` + `InjectionContext`) and resolves each
/// injected dependency before calling the function. Native expansions preserve
/// the same context in the complete HTTP, WebSocket, gRPC, DI, and streaming
/// route aggregate returned to server startup.
///
/// # Target behavior
///
/// The synchronous form (1) registers both native routes and client routes: on
/// `wasm32-unknown-unknown` it submits a `ClientRouterRegistration` built from
/// the router's client side. The async forms (2 and 3) are native-only: the
/// annotated function is compiled out of wasm builds, so no client routes could
/// be registered and the single-page application would launch with an empty
/// route table. To surface that at build time, an `async fn` annotated with
/// `#[routes]` fails to compile for wasm with a diagnostic that asks for a
/// synchronous function. Keep `routes()` synchronous and move native-only async
/// setup behind a native `#[cfg]` when the project also builds for wasm. Client
/// registration from an async function is tracked in
/// [issue #6733](https://github.com/kent8192/reinhardt-web/issues/6733).
///
/// # Arguments
///
/// The `#[routes]` macro does not accept any arguments. It only emits
/// `inventory::submit!(UrlPatternsRegistration)` and a linker marker.
///
/// Previous flags (`standalone`, `client_inventory`, `server_only`,
/// `no_client_resolvers`, `no_ws_resolvers`) were removed as part of
/// the URL routing simplification (Issue #4784).
///
/// # Notes
///
/// - The function can have any name (e.g., `routes`, `app_routes`, `url_patterns`)
/// - The return type must be `UnifiedRouter` (not `Arc<UnifiedRouter>`)
/// - Native registration preserves the complete protocol aggregate
/// - Sync functions cannot use `#[inject]` (DI resolution is inherently async)
/// - Async functions are native-only and are rejected on wasm (see
///   "Target behavior")
#[proc_macro_attribute]
pub fn routes(args: TokenStream, input: TokenStream) -> TokenStream {
	let input = parse_macro_input!(input as ItemFn);

	routes_impl(args.into(), input)
		.unwrap_or_else(|e| e.to_compile_error())
		.into()
}

/// Generate URL resolver traits for a ViewSet function.
///
/// When applied to a function returning a ViewSet (e.g., `ModelViewSet`), extracts
/// the basename from the function body and generates `__url_resolver_{basename}_list`
/// and `__url_resolver_{basename}_detail` modules.
///
/// # Example
///
/// ```rust,ignore
/// #[viewset]
/// pub fn viewset() -> ModelViewSet<Snippet, SnippetSerializer> {
///     ModelViewSet::new("snippet")
/// }
/// // Generates: __url_resolver_snippet_list, __url_resolver_snippet_detail
/// ```
///
/// # Custom actions
///
/// On an impl block, `basename` is required and each `#[action]` function is
/// registered for `ServerRouter::viewset_with_actions`. The block's type only
/// names the actions and is never instantiated, so the functions cannot take
/// `self`. Their parameters are filled from the request:
///
/// - `Request` or `&Request` receives the request.
/// - A parameter named like a `url_path` placeholder receives that value.
/// - With `detail = true`, the one other parameter receives the lookup value.
/// - `#[inject]` parameters are resolved when `use_inject = true`.
///
/// A path value that does not parse is answered with `400`.
///
/// ```rust,ignore
/// #[viewset(basename = "snippet")]
/// impl SnippetActions {
///     #[action(methods = "POST", detail = true)]
///     async fn highlight(id: i64, request: Request) -> ViewResult<Response> {
///         Ok(Response::ok())
///     }
/// }
/// ```
///
#[doc = include_str!("upstream_workaround_note.md")]
#[proc_macro_attribute]
pub fn viewset(args: TokenStream, input: TokenStream) -> TokenStream {
	viewset_macro::viewset_macro_impl(args.into(), input.into())
		.unwrap_or_else(|e| e.to_compile_error())
		.into()
}

/// Validate URL patterns at compile time
///
/// This macro validates URL pattern syntax at compile time, catching common errors
/// before they reach runtime. It supports both simple parameters and Django-style
/// typed parameters.
///
/// # Compile-time Validation
///
/// The macro will fail to compile if:
/// - Braces are not properly matched (e.g., `{id` or `id}`)
/// - Parameter names are empty (e.g., `{}`)
/// - Parameter names contain invalid characters
/// - Type specifiers are invalid (valid: `int`, `str`, `uuid`, `slug`, `path`)
/// - Django-style parameters are used outside braces (e.g., `<int:id>` instead of `{<int:id>}`)
///
/// # Supported Type Specifiers
///
/// - `int` - Integer values
/// - `str` - String values
/// - `uuid` - UUID values
/// - `slug` - Slug strings (alphanumeric, hyphens, underscores)
/// - `path` - Path segments (can include slashes)
///
#[proc_macro]
pub fn path(input: TokenStream) -> TokenStream {
	path_impl(input.into())
		.unwrap_or_else(|e| e.to_compile_error())
		.into()
}

/// Connect a receiver function to a signal automatically
///
/// This macro provides Django-style `@receiver` decorator functionality for Rust.
/// It automatically registers the function as a signal receiver at startup.
///
#[proc_macro_attribute]
pub fn receiver(args: TokenStream, input: TokenStream) -> TokenStream {
	let input = parse_macro_input!(input as ItemFn);

	receiver_impl(args.into(), input)
		.unwrap_or_else(|e| e.to_compile_error())
		.into()
}

/// Attribute macro for registering lifecycle hooks.
///
/// Currently supports `runserver` hooks for extending server startup behavior.
///
/// # Usage
///
/// ```rust,ignore
/// use reinhardt::commands::{RunserverHook, RunserverContext};
///
/// #[reinhardt::hook(on = runserver)]
/// struct MyValidationHook;
///
/// #[async_trait]
/// impl RunserverHook for MyValidationHook {
///     async fn validate(&self) -> Result<(), Box<dyn Error + Send + Sync>> {
///         // Fail-fast validation before server starts
///         Ok(())
///     }
/// }
/// ```
#[proc_macro_attribute]
pub fn hook(args: TokenStream, input: TokenStream) -> TokenStream {
	let input = parse_macro_input!(input as ItemStruct);
	hook::hook_impl(args.into(), input)
		.unwrap_or_else(|e| e.to_compile_error())
		.into()
}

/// Automatic dependency injection macro
///
/// This macro enables FastAPI-style dependency injection using parameter attributes.
/// Parameters marked with `#[inject]` will be automatically resolved from the
/// `InjectionContext`. Can be used with any function, not just endpoints.
///
/// # Generated Code
///
/// The macro transforms the function by:
/// 1. Removing `#[inject]` parameters from the signature
/// 2. Adding an `InjectionContext` parameter
/// 3. Injecting dependencies at the start of the function
///
#[proc_macro_attribute]
pub fn use_inject(args: TokenStream, input: TokenStream) -> TokenStream {
	let input = parse_macro_input!(input as ItemFn);

	use_inject_impl(args.into(), input)
		.unwrap_or_else(|e| e.to_compile_error())
		.into()
}

/// Derive macro for type-safe field lookups
///
/// Automatically generates field accessor methods for models, enabling
/// compile-time validated field lookups.
///
/// # Generated Methods
///
/// For each field in the struct, the macro generates a static method that
/// returns a `Field<Model, FieldType>`. The field type determines which
/// lookup methods are available:
///
/// - String fields: `lower()`, `upper()`, `trim()`, `contains()`, etc.
/// - Numeric fields: `abs()`, `ceil()`, `floor()`, `round()`
/// - DateTime fields: `year()`, `month()`, `day()`, `hour()`, etc.
/// - All fields: `eq()`, `ne()`, `gt()`, `gte()`, `lt()`, `lte()`
///
#[proc_macro_derive(QueryFields)]
pub fn derive_query_fields(input: TokenStream) -> TokenStream {
	let input = parse_macro_input!(input as syn::DeriveInput);

	derive_query_fields_impl(input)
		.unwrap_or_else(|e| e.to_compile_error())
		.into()
}

/// Derive macro for automatic OpenAPI schema generation
///
/// Automatically implements the `ToSchema` trait for structs and enums,
/// generating OpenAPI 3.0 schemas from Rust type definitions.
///
/// # Supported Types
///
/// - Primitives: `String`, `i32`, `i64`, `f32`, `f64`, `bool`
/// - `Option<T>`: Makes fields optional in the schema
/// - `Vec<T>`: Generates array schemas
/// - Custom types implementing `ToSchema`
///
/// # Features
///
/// - Automatic field metadata extraction
/// - Documentation comments become field descriptions
/// - Required/optional field detection
/// - Nested schema support
/// - Enum variant handling
///
#[proc_macro_derive(Schema)]
pub fn derive_schema(input: TokenStream) -> TokenStream {
	let input = parse_macro_input!(input as syn::DeriveInput);

	derive_schema_impl(input)
		.unwrap_or_else(|e| e.to_compile_error())
		.into()
}

/// Implements HTTP status and client-message mapping for application error enums.
#[proc_macro_derive(HttpError, attributes(http_error))]
pub fn derive_http_error(input: TokenStream) -> TokenStream {
	let input = parse_macro_input!(input as syn::DeriveInput);

	derive_http_error_impl(input)
		.unwrap_or_else(|e| e.to_compile_error())
		.into()
}

/// Attribute macro for injectable factory/provider functions and structs
///
/// This macro can be applied to both functions and structs to enable dependency injection.
///
/// # Field Attributes (Struct Only)
///
/// All struct fields must have either `#[inject]` or `#[no_inject]` attribute:
///
/// - **`#[inject]`**: Inject this field from the DI container
/// - **`#[inject(cache = false)]`**: Inject without caching
/// - **`#[inject(scope = Singleton)]`**: Use singleton scope
/// - **`#[no_inject(default = Default)]`**: Initialize with `Default::default()`
/// - **`#[no_inject(default = value)]`**: Initialize with specific value
/// - **`#[no_inject]`**: Initialize with `None` (field must be `Option<T>`)
///
/// # Restrictions
///
/// **For functions:**
/// - Function must have an explicit return type
/// - All parameters must be marked with `#[inject]`
///
/// **For structs:**
/// - Struct must have named fields
/// - All fields must have either `#[inject]` or `#[no_inject]` attribute
/// - `#[no_inject]` without default value requires field type to be `Option<T>`
/// - `Clone` is auto-derived if not already present (used by generated injection and caching paths)
/// - All `#[inject]` field types must implement `Injectable` or `InjectableType`
///
/// # Attribute Ordering
///
/// **`#[injectable]` must be placed above `#[derive(...)]` attributes.**
///
/// In Rust 2024 edition, attribute macros can only see attributes listed
/// below them. If `#[derive(Clone)]` appears above `#[injectable]`, the
/// macro cannot detect it and will add a duplicate `#[derive(Clone)]`,
/// causing a compilation error.
///
/// ```ignore
/// // Correct
/// #[injectable]
/// #[derive(Default, Debug)]
/// struct MyService { /* ... */ }
///
/// // Incorrect — may cause duplicate Clone derive
/// #[derive(Default, Debug)]
/// #[injectable]
/// struct MyService { /* ... */ }
/// ```
///
#[proc_macro_attribute]
pub fn injectable(args: TokenStream, input: TokenStream) -> TokenStream {
	// Try to parse as ItemFn first
	if let Ok(item_fn) = syn::parse::<ItemFn>(input.clone()) {
		return injectable_fn_impl(proc_macro2::TokenStream::new(), item_fn)
			.unwrap_or_else(|e| e.to_compile_error())
			.into();
	}

	// Try to parse as ItemStruct
	if let Ok(item_struct) = syn::parse::<ItemStruct>(input.clone()) {
		// Convert ItemStruct to DeriveInput for compatibility
		let derive_input = syn::DeriveInput {
			attrs: item_struct.attrs,
			vis: item_struct.vis,
			ident: item_struct.ident,
			generics: item_struct.generics,
			data: syn::Data::Struct(syn::DataStruct {
				struct_token: item_struct.struct_token,
				fields: item_struct.fields,
				semi_token: item_struct.semi_token,
			}),
		};

		return injectable_struct_impl(args.into(), derive_input)
			.unwrap_or_else(|e| e.to_compile_error())
			.into();
	}

	// Neither ItemFn nor ItemStruct
	syn::Error::new(
		proc_macro2::Span::call_site(),
		"#[injectable] can only be applied to functions or structs",
	)
	.to_compile_error()
	.into()
}

/// Attribute macro for Django-style model definition with automatic derive
///
/// Automatically adds `#[derive(Model)]` and keeps the `#[model(...)]` attribute.
/// This provides a cleaner syntax by eliminating the need to explicitly write
/// `#[derive(Model)]` on every model struct.
///
/// # Declaring relationships with `#[rel]`
///
/// `#[rel(foreign_key)]` and `#[rel(one_to_one)]` generate a `{field}_id` field
/// with the visibility of the relationship. `ForeignKeyField<User>` uses
/// the primary key of `User`. Use `ForeignKeyField<User, String>` and
/// `to_field = "code"` for a string-valued alternate key. Set `null = true`
/// to store an `Option` around the key.
///
/// A string target lets the source crate compile without the target crate.
/// Use `ForeignKeyField<"storage.Object", String>` with
/// `#[rel(foreign_key, to_field = "code", null = true)]` to store the object's
/// code in an `Option<String>`, even when its primary key is a UUID.
/// The second argument must name the underlying key type. An unqualified
/// name such as `"Object"` selects the declaring app.
///
/// The application links both crates. Before `Apps::populate()` validates
/// their relationships, register distinct but compatible Rust key types with
/// `global_registry().register_key_compatibility::<ExternalUserId, UserId>()?`.
/// Each pair needs its own registration. Storage, domain and field constraints
/// must still match.
///
/// On native builds, `row.owner(&mut db).await?` returns an optional read-only
/// `DynamicRecord` for a string target or the concrete model for a typed target.
/// Hits and misses are cached per instance, key and execution scope. Call
/// `row.reload_owner(&mut db).await?` after writes that may change the result.
///
/// # Serialization (P2)
///
/// Both the model and its Info companion derive Serde traits by default.
/// Explicit derives after `#[model]` are preserved. For earlier derives or
/// handwritten implementations, set `serde = false`. The ORM still requires
/// both traits. Set `info_serde = true` to restore automatic derives only on
/// the companion, or `info_serde = false` to disable them independently.
///
/// # Info Companion Type (Issues #4194, #5272)
///
/// # Shared columns and deferral
///
/// `shared_fields = ["tenant"]` matches the non-nullable tenant on both sides
/// using each model's `db_column`. For example, a `user` field declared as
/// `OneToOneField<"auth.User", i64>` with
/// `#[rel(one_to_one, shared_fields = ["tenant"])]` enforces uniqueness on
/// `(tenant, user_id)` and allows different tenants to reuse a user ID.
/// Every shared field must be required on both models, even if a SQL check
/// pairs the nullability of two columns. The reference itself can remain optional.
/// `SetNull` and `SetDefault` would overwrite shared columns and are rejected.
///
/// `db_constraint` names the constraint. On SQLite and PostgreSQL,
/// `deferrable = Immediate` starts with immediate checks and allows a transaction
/// to defer them. `deferrable = Deferred` checks at commit by default, so a
/// transaction can insert both halves of a required cycle. MySQL rejects either
/// explicit mode before applying the migration. Omit `deferrable` to keep the
/// backend's default timing.
///
/// # Info companion and serialization
///
/// `{Model}Info` carries `RelationInfo<T>` for implicit primary keys and
/// `RelationKeyInfo<K>` for explicit keys. Both serialize as `{"id": ...}`
/// on native and WASM (P2). Use `skip_info = true` on fields to exclude them.
/// `info = false` disables the companion. By default, the model and companion
/// derive Serde traits. Place explicit derives after `#[model]` or set
/// `serde = false` for earlier derives or handwritten implementations.
/// `info_serde` overrides that default for the companion alone. Without a
/// serializable companion, the dynamic record only supports model recovery.
///
/// The relationship markers contain an instance cache on native builds.
/// Code that copied a marker by value must use `clone()` to copy its cache.
///
/// # Model Attributes
///
/// Same as `#[derive(Model)]`. See [`derive_model`] for details.
///
#[proc_macro_attribute]
pub fn model(args: TokenStream, input: TokenStream) -> TokenStream {
	let input = parse_macro_input!(input as ItemStruct);

	model_attribute_impl(args.into(), input)
		.unwrap_or_else(|e| e.to_compile_error())
		.into()
}

/// Attribute macro for generating auth trait implementations.
///
/// Generates `BaseUser`, `FullUser` (when `full = true`), `PermissionsMixin`
/// (when `user_permissions` and `groups` fields exist), and `AuthIdentity`
/// trait implementations based on struct fields.
///
/// # Arguments
///
/// - `hasher`: Type implementing `PasswordHasher + Default` (required)
/// - `username_field`: Name of the field used as username (required)
/// - `full`: Generate `FullUser` impl (default: `false`)
///
/// # Password Hash Info Exclusion
///
/// When `#[user]` is combined with `#[model]`, the mapped password-hash field
/// is automatically excluded from the generated `{User}Info` companion on both
/// native and WASM targets. Converting `{User}Info` back into the model uses the
/// password-hash field's default value. No explicit
/// `#[field(skip_info = true)]` annotation is required for that mapped field.
///
/// # Examples
///
/// ```rust,ignore
/// #[user(hasher = reinhardt::Argon2Hasher, username_field = "email", full = true)]
/// #[derive(Serialize, Deserialize)]
/// pub struct MyUser {
///     pub id: Uuid,
///     pub email: String,
///     pub password_hash: Option<String>,
///     pub last_login: Option<DateTime<Utc>>,
///     pub is_active: bool,
///     pub is_superuser: bool,
/// }
/// ```
#[proc_macro_attribute]
pub fn user(args: TokenStream, input: TokenStream) -> TokenStream {
	let input = parse_macro_input!(input as ItemStruct);

	user_attribute_impl(args.into(), input)
		.unwrap_or_else(|e| e.to_compile_error())
		.into()
}

/// Derive macro for automatic Model implementation and migration registration
///
/// Automatically implements the `Model` trait and registers the model with the global
/// ModelRegistry for automatic migration generation.
///
/// # Model Attributes
///
/// - `app_label`: Application label (required)
/// - `table_name`: Database table name (optional; defaults to the app label and
///   struct name converted to snake_case without pluralization, such as
///   `network::HTTPRoute` to `network_http_route`)
/// - `constraints`: List of unique constraints (e.g., `unique(fields = ["field1", "field2"], name = "name")`)
///
/// # Field Attributes
///
/// - `primary_key`: Mark field as primary key (required for exactly one field)
/// - `max_length`: Maximum length for String fields (required for String)
/// - `null`: Allow NULL values (default: inferred from `Option<T>`)
/// - `blank`: Allow blank values in forms
/// - `unique`: Enforce uniqueness constraint
/// - `default`: Default value
/// - `db_column`: Custom database column name
/// - `editable`: Whether field is editable (default: true)
/// - `index`: Create a non-unique database index
/// - `condition`: SQL predicate for a partial index; requires `index = true`
/// - `upload_to`: UTC directory template required by `FileField`
/// - `file_storage`: Named storage alias for `FileField` (default: `default`)
///
/// # Supported Types
///
/// - `i32` → IntegerField
/// - `i64` → BigIntegerField
/// - `String` → CharField (requires max_length)
/// - `bool` → BooleanField
/// - `DateTime<Utc>` → DateTimeField
/// - `Date` → DateField
/// - `Time` → TimeField
/// - `f32`, `f64` → FloatField
/// - `Option<T>` → Sets null=true automatically
/// - `FileField` and `Option<FileField>` → Storage-backed logical file keys
///
/// # Requirements
///
/// - Struct must have named fields
/// - Struct must implement `Serialize` and `Deserialize`
/// - Exactly one field must be marked with `primary_key = true`
/// - String fields must specify `max_length`
///
/// # Storage-backed `FileField`
///
/// `FileField` is a typed model value when the database `file-storage` feature
/// is enabled. Its declaration must include `upload_to`, a relative UTC
/// directory template. Supported tokens are `%Y`, `%m`, `%d`, `%H`, `%M`, and
/// `%S`; rooted paths, parent components, backslashes, and unsafe components
/// are rejected. `file_storage` names a lowercase ASCII storage alias and
/// defaults to `default`. The generated `file_<field>()` descriptor exposes
/// `store(upload).await`, while `field_<field>()` carries the alias policy for
/// typed queries and assignments.
///
/// ```rust,ignore
/// #[model(app_label = "profiles", table_name = "profiles")]
/// #[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
/// struct Profile {
///     #[field(primary_key = true)]
///     id: Option<i64>,
///     #[field(
///         upload_to = "avatars/%Y/%m/%d",
///         file_storage = "private_uploads",
///         max_length = 255
///     )]
///     avatar: db::orm::FileField,
/// }
///
/// // The generated descriptor is selected explicitly for an upload.
/// let avatar = Profile::file_avatar().store(upload).await?;
/// let mut profile = Profile::build().avatar(avatar).finish();
/// profile.save().await?;
/// ```
///
/// The database migration metadata records `model_field_type = file`,
/// `upload_to`, `file_storage`, and `max_length` independently from a
/// PostgreSQL physical `storage` parameter. The value persists only its
/// logical path; hydration restores the alias from this field metadata.
/// `ImageField` is intentionally reserved for the Phase B image API. The
/// former synchronous descriptors are exposed as deprecated `LegacyFileField`
/// and `LegacyImageField` types instead.
///
#[proc_macro_derive(
	Model,
	attributes(
		model,
		model_config,
		field,
		form,
		rel,
		fk_id_field,
		serde,
		reinhardt_internal_relation_serde_skip,
		reinhardt_internal_rel_target
	)
)]
pub fn derive_model(input: TokenStream) -> TokenStream {
	let input = parse_macro_input!(input as syn::DeriveInput);

	model_derive_impl(input)
		.unwrap_or_else(|e| e.to_compile_error())
		.into()
}

/// Derive macro for automatic OrmReflectable implementation
///
/// Automatically implements the `OrmReflectable` trait for structs,
/// enabling reflection-based field and relationship access for association proxies.
///
/// ## Type Inference
///
/// Fields are automatically classified based on their types:
/// - `Vec<T>` → Collection relationship
/// - `Option<T>` (where T is non-primitive) → Scalar relationship
/// - Primitive types (i32, String, etc.) → Regular fields
///
/// ## Attributes
///
/// Override automatic inference with explicit attributes:
///
/// - `#[orm_field(type = "Integer")]` - Mark as regular field with specific type
/// - `#[orm_relationship(type = "collection")]` - Mark as collection relationship
/// - `#[orm_relationship(type = "scalar")]` - Mark as scalar relationship
/// - `#[orm_ignore]` - Exclude field from reflection
///
/// ## Supported Field Types
///
/// - **Integer**: i8, i16, i32, i64, i128, u8, u16, u32, u64, u128
/// - **Float**: f32, f64
/// - **Boolean**: bool
/// - **String**: String, str
///
#[proc_macro_derive(OrmReflectable, attributes(orm_field, orm_relationship, orm_ignore))]
pub fn derive_orm_reflectable(input: TokenStream) -> TokenStream {
	orm_reflectable_derive_impl(input)
}

/// Attribute macro for Django-style AppConfig definition with automatic derive
///
/// Automatically adds `#[derive(AppConfig)]` and keeps the `#[app_config(...)]` attribute.
/// This provides a cleaner syntax by eliminating the need to explicitly write
/// `#[derive(AppConfig)]` on every app config struct.
///
/// # Example
///
/// ```rust,ignore
/// #[app_config(name = "hello", label = "hello")]
/// pub struct HelloConfig;
///
/// // Generates a config() method:
/// let config = HelloConfig::config();
/// assert_eq!(config.name, "hello");
/// assert_eq!(config.label, "hello");
/// ```
///
/// # Attributes
///
/// - `name`: Application name (required, string literal)
/// - `label`: Application label (required, string literal)
/// - `verbose_name`: Verbose name (optional, string literal)
///
/// # Note
///
/// Direct use of `#[derive(AppConfig)]` is not allowed. Always use
/// `#[app_config(...)]` attribute macro instead.
///
#[proc_macro_attribute]
pub fn app_config(args: TokenStream, input: TokenStream) -> TokenStream {
	let input = parse_macro_input!(input as ItemStruct);

	app_config_attribute_impl(args.into(), input)
		.unwrap_or_else(|e| e.to_compile_error())
		.into()
}

/// Derive macro for automatic AppConfig factory method generation
///
/// **Note**: Do not use this derive macro directly. Use `#[app_config(...)]`
/// attribute macro instead.
///
/// This derive macro is invoked automatically by the `#[app_config(...)]` attribute.
/// Direct use will result in a compile error.
///
#[proc_macro_derive(AppConfig, attributes(app_config, app_config_internal))]
pub fn derive_app_config(input: TokenStream) -> TokenStream {
	app_config_derive::derive(input)
}

/// Collect migrations and register them with the global registry
///
/// # Deprecated since 0.2.0
///
/// **This macro is deprecated.** Use `FilesystemSource` instead for loading migrations.
/// `FilesystemSource` scans directories for `.rs` migration files and does not require
/// compile-time registration. It is consistent with `manage migrate` behavior and
/// works reliably in Cargo workspaces when using `env!("CARGO_MANIFEST_DIR")`.
///
/// This macro generates a `MigrationProvider` implementation and automatically
/// registers it with the global migration registry using `linkme::distributed_slice`.
///
/// # Requirements
///
/// - Each migration module must export a `migration()` function returning `Migration`
/// - The crate must have `reinhardt-migrations` and `linkme` as dependencies
///
#[proc_macro]
pub fn collect_migrations(input: TokenStream) -> TokenStream {
	collect_migrations::collect_migrations_impl(input.into())
		.unwrap_or_else(|e| e.to_compile_error())
		.into()
}

/// Attribute macro for ModelAdmin configuration
///
/// Automatically implements the `ModelAdmin` trait for a struct with compile-time
/// field validation against the specified model type.
///
/// # Attributes
///
/// ## Required
///
/// - `for = ModelType` - The model type to validate fields against
/// - `name = "ModelName"` - The display name for the model
///
/// ## Optional
///
/// - `list_display = [field1, field2, ...]` - Fields to display in list view (default: `[id]`)
/// - `list_select_related = [relation1, relation2, ...]` - One-level forward foreign keys to
///   eager-load in list view (default: `[]`)
/// - `date_hierarchy = field` - Date or datetime field for changelist drill-down (default: none)
/// - `list_editable = [field1, field2, ...]` - Fields editable in list view (default: `[]`)
/// - `list_filter = [field1, field2, ...]` - Fields for filtering (default: `[]`)
/// - `search_fields = [field1, field2, ...]` - Fields for search (default: `[]`)
/// - `filter_horizontal = [field1, field2, ...]` - Many-to-many fields using a horizontal selector (default: `[]`)
/// - `filter_vertical = [field1, field2, ...]` - Many-to-many fields using a vertical selector (default: `[]`)
/// - `fields = [field1, field2, ...]` - Fields to display in forms (default: all)
/// - `fieldsets = [(title = "Main", fields = [field1]), (fields = [field2], collapsed = true)]`
///   - Grouped form fields; `title` and `collapsed` are optional
///   - Cannot be combined with `fields`
/// - `readonly_fields = [field1, field2, ...]` - Read-only fields (default: `[]`)
/// - `autocomplete_fields = [field1, field2, ...]` - Foreign keys rendered as searchable controls (default: `[]`)
/// - `raw_id_fields = [field1, field2, ...]` - Foreign keys rendered as direct primary-key inputs (default: `[]`)
/// - `ordering = [(field1, asc/desc), ...]` - Default ordering (default: `[(id, desc)]`)
/// - `list_per_page = N` - Items per page (default: site default)
///
/// Relation names may be the logical model field or the persisted ID column.
/// They are normalized before form rendering and mutation. Autocomplete
/// targets must have a related `ModelAdmin::search_fields` configuration;
/// related view permission is checked before any option is returned. Option
/// labels come from `ModelAdmin::object_label`, with the target primary key as
/// the fallback. The server revalidates the target, permission, scalar ID,
/// existence, and nullability before every create or update.
///
/// # Compile-time Field Validation
///
/// Field names are validated at compile time against the model's `field_xxx()` methods.
/// Entries in `list_select_related` are validated against the model's generated
/// `ForeignKeyField` accessors. Scalar, one-to-one, reverse, many-to-many, and unknown
/// fields are rejected at compile time.
///
/// # Generated Code
///
/// The macro generates:
/// 1. The struct definition
/// 2. Compile-time field validation code
/// 3. `ModelAdmin` trait implementation with `#[async_trait]`
///
#[proc_macro_attribute]
pub fn admin(args: TokenStream, input: TokenStream) -> TokenStream {
	let input = parse_macro_input!(input as ItemStruct);

	admin_impl(args.into(), input)
		.unwrap_or_else(|e| e.to_compile_error())
		.into()
}

/// Attribute macro for applying partial updates to target structs
///
/// Automatically adds `#[derive(ApplyUpdate)]` and creates a helper config attribute.
/// This provides a cleaner syntax for defining update request structs.
///
/// # Attributes
///
/// - `target(Type1, Type2, ...)`: Target types to generate `ApplyUpdate` implementations for
///
/// # Field Attributes
///
/// - `#[apply_update(skip)]`: Skip this field during update application
/// - `#[apply_update(rename = "field_name")]`: Use a different field name on the target
///
#[proc_macro_attribute]
pub fn apply_update(args: TokenStream, input: TokenStream) -> TokenStream {
	let input = parse_macro_input!(input as ItemStruct);

	apply_update_attribute_impl(args.into(), input)
		.unwrap_or_else(|e| e.to_compile_error())
		.into()
}

/// Derive macro for automatic `ApplyUpdate` trait implementation
///
/// **Note**: Do not use this derive macro directly. Use `#[apply_update(...)]`
/// attribute macro instead.
///
#[proc_macro_derive(ApplyUpdate, attributes(apply_update, apply_update_config))]
pub fn derive_apply_update(input: TokenStream) -> TokenStream {
	let input = parse_macro_input!(input as syn::DeriveInput);

	apply_update_derive_impl(input)
		.unwrap_or_else(|e| e.to_compile_error())
		.into()
}

/// Derive macro for struct-level validation
///
/// Implements the `Validate` trait using `#[validate(...)]` field attributes
/// to call Reinhardt's built-in validators.
///
/// # Supported Attributes
///
/// - `#[validate(email)]` - Validate email format
/// - `#[validate(url)]` - Validate URL format
/// - `#[validate(length(min = N, max = M))]` - Validate string length
/// - `#[validate(range(min = N, max = M))]` - Validate numeric range
/// - `message = "..."` - Custom error message (inside rule parentheses)
///
/// `Option<T>` fields are skipped when `None`.
///
#[proc_macro_derive(Validate, attributes(validate))]
pub fn derive_validate(input: TokenStream) -> TokenStream {
	let input = parse_macro_input!(input as syn::DeriveInput);

	validate_derive::validate_derive_impl(input)
		.unwrap_or_else(|e| e.to_compile_error())
		.into()
}

/// Derives explicit database codecs for a unit enum.
///
/// The enum must declare its physical representation and every unit variant
/// must declare an explicit persistent value. String and `i32` representations
/// are supported:
///
/// ```rust,ignore
/// use reinhardt::ModelEnum;
/// use reinhardt::core::serde::{Deserialize, Serialize};
///
/// #[derive(ModelEnum, Clone, Debug, PartialEq, Serialize, Deserialize)]
/// #[model_enum(repr = "string")]
/// enum Status {
///     #[model_enum(value = "queued")]
///     Queued,
///     #[model_enum(value = "in_progress")]
///     Running,
/// }
///
/// #[derive(ModelEnum, Clone, Debug, PartialEq, Serialize, Deserialize)]
/// #[model_enum(repr = "i32")]
/// enum Priority {
///     #[model_enum(value = 10)]
///     Low,
///     #[model_enum(value = 20)]
///     High,
/// }
/// ```
///
/// The derive implements the ORM's database codec and model-enum metadata
/// contracts. Model fields may use the enum directly or as `Option<Enum>`.
/// Generated migrations use a character column for `"string"`, an integer
/// column for `"i32"`, and a named check constraint containing the declared
/// values.
///
/// Rust variant names, serde names, and database values are independent
/// contracts. For example, `#[serde(rename = "RUNNING")]` changes serialized
/// data but does not change `#[model_enum(value = "in_progress")]`.
///
/// Duplicate values, missing values, data-carrying variants, explicit Rust
/// discriminants, and values that do not match the selected representation are
/// rejected at compile time. An unknown scalar read from the database returns
/// a contextual ORM hydration error instead of selecting a fallback variant.
#[proc_macro_derive(ModelEnum, attributes(model_enum))]
pub fn derive_model_enum(input: TokenStream) -> TokenStream {
	let input = parse_macro_input!(input as syn::DeriveInput);

	model_enum_derive::model_enum_derive_impl(input)
		.unwrap_or_else(|error| error.to_compile_error())
		.into()
}

/// Attribute macro for DTOs shared between the server (`native` cfg) and
/// client (`wasm`) builds.
///
/// The macro:
///
/// 1. Emits shared `#[derive(::reinhardt::Validate)]` support for DTO checks
///    that run in both client and server builds.
/// 2. Leaves every `#[validate(...)]` field attribute unconditional instead of
///    wrapping validation attributes in native-only `cfg_attr` gates. With the
///    explicit `schema` option, it also emits a native-only
///    `::reinhardt::rest::openapi::Schema` derive and gates `#[schema(...)]`
///    attributes to native builds.
/// 3. Is idempotent: legacy `#[cfg_attr(native, derive(Validate))]` forms that
///    appear below `#[dto]` are normalized to the shared derive instead of
///    duplicated.
///
/// # `#[dto]` vs [`macro@model`]
///
/// Both are struct attributes, but they describe different things and live in
/// different files:
///
/// | | `#[model]` (ORM) | `#[dto]` (this macro) |
/// |---|---|---|
/// | What | A persistent record | A wire-level data shape |
/// | Where it lives | `apps/<app>/models/*.rs` | `apps/<app>/shared/types.rs` |
/// | Where it runs | Server only (`native`) | Both server (`native`) and client (`wasm`) |
/// | What it adds | Table mapping, primary key, FK fields, migrations | Shared `Validate` derive and optional native-only `Schema` derive |
/// | Boundary it crosses | Rust ↔ database | Server ↔ client (via `#[server_fn]`, REST handlers, WebSocket payloads) |
///
/// "DTO" is the industry-standard term for the second row — a data-transfer
/// object that is serialized on one side, sent over the wire, and
/// deserialized on the other side.
///
/// # Example
///
/// ```rust,ignore
/// use reinhardt::dto;
/// use serde::{Deserialize, Serialize};
///
/// #[dto(schema)]
/// #[derive(Debug, Clone, Serialize, Deserialize)]
/// pub struct LoginRequest {
///     #[validate(email(message = "Invalid email address"))]
///     pub email: String,
///
///     #[validate(length(min = 1, message = "Password is required"))]
///     pub password: String,
/// }
/// ```
///
/// Expands (conceptually) to:
///
/// ```rust,ignore
/// #[derive(::reinhardt::Validate)]
/// #[cfg_attr(native, derive(::reinhardt::rest::openapi::Schema))]
/// #[derive(Debug, Clone, Serialize, Deserialize)]
/// pub struct LoginRequest {
///     #[validate(email(message = "Invalid email address"))]
///     pub email: String,
///
///     #[validate(length(min = 1, message = "Password is required"))]
///     pub password: String,
/// }
/// ```
///
/// # Requirements
///
/// - OpenAPI schema generation is not implicit. Add the bare `schema` option
///   (`#[dto(schema)]`) for a DTO that should be part of generated OpenAPI
///   documentation. The consumer's native build must enable the `openapi`
///   feature.
/// - Applies only to named-field `struct` items. Tuple structs, unit structs,
///   enums, and unions produce a compile error.
/// - The only supported argument is `schema`; all other arguments produce a
///   compile error.
/// - Unconditional `#[derive(Validate)]` on the same struct is supported when
///   it is written *below* `#[dto]`. `#[dto]` treats it as the shared validation
///   derive and does not emit a duplicate.
/// - Legacy `#[cfg_attr(native, derive(Validate))]` forms are accepted and
///   normalized to the shared validation derive for client and server builds
///   when they are written *below* `#[dto]`. Attribute proc macros only observe
///   attributes that appear under them in source order.
/// - Existing `Validate` derives may use a qualified path; the final path
///   segment is used when checking for an existing derive.
/// - With `#[dto(schema)]`, a bare separate `#[derive(Schema)]` is rejected.
///   Qualified facade and directly referenced
///   `reinhardt_rest::openapi::Schema` derives are normalized to native-only
///   `cfg_attr` derives.
///
/// ```rust,ignore
/// #[dto(schema)]
/// #[cfg_attr(native, derive(Validate))]
/// pub struct LoginRequest { /* ... */ }
/// ```
#[proc_macro_attribute]
pub fn dto(args: TokenStream, input: TokenStream) -> TokenStream {
	let input = parse_macro_input!(input as syn::DeriveInput);

	dto::dto_impl(args.into(), input)
		.unwrap_or_else(|e| e.to_compile_error())
		.into()
}

/// Settings attribute macro for composable configuration.
///
/// # Fragment mode
///
/// Marks a struct as a root settings fragment:
///
/// ```rust,ignore
/// #[settings(fragment = true, section = "cache")]
/// pub struct CacheSettings {
///     pub backend: String,
/// }
/// ```
///
/// Mark a terminal field as secret with `#[setting(secret)]`. Resolved settings
/// metadata records only its classification and key presence, never its value.
/// When the fragment derives `Debug` (explicitly or through the macro's default
/// derives), the macro replaces that derive with an impl that prints secret
/// fields as `"[REDACTED]"` (`Some("[REDACTED]")` / `None` for `Option`).
/// A hand-written `Debug` impl is left untouched.
///
/// Omitting `section = "..."` creates an embedded settings node instead of a
/// root fragment. Embedded nodes participate in recursive schema metadata and
/// required-field validation below a root fragment, but they do not implement
/// `SettingsFragment` and cannot be composed directly:
///
/// ```rust,ignore
/// #[settings(fragment = true, default_policy = "required")]
/// pub struct DatabaseConfig {
///     pub engine: String,
///     pub host: String,
/// }
/// ```
///
/// Fields whose released Rust type cannot use a secret wrapper can opt into
/// secret schema classification explicitly. The generated schema then exposes
/// a leaf in settings metadata and includes the field in redaction paths while
/// preserving its ordinary typed `FieldRef`:
///
/// ```rust,ignore
/// #[settings(fragment = true, section = "service")]
/// pub struct ServiceSettings {
///     #[setting(secret)]
///     pub api_key: String,
/// }
/// ```
///
/// # Composition mode
///
/// Composes fragments into a project settings struct.
///
/// Supports two syntax forms:
/// - **Explicit**: `key: Type` — specify field name explicitly
/// - **Implicit**: `Type` — infer field name from type (requires `Settings` suffix)
///
/// Both forms can be mixed freely:
///
/// ```rust,ignore
/// // All implicit (XxxSettings → xxx)
/// #[settings(CoreSettings | CacheSettings | SessionSettings)]
/// pub struct ProjectSettings;
///
/// // Mixed implicit + explicit
/// #[settings(CoreSettings | CacheSettings | static_files: StaticSettings)]
/// pub struct ProjectSettings;
///
/// // Explicit only (original syntax, still fully supported)
/// #[settings(core: CoreSettings | cache: CacheSettings)]
/// pub struct ProjectSettings;
/// ```
///
/// Types without `Settings` suffix require explicit `key: Type` syntax. Note that
/// even for `*Settings` types, if the inferred field name would be a Rust keyword
/// (e.g. `StaticSettings` → `static`), you must use explicit `key: Type` syntax,
/// as in `static_files: StaticSettings` above.
#[proc_macro_attribute]
pub fn settings(args: TokenStream, input: TokenStream) -> TokenStream {
	let input_struct = parse_macro_input!(input as ItemStruct);

	// Detect mode: if args contain "fragment", use fragment handler
	let args_str = args.to_string();
	if args_str.contains("fragment") {
		settings_fragment::settings_fragment_impl(args.into(), input_struct)
			.unwrap_or_else(|e| e.to_compile_error())
			.into()
	} else {
		settings_compose::settings_compose_impl(args.into(), input_struct)
			.unwrap_or_else(|e| e.to_compile_error())
			.into()
	}
}

/// WebSocket consumer macro. Parallel to `#[get]` / `#[post]`.
///
/// Annotates an `async fn` that handles WebSocket messages (`on_message`).
/// Generates a `{FnName}Consumer` struct implementing `WebSocketConsumer`,
/// a route selector, fallible executable registration, inventory metadata,
/// and URL resolver extension traits.
///
/// # Example
///
/// ```ignore
/// use reinhardt::websocket;
/// use reinhardt_websockets::consumers::{ConsumerContext, WebSocketResult};
/// use reinhardt_websockets::connection::Message;
///
/// #[websocket("/ws/chat/{room_id}/", name = "chat_ws")]
/// pub async fn chat_ws(
///     context: &mut ConsumerContext,
///     message: Message,
/// ) -> WebSocketResult<()> {
///     context.send_text("pong".to_string()).await
/// }
/// ```
#[proc_macro_attribute]
pub fn websocket(args: TokenStream, input: TokenStream) -> TokenStream {
	let input = parse_macro_input!(input as ItemFn);
	websocket::websocket_impl(args.into(), input)
		.unwrap_or_else(|e| e.to_compile_error())
		.into()
}

/// Function-like proc macro for multi-file view modules.
///
/// When a view module uses per-file endpoint organization (one file per view in
/// `views/`), the URL resolver modules generated by `#[get]`/`#[post]`/etc.
/// live inside the submodules. This macro generates `pub use submod::*;`
/// for each `pub mod` declaration, bringing endpoint functions and their
/// resolver modules into the parent module scope.
///
/// This enables resolvers to be discovered using the standard
/// parent-module path convention (e.g., `.endpoint(views::login)`).
///
/// # Usage
///
/// ```rust,ignore
/// // views.rs (multi-file pattern)
/// use reinhardt::flatten_imports;
///
/// flatten_imports! {
///     pub mod login;
///     pub mod register;
/// }
///
/// // Generates:
/// //   pub mod login;
/// //   pub mod register;
/// //   pub use login::*;
/// //   pub use register::*;
/// ```
///
/// For single-file views where all functions are defined directly in
/// `views.rs`, this macro is not needed.
#[proc_macro]
pub fn flatten_imports(input: TokenStream) -> TokenStream {
	flatten_imports::flatten_imports_impl(input.into())
		.unwrap_or_else(|e| e.to_compile_error())
		.into()
}
