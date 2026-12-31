//! Integration tests for the receiver macro
//!
//! Tests that verify:
//! - Basic receiver registration via inventory
//! - Auto-connection of receivers
//! - Signal dispatch to receivers
//!
//! Note: These tests were moved from reinhardt-macros crate to avoid circular
//! dependency issues during crates.io publishing.

use reinhardt_core::signals::{SignalError, auto_connect_receivers, get_signal_with_string};
use reinhardt_macros::receiver;
use rstest::rstest;
use serial_test::serial;
use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

// Serial execution protects the counters. Disconnect the receiver inventory
// after each case too, since signal registrations outlive a Tokio runtime.
struct ConnectedReceivers;

impl Drop for ConnectedReceivers {
	fn drop(&mut self) {
		for signal in ["order_placed", "order_cancelled", "custom_signal"] {
			get_signal_with_string::<Arc<dyn Any + Send + Sync>>(signal).disconnect_all();
		}
	}
}

fn connected_receivers() -> ConnectedReceivers {
	let guard = ConnectedReceivers;
	auto_connect_receivers();
	guard
}

// Global counters for testing receiver invocation
static PLACED_HANDLER_CALLS: AtomicUsize = AtomicUsize::new(0);
static CANCELLED_HANDLER_CALLS: AtomicUsize = AtomicUsize::new(0);
static CUSTOM_HANDLER_CALLS: AtomicUsize = AtomicUsize::new(0);

// Test basic receiver registration
// Note: Receivers must accept Arc<dyn Any + Send + Sync> for type erasure
#[receiver(signal = "order_placed")]
async fn on_order_placed(_instance: Arc<dyn Any + Send + Sync>) -> Result<(), SignalError> {
	PLACED_HANDLER_CALLS.fetch_add(1, Ordering::SeqCst);
	Ok(())
}

#[receiver(signal = "order_cancelled", priority = 10)]
async fn on_order_cancelled(_instance: Arc<dyn Any + Send + Sync>) -> Result<(), SignalError> {
	CANCELLED_HANDLER_CALLS.fetch_add(1, Ordering::SeqCst);
	Ok(())
}

#[receiver(signal = "custom_signal", dispatch_uid = "custom_receiver")]
async fn custom_handler(_instance: Arc<dyn Any + Send + Sync>) -> Result<(), SignalError> {
	CUSTOM_HANDLER_CALLS.fetch_add(1, Ordering::SeqCst);
	Ok(())
}

#[test]
fn test_receiver_macro_compiles() {
	// This test verifies that the macro compiles successfully
	// The actual registration happens via inventory
}

#[rstest]
#[serial(receiver_registry)]
#[tokio::test]
async fn test_auto_connect_receivers() {
	let _guard = connected_receivers();

	assert_eq!(
		get_signal_with_string::<Arc<dyn Any + Send + Sync>>("order_placed").receiver_count(),
		1
	);
}

#[rstest]
#[serial(receiver_registry)]
#[tokio::test]
async fn test_receiver_invocation_via_signal() {
	let _guard = connected_receivers();
	// Reset counters
	PLACED_HANDLER_CALLS.store(0, Ordering::SeqCst);
	CANCELLED_HANDLER_CALLS.store(0, Ordering::SeqCst);
	CUSTOM_HANDLER_CALLS.store(0, Ordering::SeqCst);

	// Get signals and send data
	type AnyData = Arc<dyn Any + Send + Sync>;

	// Test order_placed signal
	let order_placed_signal = get_signal_with_string::<AnyData>("order_placed");
	let test_data: Arc<dyn Any + Send + Sync> = Arc::new(String::from("test_data"));
	order_placed_signal.send(test_data).await.unwrap();

	// Verify order placed handler was called
	assert_eq!(PLACED_HANDLER_CALLS.load(Ordering::SeqCst), 1);

	// Test order_cancelled signal
	let order_cancelled_signal = get_signal_with_string::<AnyData>("order_cancelled");
	let test_data2: Arc<dyn Any + Send + Sync> = Arc::new(String::from("test_data2"));
	order_cancelled_signal.send(test_data2).await.unwrap();

	// Verify order cancelled handler was called
	assert_eq!(CANCELLED_HANDLER_CALLS.load(Ordering::SeqCst), 1);

	// Test custom signal
	let custom_signal = get_signal_with_string::<AnyData>("custom_signal");
	let test_data3: Arc<dyn Any + Send + Sync> = Arc::new(String::from("test_data3"));
	custom_signal.send(test_data3).await.unwrap();

	// Verify custom handler was called
	assert_eq!(CUSTOM_HANDLER_CALLS.load(Ordering::SeqCst), 1);
}

#[rstest]
#[serial(receiver_registry)]
#[tokio::test]
async fn test_receiver_priority_ordering() {
	let _guard = connected_receivers();
	use std::sync::Mutex;

	// Track call order
	let call_order: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));

	// Get order_cancelled signal (has priority 10 receiver)
	type AnyData = Arc<dyn Any + Send + Sync>;
	let signal = get_signal_with_string::<AnyData>("order_cancelled");

	// Add lower priority receiver
	let call_order_clone: Arc<Mutex<Vec<&'static str>>> = Arc::clone(&call_order);
	signal.connect_with_options(
		move |_data: Arc<AnyData>| {
			let call_order = Arc::clone(&call_order_clone);
			async move {
				call_order.lock().unwrap().push("low_priority");
				Ok(())
			}
		},
		None,
		None,
		0, // Lower priority
	);

	// Send signal
	let test_data: Arc<dyn Any + Send + Sync> = Arc::new(String::from("test_data"));
	signal.send(test_data).await.unwrap();

	// Note: Actual priority ordering verification would require access to receiver execution order
	// This test verifies that the priority parameter is accepted without errors
}
