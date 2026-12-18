//! Introspection and URL reversal helpers for [`ServerRouter`].
//!
//! Exposes router metadata (prefix, namespace, middleware registry),
//! recursive route enumeration, and namespace-aware URL reversal.

use super::ServerRouter;
#[cfg(feature = "viewsets")]
use super::types::RouteContractMetadata;
use super::types::{
	DocumentedTopology, MiddlewareInfo, MountedRouteContract, RouteInfo, join_path,
};
use crate::routers::RouteTopologyError;
use hyper::Method;
use reinhardt_core::endpoint::{DocumentedOperation, ResolvedEndpoint};
use reinhardt_core::openapi_document::OperationDefaults;
use std::borrow::Cow;
use std::sync::Arc;

fn introspection_route_name(name: &Option<String>) -> Option<String> {
	name.as_deref()
		.map(|name| name.strip_prefix('!').unwrap_or(name).to_string())
}

fn mounted_contract_name(name: &Option<String>, namespace: Option<&str>) -> Option<String> {
	introspection_route_name(name).map(|name| match namespace {
		Some(namespace) => format!("{namespace}:{name}"),
		None => name,
	})
}

/// The mounted ViewSets of a router, ordered by prefix.
///
/// ViewSets are stored in a `HashMap`, whose iteration order changes between
/// runs; documented operations and contracts must not.
#[cfg(feature = "viewsets")]
fn viewsets_by_prefix(
	router: &ServerRouter,
) -> Vec<(
	&String,
	&std::sync::Arc<dyn reinhardt_views::viewsets::ViewSet>,
)> {
	let mut viewsets: Vec<_> = router.viewsets.iter().collect();
	viewsets.sort_by_key(|(prefix, _)| *prefix);
	viewsets
}

/// One route that a mounted ViewSet serves.
#[cfg(feature = "viewsets")]
struct ViewSetRoute {
	path: String,
	method: Method,
	/// Built-in action, such as `list` or `retrieve`.
	action: &'static str,
	/// Route name: `<basename>-list` or `<basename>-detail`.
	name: Option<String>,
}

/// The routes a ViewSet mounted at `prefix` serves below `current_prefix`.
///
/// Only the built-in actions the ViewSet supports are routed: `list` and
/// `create` on the collection path, and `retrieve`, `update`, and `destroy`
/// on the detail path.
#[cfg(feature = "viewsets")]
fn viewset_routes(
	current_prefix: &str,
	prefix: &str,
	viewset: &dyn reinhardt_views::viewsets::ViewSet,
) -> Vec<ViewSetRoute> {
	let prefix = format!("/{}", prefix.trim_matches('/'));
	let base_path = crate::routers::path_utils::join_prefix_path(current_prefix, &prefix);
	let base_without_trailing_slash = base_path.trim_end_matches('/');
	let collection_path = if base_without_trailing_slash.is_empty() {
		"/".to_string()
	} else {
		format!("{base_without_trailing_slash}/")
	};
	let detail_path = format!(
		"{base_without_trailing_slash}/{{{}}}/",
		viewset.get_lookup_field()
	);
	let list_name = Some(format!("{}-list", viewset.get_basename()));
	let detail_name = Some(format!("{}-detail", viewset.get_basename()));
	[
		(collection_path.clone(), Method::GET, "list", &list_name),
		(collection_path, Method::POST, "create", &list_name),
		(detail_path.clone(), Method::GET, "retrieve", &detail_name),
		(detail_path.clone(), Method::PUT, "update", &detail_name),
		(detail_path, Method::DELETE, "destroy", &detail_name),
	]
	.into_iter()
	.filter(|(_, _, action, _)| viewset.supports_contract_action(action))
	.map(|(path, method, action, name)| ViewSetRoute {
		path,
		method,
		action,
		name: name.clone(),
	})
	.collect()
}

/// Authentication level of a mounted ViewSet's routes.
#[cfg(feature = "viewsets")]
fn viewset_authentication(
	viewset: &dyn reinhardt_views::viewsets::ViewSet,
) -> reinhardt_core::endpoint::AuthProtection {
	use reinhardt_core::endpoint::AuthProtection;
	if !viewset.requires_login() {
		AuthProtection::Public
	} else if viewset
		.get_middleware()
		.is_some_and(|middleware| middleware.enforces_authentication())
	{
		AuthProtection::Protected
	} else {
		AuthProtection::None
	}
}

