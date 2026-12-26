//! ViewSet routes in the OpenAPI document.
//!
//! ViewSets are mounted on a `ServerRouter`, and their operations are read
//! back from the document served by `OpenApiRouter`.

use hyper::Method;
use reinhardt::{OpenApiDocument, OpenApiRouter, SecurityScheme};
use reinhardt_http::{Handler, Request, Response};
use reinhardt_macros::model;
use reinhardt_rest::openapi::SchemaError;
use reinhardt_rest::serializers::JsonSerializer;
use reinhardt_urls::routers::ServerRouter;
use reinhardt_views::viewsets::{
	ActionMetadata, FunctionActionHandler, GenericViewSet, ModelViewSet, ReadOnlyModelViewSet,
	register_action,
};
use rstest::rstest;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::marker::PhantomData;
use std::sync::Once;

mod apps {
	pub(super) mod notes {
		use hyper::Method;
		use reinhardt_http::{Request, Response, Result};
		use reinhardt_views::viewsets::{
			Action, ActionMetadata, AuthenticationMiddleware, ViewSet, ViewSetMiddleware,
		};
		use std::sync::Arc;

		/// A ViewSet whose type lives in the `notes` app.
		pub(in crate::rest) struct NoteViewSet {
			pub(in crate::rest) login_required: bool,
		}

		#[async_trait::async_trait]
		impl ViewSet for NoteViewSet {
			fn get_basename(&self) -> &str {
				"notes"
			}

			async fn dispatch(&self, _request: Request, _action: Action) -> Result<Response> {
				Ok(Response::ok())
			}

			fn get_extra_actions(&self) -> Vec<ActionMetadata> {
				vec![
					ActionMetadata::new("publish")
						.with_detail(true)
						.with_methods(vec![Method::POST]),
				]
			}

			fn requires_login(&self) -> bool {
				self.login_required
			}

			fn get_middleware(&self) -> Option<Arc<dyn ViewSetMiddleware>> {
				self.login_required
					.then(|| Arc::new(AuthenticationMiddleware::new(true)) as _)
			}
		}
	}
}

use apps::notes::NoteViewSet;

async fn served_document(router: ServerRouter) -> serde_json::Value {
	let wrapped = OpenApiRouter::wrap(router).expect("document generation succeeds");
	let request = Request::builder()
		.uri("/api/openapi.json")
		.build()
		.expect("request is valid");
	let response = wrapped.handle(request).await.expect("document is served");
	serde_json::from_slice(&response.body).expect("document is JSON")
}

#[rstest]
#[tokio::test]
async fn mounted_viewset_actions_are_documented_at_their_mounted_paths() {
	// Arrange
	let router = ServerRouter::new().mount(
		"/api/",
		ServerRouter::new().with_namespace("api").viewset(
			"notes",
			NoteViewSet {
				login_required: false,
			},
		),
	);

	// Act
	let document = served_document(router).await;

	// Assert
	let paths = &document["paths"];
	let operations = [
		("/api/notes/", "get", "api:notes-list", "Notes List", "200"),
		(
			"/api/notes/",
			"post",
			"api:notes-create",
			"Notes Create",
			"201",
		),
		(
			"/api/notes/{id}/",
			"get",
			"api:notes-retrieve",
			"Notes Retrieve",
			"200",
		),
		(
			"/api/notes/{id}/",
			"put",
			"api:notes-update",
			"Notes Update",
			"200",
		),
		(
			"/api/notes/{id}/",
			"delete",
			"api:notes-destroy",
			"Notes Destroy",
			"204",
		),
		(
			"/api/notes/{id}/",
			"patch",
			"api:notes-partial_update",
			"Notes Partial Update",
			"200",
		),
		(
			"/api/notes/{id}/publish/",
			"post",
			"api:notes-publish",
			"Notes Publish",
			"200",
		),
	];
	for (path, method, operation_id, summary, success) in operations {
		let operation = &paths[path][method];
		assert_eq!(operation["operationId"], operation_id, "{method} {path}");
		assert_eq!(operation["summary"], summary, "{method} {path}");
		assert_eq!(operation["tags"], json!(["Notes"]), "{method} {path}");
		assert!(
			operation["responses"].get(success).is_some(),
			"{method} {path} documents {success}"
		);
		assert_eq!(operation["security"], json!([{}]), "{method} {path}");
	}
	assert_eq!(
		paths["/api/notes/{id}/"]["get"]["parameters"],
		json!([{"name": "id", "in": "path", "required": true, "schema": {"type": "string"}}])
	);
	assert_eq!(
		paths["/api/notes/"]["post"]["requestBody"]["content"],
		json!({"application/json": {}})
	);
	assert_eq!(
		paths["/api/notes/{id}/"]["put"]["responses"]
			.as_object()
			.map(|responses| responses.keys().cloned().collect::<Vec<_>>()),
		Some(vec![
			"200".to_string(),
			"400".to_string(),
			"404".to_string()
		])
	);
}

