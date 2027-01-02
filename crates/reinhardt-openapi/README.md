# reinhardt-openapi

OpenAPI router wrapper for Reinhardt framework.

## Overview

This crate provides a router wrapper that automatically adds OpenAPI documentation endpoints to a router. The wrapper intercepts requests to documentation paths and serves them from memory, delegating all other requests to the wrapped router.

The document describes exactly the routes the wrapped router mounts, at their mounted paths. Only handlers declared with an HTTP method macro (`#[get]`, `#[post]`, ...) are documented. Document-level configuration is declared on the root router with `openapi_document(OpenApiDocument::new()...)`. `runserver` wraps the launch router automatically unless `--no-docs` is passed.

## Features

- **Mounted-route documents**: Paths include mount prefixes, and operation IDs include namespaces
- **Zero-copy documentation serving**: OpenAPI schema is generated once at wrap time
- **Configurable endpoints**: Customize paths via `OpenApiEndpoints` and `OpenApiRouter::wrap_with`, with validation and static route collision detection
- **Swagger UI**: Interactive API documentation at `/api/docs` by default
- **Redoc UI**: Alternative documentation view at `/api/redoc` by default
- **OpenAPI JSON**: Raw specification at `/api/openapi.json` by default

## Usage

When using `runserver`, your `#[routes]` function returns a `UnifiedRouter` or `ServerRouter` and `runserver` wraps it automatically. To wrap a router directly, call `OpenApiRouter::wrap` for the default paths or `OpenApiRouter::wrap_with` with `OpenApiEndpoints`:

```rust
use reinhardt_openapi::{OpenApiEndpoints, OpenApiRouter};
use reinhardt_urls::routers::ServerRouter;

let router = ServerRouter::new();

// Default paths: /api/openapi.json, /api/docs, /api/redoc
let wrapped = OpenApiRouter::wrap(router)?;

// Custom paths:
let endpoints = OpenApiEndpoints::new()
    .json_path("/docs/openapi.json")
    .swagger_path("/docs")
    .redoc_path("/docs/redoc");
let custom_wrapped = OpenApiRouter::wrap_with(ServerRouter::new(), endpoints)?;
```

## Why a Separate Crate?

This crate exists to break a circular dependency chain in the Reinhardt framework:

```
reinhardt-urls → reinhardt-views → reinhardt-rest → reinhardt-urls (cycle!)
```

By placing `OpenApiRouter` in its own crate that depends on both `reinhardt-urls` and `reinhardt-rest`, we avoid this cycle:

```
reinhardt-openapi
    ├── reinhardt-urls (Route, Router trait)
    └── reinhardt-rest (SchemaGenerator, SwaggerUI, RedocUI)
```

## License

Licensed under the BSD 3-Clause License.
