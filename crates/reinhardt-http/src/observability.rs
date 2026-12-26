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
//! - [`TraceContext`] is the W3C trace context a trusted upstream sent.
//!   Its trace id is recorded on the request span and the access log; a
//!   [`RequestSpanHook`] can hand it to OpenTelemetry.
//! - [`RequestIdPolicy`] names the request id header and the
//!   [`RequestIdValidator`] an inbound request id must pass.
//!
//! Servers also emit two kinds of `tracing` events:
//!
//! - one [access log](AccessLog) event per finished request, with target
//!   [`ACCESS_LOG_TARGET`];
//! - one error detail event each time an error is turned into a response,
//!   with target [`ERROR_DETAIL_TARGET`]: `error` for 5xx, `debug` for 4xx.
//!   It carries the error kind and message, never raw request values.

mod access_log;
mod entry;
mod request_id;
mod trace_context;
mod trusted_upstreams;

pub use access_log::{ACCESS_LOG_TARGET, AccessLog, ERROR_DETAIL_TARGET};
pub use entry::{EnteredRequest, REQUEST_TRACING_TARGET, RequestEntry, RequestSpanHook};
pub(crate) use entry::{MatchedRoute, RequestSpan};
pub use request_id::{REQUEST_ID_HEADER, RequestId, RequestIdPolicy, RequestIdValidator};
pub use trace_context::{TRACEPARENT_HEADER, TRACESTATE_HEADER, TraceContext};
pub use trusted_upstreams::{InvalidTrustedUpstream, TrustedUpstreams};
