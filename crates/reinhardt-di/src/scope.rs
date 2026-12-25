//! Dependency scopes

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock, Weak};
use tokio::sync::watch;

static NEXT_IN_FLIGHT_ID: AtomicU64 = AtomicU64::new(1);

struct InFlightEntry {
	id: u64,
	rx: watch::Receiver<bool>,
}

/// Defines the lifetime scope of a dependency.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
	/// A new instance is created for each request.
	Request,
	/// A single instance is shared across the entire application lifetime.
	Singleton,
}

struct RequestScopeInner {
	cache: RwLock<HashMap<TypeId, Arc<dyn Any + Send + Sync>>>,
	/// Per-TypeId singleflight coordination for concurrent resolution on the
	/// same active request scope. The synchronous `Mutex` is only held for
	/// quick map operations and is never held across an `.await`.
	in_flight: Mutex<HashMap<TypeId, InFlightEntry>>,
}

impl RequestScopeInner {
	fn new(map: HashMap<TypeId, Arc<dyn Any + Send + Sync>>) -> Self {
		Self {
			cache: RwLock::new(map),
			in_flight: Mutex::new(HashMap::new()),
		}
	}
}

/// RAII guard for an in-flight request-scoped dependency construction.
///
/// Removes the `TypeId` entry from `in_flight` and signals completion via the
/// stateful `watch` channel on drop — whether the leader succeeded (after
/// populating the cache), returned an error, panicked, or was cancelled —
/// preventing cache poisoning and lost wakeups.
pub(crate) struct RequestInFlightGuard {
	inner: Weak<RequestScopeInner>,
	type_id: TypeId,
	id: u64,
	tx: watch::Sender<bool>,
}

impl Drop for RequestInFlightGuard {
	fn drop(&mut self) {
		if let Some(inner) = self.inner.upgrade() {
			let mut in_flight = inner
				.in_flight
				.lock()
				.unwrap_or_else(PoisonError::into_inner);
			if in_flight
				.get(&self.type_id)
				.is_some_and(|existing| existing.id == self.id)
			{
				in_flight.remove(&self.type_id);
			}
		}
		let _ = self.tx.send(true);
	}
}

/// Result of attempting to claim or wait on a request-scoped resolution slot.
pub(crate) enum RequestResolveSlot<T> {
	/// A cached instance was already available.
	Cached(Arc<T>),
	/// Caller owns construction for this `TypeId` and must drop the guard after
	/// caching (or on failure/cancellation).
	Leader(RequestInFlightGuard),
	/// Another task is currently constructing this `TypeId`; await the
	/// `watch` channel signal and re-check the cache.
	Wait(watch::Receiver<bool>),
	/// The owning `RequestScope` has already been dropped (dangling `Weak`).
	Unowned,
}

#[derive(Clone)]
enum RequestScopeStorage {
	/// Owning handle created by `RequestScope::new()` or `deep_clone()`.
	Owned(Arc<RequestScopeInner>),
	/// Non-owning handle used by factory invocations sharing an active request scope.
	///
	/// Using a `Weak` reference prevents a strong reference cycle when a
	/// request-scoped provider retains the factory's `Arc<InjectionContext>`
	/// (either from `AsyncFactory`'s parameter or `get_di_context(Current)`).
	Borrowed(Weak<RequestScopeInner>),
}

impl RequestScopeStorage {
	fn upgrade(&self) -> Option<Arc<RequestScopeInner>> {
		match self {
			Self::Owned(arc) => Some(Arc::clone(arc)),
			Self::Borrowed(weak) => weak.upgrade(),
		}
	}
}

/// Per-request dependency cache that stores resolved instances for the duration of a request.
#[derive(Clone)]
pub struct RequestScope {
	storage: RequestScopeStorage,
}

impl RequestScope {
	/// Creates a new RequestScope with an empty cache.
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_di::RequestScope;
	///
	/// let scope = RequestScope::new();
	/// ```
	pub fn new() -> Self {
		Self {
			storage: RequestScopeStorage::Owned(Arc::new(RequestScopeInner::new(HashMap::new()))),
		}
	}