#[rstest]
#[tokio::test]
async fn protected_viewset_documents_security() {
	// Arrange
	let router = ServerRouter::new()
		.openapi_document(
			OpenApiDocument::new().security_scheme("bearer_auth", SecurityScheme::http_bearer()),
		)
		.viewset(
			"notes",
			NoteViewSet {
				login_required: true,
			},
		);

	// Act
	let document = served_document(router).await;

	// Assert
	assert_eq!(
		document["paths"]["/notes/"]["get"]["security"],
		json!([{"bearer_auth": []}])
	);
}

#[rstest]
#[tokio::test]
async fn unmounted_viewset_is_not_documented() {
	// Arrange
	let _unmounted = ServerRouter::new().viewset(
		"notes",
		NoteViewSet {
			login_required: false,
		},
	);
	let router = ServerRouter::new();

	// Act
	let document = served_document(router).await;

	// Assert
	assert_eq!(document["paths"], json!({}));
}

#[rstest]
fn viewset_operation_ids_take_part_in_the_collision_check() {
	// Arrange
	let router = ServerRouter::new()
		.mount(
			"/v1/",
			ServerRouter::new().viewset(
				"notes",
				NoteViewSet {
					login_required: false,
				},
			),
		)
		.mount(
			"/v2/",
			ServerRouter::new().viewset(
				"notes",
				NoteViewSet {
					login_required: false,
				},
			),
		);

	// Act
	let error = OpenApiRouter::wrap(router).err();

	// Assert
	assert!(
		matches!(
			&error,
			Some(SchemaError::DuplicateOperationId { operation_id, .. })
				if operation_id == "notes-list"
		),
		"{:?}",
		error.map(|error| error.to_string())
	);
}

#[allow(
	dead_code,
	reason = "fields exist only to satisfy #[model] schema wiring in contract tests"
)]
#[model(
	app_label = "openapi_viewset_test",
	table_name = "openapi_contract_items"
)]
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ContractItem {
	#[field(primary_key = true)]
	id: i64,
	#[field(max_length = 255)]
	title: String,
}

struct CustomOnlyGenericActions;

fn register_custom_only_generic_action() {
	static REGISTER: Once = Once::new();
	REGISTER.call_once(|| {
		register_action(
			std::any::type_name::<CustomOnlyGenericActions>(),
			ActionMetadata::new("ping")
				.with_methods(vec![Method::GET])
				.with_handler(FunctionActionHandler::new(|_req| {
					Box::pin(async { Ok(Response::ok().with_body("pong")) })
				})),
		);
	});
}

