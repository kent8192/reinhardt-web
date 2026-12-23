//! `#[action]` methods of a `#[viewset]` impl block, served by the routers.

use async_trait::async_trait;
use hyper::{Method, StatusCode};
use reinhardt_auth::{AllowAny, Permission, PermissionContext};
use reinhardt_di::{InjectionContext, SingletonScope};
use reinhardt_http::{Error, Handler, Request, Response, Result, ViewResult};
use reinhardt_macros::{action, injectable, model, viewset};
use reinhardt_rest::serializers::JsonSerializer;
use reinhardt_urls::routers::{DefaultRouter, ServerRouter};
use reinhardt_views::viewsets::{
	ModelViewSet, ReadOnlyModelViewSet, bridge_marker_actions_to_viewset,
};
use rstest::rstest;
use serde::{Deserialize, Serialize};
use std::marker::PhantomData;
use std::sync::Arc;

#[model(app_label = "default", table_name = "action_notes")]
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Note {
	#[field(primary_key = true)]
	id: i64,
	#[field(max_length = 255)]
	name: String,
}

type NoteViewSet = ModelViewSet<Note, JsonSerializer<Note>>;

#[injectable]
struct Greeter {
	#[no_inject(default = "hello".to_string())]
	greeting: String,
}

/// Names the custom actions of the notes ViewSet.
struct NoteActions;

#[viewset(basename = "notes")]
impl NoteActions {
	#[action(methods = "GET", detail = false)]
	async fn recent(request: Request) -> ViewResult<Response> {
		Ok(Response::ok().with_body(format!("recent {}", request.uri.path())))
	}

	#[action(methods = "POST,PUT", detail = true, url_path = "/publish")]
	async fn publish(id: i64, request: &Request) -> ViewResult<Response> {
		Ok(Response::ok().with_body(format!("{} {id}", request.method)))
	}

	#[action(
		methods = "GET",
		detail = true,
		url_path = "/comments/{<int:comment_id>}"
	)]
	async fn comment(comment_id: i64, note: String) -> ViewResult<Response> {
		Ok(Response::ok().with_body(format!("note {note} comment {comment_id}")))
	}

	#[action(methods = "GET", detail = true)]
	fn missing(_id: i64) -> std::result::Result<Response, Error> {
		Err(Error::NotFound("no such note".to_string()))
	}

	#[action(methods = "GET", detail = true, use_inject = true)]
	async fn greet(id: i64, #[inject] greeter: Greeter) -> ViewResult<Response> {
		Ok(Response::ok().with_body(format!("{} {id}", greeter.greeting)))
	}
}

struct DenyAll;

#[async_trait]
impl Permission for DenyAll {
	async fn has_permission(&self, _context: &PermissionContext<'_>) -> bool {
		false
	}
}

fn note_viewset(permission: Arc<dyn Permission>) -> NoteViewSet {
	NoteViewSet::new("notes")
		.with_lookup_field("note_id")
		.with_queryset(Vec::new())
		.add_permission(permission)
}

/// Register the ViewSet below a path parameter, so the lookup value is not the
/// only parameter of the request.
fn server_router(permission: Arc<dyn Permission>) -> ServerRouter {
	let context = InjectionContext::builder(Arc::new(SingletonScope::new())).build();
	ServerRouter::new()
		.with_di_context(Arc::new(context))
		.mount(
			"/api/",
			ServerRouter::new().viewset_with_actions(
				"/teams/{team}/notes",
				note_viewset(permission),
				PhantomData::<NoteActions>,
			),
		)
}

fn default_router(permission: Arc<dyn Permission>) -> DefaultRouter {
	bridge_marker_actions_to_viewset(
		std::any::type_name::<NoteActions>(),
		std::any::type_name::<NoteViewSet>(),
	);
	let mut router = DefaultRouter::new();
	router.register_viewset("notes", Arc::new(note_viewset(permission)));
	router
}

async fn send(router: &dyn Handler, method: Method, uri: &str) -> (StatusCode, String) {
	let request = Request::builder().method(method).uri(uri).build().unwrap();
	let result: Result<Response> = router.handle(request).await;
	let response = result.unwrap_or_else(Response::from);
	(
		response.status,
		String::from_utf8(response.body.to_vec()).unwrap(),
	)
}

