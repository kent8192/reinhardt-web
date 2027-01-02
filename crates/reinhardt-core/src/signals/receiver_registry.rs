//! Receiver function registry for automatic signal connection
//!
//! This module provides infrastructure for the `#[receiver]` macro to automatically
//! register receiver functions and connect them to signals at runtime.

use super::error::SignalError;
use std::any::TypeId;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

/// Type alias for receiver function
pub type ReceiverFunction = dyn Fn(
		Arc<dyn std::any::Any + Send + Sync>,
	) -> Pin<Box<dyn Future<Output = Result<(), SignalError>> + Send>>
	+ Send
	+ Sync;

/// Entry in the receiver registry collected by inventory
///
/// This struct holds metadata about a receiver function that should be
/// automatically connected to a signal at runtime.
pub struct ReceiverRegistryEntry {
	/// Name of the signal to connect to
	pub signal_name: &'static str,

	/// Name of the receiver function (for debugging)
	pub receiver_name: &'static str,

	/// Optional sender type filter (computed lazily)
	pub sender_type_fn: Option<fn() -> TypeId>,

	/// Optional dispatch UID for this receiver
	pub dispatch_uid: Option<&'static str>,

	/// Priority for receiver execution (higher values execute first)
	pub priority: i32,

	/// Factory function to create the receiver
	pub receiver_factory: fn() -> Arc<ReceiverFunction>,
}

impl ReceiverRegistryEntry {
	/// Create a new receiver registry entry
	pub const fn new(
		signal_name: &'static str,
		receiver_name: &'static str,
		receiver_factory: fn() -> Arc<ReceiverFunction>,
	) -> Self {
		Self {
			signal_name,
			receiver_name,
			sender_type_fn: None,
			dispatch_uid: None,
			priority: 0,
			receiver_factory,
		}
	}

	/// Set sender type filter
	pub const fn with_sender_type(mut self, sender_type_fn: fn() -> TypeId) -> Self {
		self.sender_type_fn = Some(sender_type_fn);
		self
	}

	/// Set dispatch UID
	pub const fn with_dispatch_uid(mut self, dispatch_uid: &'static str) -> Self {
		self.dispatch_uid = Some(dispatch_uid);
		self
	}

	/// Set priority
	pub const fn with_priority(mut self, priority: i32) -> Self {
		self.priority = priority;
		self
	}
}

// Collect all ReceiverRegistryEntry instances via inventory
inventory::collect!(ReceiverRegistryEntry);

/// Automatically connect all registered receivers to their signals
///
/// This function should be called during application initialization to connect
/// all receivers that were registered via the `#[receiver]` macro.
///
/// Calling this function multiple times is idempotent: each registered entry
/// is deduplicated via its explicit `dispatch_uid` or an internal deterministic
/// UID derived from the static entry. If a signal's receivers are cleared (for
/// example with [`Signal::disconnect_all`](super::Signal::disconnect_all)),
/// calling this function again reconnects the registered entries.
///
/// # Examples
///
/// ```rust,no_run
/// use reinhardt_core::signals::auto_connect_receivers;
///
/// #[tokio::main]
/// async fn main() {
///     // Connect all registered receivers
///     auto_connect_receivers();
///
///     // Your application code here
/// }
/// ```
pub fn auto_connect_receivers() {
	for entry in inventory::iter::<ReceiverRegistryEntry> {
		// Create the receiver function
		let receiver = (entry.receiver_factory)();

		// Connect the receiver to the signal using type-erased approach
		connect_receiver_to_signal(entry, receiver);
	}
}

/// Resolve the dispatch UID for a registered receiver entry.
///
/// Explicit `dispatch_uid` values are preserved so callers can still disconnect
/// them by UID. Entries without an explicit UID receive a deterministic UID
/// tied to their static inventory address so repeated calls to
/// [`auto_connect_receivers`] deduplicate cleanly without preventing
/// reconnection after [`Signal::disconnect_all`](super::Signal::disconnect_all).
fn resolve_dispatch_uid(entry: &'static ReceiverRegistryEntry) -> String {
	match entry.dispatch_uid {
		Some(uid) => uid.to_string(),
		None => format!(
			"__reinhardt_auto_receiver:{}:{}:{:p}",
			entry.signal_name,
			entry.receiver_name,
			std::ptr::from_ref(entry)
		),
	}
}

