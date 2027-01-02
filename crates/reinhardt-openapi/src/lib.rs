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
//! By default, `OpenApiRouter::wrap` serves the OpenAPI JSON specification at
//! `/api/openapi.json`, Swagger UI at `/api/docs`, and Redoc UI at `/api/redoc`.
//! When using `runserver`, your `#[routes]` function returns a `UnifiedRouter`
//! or `ServerRouter` and `runserver` wraps it automatically. To wrap a router
//! directly, call [`OpenApiRouter::wrap`] or [`OpenApiRouter::wrap_with`]:
//!
//! ```rust
//! use reinhardt_openapi::{OpenApiEndpoints, OpenApiRouter};
//! use reinhardt_urls::routers::ServerRouter;
//!
//! # fn main() -> Result<(), reinhardt_openapi::SchemaError> {
//! let router = ServerRouter::new();
//!
//! // Default paths: /api/openapi.json, /api/docs, /api/redoc
//! let default_wrapped = OpenApiRouter::wrap(router)?;
//! assert_eq!(default_wrapped.json_path(), "/api/openapi.json");
//!
//! // Custom paths via OpenApiEndpoints
//! let endpoints = OpenApiEndpoints::new()
//!     .json_path("/docs/openapi.json")
//!     .swagger_path("/docs")
//!     .redoc_path("/docs/redoc");
//! let custom_wrapped = OpenApiRouter::wrap_with(ServerRouter::new(), endpoints)?;
//! assert_eq!(custom_wrapped.swagger_path(), "/docs");
//! # Ok(())
//! # }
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
pub use router_wrapper::OpenApiEndpoints;
pub use router_wrapper::OpenApiRouter;