	/// Creates a non-owning handle referencing the same active cache.
	///
	/// Reads and writes operate on the live cache while the owning
	/// `RequestScope` is alive. Once the owning scope drops, further reads
	/// return `None` and writes are ignored instead of keeping the cache alive
	/// through a reference cycle.
	pub(crate) fn downgrade_handle(&self) -> Self {
		let weak = match &self.storage {
			RequestScopeStorage::Owned(arc) => Arc::downgrade(arc),
			RequestScopeStorage::Borrowed(weak) => Weak::clone(weak),
		};
		Self {
			storage: RequestScopeStorage::Borrowed(weak),
		}
	}

	/// Atomically checks the cache or claims/awaits an in-flight construction
	/// slot for `T` without holding any synchronous lock across `.await`.
	pub(crate) fn begin_or_wait<T: Any + Send + Sync + 'static>(&self) -> RequestResolveSlot<T> {
		let Some(inner) = self.storage.upgrade() else {
			return RequestResolveSlot::Unowned;
		};
		let type_id = TypeId::of::<T>();

		// Hold `in_flight` briefly to check the cache and register either a
		// leader or an owned waiter (eliminating missed wakeups).
		let mut in_flight = inner
			.in_flight
			.lock()
			.unwrap_or_else(PoisonError::into_inner);
		{
			let cache = inner.cache.read().unwrap_or_else(PoisonError::into_inner);
			if let Some(cached) = cache
				.get(&type_id)
				.and_then(|arc| arc.clone().downcast::<T>().ok())
			{
				return RequestResolveSlot::Cached(cached);
			}
		}

		if let Some(existing) = in_flight.get(&type_id) {
			return RequestResolveSlot::Wait(existing.rx.clone());
		}

		let id = NEXT_IN_FLIGHT_ID.fetch_add(1, Ordering::Relaxed);
		let (tx, rx) = watch::channel(false);
		in_flight.insert(type_id, InFlightEntry { id, rx });
		RequestResolveSlot::Leader(RequestInFlightGuard {
			inner: Arc::downgrade(&inner),
			type_id,
			id,
			tx,
		})
	}

	/// Retrieves a value from the request scope cache by type.
	///
	/// Returns `None` if no value of type `T` exists in the cache.
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_di::RequestScope;
	///
	/// let scope = RequestScope::new();
	/// scope.set(42i32);
	///
	/// let value = scope.get::<i32>().unwrap();
	/// assert_eq!(*value, 42);
	/// ```
	pub fn get<T: Any + Send + Sync>(&self) -> Option<Arc<T>> {
		let inner = self.storage.upgrade()?;
		let cache = inner.cache.read().unwrap_or_else(PoisonError::into_inner);
		let type_id = TypeId::of::<T>();
		cache
			.get(&type_id)
			.and_then(|arc| arc.clone().downcast::<T>().ok())
	}
	/// Stores a value in the request scope cache.
	///
	/// The value is stored by its type and can be retrieved later using `get`.
	/// Any displaced previous value is dropped after releasing the write lock
	/// so destructors that inspect the request context cannot deadlock.
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_di::RequestScope;
	///
	/// let scope = RequestScope::new();
	/// scope.set(42i32);
	/// scope.set("hello".to_string());
	///
	/// assert_eq!(*scope.get::<i32>().unwrap(), 42);
	/// assert_eq!(*scope.get::<String>().unwrap(), "hello");
	/// ```
	pub fn set<T: Any + Send + Sync>(&self, value: T) {
		let Some(inner) = self.storage.upgrade() else {
			return;
		};
		let type_id = TypeId::of::<T>();
		let displaced = {
			let mut cache = inner.cache.write().unwrap_or_else(PoisonError::into_inner);
			cache.insert(type_id, Arc::new(value))
		};
		drop(displaced);
	}

	/// Stores a pre-wrapped `Arc<T>` in the request scope cache.
	///
	/// Unlike `set`, this method accepts an already-wrapped Arc value,
	/// avoiding the need to unwrap and re-wrap. This is useful when
	/// the value is produced by a factory that returns `Arc<T>`.
	/// Any displaced previous value is dropped after releasing the write lock
	/// so destructors that inspect the request context cannot deadlock.
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_di::RequestScope;
	/// use std::sync::Arc;
	///
	/// let scope = RequestScope::new();
	/// let value = Arc::new(42i32);
	/// scope.set_arc(value);
	///
	/// assert_eq!(*scope.get::<i32>().unwrap(), 42);
	/// ```
	pub fn set_arc<T: Any + Send + Sync>(&self, value: Arc<T>) {
		let Some(inner) = self.storage.upgrade() else {
			return;
		};
		let type_id = TypeId::of::<T>();
		let displaced = {
			let mut cache = inner.cache.write().unwrap_or_else(PoisonError::into_inner);
			cache.insert(type_id, value)
		};
		drop(displaced);
	}
}