/// Operation documentation of the built-in ViewSet actions.
///
/// ViewSets carry no declared documentation, so each action documents its
/// conventional statuses. Bodies have no schema because a ViewSet does not
/// expose its serializer's types.
#[cfg(feature = "viewsets")]
mod viewset_docs {
	use reinhardt_core::endpoint::{EndpointDocs, RequestBodyDocs, ResponseDocs};

	const JSON_BODY: RequestBodyDocs = RequestBodyDocs::new("application/json", None);
	const NOT_FOUND: ResponseDocs = ResponseDocs::new("404").with_description("Not found");
	const BAD_REQUEST: ResponseDocs =
		ResponseDocs::new("400").with_description("Invalid request body");

	static CREATE_RESPONSES: [ResponseDocs; 1] = [BAD_REQUEST];
	static DETAIL_RESPONSES: [ResponseDocs; 1] = [NOT_FOUND];
	static UPDATE_RESPONSES: [ResponseDocs; 2] = [BAD_REQUEST, NOT_FOUND];

	static LIST: EndpointDocs = EndpointDocs::EMPTY;
	static CREATE: EndpointDocs = EndpointDocs::EMPTY
		.with_status_code(201)
		.with_request_body(JSON_BODY)
		.with_responses(&CREATE_RESPONSES);
	static RETRIEVE: EndpointDocs = EndpointDocs::EMPTY.with_responses(&DETAIL_RESPONSES);
	static UPDATE: EndpointDocs = EndpointDocs::EMPTY
		.with_request_body(JSON_BODY)
		.with_responses(&UPDATE_RESPONSES);
	static DESTROY: EndpointDocs = EndpointDocs::EMPTY
		.with_status_code(204)
		.with_responses(&DETAIL_RESPONSES);

	/// Documentation of a built-in action.
	pub(super) fn for_action(action: &str) -> &'static EndpointDocs {
		match action {
			"create" => &CREATE,
			"retrieve" => &RETRIEVE,
			"update" => &UPDATE,
			"destroy" => &DESTROY,
			_ => &LIST,
		}
	}
}

impl ServerRouter {
	/// Get the prefix of this router
	pub fn prefix(&self) -> &str {
		&self.prefix
	}

	/// Get the namespace of this router
	pub fn namespace(&self) -> Option<&str> {
		self.namespace.as_deref()
	}

	/// Get the number of child routers
	pub fn children_count(&self) -> usize {
		self.children.len()
	}

	/// Get all registered middleware information
	///
	/// Returns a deduplicated list of middleware registered on this router
	/// and all child routers. The order reflects registration order.
	pub fn get_registered_middleware(&self) -> Vec<MiddlewareInfo> {
		let mut all = self.middleware_names.clone();

		// Collect from children recursively
		for child in &self.children {
			all.extend(child.get_registered_middleware());
		}

		// Deduplicate while preserving order
		let mut seen = std::collections::HashSet::new();
		all.retain(|info| seen.insert(info.type_name.clone()));
		all
	}

