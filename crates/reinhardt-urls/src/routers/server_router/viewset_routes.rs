//! The routes that mounted ViewSets serve.
//!
//! Route compilation, application contracts, and OpenAPI documentation all
//! read this table, so a documented ViewSet route is always a served one.

use crate::routers::path_utils::{join_prefix_path, viewset_action_name, viewset_action_path};
use hyper::Method;
use reinhardt_views::viewsets::metadata::get_actions_for_viewset;
use reinhardt_views::viewsets::{
	Action, ActionHandler, ActionMetadata, ViewSet, get_registered_actions,
};
use std::sync::Arc;

/// A ViewSet and the custom actions declared for this mount.
///
/// The actions of a `#[viewset]` marker belong to the mount that names the
/// marker. Another mount of the same ViewSet type, which may have different
/// permissions, must not serve them.
pub(crate) struct MountedViewSet {
	pub viewset: Arc<dyn ViewSet>,
	marker_actions: Vec<ActionMetadata>,
}

impl MountedViewSet {
	pub(crate) fn new(viewset: Arc<dyn ViewSet>) -> Self {
		Self {
			viewset,
			marker_actions: Vec::new(),
		}
	}

	/// Add the actions registered under a marker's type name.
	pub(crate) fn with_marker_actions(mut self, marker_type: &str) -> Self {
		self.marker_actions = get_registered_actions(marker_type);
		self.marker_actions
			.extend(get_actions_for_viewset(marker_type));
		self
	}

	/// The ViewSet's own custom actions, then those of the marker.
	pub(crate) fn custom_actions(&self) -> Vec<ActionMetadata> {
		let mut actions = self.viewset.get_extra_actions();
		for action in &self.marker_actions {
			// A marker that is itself the ViewSet type reports its actions twice.
			if !actions.iter().any(|known| {
				(&known.name, &known.url_name, known.detail)
					== (&action.name, &action.url_name, action.detail)
			}) {
				actions.push(action.clone());
			}
		}
		actions
	}
}

/// What a ViewSet route runs.
pub(super) enum ViewSetRouteTarget {
	/// A built-in action, run by `ViewSet::dispatch`.
	Builtin(Action),
	/// A custom action, run by its own handler.
	Custom(Arc<dyn ActionHandler>),
}

/// One route that a mounted ViewSet serves.
pub(super) struct ViewSetRoute {
	pub path: String,
	pub method: Method,
	/// Action name, such as `list` or the name of a custom action.
	pub action: String,
	/// Route name used for reversal. Several operations can share it.
	pub name: String,
	/// Name that identifies the operation among the ViewSet's operations.
	pub operation_name: String,
	pub target: ViewSetRouteTarget,
}

/// The routes a ViewSet mounted at `prefix` serves below `current_prefix`.
///
/// `list` and `create` are served on the collection path, and `retrieve`,
/// `update`, `partial_update`, and `destroy` on the detail path. Custom
/// actions follow, with one route per accepted method.
pub(super) fn viewset_routes(
	current_prefix: &str,
	prefix: &str,
	mounted: &MountedViewSet,
) -> Vec<ViewSetRoute> {
	let viewset = &mounted.viewset;
	let prefix = format!("/{}", prefix.trim_matches('/'));
	let base_path = join_prefix_path(current_prefix, &prefix);
	let base_path = base_path.trim_end_matches('/');
	let basename = viewset.get_basename();
	let lookup_field = viewset.get_lookup_field();

	let mut routes: Vec<_> = [
		(Method::GET, "list", Action::list()),
		(Method::POST, "create", Action::create()),
		(Method::GET, "retrieve", Action::retrieve()),
		(Method::PUT, "update", Action::update()),
		(Method::PATCH, "partial_update", Action::partial_update()),
		(Method::DELETE, "destroy", Action::destroy()),
	]
	.into_iter()
	.map(|(method, name, action)| {
		let (path, route_kind) = if action.detail {
			(format!("{base_path}/{{{lookup_field}}}/"), "detail")
		} else {
			(format!("{base_path}/"), "list")
		};
		ViewSetRoute {
			path,
			method,
			action: name.to_string(),
			name: format!("{basename}-{route_kind}"),
			operation_name: format!("{basename}-{name}"),
			target: ViewSetRouteTarget::Builtin(action),
		}
	})
	.collect();

	for action in mounted.custom_actions() {
		let path = viewset_action_path(base_path, lookup_field, &action);
		let name = viewset_action_name(basename, &action);
		let mut methods: Vec<&Method> = Vec::new();
		for method in &action.methods {
			if !methods.contains(&method) {
				methods.push(method);
			}
		}
		for method in &methods {
			let operation_name = if methods.len() == 1 {
				name.clone()
			} else {
				format!("{name}-{}", method.as_str().to_ascii_lowercase())
			};
			routes.push(ViewSetRoute {
				path: path.clone(),
				method: (*method).clone(),
				action: action.name.clone(),
				name: name.clone(),
				operation_name,
				target: ViewSetRouteTarget::Custom(action.handler.clone()),
			});
		}
	}
	routes
}

/// The routes of [`viewset_routes`] that the ViewSet supports.
///
/// Every built-in route is served, but a ViewSet can answer some of them with
/// `405`; those are not part of its contract.
pub(super) fn documented_viewset_routes(
	current_prefix: &str,
	prefix: &str,
	mounted: &MountedViewSet,
) -> impl Iterator<Item = ViewSetRoute> {
	viewset_routes(current_prefix, prefix, mounted)
		.into_iter()
		.filter(|route| match route.target {
			ViewSetRouteTarget::Builtin(_) => {
				mounted.viewset.supports_contract_action(&route.action)
			}
			ViewSetRouteTarget::Custom(_) => true,
		})
}