#[rstest]
#[case::collection(
	Method::GET,
	"/api/teams/a/notes/recent/",
	"recent /api/teams/a/notes/recent/"
)]
#[case::detail(Method::POST, "/api/teams/a/notes/7/publish/", "POST 7")]
#[case::second_method(Method::PUT, "/api/teams/a/notes/7/publish/", "PUT 7")]
#[case::placeholder(Method::GET, "/api/teams/a/notes/7/comments/3/", "note 7 comment 3")]
#[case::injected(Method::GET, "/api/teams/a/notes/7/greet/", "hello 7")]
#[tokio::test]
async fn server_router_calls_the_action_method(
	#[case] method: Method,
	#[case] uri: &str,
	#[case] body: &str,
) {
	// Arrange
	let router = server_router(Arc::new(AllowAny));

	// Act
	let response = send(&router, method, uri).await;

	// Assert
	assert_eq!(response, (StatusCode::OK, body.to_string()));
}

#[rstest]
#[case::method_error("/api/teams/a/notes/7/missing/", StatusCode::NOT_FOUND)]
#[case::unparsable_lookup("/api/teams/a/notes/seven/missing/", StatusCode::BAD_REQUEST)]
#[case::unparsable_placeholder("/api/teams/a/notes/7/comments/three/", StatusCode::BAD_REQUEST)]
#[tokio::test]
async fn server_router_reports_action_errors(#[case] uri: &str, #[case] expected: StatusCode) {
	// Arrange
	let router = server_router(Arc::new(AllowAny));

	// Act
	let (status, _) = send(&router, Method::GET, uri).await;

	// Assert
	assert_eq!(status, expected);
}

#[rstest]
#[case::detail(Method::POST, "/notes/7/publish/", "POST 7")]
#[case::placeholder(Method::GET, "/notes/7/comments/3/", "note 7 comment 3")]
#[tokio::test]
async fn default_router_calls_the_action_method(
	#[case] method: Method,
	#[case] uri: &str,
	#[case] body: &str,
) {
	// Arrange
	let router = default_router(Arc::new(AllowAny));

	// Act
	let response = send(&router, method, uri).await;

	// Assert
	assert_eq!(response, (StatusCode::OK, body.to_string()));
}

#[rstest]
#[case::server_router(
	Box::new(server_router(Arc::new(DenyAll))) as Box<dyn Handler>,
	"/api/teams/a/notes/recent/"
)]
#[case::default_router(
	Box::new(default_router(Arc::new(DenyAll))) as Box<dyn Handler>,
	"/notes/recent/"
)]
#[tokio::test]
async fn model_viewset_permissions_guard_custom_actions(
	#[case] router: Box<dyn Handler>,
	#[case] uri: &str,
) {
	// Act
	let (status, _) = send(router.as_ref(), Method::GET, uri).await;

	// Assert
	assert_eq!(status, StatusCode::FORBIDDEN);
}

#[rstest]
#[case::marker_first(true)]
#[case::marker_last(false)]
#[tokio::test]
async fn marker_actions_stay_on_the_mount_that_declares_them(#[case] marker_first: bool) {
	// Arrange: two mounts of one ViewSet type that no other test bridges.
	let viewset = || {
		ReadOnlyModelViewSet::<Note, JsonSerializer<Note>>::new("notes").with_queryset(Vec::new())
	};
	let with_actions = |router: ServerRouter| {
		router.viewset_with_actions("/admin", viewset(), PhantomData::<NoteActions>)
	};
	let without_actions = |router: ServerRouter| router.viewset("/public", viewset());
	let router = if marker_first {
		without_actions(with_actions(ServerRouter::new()))
	} else {
		with_actions(without_actions(ServerRouter::new()))
	};

	// Act
	let admin = send(&router, Method::POST, "/admin/7/publish/").await;
	let (public_status, _) = send(&router, Method::POST, "/public/7/publish/").await;

	// Assert
	assert_eq!(admin, (StatusCode::OK, "POST 7".to_string()));
	assert_eq!(public_status, StatusCode::NOT_FOUND);
	let public_actions = router
		.get_mounted_route_contracts()
		.unwrap()
		.into_iter()
		.filter(|contract| contract.path.starts_with("/public/"))
		.map(|contract| contract.metadata.handler)
		.collect::<Vec<_>>();
	assert_eq!(
		public_actions,
		vec!["viewset:notes::list", "viewset:notes::retrieve"]
	);
}