/// Connect a receiver to its signal using dynamic dispatch
///
/// This function uses type erasure to connect receivers to signals at runtime,
/// since we don't know the concrete signal data type at compile time.
fn connect_receiver_to_signal(
	entry: &'static ReceiverRegistryEntry,
	receiver: Arc<ReceiverFunction>,
) {
	use super::registry::get_signal_with_string;

	// Use type-erased data type (Arc<dyn Any + Send + Sync>)
	// This allows us to handle any signal data type at runtime
	type AnyData = Arc<dyn std::any::Any + Send + Sync>;

	// Get the signal using string-based lookup
	let signal = get_signal_with_string::<AnyData>(entry.signal_name);

	// Create a receiver wrapper that calls the actual receiver function
	let receiver_wrapper = move |data: Arc<AnyData>| {
		let receiver = Arc::clone(&receiver);
		receiver(data)
	};

	// Compute sender type ID if filter function is provided
	let sender_type_id = entry.sender_type_fn.map(|f| f());

	// Connect with options (priority, dispatch_uid, sender_type)
	signal.connect_with_options(
		receiver_wrapper,
		sender_type_id,
		Some(resolve_dispatch_uid(entry)),
		entry.priority,
	);
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::signals::get_signal_with_string;
	use rstest::rstest;
	use serial_test::serial;
	use std::any::Any;
	use std::sync::atomic::{AtomicUsize, Ordering};

	type AnyData = Arc<dyn Any + Send + Sync>;

	struct SignalCleanupGuard {
		signal_name: &'static str,
	}

	impl SignalCleanupGuard {
		fn new(signal_name: &'static str) -> Self {
			get_signal_with_string::<AnyData>(signal_name).disconnect_all();
			Self { signal_name }
		}
	}

	impl Drop for SignalCleanupGuard {
		fn drop(&mut self) {
			get_signal_with_string::<AnyData>(self.signal_name).disconnect_all();
		}
	}

	static IDEMPOTENT_SIGNAL: &str = "__test_issue_7017_idempotent_auto_connect";
	static IDEMPOTENT_CALLS: AtomicUsize = AtomicUsize::new(0);

	fn idempotent_receiver_factory() -> Arc<ReceiverFunction> {
		Arc::new(|_data| {
			Box::pin(async move {
				IDEMPOTENT_CALLS.fetch_add(1, Ordering::SeqCst);
				Ok(())
			})
		})
	}

	inventory::submit! {
		ReceiverRegistryEntry::new(
			IDEMPOTENT_SIGNAL,
			"on_idempotent_event",
			idempotent_receiver_factory,
		)
	}

	static DISTINCT_SIGNAL: &str = "__test_issue_7017_distinct_entries";
	static DISTINCT_CALLS_A: AtomicUsize = AtomicUsize::new(0);
	static DISTINCT_CALLS_B: AtomicUsize = AtomicUsize::new(0);

	fn distinct_receiver_a_factory() -> Arc<ReceiverFunction> {
		Arc::new(|_data| {
			Box::pin(async move {
				DISTINCT_CALLS_A.fetch_add(1, Ordering::SeqCst);
				Ok(())
			})
		})
	}

	fn distinct_receiver_b_factory() -> Arc<ReceiverFunction> {
		Arc::new(|_data| {
			Box::pin(async move {
				DISTINCT_CALLS_B.fetch_add(1, Ordering::SeqCst);
				Ok(())
			})
		})
	}

	inventory::submit! {
		ReceiverRegistryEntry::new(
			DISTINCT_SIGNAL,
			"shared_receiver_name",
			distinct_receiver_a_factory,
		)
	}

	inventory::submit! {
		ReceiverRegistryEntry::new(
			DISTINCT_SIGNAL,
			"shared_receiver_name",
			distinct_receiver_b_factory,
		)
	}

	static EXPLICIT_UID_SIGNAL: &str = "__test_issue_7017_explicit_uid";
	static EXPLICIT_UID_CALLS: AtomicUsize = AtomicUsize::new(0);

	fn explicit_uid_receiver_factory() -> Arc<ReceiverFunction> {
		Arc::new(|_data| {
			Box::pin(async move {
				EXPLICIT_UID_CALLS.fetch_add(1, Ordering::SeqCst);
				Ok(())
			})
		})
	}

	inventory::submit! {
		ReceiverRegistryEntry::new(
			EXPLICIT_UID_SIGNAL,
			"on_explicit_uid_event",
			explicit_uid_receiver_factory,
		)
		.with_dispatch_uid("explicit_uid_issue_7017")
	}

	#[rstest]
	#[tokio::test]
	#[serial(receiver_registry)]
	async fn test_auto_connect_receivers_is_idempotent_and_reconnects_after_disconnect_all() {
		// Arrange
		let _guard = SignalCleanupGuard::new(IDEMPOTENT_SIGNAL);
		IDEMPOTENT_CALLS.store(0, Ordering::SeqCst);
		let signal = get_signal_with_string::<AnyData>(IDEMPOTENT_SIGNAL);

		// Act: connect twice without disconnecting in between
		auto_connect_receivers();
		auto_connect_receivers();
		let payload: AnyData = Arc::new(String::from("first"));
		signal.send(payload).await.unwrap();

		// Assert: receiver ran once, not twice
		assert_eq!(signal.receiver_count(), 1);
		assert_eq!(IDEMPOTENT_CALLS.load(Ordering::SeqCst), 1);

		// Act: clear all receivers, then reconnect and send again
		signal.disconnect_all();
		assert_eq!(signal.receiver_count(), 0);
		auto_connect_receivers();
		let payload2: AnyData = Arc::new(String::from("second"));
		signal.send(payload2).await.unwrap();

		// Assert: receiver reconnected and ran once more
		assert_eq!(signal.receiver_count(), 1);
		assert_eq!(IDEMPOTENT_CALLS.load(Ordering::SeqCst), 2);
	}

	#[rstest]
	#[tokio::test]
	#[serial(receiver_registry)]
	async fn test_auto_connect_receivers_keeps_distinct_entries_with_same_name() {
		// Arrange
		let _guard = SignalCleanupGuard::new(DISTINCT_SIGNAL);
		DISTINCT_CALLS_A.store(0, Ordering::SeqCst);
		DISTINCT_CALLS_B.store(0, Ordering::SeqCst);
		let signal = get_signal_with_string::<AnyData>(DISTINCT_SIGNAL);

		// Act: connect twice
		auto_connect_receivers();
		auto_connect_receivers();
		let payload: AnyData = Arc::new(String::from("event"));
		signal.send(payload).await.unwrap();

		// Assert: both distinct receivers remain connected and each runs exactly once
		assert_eq!(signal.receiver_count(), 2);
		assert_eq!(DISTINCT_CALLS_A.load(Ordering::SeqCst), 1);
		assert_eq!(DISTINCT_CALLS_B.load(Ordering::SeqCst), 1);
	}

	#[rstest]
	#[tokio::test]
	#[serial(receiver_registry)]
	async fn test_auto_connect_receivers_preserves_explicit_dispatch_uid() {
		// Arrange
		let _guard = SignalCleanupGuard::new(EXPLICIT_UID_SIGNAL);
		EXPLICIT_UID_CALLS.store(0, Ordering::SeqCst);
		let signal = get_signal_with_string::<AnyData>(EXPLICIT_UID_SIGNAL);

		// Act: connect twice, then send
		auto_connect_receivers();
		auto_connect_receivers();
		let payload: AnyData = Arc::new(String::from("event_1"));
		signal.send(payload).await.unwrap();

		// Assert: connected once and removable via explicit dispatch_uid
		assert_eq!(signal.receiver_count(), 1);
		assert_eq!(EXPLICIT_UID_CALLS.load(Ordering::SeqCst), 1);
		assert!(signal.disconnect("explicit_uid_issue_7017"));
		assert_eq!(signal.receiver_count(), 0);

		// Act: sending while disconnected does not invoke receiver; reconnecting restores it
		let payload2: AnyData = Arc::new(String::from("event_2"));
		signal.send(payload2).await.unwrap();
		assert_eq!(EXPLICIT_UID_CALLS.load(Ordering::SeqCst), 1);

		auto_connect_receivers();
		let payload3: AnyData = Arc::new(String::from("event_3"));
		signal.send(payload3).await.unwrap();

		// Assert
		assert_eq!(signal.receiver_count(), 1);
		assert_eq!(EXPLICIT_UID_CALLS.load(Ordering::SeqCst), 2);
	}
}