	/// Get all routes from this router and its children
	///
	/// Returns a vector of tuples containing (full_path, name, namespace, methods).
	/// This recursively collects routes from all child routers.
	///
	/// # Examples
	///
	/// ```ignore
	/// let router = ServerRouter::new()
	///     .with_prefix("/api/v1")
	///     .endpoint(users);
	///
	/// let routes = router.get_all_routes();
	/// // Returns: [("/api/v1/users", Some("users"), None, vec![Method::GET])]
	/// ```
	pub fn get_all_routes(&self) -> RouteInfo {
		let mut routes = Vec::new();

		// Collect routes from this router
		for route in &self.routes {
			let full_path = if self.prefix.is_empty() {
				route.path.clone()
			} else {
				join_path(&self.prefix, &route.path)
			};

			routes.push((
				full_path,
				introspection_route_name(&route.name),
				route.namespace.clone().or_else(|| self.namespace.clone()),
				vec![], // Method-agnostic handlers accept all HTTP methods (shown as "ALL" in showurls)
			));
		}

		// Collect endpoint routes
		for func_route in &self.functions {
			let full_path = if self.prefix.is_empty() {
				func_route.path.clone()
			} else {
				join_path(&self.prefix, &func_route.path)
			};

			routes.push((
				full_path,
				introspection_route_name(&func_route.name),
				self.namespace.clone(), // Use router's namespace
				vec![func_route.method.clone()],
			));
		}

		// Collect view routes
		for view_route in &self.views {
			let full_path = if self.prefix.is_empty() {
				view_route.path.clone()
			} else {
				join_path(&self.prefix, &view_route.path)
			};

			routes.push((
				full_path,
				None,                   // View routes don't have names
				self.namespace.clone(), // Use router's namespace
				vec![], // Class-based views handle method dispatch internally (accepts all methods)
			));
		}

		// Collect ViewSet routes
		#[cfg(feature = "viewsets")]
		for prefix in self.viewsets.keys() {
			// Same composition rule as `collect_routes_recursive` below: normalize
			// the viewset prefix to a single leading `/` and join via
			// `join_prefix_path` so a trailing `/` on `self.prefix` and a leading
			// `/` on `prefix` do not stack into a double / triple slash. Refs
			// Issue #4581.
			let prefix_normalized = format!("/{}", prefix.trim_matches('/'));
			let base_path =
				crate::routers::path_utils::join_prefix_path(&self.prefix, &prefix_normalized);

			// ViewSets generate standard CRUD routes
			let viewset_routes = vec![
				(format!("{}/", base_path), vec![Method::GET, Method::POST]),
				(
					format!("{}/<id>/", base_path),
					vec![Method::GET, Method::PUT, Method::DELETE],
				),
			];

			for (path, methods) in viewset_routes {
				routes.push((
					path,
					None,                   // ViewSet routes don't have individual names
					self.namespace.clone(), // Use router's namespace
					methods,
				));
			}
		}

		// Recursively collect from child routers.
		//
		// `child.get_all_routes()` already prepends `child.prefix` to each route
		// it owns, but it has no knowledge of *this* router's prefix. We must
		// therefore prepend `self.prefix` here so nested routers report fully
		// qualified paths (e.g., parent `/api` + child `/users/` + route `/foo`
		// yields `/api/users/foo`, not `/users/foo`).
		for child in &self.children {
			for (path, name, namespace, methods) in child.get_all_routes() {
				let full_path = if self.prefix.is_empty() {
					path
				} else {
					join_path(&self.prefix, &path)
				};

				// Combine namespaces (parent:child)
				let combined_namespace = match (self.namespace.as_ref(), namespace.as_ref()) {
					(Some(parent), Some(child)) => Some(format!("{}:{}", parent, child)),
					(Some(parent), None) => Some(parent.clone()),
					(None, Some(child)) => Some(child.clone()),
					(None, None) => None,
				};

				routes.push((full_path, name, combined_namespace, methods));
			}
		}

		routes
	}

	/// Get every executable route with application-contract metadata.
	///
	/// Routes are resolved through mounted prefixes and namespaces while preserving
	/// every mount instance. Erased handlers must provide metadata explicitly.
	pub fn get_mounted_route_contracts(&self) -> Result<Vec<MountedRouteContract>, String> {
		let contracts = self.collect_mounted_route_contracts(None, "", true)?;
		let mut seen = std::collections::HashSet::new();
		for contract in &contracts {
			if !seen.insert((contract.path.clone(), contract.method.clone())) {
				return Err(format!(
					"mounted route collision for `{}` {}",
					contract.path, contract.method,
				));
			}
		}
		Ok(contracts)
	}

	/// Get every mounted route contract without rejecting duplicate routes.
	///
	/// Contract verification needs every mounted handler, including handlers
	/// that share a method and path while route validation remains responsible
	/// for reporting the collision before startup.
	pub(crate) fn get_mounted_route_contracts_unchecked(
		&self,
	) -> Result<Vec<MountedRouteContract>, String> {
		let compilation_errors: Vec<_> = self
			.compile_routes()
			.into_iter()
			.filter(|error| {
				!error.contains("Insertion failed due to conflict with previously registered route")
			})
			.collect();
		if !compilation_errors.is_empty() {
			return Err(format!(
				"route compilation failed: {}",
				compilation_errors.join("; ")
			));
		}
		self.collect_mounted_route_contracts(None, "", false)
	}

