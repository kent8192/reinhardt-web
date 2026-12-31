# WASM/Native API Parity Contract

Public APIs that can be named by normal application code in both native and
`wasm32-unknown-unknown` builds must declare one parity level.

## Parity Levels

| Level | Name | Contract | Call-site result |
|---|---|---|---|
| P2 | Behavioral parity | The symbol exists and performs meaningful target-specific behavior on both targets. | cfg-free use on both targets |
| P1 | Symbol parity | The symbol exists on both targets, and one target is inert by design. | cfg-free naming and type-checking |
| P0 | Target-only behavior | The behavior is intentionally absent from the other target. | misuse fails at compile time |

The level applies per symbol. A type can be P1 while selected methods are P0.

## P2 API Surface

| API | Native behavior | WASM behavior |
|---|---|---|
| Reinhardt Query sequence/identity ASTs and builders | Construct literal qualified sequence identifiers, options, ownership, and identity clauses. | Construct and render the same driver-free SQL ASTs. |
| Generated `ModelFormPatchPayload::clean_and_validate_patch` implementation with native forms support | Requires `reinhardt-forms` or facade `forms`; validates submitted values through the native forms engine. | Core `macros` and `validators` or facade `pages` validate the same submitted values without persistence dependencies. |
| `QueryHandle::is_invalidated` | Reports whether an explicit invalidation still needs a successful completion, independently of hydration staleness. | Reports the same reactive invalidation state. |
| `WebSocketEventError` | Represents the same payload-free error categories. | Represents the same payload-free error categories. |
| `WebSocketSubscriptionOptions` | Stores the nonzero frame-size limit. | Stores the same limit for event decoding. |
| `WebSocketSubscriptionOptions::new` | Constructs options from a nonzero byte limit. | Constructs the same options. |
| `page!` controlled `bind:` directive and `control_binding` support types | Renders signal state during SSR and synchronizes values in native component tests. | Adopts the live control property during hydration, then synchronizes user and signal writes. |
| `model_info::RelationKeyInfo<K>` and `InfoModel` identity constants (`APP_LABEL`, `MODEL_NAME`, `QUALIFIED_NAME`) | Carries key-only `{Model}Info` relationship payloads (`{"id": ...}`) and canonical app-qualified model identity for string-targeted and custom-key relationships. | Serializes and deserializes the same key-only `{Model}Info` payloads without linking target models, runtime registries, or database drivers. |

Both targets apply browser text-fallback sanitization for unknown input types
and ignore reactive type or select-cardinality changes that would invalidate an
existing binding.

Without native forms support, generated model-form patch validation has P0
(WASM-only) parity. The core trait remains nameable on both targets, but native
core-only derives do not emit its implementation or named cleaned payload type.

## P1 API Surface

| API | Native behavior | WASM behavior |
|---|---|---|
| `UnifiedRouter::server` | Invokes the closure and stores native server routes. | Type-checks and drops the closure without invoking it. |
| `WebSocketHandle::subscribe` | Returns an inert local guard without network or callback effects. | Decodes and delivers each browser frame in the live owner scope. |
| `WebSocketHandle::subscribe_json` | Returns an inert local guard without network or callback effects. | Decodes and delivers JSON text events. |
| `WebSocketSubscription` | Owns inert local cleanup without network or callback effects. | Revokes delivery when dropped. |
| `use_websocket_subscription` | Retains an inert guard for local scope cleanup without external registration or I/O. | Owns typed event delivery until scope disposal. |
| `use_websocket_json_subscription` | Retains an inert guard for local scope cleanup without external registration or I/O. | Owns JSON event delivery until scope disposal. |
| `UnifiedRouter::client` | Type-checks and drops the closure without invoking it. | Invokes the closure and stores client routes. |
| `UnifiedRouter::openapi_document` / `ServerRouter::openapi_document` | Stores the OpenAPI document configuration on the server router. | Drops the configuration; WASM builds register no server routes. |
| `OpenApiDocument` | Configures the document generated from the mounted routes. | Constructs the same value so shared router builders type-check. |
| `SecurityScheme`, `SecuritySchemeKind`, `ApiKeyLocation` | Declare the security schemes published in the generated document. | Construct the same values so shared `OpenApiDocument` configuration type-checks. |
| `DocumentTag`, `DocumentServer` | Read back the tags and servers declared on `OpenApiDocument`. | Expose the same declared values; nothing is generated. |
| `UnifiedRouter::openapi_defaults` / `ServerRouter::openapi_defaults` | Stores operation defaults that apply to documented operations mounted beneath the server router. | Drops the defaults; WASM builds register no server routes. |
| `OperationDefaults`, `DefaultResponse` | Declare tags, responses, deprecation, and security for operations beneath a router. | Construct the same values so shared router builders type-check. |
| `FormPageSource` | Builds the page structure and remains inert with respect to browser submission. | Builds the page structure with the existing control-binding and mutation lifecycle. |
| `#[url_patterns]` | When `cfg(server)` is enabled, retains the complete `.server(...)` configuration and its native handler references; otherwise uses the inert/erased arm. | Erases the complete `.server(...)` argument before browser-WASM name resolution while preserving the shared builder chain. |
| `RouterHandle::current_path` / `RouterHandle::current_route_name` | No launcher installs an SPA router, so both return `Err(NavigateError::RouterNotInstalled)` without side effects. | Return the installed router's reactive path and route-name signals, which update on every committed navigation. |
| `Link` active-link rendering (`active_class`, `match_prefix`, automatic `aria-current`) | Renders only static attributes because no SPA router is installed. | Toggles `aria-current="page"` and the active class reactively as the current route changes. |

Inactive `UnifiedRouter` closures must not contain required side effects. Each
active target must have an executable test proving its route configuration.

## Stub Taxonomy

- Mirror: the same user-facing operation is meaningful on both targets.
- No-op passthrough: the inert side accepts the same call shape and returns the builder unchanged.
- Marker stub: a zero-sized symbol exists for type checking and registration syntax.
- Inert data: data and metadata compile on both targets while runtime behavior stays native-only.
- Native page stub: a client page function returns `Page::empty()` on native for route-table construction.

## Accepted Application Paths

The strict cfg-free acceptance scope is:

- `examples/**/src/apps/**`
- `examples/**/src/config/**`
- `examples/**/src/shared/**`

The scan excludes `#[cfg(test)]`, `build.rs`, binary entrypoints, and framework internals.

## Review Checklist

When adding a public API that can cross the client/server boundary:

1. Declare P0, P1, or P2 in rustdoc.
2. For P1, document the inert side and prove it has no network, database, filesystem, or registration side effect.
3. For P0, keep the absent target unnameable so misuse fails at compile time.
4. For WASM-visible symbols, verify that native-only dependencies do not enter the WASM graph.
5. Add at least one compile test or example check for the parity surface.