#[rstest]
#[tokio::test]
async fn generic_viewset_documents_only_custom_actions_and_omits_crud() {
	// Arrange
	register_custom_only_generic_action();
	let build_router = || {
		ServerRouter::new().viewset_with_actions(
			"widgets",
			GenericViewSet::new("widgets", ()),
			PhantomData::<CustomOnlyGenericActions>,
		)
	};
	let router = build_router();

	// Act: custom action succeeds while absent CRUD dispatch returns NotFound.
	let custom_resp = router
		.handle(
			Request::builder()
				.method(Method::GET)
				.uri("/widgets/ping/")
				.build()
				.unwrap(),
		)
		.await
		.expect("custom action succeeds");
	let crud_result = router
		.handle(
			Request::builder()
				.method(Method::GET)
				.uri("/widgets/")
				.build()
				.unwrap(),
		)
		.await;
	let document = served_document(build_router()).await;

	// Assert
	assert_eq!(custom_resp.status, hyper::StatusCode::OK);
	assert_eq!(custom_resp.body.as_ref(), b"pong");
	assert!(crud_result.is_err());
	let paths = document["paths"].as_object().expect("paths object");
	assert!(paths.contains_key("/widgets/ping/"));
	assert!(!paths.contains_key("/widgets/"));
	assert!(!paths.contains_key("/widgets/{id}/"));
}

#[rstest]
#[tokio::test]
async fn model_and_readonly_viewsets_retain_their_crud_contracts() {
	// Arrange
	let model_vs: ModelViewSet<ContractItem, JsonSerializer<ContractItem>> =
		ModelViewSet::new("items");
	let readonly_vs: ReadOnlyModelViewSet<ContractItem, JsonSerializer<ContractItem>> =
		ReadOnlyModelViewSet::new("readonly-items");
	let router = ServerRouter::new()
		.viewset("items", model_vs)
		.viewset("readonly-items", readonly_vs);

	// Act
	let document = served_document(router).await;

	// Assert: ModelViewSet keeps full CRUD; ReadOnlyModelViewSet keeps list + retrieve only.
	let paths = &document["paths"];
	assert!(paths["/items/"].get("get").is_some());
	assert!(paths["/items/"].get("post").is_some());
	assert!(paths["/items/{id}/"].get("get").is_some());
	assert!(paths["/items/{id}/"].get("put").is_some());
	assert!(paths["/items/{id}/"].get("patch").is_some());
	assert!(paths["/items/{id}/"].get("delete").is_some());

	assert!(paths["/readonly-items/"].get("get").is_some());
	assert!(paths["/readonly-items/"].get("post").is_none());
	assert!(paths["/readonly-items/{id}/"].get("get").is_some());
	assert!(paths["/readonly-items/{id}/"].get("put").is_none());
	assert!(paths["/readonly-items/{id}/"].get("patch").is_none());
	assert!(paths["/readonly-items/{id}/"].get("delete").is_none());
}

struct CatchAllAssetActions;

fn register_catchall_asset_action() {
	static REGISTER: Once = Once::new();
	REGISTER.call_once(|| {
		register_action(
			std::any::type_name::<CatchAllAssetActions>(),
			ActionMetadata::new("files")
				.with_url_path("/files/{<path:asset>}")
				.with_methods(vec![Method::GET])
				.with_handler(FunctionActionHandler::new(|req| {
					Box::pin(async move {
						let asset = req.path_params.get("asset").unwrap_or_default().to_owned();
						Ok(Response::ok().with_body(asset))
					})
				})),
		);
	});
}

#[rstest]
#[tokio::test]
async fn viewset_catchall_custom_action_compiles_serves_and_documents() {
	// Arrange
	register_catchall_asset_action();
	let build_router = || {
		ServerRouter::new().viewset_with_actions(
			"articles",
			GenericViewSet::new("articles", ()),
			PhantomData::<CatchAllAssetActions>,
		)
	};
	let router = build_router();

	// Act
	router
		.validate_routes()
		.expect("catch-all ViewSet action compiles cleanly");
	let served = router
		.handle(
			Request::builder()
				.method(Method::GET)
				.uri("/articles/files/a/b.txt")
				.build()
				.unwrap(),
		)
		.await
		.expect("catch-all action responds");
	let document = served_document(build_router()).await;

	// Assert
	assert_eq!(served.status, hyper::StatusCode::OK);
	assert_eq!(served.body.as_ref(), b"a/b.txt");
	assert!(
		document["paths"]["/articles/files/{asset}"]
			.get("get")
			.is_some()
	);
}