	/// Collect the operations this router documents and its OpenAPI document
	/// configuration.
	///
	/// Routes registered through [`Self::endpoint`] and its synchronous
	/// variants are documented: their handlers were declared with an HTTP
	/// method macro. The built-in actions of mounted ViewSets are documented
	/// too, each named `<basename>-<action>`, such as `users-create`. Raw
	/// handlers, closures, and views are served but left out. Operations
	/// keep registration order, paths are the mounted paths, and names
	/// include the mounted namespaces.
	///
	/// # Errors
	///
	/// Returns [`RouteTopologyError::NestedOpenApiDocument`] when a router
	/// mounted below this one declares an OpenAPI document with
	/// [`Self::openapi_document`].
	///
	/// [`RouteTopologyError::NestedOpenApiDocument`]: crate::routers::RouteTopologyError::NestedOpenApiDocument
	pub fn documented_topology(&self) -> Result<DocumentedTopology, RouteTopologyError> {
		let mut operations = Vec::new();
		self.collect_documented_operations(None, "", &[], &mut operations)?;
		Ok(DocumentedTopology {
			document: self.openapi_document.clone().unwrap_or_default(),
			operations,
		})
	}

	fn collect_documented_operations(
		&self,
		parent_namespace: Option<&str>,
		parent_prefix: &str,
		parent_defaults: &[Arc<OperationDefaults>],
		operations: &mut Vec<DocumentedOperation>,
	) -> Result<(), RouteTopologyError> {
		let full_namespace = self.get_full_namespace(parent_namespace);
		let current_prefix =
			crate::routers::path_utils::join_prefix_path(parent_prefix, &self.prefix);
		let mut defaults = parent_defaults.to_vec();
		defaults.extend(self.openapi_defaults.clone());
		let document = |endpoint: ResolvedEndpoint| {
			DocumentedOperation::new(endpoint).with_defaults(defaults.clone())
		};

		for route in &self.functions {
			if route.metadata.docs.is_none() {
				continue;
			}
			let contract = MountedRouteContract {
				path: self.mounted_route_path(&current_prefix, &route.path),
				method: route.method.clone(),
				name: mounted_contract_name(&route.name, full_namespace.as_deref()),
				metadata: route.metadata.clone(),
			};
			operations.push(document(contract.into_resolved_endpoint()));
		}

		#[cfg(feature = "viewsets")]
		for (prefix, viewset) in viewsets_by_prefix(self) {
			let basename = viewset.get_basename();
			let authentication = viewset_authentication(viewset.as_ref());
			for route in viewset_routes(&current_prefix, prefix, viewset.as_ref()) {
				// List and create share a route name, as do the detail actions,
				// so each operation is named after its action instead.
				let operation_name = Some(format!("{basename}-{}", route.action));
				operations.push(document(ResolvedEndpoint {
					handler_identity: format!("viewset:{basename}::{}", route.action),
					method: route.method.to_string(),
					resolved_path: route.path,
					name: mounted_contract_name(&operation_name, full_namespace.as_deref()),
					auth_protection: authentication,
					guard_description: None,
					// The type name locates the app, also through the model
					// argument of a generic ViewSet.
					module_path: viewset.type_name().to_string(),
					function_name: route.action.to_string(),
					docs: Some(viewset_docs::for_action(route.action)),
				}));
			}
		}

		for child in &self.children {
			if child.openapi_document.is_some() {
				return Err(RouteTopologyError::NestedOpenApiDocument {
					prefix: crate::routers::path_utils::join_prefix_path(
						&current_prefix,
						&child.prefix,
					),
				});
			}
			child.collect_documented_operations(
				full_namespace.as_deref(),
				&current_prefix,
				&defaults,
				operations,
			)?;
		}

		Ok(())
	}

	/// Resolves a route path registered on this router to its mounted path.
	fn mounted_route_path(&self, current_prefix: &str, route_path: &str) -> String {
		let route_path = Self::strip_prefix_normalized(&self.prefix, route_path)
			.unwrap_or(Cow::Borrowed(route_path));
		crate::routers::path_utils::join_prefix_path(current_prefix, route_path.as_ref())
	}

