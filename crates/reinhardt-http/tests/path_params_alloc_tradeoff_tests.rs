//! Allocation-counting regression tests for `PathParams` documenting both
//! the clone-path savings (inline `<= 38B` and `Arc<str>` sharing `>= 39B`)
//! and the consuming no-clone trade-off (`PathParams::into_vec()` / `IntoIterator`
//! allocating a `String` copy for `>= 39B` `Arc<str>` values).

use reinhardt_http::PathParams;
use rstest::rstest;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

struct CountingAlloc;

static COUNT_ACTIVE: AtomicBool = AtomicBool::new(false);
static ALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);
static ALLOC_BYTES: AtomicUsize = AtomicUsize::new(0);

thread_local! {
	static COUNT_THIS_THREAD: Cell<bool> = const { Cell::new(false) };
}

unsafe impl GlobalAlloc for CountingAlloc {
	unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
		if COUNT_ACTIVE.load(Ordering::Relaxed)
			&& COUNT_THIS_THREAD.try_with(Cell::get).unwrap_or(false)
		{
			ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
			ALLOC_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
		}
		unsafe { System.alloc(layout) }
	}

	unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
		unsafe { System.dealloc(ptr, layout) }
	}
}

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

static ALLOC_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn measure_allocs<T>(f: impl FnOnce() -> T) -> (T, usize, usize) {
	struct Guard;
	impl Drop for Guard {
		fn drop(&mut self) {
			COUNT_THIS_THREAD.with(|c| c.set(false));
			COUNT_ACTIVE.store(false, Ordering::SeqCst);
		}
	}
	let _lock = ALLOC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
	ALLOC_COUNT.store(0, Ordering::SeqCst);
	ALLOC_BYTES.store(0, Ordering::SeqCst);
	COUNT_THIS_THREAD.with(|c| c.set(true));
	COUNT_ACTIVE.store(true, Ordering::SeqCst);
	let _guard = Guard;
	let out = f();
	let count = ALLOC_COUNT.load(Ordering::SeqCst);
	let bytes = ALLOC_BYTES.load(Ordering::SeqCst);
	(out, count, bytes)
}

#[rstest]
fn clone_of_short_inline_and_long_shared_params_avoids_value_reallocations() {
	// Arrange — 36-byte UUID (inline) + 52-byte UTF-8 slug (Arc<str> shared).
	let names: Arc<[String]> = Arc::from([String::from("uuid"), String::from("slug")]);
	let uuid = "550e8400-e29b-41d4-a716-446655440000";
	let long_utf8 = format!("tenant-{}", "あ".repeat(15));
	assert_eq!(uuid.len(), 36);
	assert_eq!(long_utf8.len(), 52);

	let params = PathParams::from_shared_names(Arc::clone(&names), [uuid, long_utf8.as_str()]);

	// Act — clone `PathParams` twice (modeling `clone_for_di` + `fork_for_request`).
	// Only the outer `SmallVec<[PathParamEntry; 4]>` is inline for <= 4 params,
	// so cloning 2 params performs 0 heap allocations (inline value copy +
	// `Arc::clone` refcount bump).
	let ((c1, c2), allocs, bytes) = measure_allocs(|| (params.clone(), params.clone()));

	// Assert
	assert_eq!(
		allocs, 0,
		"cloning <=4 params (inline + Arc<str>) must perform 0 heap allocations, got {allocs} ({bytes} B)"
	);
	assert_eq!(c1.get("uuid"), Some(uuid));
	assert_eq!(c2.get("slug"), Some(long_utf8.as_str()));
}

#[rstest]
#[case(1)]
#[case(4)]
fn consuming_no_clone_long_utf8_params_documents_expected_string_copy_tradeoff(
	#[case] param_count: usize,
) {
	// Arrange — build `param_count` distinct >=39-byte UTF-8 values with shared names.
	let names: Arc<[String]> = (0..param_count)
		.map(|i| format!("param_{i}"))
		.collect::<Vec<_>>()
		.into();
	let values: Vec<String> = (0..param_count)
		.map(|i| format!("segment-{i}-{}", "あ".repeat(13)))
		.collect();
	for v in &values {
		assert!(v.len() >= 39, "test value must spill into Arc<str>");
	}

	// Act — measure construction + immediate consuming `into_vec()` (no clone).
	// Expected allocations:
	// - construction: `param_count` allocations for `Arc<str>` values (entries fit inline <= 4)
	// - `into_vec()`: 1 `Vec` buffer + `param_count` key `String` clones + `param_count`
	//   value `String` copies from `Arc<str>::to_owned()` (the documented Item 6 trade-off
	//   vs `SmallVec<[u8; 32]>::into_vec()` transferring its heap buffer without realloc).
	let (params, construct_allocs, construct_bytes) = measure_allocs(|| {
		PathParams::from_shared_names(Arc::clone(&names), values.iter().map(String::as_str))
	});
	let (vec, consume_allocs, consume_bytes) = measure_allocs(|| params.into_vec());

	// Assert
	assert_eq!(vec.len(), param_count);
	for (i, (k, v)) in vec.iter().enumerate() {
		assert_eq!(k, &names[i]);
		assert_eq!(v, &values[i]);
	}
	assert_eq!(
		construct_allocs, param_count,
		"construction should allocate exactly one Arc<str> per >=39B value (got {construct_allocs}, {construct_bytes} B)"
	);
	assert_eq!(
		consume_allocs,
		1 + 2 * param_count,
		"consuming into_vec() allocates 1 Vec + param_count keys + param_count Arc<str>->String copies (got {consume_allocs}, {consume_bytes} B)"
	);
}
