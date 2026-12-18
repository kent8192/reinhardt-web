#![warn(missing_docs)]

//! # Reinhardt OpenAPI Router
//!
//! OpenAPI router wrapper that automatically adds documentation endpoints.
//!
//! ## Overview
//!
//! This crate provides a router wrapper that intercepts requests to OpenAPI
//! documentation paths and serves them from memory, delegating all other
//! requests to the wrapped router.
//!
//! The document describes exactly the routes the wrapped router mounts, at
//! their mounted paths. Only handlers declared with an HTTP method macro
//! (`#[get]`, `#[post]`, ...) are documented. Document-level configuration
//! is declared on the root router with `openapi_document`.
//!
//! `runserver` wraps the launch router automatically unless `--no-docs` is
//! passed, and the `generateopenapi` command writes the same document to a
//! file.
//!
//! ## Example
//!
//! Apply `OpenApiRouter::wrap` inside the `#[routes]` function to expose OpenAPI
//! documentation alongside your application routes:
//!
//! ```rust,ignore
//! use reinhardt::routes;
//! use reinhardt_openapi::OpenApiRouter;
//! use reinhardt_urls::routers::UnifiedRouter;
//!
//! #[routes]
//! pub fn routes() -> OpenApiRouter<UnifiedRouter> {
//!     let router = UnifiedRouter::new()
//!         // Mount your application routes here
//!         .mount("/", some_app::urls::routes());
//!
//!     // Wrap with OpenAPI endpoints — served at:
//!     // - /api/openapi.json (OpenAPI spec)
//!     // - /api/docs (Swagger UI)
//!     // - /api/redoc (Redoc UI)
//!     OpenApiRouter::wrap(router).expect("Failed to wrap router with OpenAPI")
//! }
//! ```
//!
//! ## Separation Rationale
//!
//! This crate exists separately from `reinhardt-rest` to break a circular
//! dependency chain:
//!
//! ```text
//! reinhardt-urls → reinhardt-views → reinhardt-rest → reinhardt-urls (cycle!)
//! ```
//!
//! By placing `OpenApiRouter` in its own crate that depends on both
//! `reinhardt-urls` and `reinhardt-rest`, we avoid this cycle:
//!
//! ```text
//! reinhardt-openapi
//!     ├── reinhardt-urls (Route, Router trait, documented route topology)
//!     └── reinhardt-rest (SchemaGenerator, SwaggerUI, RedocUI)
//! ```

mod router_wrapper;

pub use reinhardt_rest::openapi::SchemaError;
pub use router_wrapper::AuthGuard;
pub use router_wrapper::DocumentedRouter;
pub use router_wrapper::OpenApiRouter;