	fn collect_mounted_route_contracts(
		&self,
		parent_namespace: Option<&str>,
		parent_prefix: &str,
		validate_compilation: bool,
	) -> Result<Vec<MountedRouteContract>, String> {
		if validate_compilation {
			let compilation_errors = self.compile_routes();
			if !compilation_errors.is_empty() {
				return Err(format!(
					"route compilation failed: {}",
					compilation_errors.join("; ")
				));
			}
		}
		let full_namespace = self.get_full_namespace(parent_namespace);
		let current_prefix =
			crate::routers::path_utils::join_prefix_path(parent_prefix, &self.prefix);
		let mounted_path = |route_path: &str| self.mounted_route_path(&current_prefix, route_path);
		let mut contracts = Vec::new();

		for route in &self.routes {
			let path = mounted_path(&route.path);
			let metadata = route.contract_metadata.clone().ok_or_else(|| {
				format!(
					"mounted route `{path}` has no application-contract metadata; use a typed registration method or handler_arc_with_contract_metadata"
				)
			})?;
			for method in [
				Method::GET,
				Method::POST,
				Method::PUT,
				Method::DELETE,
				Method::PATCH,
			] {
				contracts.push(MountedRouteContract {
					path: path.clone(),
					method,
					name: mounted_contract_name(&route.name, full_namespace.as_deref()),
					metadata: metadata.clone(),
				});
			}
		}

		for route in &self.functions {
			contracts.push(MountedRouteContract {
				path: mounted_path(&route.path),
				method: route.method.clone(),
				name: mounted_contract_name(&route.name, full_namespace.as_deref()),
				metadata: route.metadata.clone(),
			});
		}

		for route in &self.views {
			let path = mounted_path(&route.path);
			let metadata = route.metadata.clone().ok_or_else(|| {
				format!(
					"mounted route `{path}` has no application-contract metadata; use a typed registration method or handler_arc_with_contract_metadata"
				)
			})?;
			for method in [
				Method::GET,
				Method::POST,
				Method::PUT,
				Method::DELETE,
				Method::PATCH,
			] {
				contracts.push(MountedRouteContract {
					path: path.clone(),
					method,
					name: mounted_contract_name(&route.name, full_namespace.as_deref()),
					metadata: metadata.clone(),
				});
			}
		}

		#[cfg(feature = "viewsets")]
		for (prefix, viewset) in viewsets_by_prefix(self) {
			let handler = format!("viewset:{}", viewset.get_basename());
			let authentication = viewset_authentication(viewset.as_ref());
			for route in viewset_routes(&current_prefix, prefix, viewset.as_ref()) {
				contracts.push(MountedRouteContract {
					path: route.path,
					method: route.method,
					name: mounted_contract_name(&route.name, full_namespace.as_deref()),
					metadata: RouteContractMetadata {
						handler: format!("{handler}::{}", route.action),
						module_path: None,
						function_name: None,
						authentication,
						guard: None,
						docs: None,
					},
				});
			}
		}

		for child in &self.children {
			contracts.extend(child.collect_mounted_route_contracts(
				full_namespace.as_deref(),
				&current_prefix,
				validate_compilation,
			)?);
		}

		Ok(contracts)
	}

	/// Get the fully qualified namespace for this router
	///
	/// Returns the complete namespace chain from root to this router.
	/// For example, if this router has namespace "users" and its parent has "v1",
	/// this returns "v1:users".
	///
	/// # Arguments
	///
	/// * `parent_namespace` - The parent router's namespace (if any)
	///
	/// # Examples
	///
	/// ```ignore
	/// let router = ServerRouter::new().with_namespace("users");
	/// assert_eq!(router.get_full_namespace(Some("v1")), Some("v1:users".to_string()));
	/// assert_eq!(router.get_full_namespace(None), Some("users".to_string()));
	/// ```
	pub fn get_full_namespace(&self, parent_namespace: Option<&str>) -> Option<String> {
		match (parent_namespace, self.namespace.as_deref()) {
			(Some(parent), Some(child)) => Some(format!("{}:{}", parent, child)),
			(Some(parent), None) => Some(parent.to_string()),
			(None, Some(child)) => Some(child.to_string()),
			(None, None) => None,
		}
	}

