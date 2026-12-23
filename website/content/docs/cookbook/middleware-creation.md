+++
title = "Middleware Creation"
weight = 30
+++

# Middleware Creation

Guide to creating custom middleware.

## Table of Contents

- [Middleware trait](#middleware-trait)
- [Basic Middleware](#basic-middleware)
- [Conditional Execution](#conditional-execution)
- [Stateful Middleware](#stateful-middleware)
- [Middleware Ordering](#middleware-ordering)
- [Available Middleware](#available-middleware)

---

## Middleware trait

All middleware must implement the `Middleware` trait.

```rust
use async_trait::async_trait;
use reinhardt::{Handler, Request, Response, ViewResult};
use std::sync::Arc;

// The framework provides this trait (shown here for reference):
#[async_trait]
pub trait Middleware: Send + Sync {
    /// Process the request and optionally call the next handler
    async fn process(&self, request: Request, next: Arc<dyn Handler>) -> ViewResult<Response>;

    /// Determine if this middleware should process the request
    fn should_continue(&self, _request: &Request) -> bool {
        true
    }
}
```

---

## Basic Middleware

### Request Logging Middleware

```rust
use async_trait::async_trait;
use reinhardt::{Handler, Middleware, Request, Response, ViewResult};
use std::sync::Arc;

pub struct LoggingMiddleware;

#[async_trait]
impl Middleware for LoggingMiddleware {
    async fn process(&self, request: Request, next: Arc<dyn Handler>) -> ViewResult<Response> {
        println!("Request: {} {}", request.method, request.uri.path());

        // Call next handler or middleware
        let response = next.handle(request).await?;

        println!("Response: {}", response.status);
        Ok(response)
    }
}
```

### Custom Header Middleware

```rust
use async_trait::async_trait;
use reinhardt::{Handler, Middleware, Request, Response, ViewResult};
use std::sync::Arc;

pub struct CustomHeaderMiddleware {
    pub header_name: String,
    pub header_value: String,
}

impl CustomHeaderMiddleware {
    pub fn new(name: &str, value: &str) -> Self {
        Self {
            header_name: name.to_string(),
            header_value: value.to_string(),
        }
    }
}

#[async_trait]
impl Middleware for CustomHeaderMiddleware {
    async fn process(&self, request: Request, next: Arc<dyn Handler>) -> ViewResult<Response> {
        let mut response = next.handle(request).await?;

        // Add custom header to response
        response.headers.insert(
            hyper::header::HeaderName::from_bytes(self.header_name.as_bytes()).unwrap(),
            hyper::header::HeaderValue::from_str(&self.header_value).unwrap(),
        );

        Ok(response)
    }
}
```

---

## Conditional Execution

### Implementing `should_continue()`

Execute middleware only under certain conditions.

```rust
use async_trait::async_trait;
use reinhardt::{Handler, Middleware, Request, Response, ViewResult};
use std::sync::Arc;

pub struct AdminOnlyMiddleware;

#[async_trait]
impl Middleware for AdminOnlyMiddleware {
    fn should_continue(&self, request: &Request) -> bool {
        // Only process /admin/ paths
        request.uri.path().starts_with("/admin/")
    }

    async fn process(&self, request: Request, next: Arc<dyn Handler>) -> ViewResult<Response> {
        // Admin check logic
        let auth_header = request.get_header("Authorization");

        if auth_header.is_some() && auth_header.unwrap().starts_with("Bearer admin") {
            next.handle(request).await
        } else {
            Ok(Response::forbidden())
        }
    }
}
```

---

## Stateful Middleware

### Rate Limiting Middleware

```rust
use async_trait::async_trait;
use reinhardt::{Handler, Middleware, Request, Response, ViewResult};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub struct RateLimiter {
    requests: Arc<Mutex<HashMap<String, Vec<Instant>>>>,
    max_requests: usize,
    window: Duration,
}

impl RateLimiter {
    pub fn new(max_requests: usize, window: Duration) -> Self {
        Self {
            requests: Arc::new(Mutex::new(HashMap::new())),
            max_requests,
            window,
        }
    }

    fn check_rate_limit(&self, key: &str) -> bool {
        let mut requests = self.requests.lock().unwrap();
        let now = Instant::now();
        let entry = requests.entry(key.to_string()).or_insert_with(Vec::new);

        // Remove old requests
        entry.retain(|&t| now.duration_since(t) < self.window);

        if entry.len() >= self.max_requests {
            false
        } else {
            entry.push(now);
            true
        }
    }
}

#[async_trait]
impl Middleware for RateLimiter {
    fn should_continue(&self, _request: &Request) -> bool {
        true
    }

    async fn process(&self, request: Request, next: Arc<dyn Handler>) -> ViewResult<Response> {
        let client_ip = request.get_client_ip()
            .map(|ip| ip.to_string())
            .unwrap_or_else(|| "unknown".to_string());

        if self.check_rate_limit(&client_ip) {
            next.handle(request).await
        } else {
            Ok(Response::internal_server_error()
                .with_body("Rate limit exceeded")
                .with_stop_chain(true))
        }
    }
}
```

---

## Middleware Ordering

### Recommended Order

Middleware execution order matters. The server assigns the request id and
opens the request tracing span before any middleware runs, so middleware can
read the id with `request.request_id()`, and it logs every request itself
(see [Request logging](#request-logging) and
[Distributed tracing](#distributed-tracing)). A typical recommended order:

1. `SecurityMiddleware` - Apply security headers
2. `CorsMiddleware` - Handle CORS preflight
3. `SessionMiddleware` - Load session
4. `AuthenticationMiddleware` - Authenticate user
5. `CsrfMiddleware` - Validate CSRF token
6. `RateLimitMiddleware` - Apply rate limits
7. Application handlers

```rust
use reinhardt::ServerRouter;
use reinhardt::{CorsMiddleware, SessionMiddleware};
use reinhardt_middleware::{SecurityMiddleware, CsrfMiddleware, RateLimitMiddleware};

let router = ServerRouter::new()
    .with_middleware(SecurityMiddleware::new())
    .with_middleware(CorsMiddleware::permissive())
    .with_middleware(SessionMiddleware::new(store))
    .with_middleware(CsrfMiddleware::default())
    .with_middleware(RateLimitMiddleware::new(strategy, store));
```

---

## Available Middleware

Reinhardt includes 30+ built-in middleware components.

### Authentication & Authorization

| Middleware | Description |
|------------|-------------|
| `AuthenticationMiddleware` | Session-based user authentication |

### Security

| Middleware | Description |
|------------|-------------|
| `CorsMiddleware` | Cross-Origin Resource Sharing |
| `CsrfMiddleware` | CSRF token protection |
| `CspMiddleware` | Content Security Policy headers |
| `XFrameOptionsMiddleware` | Clickjacking protection |
| `HttpsRedirectMiddleware` | Force HTTPS connections |
| `SecurityMiddleware` | Combined security headers |

### Performance

| Middleware | Description |
|------------|-------------|
| `CacheMiddleware` | HTTP response caching |
| `GZipMiddleware` | Gzip compression |
| `BrotliMiddleware` | Brotli compression |
| `ETagMiddleware` | ETag generation and validation |
| `ConditionalGetMiddleware` | Conditional GET support |

### Observability

| Middleware | Description |
|------------|-------------|
| `MetricsMiddleware` | Performance metrics collection |

### Request logging

The HTTP servers log every request themselves, including responses produced
before middleware runs (admission rejections, body limits and timeouts). Each
finished or aborted response emits one `tracing` event with target
`reinhardt::access`; turning an error into a response emits one event with
target `reinhardt::error` (`error` for 5xx, `debug` for 4xx).

`runserver` prints access log events in the Django development server format
and other events at `warn`. Set `RUST_LOG` to change the filter, for example
`RUST_LOG=warn,reinhardt::request=info,reinhardt::access=info,reinhardt::error=debug`. Applications that
install their own subscriber can add `reinhardt::server::AccessLogRenderer` to
keep the development format.

`runserver`'s gRPC listener does the same for every call through
`reinhardt::grpc::RequestObservabilityLayer`: the same request id and trusted
upstreams, an `rpc.request` span, and one access log event with `rpc.service`,
`rpc.method` and `rpc.grpc.status_code` when the response stream ends. The
event is logged at `error` for `UNKNOWN`, `DEADLINE_EXCEEDED`, `UNIMPLEMENTED`,
`INTERNAL`, `UNAVAILABLE` and `DATA_LOSS`, and at `info` otherwise. To get the
same behaviour on your own tonic server, add the layer as its outermost layer.

### Distributed tracing

Every request runs inside an `http.request` span. When a trusted upstream
(listed in `[core.security] trusted_upstreams`) sends W3C `traceparent` and
`tracestate` headers, the server records the trace id as `trace_id` on the span
and on the access log event, and stores a `TraceContext` in the request
extensions. Trace context from any other peer is ignored.

When the router matches a route, it records the declared route template on the
span as `http.route` and names the span after it, for example
`GET /api/users/{id}/`. Group spans and metrics by the template rather than the
concrete path, which creates one series per id. Requests that match no route
leave `http.route` empty, and the span name stays the method alone.

Reinhardt does not depend on OpenTelemetry. To export spans with a remote
parent, register a request span hook; it runs before the span is first
entered, which `tracing-opentelemetry` requires:

```rust
use reinhardt::server::RequestSpanHook;
use tracing_opentelemetry::OpenTelemetrySpanExt;

let server = HttpServer::new(router).with_request_span_hook(RequestSpanHook::new(
    |span, trace_context| {
        if let Some(context) = trace_context {
            // Build an OpenTelemetry context from `context.trace_id()`,
            // `context.parent_id()` and `context.trace_flags()`.
            let _ = span.set_parent(remote_otel_context(context));
        }
    },
));
```

Under `runserver`, return the same hook from `RunserverHook::request_span_hook`.
Outbound `traceparent` injection stays with your OpenTelemetry propagator.

### Rate Limiting

| Middleware | Description |
|------------|-------------|
| `RateLimitMiddleware` | API rate limiting |

### Resilience

| Middleware | Description |
|------------|-------------|
| `CircuitBreakerMiddleware` | Circuit breaker pattern |
| `TimeoutMiddleware` | Request timeout handling |

### Session & State

| Middleware | Description |
|------------|-------------|
| `SessionMiddleware` | Session management |
| `SiteMiddleware` | Multi-site support |
| `LocaleMiddleware` | Internationalization and locale detection |

### Utility

| Middleware | Description |
|------------|-------------|
| `CommonMiddleware` | Common HTTP functionality |
| `BrokenLinkEmailsMiddleware` | Broken link notification |
| `FlatpagesMiddleware` | Static page serving from database |

---

## See Also

- [CORS Configuration](../cors/)
- [Serving Static Files](../static-files/)
- [Request API](https://docs.rs/reinhardt-http/latest/reinhardt_http/struct.Request.html)
- [Response API](https://docs.rs/reinhardt-http/latest/reinhardt_http/struct.Response.html)
