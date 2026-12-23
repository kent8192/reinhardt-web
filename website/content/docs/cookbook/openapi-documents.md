+++
title = "API Documentation (OpenAPI)"
weight = 80
+++

# API Documentation (OpenAPI)

Guide to the OpenAPI document Reinhardt generates from the routes an application mounts.

## Table of Contents

- [Where the Document Comes From](#where-the-document-comes-from)
- [Serving the Document](#serving-the-document)
- [Writing the Document to a File](#writing-the-document-to-a-file)
- [Request Body Schemas](#request-body-schemas)
- [Operation Parameters](#operation-parameters)
- [Inferred Summaries and Operation IDs](#inferred-summaries-and-operation-ids)
- [Declaring Operation Details](#declaring-operation-details)
- [Declaring Responses](#declaring-responses)
- [Security Schemes](#security-schemes)
- [ViewSet Operations](#viewset-operations)
- [Router Defaults](#router-defaults)
- [Checking Responses in Tests](#checking-responses-in-tests)
- [Document Configuration](#document-configuration)

---

## Where the Document Comes From

The document describes the routes the application actually serves. Reinhardt
walks the root router and every router mounted below it, so each operation is
documented at its mounted path, with mount prefixes and namespaces applied.

Handlers declared with an HTTP method macro (`#[get]`, `#[post]`, and so on)
and registered with `endpoint(...)` are documented, and so are the routes of
mounted ViewSets (see [ViewSet Operations](#viewset-operations)). Routes
registered from raw handlers, closures, and views are served but left out of
the document. A handler or ViewSet that is declared but never mounted does not
appear.

```rust
use reinhardt::prelude::*;
use reinhardt::{get, routes};

#[get("/messages/", name = "channel-message-list")]
pub async fn channel_message_list() -> ViewResult<Response> {
    Ok(Response::ok())
}

#[routes]
pub fn routes() -> UnifiedRouter {
    UnifiedRouter::new().mount(
        "/api/",
        UnifiedRouter::new()
            .with_namespace("api")
            .endpoint(channel_message_list),
    )
}
```

The document lists `GET /api/messages/` with the operation ID
`api:channel-message-list`.

## Serving the Document

`runserver` wraps the launch router automatically and serves:

- `/api/openapi.json`: the OpenAPI document
- `/api/docs`: Swagger UI
- `/api/redoc`: Redoc

Pass `--no-docs` to turn this off. A server built by hand can wrap its router
with `OpenApiRouter::wrap`, which documents exactly the router it wraps:

```rust
use reinhardt::OpenApiRouter;
use reinhardt::urls::routers::ServerRouter;

let router = ServerRouter::new().endpoint(channel_message_list);
let wrapped = OpenApiRouter::wrap(router)?;
```

The document is generated once, when the router is wrapped. Generation errors
are returned from `wrap`, so they surface at startup instead of on the first
request.

## Writing the Document to a File

The `generateopenapi` command writes the document of the registered routes:

```bash
cargo run --bin manage -- generateopenapi --output openapi.json
cargo run --bin manage -- generateopenapi --format yaml --output openapi.yaml
```

The document information comes from the
[document configuration](#document-configuration). `OPENAPI_TITLE`,
`OPENAPI_VERSION`, and `OPENAPI_DESCRIPTION` override it for this command
only, so release tooling can stamp a generated file, for example with the
version being released.

## Request Body Schemas

The request body of a `POST`, `PUT`, or `PATCH` handler is documented from its
extractor, such as `Json<T>` or `Form<T>`. The schema comes from the payload
type's `ToSchema` implementation, which `#[derive(Schema)]` provides:

```rust
use reinhardt::post;
use reinhardt::rest::openapi::Schema;
use reinhardt_di::params::Json;
use serde::Deserialize;

#[derive(Deserialize, Schema)]
struct CreateMessage {
    body: String,
}

#[post("/messages/", name = "channel-message-create")]
pub async fn channel_message_create(Json(message): Json<CreateMessage>) -> ViewResult<Response> {
    Ok(Response::ok())
}
```

Schemas are resolved by type, so two payload types with the same name in
different modules keep their own schemas.

A payload type without `ToSchema` is still documented, with a placeholder
schema that names the type and accepts any value. Document generation logs one warning that lists every such route and
type. To turn the warning into an error, require schemas in the
[document configuration](#document-configuration).

## Operation Parameters

Path, query, header, and cookie parameters are documented from the handler's
extractors:

| Extractor | Documented parameters |
|---|---|
| none | One path parameter per placeholder of the mounted path, `{id}` or `{<int:id>}` |
| `Path<T>` | The last placeholder, typed by `T` |
| `Path<(A, B)>` | The placeholders in order, typed by `A` and `B` |
| `PathStruct<T>` | The placeholders named after `T`'s fields |
| `Query<T>` | One query parameter per field of `T` |
| `HeaderStruct<T>` / `CookieStruct<T>` | One header or cookie per field of `T`, using its serde name |
| `HeaderNamed<N, T>` / `CookieNamed<N, T>` | One header or cookie named `N::NAME` |
| `Header<T>` / `Cookie<T>` | none, because the wire name is not in the signature |

Field schemas, doc comments, and `#[derive(Schema)]` constraints carry over,
and `Option` fields and values are not required. As with request bodies, a type
without `ToSchema` is listed in the generation warning: it documents no
parameters, or a string for a path placeholder.

A `#[param(...)]` attribute documents a single parameter read by `Path<T>`,
`HeaderNamed<N, T>`, or `CookieNamed<N, T>`:

```rust
#[get("/threads/{id}/", name = "thread-detail")]
pub async fn thread_detail(
    #[param(description = "Thread id", example = 42)] Path(id): Path<u64>,
    #[param(description = "Bearer token", deprecated)] auth: HeaderNamed<Authorization, String>,
    Query(page): Query<Page>,
) -> ViewResult<Response> {
    Ok(Response::ok())
}
```

The keys are `description`, `example`, `examples(("name", value), ...)`,
`deprecated`, and `include_in_schema = false`. Path parameters are always
documented. To describe the fields of `Query<T>` and the other struct
extractors, use doc comments and `#[derive(Schema)]` field attributes on `T`;
`#[param]` on them is a compile error.

## Inferred Summaries and Operation IDs

- **Operation ID**: the route name including its mounted namespaces, such as
  `api:channel-message-create`. A handler without a `name` uses its function
  name. If two operations end up with the same operation ID, generation fails
  with an error that names both routes.
- **Summary**: the route name without namespaces, or the function name, split
  on `_` and `-` with the first letter of each word uppercased.
  `channel-message-create` becomes `Channel Message Create`, and
  `get_HTTP_status` becomes `Get HTTP Status`.
- **Tags**: inferred from the handler's module path (`apps::<app>`).
- **Description**: the handler's doc comment.

## Declaring Operation Details

The HTTP method macros accept route options that replace the inferred values.
They only document the operation; the handler runs the same way.

```rust
/// List the messages of a channel.
///
/// Messages are ordered by creation time.
/// \f
/// Not published: the query is served from the read replica.
#[get(
    "/messages/",
    name = "channel-message-list",
    summary = "List messages",
    tags = ["Messages"],
    operation_id = "listChannelMessages",
    external_docs(url = "https://docs.example.com/messages"),
    extensions("x-idempotent" = true),
)]
async fn list_messages() -> ViewResult<Response> {
    Ok(Response::ok())
}
```

| Route option | OpenAPI field | FastAPI |
|---|---|---|
| `summary = "…"` | `summary` | `summary` |
| `description = "…"` | `description` | `description` / docstring |
| `tags = ["…"]` | `tags` | `tags` |
| `deprecated` | `deprecated` | `deprecated` |
| `operation_id = "…"` | `operationId` | `operation_id` |
| `include_in_schema = false` | operation omitted | `include_in_schema` |
| `external_docs(url = "…", description = "…")` | `externalDocs` | — |
| `extensions("x-…" = value)` | `x-*` keys | `openapi_extra` |

- Without `description`, the doc comment is used. Text from a line that
  contains only `\f` to the end is left out, so internal notes can follow it.
- `include_in_schema = false` hides the operation but still serves the route.
- Extension values accept any `serde_json::json!` input. Keys must start with
  `x-`; `x-guard` is reserved for the `guard` option.
- Unknown, duplicate, or malformed route options are compile errors.

## Declaring Responses

Without declarations, every operation documents a single
`200 "Successful response"` without a schema. Response route options replace
it:

```rust
#[post(
    "/messages/",
    name = "channel-message-create",
    status_code = 201,
    response = Message,
    responses(
        (status = 404, description = "Channel not found"),
        (status = 409, description = "Channel is closed", body = Problem,
         content_type = "application/problem+json"),
        (status = 429, description = "Message limit reached",
         headers(("Retry-After", description = "Seconds to wait"))),
        (status = 201, headers(("Location", description = "URL of the message"))),
    ),
)]
async fn create_message(Json(payload): Json<NewMessage>) -> ViewResult<Response> {
    // ...
}
```

| Route option | OpenAPI | FastAPI |
|---|---|---|
| `status_code = 201` | Success response key | `status_code` |
| `response = Type` | Success response schema | `response_model` |
| `response_description = "…"` | Success response description | `response_description` |
| `responses((…), …)` | Additional responses | `responses` |

These values only document the operation; unlike FastAPI, they do not change
the status or body the handler returns. `response` and `body` types must
derive `Schema` (implement `ToSchema`), or the handler does not compile. A
`responses` entry with the same status as `status_code` adds its headers and
examples to the success response. Each entry may also declare
`example = <value>` or `examples(("name", <value>), …)`.

## Security Schemes

Declare the security schemes once, in the document configuration on the root
router. They are published under `components.securitySchemes`:

```rust
use reinhardt::{OpenApiDocument, SecurityScheme};

UnifiedRouter::new().openapi_document(
    OpenApiDocument::new()
        .security_scheme("bearer_auth", SecurityScheme::http_bearer().bearer_format("JWT")),
)
```

An operation's `auth` route option decides whether authentication is
required. `auth = "protected"` requires any one of the declared schemes,
`auth = "optional"` also allows anonymous access (`{}`), and
`auth = "public"` documents `security: [{}]`. The `security` route option
narrows the applicable schemes:

```rust
#[get("/reports/", name = "report-list", auth = "protected", security = ["bearer_auth"])]
```

`security` is a compile error with `auth = "public"`, `auth = "none"`, or no
`auth`, and naming an undeclared scheme fails document generation in
`runserver`, `OpenApiRouter::wrap`, and `generateopenapi`.

## ViewSet Operations

A ViewSet mounted with `viewset(prefix, viewset)` documents the actions it
routes, at their mounted paths:

| Action | Operation | Success | Other responses |
|---|---|---|---|
| `list` | `GET {prefix}/` | `200` | none |
| `create` | `POST {prefix}/` with a JSON body | `201` | `400` |
| `retrieve` | `GET {prefix}/{lookup}/` | `200` | `404` |
| `update` | `PUT {prefix}/{lookup}/` with a JSON body | `200` | `400`, `404` |
| `partial_update` | `PATCH {prefix}/{lookup}/` with a JSON body | `200` | `400`, `404` |
| `destroy` | `DELETE {prefix}/{lookup}/` | `204` | `404` |
| custom, `detail = false` | `{prefix}/{url_path}/`, for each declared method | `200` | none |
| custom, `detail = true` | `{prefix}/{lookup}/{url_path}/`, for each declared method | `200` | none |

Each operation is named `<basename>-<action>`, such as `users-create`, with the
mounted namespaces in front. A custom action uses its `url_name`, and adds the
HTTP method when it accepts several, as in `users-publish-post`. The summary and `operationId` are inferred from
that name, and the tag from the app module of the ViewSet or its model. The
operations follow the ViewSet's authentication in their `security`. Request
and response bodies have no schema.

Custom actions are `#[action]` functions in a `#[viewset]` impl block, mounted
with `viewset_with_actions`:

```rust
pub struct UserActions;

#[viewset(basename = "users")]
impl UserActions {
    #[action(methods = "POST", detail = true, url_path = "/badges/{badge}")]
    pub async fn award(id: i64, badge: String, request: Request) -> ViewResult<Response> {
        Ok(Response::ok())
    }
}

let router = ServerRouter::new().viewset_with_actions(
    "/users",
    ModelViewSet::<User, JsonSerializer<User>>::new("users"),
    PhantomData::<UserActions>,
);
```

The block type only names the actions, so the functions take no `self`. A
`Request` or `&Request` parameter receives the request, a parameter named like
a `url_path` placeholder receives that value, and with `detail = true` the one
other parameter receives the lookup value. A value that does not parse is
answered with `400`. With `use_inject = true`, `#[inject]` parameters are
resolved too. The ViewSet's middleware and permissions run before the function.

## Router Defaults

Documentation shared by every operation beneath a router is declared on that
router with `openapi_defaults`, like FastAPI's `APIRouter(tags=…,
responses=…)`. It applies to the operations of nested routers too:

```rust
use reinhardt::OperationDefaults;
use reinhardt::prelude::*;

pub fn url_patterns() -> UnifiedRouter {
    UnifiedRouter::new()
        .openapi_defaults(
            OperationDefaults::new()
                .tags(["Threads"])
                .response(404, "Thread not found")
                .response("5XX", "Server error")
                .security(["bearer_auth"]),
        )
        .endpoint(views::list_threads)
        .endpoint(views::get_thread)
}
```

Defaults of nested routers and the operation's route options merge per key:

| Key | Rule |
|---|---|
| `tags` | Concatenated from the outer router, to the inner router, to the operation, without duplicates. Tags are inferred from the module path only when no level declares any |
| `responses` | Merged by status. An inner router overrides an outer one, and the operation overrides both |
| `deprecated` | `true` at any level deprecates the operation |
| `security` | The innermost declaration wins: the operation's `security` route option, then the inner router, then the outer router. It applies only to operations whose `auth` is `"protected"` or `"optional"` |

ViewSet actions mounted beneath the router receive the defaults too. Their
built-in responses, such as `404` on `retrieve`, win over a default with the
same status.

A response status must be a status code from `100` to `599`, a range from
`"1XX"` to `"5XX"`, or `"default"`, and may appear once in one
`OperationDefaults`. An invalid or duplicate status, or a security scheme the
document does not declare, fails document generation when at least one
documented operation is mounted beneath the router.

## Checking Responses in Tests

Route options such as `status_code`, `response`, and `responses` document a
handler without changing what it returns. To catch a handler that drifts from
its documentation, check test responses against the generated document with
`OpenApiContract`, from the `openapi` feature of `reinhardt-test`:

```rust
use reinhardt::OpenApiRouter;
use reinhardt_test::client::APIClient;
use reinhardt_test::openapi::OpenApiContract;

let wrapped = OpenApiRouter::wrap(routes())?;
let document = wrapped
    .handle(Request::builder().uri("/api/openapi.json").build()?)
    .await?;
let contract = OpenApiContract::new(serde_json::from_slice(&document.body)?)
    .validate_bodies();

let client = APIClient::from_handler(routes());
client.get("/api/threads/7/").await?.assert_documented(&contract);
```

`assert_documented` finds the operation by the request's method and path. A
literal segment matches before a `{placeholder}`. It panics unless the
operation declares the received status exactly, by its range such as `"4XX"`,
or by `"default"`. The message names the operation and lists the declared
statuses. Router defaults count, because the document already merges them.
`OpenApiContract::check` returns the violation instead, for a response with a
known method and path.

`validate_bodies` also validates JSON bodies against the schema declared for
the received status and media type, including local `#/components/...`
references (external references are rejected). A non-empty body with an
undeclared or missing `Content-Type` header fails when the response declares
content. A response without declared content or schema, and an empty body,
are not validated.

## Document Configuration

Document-level configuration is declared on the root router:

```rust
use reinhardt::OpenApiDocument;
use reinhardt::prelude::*;
use reinhardt::routes;

#[routes]
pub fn routes() -> UnifiedRouter {
    UnifiedRouter::new()
        .openapi_document(OpenApiDocument::new().require_schemas())
        .mount("/api/", crate::apps::messages::urls::url_patterns())
}
```

`require_schemas()` makes generation fail when a request body type has no
schema. The configuration travels with the router, so `runserver`, a manual
`OpenApiRouter::wrap`, and `generateopenapi` all apply it. Declaring it on a
router mounted below the root is a generation error.

The configuration also sets the document metadata:

```rust
OpenApiDocument::new()
    .title("Messaging API")
    .version("2.3.0")
    .description("Threads and messages")
    .tag("Threads", "Conversation threads")
    .tag_external_docs("Threads", "https://docs.example.com/threads")
    .tag("Messages", "Messages in a thread")
    .server("https://api.example.com", "Production")
```

| Method | Document field | When absent |
|---|---|---|
| `title` | `info.title` | `API Documentation` |
| `version` | `info.version` | `1.0.0` |
| `description` | `info.description` | `Auto-generated API documentation` |
| `tag` / `tag_external_docs` | `tags` | Only the tags operations use |
| `server` | `servers` | No `servers` |

Declared tags are listed in declaration order, including tags no operation
uses. Tags that operations use without a declaration follow, without a
description.

Servers usually differ per environment. Build the configuration in the routes
function from the values your settings provide, as with any other router
configuration.