	/// Register all routes with the URL reverser
	///
	/// This recursively registers all routes from this router and its children
	/// with their fully qualified names (namespace:name format).
	///
	/// # Examples
	///
	/// ```ignore
	/// let mut router = ServerRouter::new()
	///     .with_namespace("v1");
	///
	/// // After registering routes, you can reverse them:
	/// router.register_all_routes();
	/// let url = router.reverse("v1:users:detail", &[("id", "123")]);
	/// ```
	#[must_use]
	pub fn register_all_routes(&mut self) -> Vec<String> {
		// Flush any middleware-contributed DI registrations that were staged
		// when no `InjectionContext` was attached, walking children as well.
		// If a context was attached later via `with_di_context` (or inherited
		// via `mount`), the staging list is already empty. If no context is
		// ever attached on this subtree, push the staged registrations onto
		// the global deferred list so server startup can apply them. See #4426.
		Self::flush_pending_middleware_di_recursive(self);
		let registrations = self.collect_routes_recursive(None, "");
		let mut errors = Vec::new();
		for (name, path) in registrations {
			if let Err(e) = self.reverser.register_path(&name, &path) {
				errors.push(e);
			}
		}
		errors
	}

	/// Recursively drain middleware-contributed DI registrations that were
	/// staged before a context could be attached, pushing them to the global
	/// deferred list when the owning subtree has no `InjectionContext`. See
	/// #4426.
	fn flush_pending_middleware_di_recursive(router: &mut ServerRouter) {
		if !router.pending_middleware_di.is_empty() && router.di_context.is_none() {
			let pending = std::mem::take(&mut router.pending_middleware_di);
			crate::routers::register_di_registrations(pending);
		}
		for child in router.children.iter_mut() {
			Self::flush_pending_middleware_di_recursive(child);
		}
	}

	/// Returns a reference to the internal URL reverser.
	///
	/// The reverser is populated after [`register_all_routes()`](Self::register_all_routes)
	/// has been called.
	pub fn reverser(&self) -> &crate::routers::UrlReverser {
		&self.reverser
	}

	/// Register an alias for a route name in this router's reverser.
	///
	/// See `UrlReverser::add_name_alias` for details.
	pub fn add_name_alias(&mut self, alias: &str, canonical: &str) {
		self.reverser.add_name_alias(alias, canonical);
	}