impl RequestScope {
	/// Creates a deep clone of this scope with an independent cache.
	///
	/// The cloned scope contains the same cached entries as the original,
	/// but modifications to either scope will not affect the other.
	pub fn deep_clone(&self) -> Self {
		let cloned_map = match self.storage.upgrade() {
			Some(inner) => {
				let cache = inner.cache.read().unwrap_or_else(PoisonError::into_inner);
				cache.clone()
			}
			None => HashMap::new(),
		};
		Self {
			storage: RequestScopeStorage::Owned(Arc::new(RequestScopeInner::new(cloned_map))),
		}
	}
}

impl Default for RequestScope {
	fn default() -> Self {
		Self::new()
	}
}

/// Application-wide dependency cache that persists across all requests.
pub struct SingletonScope {
	cache: Arc<RwLock<HashMap<TypeId, Arc<dyn Any + Send + Sync>>>>,
}

impl SingletonScope {
	/// Creates a new SingletonScope with an empty cache.
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_di::SingletonScope;
	///
	/// let scope = SingletonScope::new();
	/// ```
	pub fn new() -> Self {
		Self {
			cache: Arc::new(RwLock::new(HashMap::new())),
		}
	}
	/// Retrieves a singleton value from the cache by type.
	///
	/// Returns `None` if no value of type `T` exists in the singleton cache.
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_di::SingletonScope;
	///
	/// let scope = SingletonScope::new();
	/// scope.set(100u64);
	///
	/// let value = scope.get::<u64>().unwrap();
	/// assert_eq!(*value, 100);
	/// ```
	pub fn get<T: Any + Send + Sync>(&self) -> Option<Arc<T>> {
		let cache = self.cache.read().unwrap_or_else(PoisonError::into_inner);
		let type_id = TypeId::of::<T>();
		cache
			.get(&type_id)
			.and_then(|arc| arc.clone().downcast::<T>().ok())
	}
	/// Stores a singleton value in the cache.
	///
	/// The value persists across multiple requests and is shared application-wide.
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_di::SingletonScope;
	///
	/// let scope = SingletonScope::new();
	/// scope.set(42i32);
	///
	/// // Same value retrieved across multiple calls
	/// let val1 = scope.get::<i32>().unwrap();
	/// let val2 = scope.get::<i32>().unwrap();
	/// assert_eq!(*val1, *val2);
	/// ```
	pub fn set<T: Any + Send + Sync>(&self, value: T) {
		let mut cache = self.cache.write().unwrap_or_else(PoisonError::into_inner);
		let type_id = TypeId::of::<T>();
		cache.insert(type_id, Arc::new(value));
	}

	/// Stores a pre-wrapped `Arc<T>` in the singleton scope cache.
	///
	/// Unlike `set`, this method accepts an already-wrapped Arc value,
	/// avoiding the need to unwrap and re-wrap. This is useful when
	/// the value is produced by a factory that returns `Arc<T>`.
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_di::SingletonScope;
	/// use std::sync::Arc;
	///
	/// let scope = SingletonScope::new();
	/// let value = Arc::new(42i32);
	/// scope.set_arc(value);
	///
	/// assert_eq!(*scope.get::<i32>().unwrap(), 42);
	/// ```
	pub fn set_arc<T: Any + Send + Sync>(&self, value: Arc<T>) {
		let mut cache = self.cache.write().unwrap_or_else(PoisonError::into_inner);
		let type_id = TypeId::of::<T>();
		cache.insert(type_id, value);
	}

	/// Inserts a pre-erased `Arc<dyn Any + Send + Sync>` keyed by an explicit
	/// `TypeId`.
	///
	/// This is the type-erased counterpart of [`set_arc`](Self::set_arc) and
	/// is intended for callers (such as the `Middleware::di_registrations`
	/// bridge in `reinhardt-urls`) that have already type-erased the value to
	/// avoid a circular crate dependency on `reinhardt-di`.
	pub fn set_arc_any(&self, type_id: TypeId, value: Arc<dyn Any + Send + Sync>) {
		let mut cache = self.cache.write().unwrap_or_else(PoisonError::into_inner);
		cache.insert(type_id, value);
	}
}

impl Default for SingletonScope {
	fn default() -> Self {
		Self::new()
	}
}
