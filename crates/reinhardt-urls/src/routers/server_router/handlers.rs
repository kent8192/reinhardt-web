//! Handler adapters for ViewSets.

#[cfg(feature = "viewsets")]
use async_trait::async_trait;
#[cfg(feature = "viewsets")]
use reinhardt_http::{Handler, Request, Response, Result};
#[cfg(feature = "viewsets")]
use reinhardt_views::viewsets::middleware::{dispatch_custom_action, process_viewset_request};
#[cfg(feature = "viewsets")]
use reinhardt_views::viewsets::{Action, ActionHandler, ViewSet};
#[cfg(feature = "viewsets")]
use std::sync::Arc;

/// Handler adapter for ViewSets
#[cfg(feature = "viewsets")]
pub(crate) struct ViewSetHandler {
	pub viewset: Arc<dyn ViewSet>,
	pub action: Action,
}

#[cfg(feature = "viewsets")]
#[async_trait]
impl Handler for ViewSetHandler {
	async fn handle(&self, req: Request) -> Result<Response> {
		// ViewSets use constructor-level dependency injection via the `Injectable` trait.
		// Dependencies are injected once at ViewSet creation time using `ViewSet::inject(&ctx)`,
		// and the `dispatch()` method uses those pre-injected dependencies.
		// This pattern avoids runtime DI context lookups and provides better performance.
		process_viewset_request(self.viewset.as_ref(), req, |req| {
			self.viewset.dispatch(req, self.action.clone())
		})
		.await
	}
}

/// Handler adapter for a ViewSet's custom action.
#[cfg(feature = "viewsets")]
pub(crate) struct ViewSetActionHandler {
	pub viewset: Arc<dyn ViewSet>,
	pub handler: Arc<dyn ActionHandler>,
}

#[cfg(feature = "viewsets")]
#[async_trait]
impl Handler for ViewSetActionHandler {
	async fn handle(&self, req: Request) -> Result<Response> {
		dispatch_custom_action(self.viewset.as_ref(), self.handler.as_ref(), req).await
	}
}