	/// Recursively collect all routes with accumulated prefixes and namespaces.
	///
	/// Returns a list of `(qualified_name, full_path)` pairs to be registered
	/// in the root router's reverser.
	pub(crate) fn collect_routes_recursive(
		&self,
		parent_namespace: Option<&str>,
		parent_prefix: &str,
	) -> Vec<(String, String)> {
		let full_namespace = self.get_full_namespace(parent_namespace);
		let current_prefix =
			crate::routers::path_utils::join_prefix_path(parent_prefix, &self.prefix);
		let mut registrations = Vec::new();

		// Collect routes from this router
		for route in &self.routes {
			if let Some(name) = &route.name {
				let qualified_name = if let Some(ref ns) = full_namespace {
					format!("{}:{}", ns, name)
				} else {
					name.clone()
				};

				let full_path =
					crate::routers::path_utils::join_prefix_path(&current_prefix, &route.path);
				registrations.push((qualified_name, full_path));
			}
		}

		// Collect endpoint routes
		for func_route in &self.functions {
			if let Some(ref name) = func_route.name {
				let qualified_name = if let Some(ref ns) = full_namespace {
					format!("{}:{}", ns, name)
				} else {
					name.clone()
				};

				let full_path =
					crate::routers::path_utils::join_prefix_path(&current_prefix, &func_route.path);
				registrations.push((qualified_name, full_path));
			}
		}

		// Collect view routes
		for view_route in &self.views {
			if let Some(ref name) = view_route.name {
				let qualified_name = if let Some(ref ns) = full_namespace {
					format!("{}:{}", ns, name)
				} else {
					name.clone()
				};

				let full_path =
					crate::routers::path_utils::join_prefix_path(&current_prefix, &view_route.path);
				registrations.push((qualified_name, full_path));
			}
		}

		// Collect ViewSet routes with standard names (Django convention: basename, not prefix)
		#[cfg(feature = "viewsets")]
		for (prefix, viewset) in &self.viewsets {
			// Normalize the viewset prefix to a single leading `/` (and no
			// trailing `/`) before composing it under `current_prefix` with
			// `join_prefix_path`. Function and view routes already go through
			// `join_prefix_path` (see above), but the viewset branch used to
			// concatenate with a raw `format!("{}/{}", current_prefix, prefix)`,
			// which produced a triple slash whenever `current_prefix` carried
			// a trailing `/` (e.g. from `UnifiedRouter::mount("/api/", ...)`)
			// AND `prefix` carried a leading `/` (the common user input from
			// `.viewset("/snippets-viewset", ...)`). Routing the viewset prefix
			// through the same slash-collapsing helper mirrors the runtime
			// `register_viewset` normalization (see `router.rs::register_viewset`,
			// which uses `prefix.trim_matches('/')`) and brings reversal in
			// line with function-route composition. Refs Issue #4581.
			let prefix_normalized = format!("/{}", prefix.trim_matches('/'));
			let base_path =
				crate::routers::path_utils::join_prefix_path(&current_prefix, &prefix_normalized);

			let basename = viewset.get_basename();
			let lookup_field = viewset.get_lookup_field();
			// Use Reinhardt's `{name}` placeholder syntax (the format
			// `PathPattern::new` parses) rather than Django's legacy `<name>`
			// notation. Without this, `router.reverse("snippet-detail",
			// &[("id", "42")])` returned the literal pattern
			// `/snippet/<id>/` instead of substituting the parameter — the
			// pattern parser only recognises `{id}` / `{<int:id>}` forms.
			// Refs Issue #4507.
			let viewset_routes = [
				(format!("{}-list", basename), format!("{}/", base_path)),
				(
					format!("{}-detail", basename),
					format!("{}/{{{}}}/", base_path, lookup_field),
				),
			];

			for (name, path) in viewset_routes {
				let qualified_name = if let Some(ref ns) = full_namespace {
					format!("{}:{}", ns, name)
				} else {
					name
				};

				registrations.push((qualified_name, path));
			}

			// Also collect routes for `#[action]`-decorated extra actions so
			// `router.reverse("<namespace>:<basename>-<action>", ...)` resolves
			// against the same routing table as the typed accessors emitted
			// by `#[viewset]` + `#[action]`. Without this, the typed accessor
			// `urls.server().<app>().<action>(id)` would panic with
			// `Route '<ns>:<basename>-<action>' not found in router`.
			// Refs Issue #4507.
			for action in viewset.get_extra_actions() {
				// `#[action]` enforces that `url_path` starts with `/`
				// (see `crates/reinhardt-core/macros/src/action.rs`). When
				// concatenated with `format!("{}/.../{}/", base_path, ...)`,
				// a stored value of `/children` would yield `.../{id}//children/`
				// (double slash). Strip the leading `/` here so the segment
				// joins cleanly, regardless of whether the value originated
				// from `#[action(url_path = "/...")]` or the
				// `action.name`-derived fallback (which has no slash).
				let raw_url_path = action.url_path.as_deref().unwrap_or(action.name.as_str());
				let action_url_path = raw_url_path.trim_start_matches('/');
				let action_url_name = action.url_name.as_deref().unwrap_or(action.name.as_str());

				let action_path = if action.detail {
					format!("{}/{{{}}}/{}/", base_path, lookup_field, action_url_path)
				} else {
					format!("{}/{}/", base_path, action_url_path)
				};
				let action_name = format!("{}-{}", basename, action_url_name);
				let qualified_name = if let Some(ref ns) = full_namespace {
					format!("{}:{}", ns, action_name)
				} else {
					action_name
				};
				registrations.push((qualified_name, action_path));
			}
		}

		// Recursively collect child routes
		for child in &self.children {
			registrations
				.extend(child.collect_routes_recursive(full_namespace.as_deref(), &current_prefix));
		}

		registrations
	}

	/// Reverse a URL by route name
	///
	/// Supports hierarchical namespace notation (e.g., "v1:users:detail").
	///
	/// # Arguments
	///
	/// * `name` - The route name, optionally with namespace (e.g., "users-detail" or "v1:users-detail")
	/// * `params` - URL parameters as key-value pairs
	///
	/// # Examples
	///
	/// ```ignore
	/// let router = ServerRouter::new()
	///     .with_namespace("v1");
	///
	/// // Reverse with namespace
	/// let url = router.reverse("v1:users:detail", &[("id", "123")]).unwrap();
	/// assert_eq!(url, "/users/123/");
	///
	/// // Reverse without namespace (searches all routes)
	/// let url = router.reverse("users-detail", &[("id", "123")]).unwrap();
	/// ```
	pub fn reverse(&self, name: &str, params: &[(&str, &str)]) -> Option<String> {
		// Try own reverser first
		if let Ok(url) = self.reverser.reverse_with(name, params) {
			return Some(url);
		}

		// Try child routers
		for child in &self.children {
			if let Some(url) = child.reverse(name, params) {
				return Some(url);
			}
		}

		None
	}
}

