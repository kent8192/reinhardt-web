//! Request dispatch internals for [`ServerRouter`].
//!
//! Implements hierarchical route resolution, prefix stripping, and the
//! method/path matchit lookup used by the `Handler` implementation.

use super::ServerRouter;
use super::types::RouteMatch;
use hyper::Method;
use reinhardt_di::InjectionContext;
use reinhardt_http::PathParams;
use reinhardt_middleware::Middleware;
use std::borrow::Cow;
use std::sync::Arc;

impl ServerRouter {
	/// Strip `prefix` from `path` and ensure the result always has a leading `/`.
	///
	/// When a prefix ends with `/` (e.g., `/api/`), `str::strip_prefix` consumes
	/// the trailing slash, leaving the remainder without a leading `/`. This breaks
	/// child router matching because child prefixes expect paths starting with `/`.
	///
	/// To avoid false-positive matches, when `prefix` does not end with `/` the
	/// match also requires a segment boundary: `path` must either equal `prefix`
	/// exactly or continue with `/`. This prevents `/api` from being treated as
	/// a prefix of `/api2/...`.
	///
	/// Returns `None` if `path` does not start with `prefix` (subject to the
	/// boundary rule above).
	pub(crate) fn strip_prefix_normalized<'a>(prefix: &str, path: &'a str) -> Option<Cow<'a, str>> {
		if prefix.is_empty() {
			return Some(Cow::Borrowed(path));
		}
		let stripped = path.strip_prefix(prefix)?;
		// Enforce segment boundary when the prefix does not already end with `/`.
		// Without this, `prefix = "/api"` would match `path = "/api2/foo"` and
		// strip into `2/foo`, mis-routing requests.
		if !prefix.ends_with('/') && !stripped.is_empty() && !stripped.starts_with('/') {
			return None;
		}
		Some(if stripped.is_empty() {
			Cow::Borrowed("/")
		} else if stripped.starts_with('/') {
			Cow::Borrowed(stripped)
		} else {
			Cow::Owned(format!("/{stripped}"))
		})
	}

	/// Resolve a request path to a route match
	///
	/// This performs hierarchical route resolution:
	/// 1. Check prefix match
	/// 2. Try child routers first (depth-first search)
	/// 3. Try own routes
	/// 4. For HEAD only, retry GET after the entire HEAD search has missed.
	pub(crate) fn resolve(&self, path: &str, method: &Method) -> Option<RouteMatch<'_>> {
		self.resolve_method(path, method).or_else(|| {
			if *method == Method::HEAD {
				self.resolve_method(path, &Method::GET)
			} else {
				None
			}
		})
	}

	/// Resolve a request path using only the routing tables for `method`.
	fn resolve_method(&self, path: &str, method: &Method) -> Option<RouteMatch<'_>> {
		let mut route_match = self.resolve_method_unprefixed(path, method)?;
		route_match.prepend_prefix(&self.prefix);
		Some(route_match)
	}

	/// [`Self::resolve_method`] with the route template relative to this
	/// router's prefix.
	fn resolve_method_unprefixed(&self, path: &str, method: &Method) -> Option<RouteMatch<'_>> {
		// 1. Check prefix and normalize remaining path (ensures leading `/`)
		let remaining_path = Self::strip_prefix_normalized(&self.prefix, path)?;

		if self.children.is_empty() && self.middleware.is_empty() {
			return self.match_own_routes_with_context(
				&remaining_path,
				method,
				Vec::new(),
				self.di_context.clone(),
			);
		}

		// 2. Try child routers first
		let own_middleware = self.build_middleware_with_exclusions();
		for child in &self.children {
			if let Some(route_match) =
				child.resolve_internal(&remaining_path, method, &own_middleware, &self.di_context)
			{
				return Some(route_match);
			}
		}

		// 3. Try own routes
		self.match_own_routes_with_context(
			&remaining_path,
			method,
			own_middleware,
			self.di_context.clone(),
		)
	}

	/// Internal route resolution with middleware and DI context inheritance
	pub(crate) fn resolve_internal(
		&self,
		path: &str,
		method: &Method,
		parent_middleware: &[Arc<dyn Middleware>],
		parent_di: &Option<Arc<InjectionContext>>,
	) -> Option<RouteMatch<'_>> {
		let mut route_match =
			self.resolve_internal_unprefixed(path, method, parent_middleware, parent_di)?;
		route_match.prepend_prefix(&self.prefix);
		Some(route_match)
	}

	/// [`Self::resolve_internal`] with the route template relative to this
	/// router's prefix.
	fn resolve_internal_unprefixed(
		&self,
		path: &str,
		method: &Method,
		parent_middleware: &[Arc<dyn Middleware>],
		parent_di: &Option<Arc<InjectionContext>>,
	) -> Option<RouteMatch<'_>> {
		// Check prefix and normalize remaining path (ensures leading `/`)
		let remaining_path = Self::strip_prefix_normalized(&self.prefix, path)?;

		// Build middleware stack (parent → child order)
		let mut middleware_stack = parent_middleware.to_vec();
		middleware_stack.extend(self.build_middleware_with_exclusions());

		// Inherit DI context
		let di_context = self.di_context.clone().or_else(|| parent_di.clone());

		// Try child routers
		for child in &self.children {
			if let Some(route_match) =
				child.resolve_internal(&remaining_path, method, &middleware_stack, &di_context)
			{
				return Some(route_match);
			}
		}

		// Try own routes
		self.match_own_routes_with_context(&remaining_path, method, middleware_stack, di_context)
	}

	/// Match routes in this router (without context)
	#[cfg(test)]
	pub(crate) fn match_own_routes(&self, path: &str, method: &Method) -> Option<RouteMatch<'_>> {
		self.match_own_routes_with_context(
			path,
			method,
			self.build_middleware_with_exclusions(),
			self.di_context.clone(),
		)
	}

	/// Match routes in this router with provided context
	///
	/// This method uses matchit for O(m) route matching where m = path length.
	/// Routes must be compiled before matching (automatically done on first match).
	pub(crate) fn match_own_routes_with_context(
		&self,
		path: &str,
		method: &Method,
		middleware_stack: Vec<Arc<dyn Middleware>>,
		di_context: Option<Arc<InjectionContext>>,
	) -> Option<RouteMatch<'_>> {
		// Compile routes on first use, then read immutable method routers
		// without taking a per-request lock.
		let compiled_routes = self.compiled_routes();

		// Normalize path for matchit lookup - routes are registered with leading slash.
		// Borrow the common already-normalized path to avoid per-request allocation.
		let search_path: Cow<'_, str> = if path.starts_with('/') {
			Cow::Borrowed(path)
		} else {
			Cow::Owned(format!("/{path}"))
		};

		// Use matchit to find matching route - O(m) complexity.
		let router = compiled_routes.router_for_method(method)?;

		macro_rules! return_route_handler_match {
			($route_handler:expr, $params:expr) => {{
				let route_handler = $route_handler;
				// Combine router-level and route-level middleware.
				let mut combined_middleware = middleware_stack;
				combined_middleware.extend(route_handler.middleware.iter().cloned());

				return Some(RouteMatch {
					handler: &route_handler.handler,
					sync_handler: route_handler.sync_handler.as_ref(),
					requestless_sync_handler: route_handler.requestless_sync_handler.as_ref(),
					params: $params,
					middleware_stack: combined_middleware,
					di_context,
					route_template: Cow::Borrowed(&route_handler.template),
				});
			}};
		}

		if let Some(route_handler) = compiled_routes
			.exact_for_method(method)
			.and_then(|routes| routes.get(search_path.as_ref()))
		{
			return_route_handler_match!(route_handler, None);
		}

		// Try matching with the original path first. Only allocate the
		// Django-style APPEND_SLASH fallback path if the primary lookup misses.
		if let Ok(matched) = router.at(search_path.as_ref()) {
			let route_handler = matched.value;
			if !route_handler.path_params_are_valid(&matched.params) {
				return None;
			}
			// Extract parameters from matchit. matchit's `Params` iterator
			// yields parameters in URL pattern declaration order, so we
			// store them in ordered `PathParams` all the way down to the
			// tuple extractor (see issue #4013).
			let params = if route_handler.param_names.is_empty() {
				None
			} else {
				Some(PathParams::from_shared_names(
					route_handler.param_names.clone(),
					matched.params.iter().map(|(_, value)| value),
				))
			};
			return_route_handler_match!(route_handler, params);
		}

		if search_path.as_ref().ends_with('/') {
			let without_slash = search_path.as_ref().trim_end_matches('/');
			let fallback_path = if without_slash.is_empty() {
				"/"
			} else {
				without_slash
			};

			if fallback_path != search_path.as_ref()
				&& let Ok(matched) = router.at(fallback_path)
			{
				let route_handler = matched.value;
				if !route_handler.path_params_are_valid(&matched.params) {
					return None;
				}
				let params = if route_handler.param_names.is_empty() {
					None
				} else {
					Some(PathParams::from_shared_names(
						route_handler.param_names.clone(),
						matched.params.iter().map(|(_, value)| value),
					))
				};
				return_route_handler_match!(route_handler, params);
			}
		} else {
			let fallback_path = format!("{}/", search_path.as_ref());
			if let Ok(matched) = router.at(&fallback_path) {
				let route_handler = matched.value;
				if !route_handler.path_params_are_valid(&matched.params) {
					return None;
				}
				let params = if route_handler.param_names.is_empty() {
					None
				} else {
					Some(PathParams::from_shared_names(
						route_handler.param_names.clone(),
						matched.params.iter().map(|(_, value)| value),
					))
				};
				return_route_handler_match!(route_handler, params);
			}
		}

		None
	}

	/// Check if a path exists in any HTTP method's router
	///
	/// This is used to determine whether to return 404 (path not found)
	/// or 405 (method not allowed) when a route doesn't match.
	pub(crate) fn path_exists_for_any_method(&self, path: &str) -> bool {
		let compiled_routes = self.compiled_routes();

		// Apply prefix stripping logic (same as resolve method, ensures leading `/`)
		let search_path = match Self::strip_prefix_normalized(&self.prefix, path) {
			Some(p) => p,
			None => return false,
		};

		let path_exists = |candidate_path: &str| {
			for router in compiled_routes.method_routers() {
				if let Ok(matched) = router.at(candidate_path)
					&& matched.value.path_params_are_valid(&matched.params)
				{
					return true;
				}
			}

			// Also check children routers with remaining path.
			for child in &self.children {
				if child.path_exists_for_any_method(candidate_path) {
					return true;
				}
			}

			false
		};

		// Try matching with the original path first. If that fails, try with
		// trailing slash toggled (Django-style APPEND_SLASH behavior).
		if path_exists(search_path.as_ref()) {
			return true;
		}

		if search_path.as_ref().ends_with('/') {
			let without_slash = search_path.as_ref().trim_end_matches('/');
			let fallback_path = if without_slash.is_empty() {
				"/"
			} else {
				without_slash
			};

			if fallback_path != search_path.as_ref() {
				return path_exists(fallback_path);
			}
		} else {
			let fallback_path = format!("{}/", search_path.as_ref());
			return path_exists(&fallback_path);
		}

		false
	}
}
