//! Request observability shared by every server entry point.
//!
//! A server runs the [entry step](RequestEntry) once per request, before
//! admission and before the request body is read. The entry step only needs
//! the request headers and the peer address, so the HTTP/1.1, HTTP/2 and
//! gRPC servers, and in-process test clients, all assign request ids the
//! same way.
//!
//! - [`RequestId`] is the identifier the server assigns to one request and
//!   returns to the client. It is never empty.
//! - [`TrustedUpstreams`] are the peers allowed to vouch for forwarded
//!   request metadata: the client address, an inbound request id, and trace
//!   context.
//! - [`RequestIdPolicy`] names the request id header and the
//!   [`RequestIdValidator`] an inbound request id must pass.

mod entry;
mod request_id;
mod trusted_upstreams;

pub use entry::{EnteredRequest, REQUEST_TRACING_TARGET, RequestEntry};
pub use request_id::{REQUEST_ID_HEADER, RequestId, RequestIdPolicy, RequestIdValidator};
pub use trusted_upstreams::{InvalidTrustedUpstream, TrustedUpstreams};