#[cfg(all(test, feature = "viewsets"))]
mod viewset_path_composition_tests {
	use super::*;
	use async_trait::async_trait;
	use reinhardt_http::{Request, Response, Result};
	use reinhardt_views::viewsets::{Action, ViewSet};
	use rstest::rstest;

	/// Minimal `ViewSet` fixture used purely for URL-pattern composition
	/// assertions — the dispatch body is irrelevant because these tests only
	/// inspect what `collect_routes_recursive` reports back.
	#[derive(Debug, Clone)]
	struct DummyViewSet {
		basename: String,
	}

	#[async_trait]
	impl ViewSet for DummyViewSet {
		fn get_basename(&self) -> &str {
			&self.basename
		}

		async fn dispatch(&self, _request: Request, _action: Action) -> Result<Response> {
			Ok(Response::ok())
		}
	}

	fn find_path<'a>(routes: &'a [(String, String)], name: &str) -> Option<&'a str> {
		routes
			.iter()
			.find_map(|(n, p)| if n == name { Some(p.as_str()) } else { None })
	}

	/// Regression for Issue #4581: when a router carries a `with_prefix("/api/")`
	/// (which is what `UnifiedRouter::mount("/api/", child)` plants on the
	/// child) AND the user passes a viewset prefix that starts with `/`
	/// (the natural form, e.g. `.viewset("/snippets-viewset", _)`), the
	/// typed-accessor URL must be a single-slashed `/api/snippets-viewset/`,
	/// not the previously observed triple-slash `/api///snippets-viewset/`.
	#[rstest]
	fn viewset_under_mount_prefix_emits_single_slash() {
		// Arrange — mirror what `UnifiedRouter::mount("/api/", url_patterns())`
		// plants: the child ServerRouter ends up with `prefix = "/api/"` and a
		// viewset registered at `/snippets-viewset`.
		let router = ServerRouter::new().with_prefix("/api/").viewset(
			"/snippets-viewset",
			DummyViewSet {
				basename: "snippet".to_string(),
			},
		);

		// Act — `register_all_routes` calls into this with `parent_prefix=""`,
		// so we replicate that contract directly.
		let routes = router.collect_routes_recursive(None, "");

		// Assert — both the list and detail forms must compose to single-slash
		// paths. The previously broken values were `/api///snippets-viewset/`
		// and `/api///snippets-viewset/{id}/`.
		assert_eq!(
			find_path(&routes, "snippet-list"),
			Some("/api/snippets-viewset/"),
			"snippet-list path corrupted (got {:?})",
			find_path(&routes, "snippet-list"),
		);
		assert_eq!(
			find_path(&routes, "snippet-detail"),
			Some("/api/snippets-viewset/{id}/"),
			"snippet-detail path corrupted (got {:?})",
			find_path(&routes, "snippet-detail"),
		);
	}

	/// Sanity check — the historical "no mount" path is unchanged. Both
	/// fed-prefix-less invocations and explicit-no-leading-slash prefixes
	/// must still produce single-slashed URLs.
	#[rstest]
	#[case::leading_slash_no_mount("", "/snippets-viewset", "/snippets-viewset/")]
	#[case::no_leading_slash_no_mount("", "snippets-viewset", "/snippets-viewset/")]
	#[case::mount_with_no_leading_slash_viewset(
		"/api/",
		"snippets-viewset",
		"/api/snippets-viewset/"
	)]
	#[case::mount_without_trailing_slash("/api", "/snippets-viewset", "/api/snippets-viewset/")]
	fn viewset_prefix_normalization_matrix(
		#[case] router_prefix: &str,
		#[case] viewset_prefix: &str,
		#[case] expected_list_path: &str,
	) {
		// Arrange
		let mut builder = ServerRouter::new();
		if !router_prefix.is_empty() {
			builder = builder.with_prefix(router_prefix);
		}
		let router = builder.viewset(
			viewset_prefix,
			DummyViewSet {
				basename: "snippet".to_string(),
			},
		);

		// Act
		let routes = router.collect_routes_recursive(None, "");

		// Assert
		assert_eq!(find_path(&routes, "snippet-list"), Some(expected_list_path));
	}
}
