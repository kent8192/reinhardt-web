//! Core framework type re-exports.

#[cfg(all(feature = "core", native))]
pub use reinhardt_core::{
	endpoint::EndpointMetadata,
	exception::{Error, HttpError, Result},
};

#[cfg(all(feature = "core", native))]
pub use reinhardt_http::{
	ExceptionHandler, ExceptionHandlingHandler, Handler, Middleware, MiddlewareChain, Request,
	Response, SyncHandler, SyncHandlerAdapter, ViewResult,
};

#[cfg(all(feature = "core", native))]
pub use reinhardt_http::Extensions;

#[cfg(native)]
pub use hyper::{Method, StatusCode};

#[cfg(all(feature = "signals", native))]
pub use reinhardt_core::signals::Signal;
