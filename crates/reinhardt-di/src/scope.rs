//! Dependency scopes

use std::any::{Any, TypeId};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock, Weak};
use tokio::sync::watch;

static NEXT_SCOPE_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_IN_FLIGHT_ID: AtomicU64 = AtomicU64::new(1);

tokio::task_local! {
	/// Per-poll stack of `(entry_id, scope_id, type_id, type_name)` request-scoped
	/// constructions actively being polled on the running Tokio task.
	///
	/// Entries are pushed only for the synchronous duration of each `Future::poll`
	/// frame and removed by `entry_id` before `poll` yields, preventing
	/// concurrently polled sibling futures (e.g. `tokio::join!`) on the same task
	/// from inheriting each other's leader identity.
	static ACTIVE_REQUEST_LEADERS: RefCell<Vec<(u64, u64, TypeId, &'static str)>>;
}

struct ActiveLeaderPollGuard {
	entry_id: u64,
}

impl Drop for ActiveLeaderPollGuard {
	fn drop(&mut self) {
		let _ = ACTIVE_REQUEST_LEADERS.try_with(|stack| {
			let mut stack = stack.borrow_mut();
			if let Some(pos) = stack
				.iter()
				.rposition(|(eid, _, _, _)| *eid == self.entry_id)
			{
				stack.remove(pos);
			}
		});
	}
}

/// Runs `fut` while recording `(scope_id, type_id, type_name)` as the active
/// request-scoped leader strictly during each `poll` of `fut`, so cross-task
/// wait cycles are detected deterministically without misattributing sibling
/// futures polled via `tokio::join!` / `select!`.
pub(crate) async fn with_request_leader_scope<F>(
	scope_id: u64,
	type_id: TypeId,
	type_name: &'static str,
	fut: F,
) -> F::Output
where
	F: Future,
{
	let entry_id = NEXT_IN_FLIGHT_ID.fetch_add(1, Ordering::Relaxed);
	let mut fut = std::pin::pin!(fut);
	let poll_scoped = std::future::poll_fn(|cx| {
		ACTIVE_REQUEST_LEADERS.with(|stack| {
			stack
				.borrow_mut()
				.push((entry_id, scope_id, type_id, type_name));
		});
		let _guard = ActiveLeaderPollGuard { entry_id };
		fut.as_mut().poll(cx)
	});
	if ACTIVE_REQUEST_LEADERS.try_with(|_| ()).is_ok() {
		poll_scoped.await
	} else {
		ACTIVE_REQUEST_LEADERS
			.scope(RefCell::new(Vec::new()), poll_scoped)
			.await
	}
}

fn current_task_leader_for_scope(scope_id: u64) -> Option<(TypeId, &'static str)> {
	ACTIVE_REQUEST_LEADERS
		.try_with(|stack| {
			stack
				.borrow()
				.iter()
				.rev()
				.find(|(_, sid, _, _)| *sid == scope_id)
				.map(|(_, _, tid, name)| (*tid, *name))
		})
		.ok()
		.flatten()
}

struct InFlightEntry {
	id: u64,
	rx: watch::Receiver<bool>,
}

#[derive(Default)]
struct InFlightGraph {
	slots: HashMap<TypeId, InFlightEntry>,
	/// Refcounted `(dependent_type, awaited_or_nested_type)` edges active inside
	/// this `RequestScope`.
	edges: HashMap<(TypeId, TypeId), usize>,
	type_names: HashMap<TypeId, &'static str>,
}

impl InFlightGraph {
	fn add_edge(&mut self, from: TypeId, to: TypeId) {
		*self.edges.entry((from, to)).or_insert(0) += 1;
	}

	fn remove_edge(&mut self, from: TypeId, to: TypeId) {
		if let Some(count) = self.edges.get_mut(&(from, to)) {
			if *count <= 1 {
				self.edges.remove(&(from, to));
			} else {
				*count -= 1;
			}
		}
	}

	/// Returns the formatted cycle `caller -> start -> ... -> caller` if `start`
	/// can already reach `caller` through active dependency/wait edges.
	fn detect_cycle_if_added(&self, caller: TypeId, start: TypeId) -> Option<String> {
		let name_of = |tid: TypeId| self.type_names.get(&tid).copied().unwrap_or("<unknown>");
		if caller == start {
			let n = name_of(caller);
			return Some(format!("{n} -> {n}"));
		}
		let mut visited = HashSet::new();
		let mut parent: HashMap<TypeId, TypeId> = HashMap::new();
		let mut queue = VecDeque::new();
		visited.insert(start);
		queue.push_back(start);

		let mut found = false;
		while let Some(curr) = queue.pop_front() {
			for (&(u, v), &count) in &self.edges {
				if count == 0 || u != curr {
					continue;
				}
				if v == caller {
					parent.insert(v, curr);
					found = true;
					break;
				}
				if visited.insert(v) {
					parent.insert(v, curr);
					queue.push_back(v);
				}
			}
			if found {
				break;
			}
		}
		if !found {
			return None;
		}

		// Reconstruct `start -> ... -> caller`, then prepend `caller`.
		let mut rev_chain = vec![caller];
		let mut cursor = caller;
		while cursor != start {
			cursor = *parent.get(&cursor)?;
			rev_chain.push(cursor);
		}
		rev_chain.push(caller);
		rev_chain.reverse();
		let names: Vec<&str> = rev_chain.into_iter().map(name_of).collect();
		Some(names.join(" -> "))
	}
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
	id: u64,
	cache: RwLock<HashMap<TypeId, Arc<dyn Any + Send + Sync>>>,
	/// Per-TypeId singleflight coordination and wait-for graph for concurrent
	/// resolution on the same active request scope. The synchronous `Mutex` is
	/// only held for quick map operations and is never held across an `.await`.
	in_flight: Mutex<InFlightGraph>,
}

impl RequestScopeInner {
	fn new(map: HashMap<TypeId, Arc<dyn Any + Send + Sync>>) -> Self {
		Self {
			id: NEXT_SCOPE_ID.fetch_add(1, Ordering::Relaxed),
			cache: RwLock::new(map),
			in_flight: Mutex::new(InFlightGraph::default()),
		}
	}
}

/// RAII guard removing a recorded `(from, to)` dependency/wait edge on drop
/// (including error, panic, or task cancellation).
pub(crate) struct RequestWaitEdgeGuard {
	inner: Weak<RequestScopeInner>,
	from: TypeId,
	to: TypeId,
}

impl Drop for RequestWaitEdgeGuard {
	fn drop(&mut self) {
		if let Some(inner) = self.inner.upgrade() {
			let mut graph = inner
				.in_flight
				.lock()
				.unwrap_or_else(PoisonError::into_inner);
			graph.remove_edge(self.from, self.to);
		}
	}
}

/// RAII guard for an in-flight request-scoped dependency construction.
///
/// Removes the `TypeId` entry from `in_flight`, cleans up any incoming leader
/// edge, and signals completion via the stateful `watch` channel on drop —
/// whether the leader succeeded (after populating the cache), returned an error,
/// panicked, or was cancelled — preventing cache poisoning and lost wakeups.
pub(crate) struct RequestInFlightGuard {
	inner: Weak<RequestScopeInner>,
	type_id: TypeId,
	id: u64,
	tx: watch::Sender<bool>,
	_edge_guard: Option<RequestWaitEdgeGuard>,
}

impl Drop for RequestInFlightGuard {
	fn drop(&mut self) {
		if let Some(inner) = self.inner.upgrade() {
			let mut graph = inner
				.in_flight
				.lock()
				.unwrap_or_else(PoisonError::into_inner);
			if graph
				.slots
				.get(&self.type_id)
				.is_some_and(|existing| existing.id == self.id)
			{
				graph.slots.remove(&self.type_id);
			}
		}
		let _ = self.tx.send(true);
	}
}

/// Result of attempting to claim or wait on a request-scoped resolution slot.
pub(crate) enum RequestResolveSlot<T> {
	/// A cached instance was already available.
	Cached(Arc<T>),
	/// Caller owns construction for this `TypeId` and must run construction
	/// inside [`with_request_leader_scope`] and drop `guard` after caching.
	Leader {
		scope_id: u64,
		type_id: TypeId,
		type_name: &'static str,
		guard: RequestInFlightGuard,
	},
	/// Another task is currently constructing this `TypeId`; await `rx` while
	/// holding `_edge_guard` and re-check the cache.
	Wait {
		rx: watch::Receiver<bool>,
		_edge_guard: Option<RequestWaitEdgeGuard>,
	},
	/// Waiting on or constructing this `TypeId` would form a wait cycle across
	/// active request-scoped resolutions in this `RequestScope`.
	Cycle(String),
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

	/// Atomically checks the cache, detects cross-task wait cycles, or
	/// claims/awaits an in-flight construction slot for `T` without holding any
	/// synchronous lock across `.await`.
	pub(crate) fn begin_or_wait<T: Any + Send + Sync + 'static>(&self) -> RequestResolveSlot<T> {
		let Some(inner) = self.storage.upgrade() else {
			return RequestResolveSlot::Unowned;
		};
		let type_id = TypeId::of::<T>();
		let type_name = std::any::type_name::<T>();
		let caller_leader = current_task_leader_for_scope(inner.id);

		// Hold `in_flight` briefly to check the cache, verify acyclicity of the
		// request wait-for graph, and register either a leader or an owned waiter.
		let mut graph = inner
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

		graph.type_names.insert(type_id, type_name);
		if let Some((caller_id, caller_name)) = caller_leader {
			graph.type_names.insert(caller_id, caller_name);
			if let Some(cycle_path) = graph.detect_cycle_if_added(caller_id, type_id) {
				return RequestResolveSlot::Cycle(cycle_path);
			}
		}

		let make_edge_guard = |graph: &mut InFlightGraph| {
			caller_leader.map(|(caller_id, _)| {
				graph.add_edge(caller_id, type_id);
				RequestWaitEdgeGuard {
					inner: Arc::downgrade(&inner),
					from: caller_id,
					to: type_id,
				}
			})
		};

		if let Some(existing) = graph.slots.get(&type_id) {
			let rx = existing.rx.clone();
			let edge_guard = make_edge_guard(&mut graph);
			return RequestResolveSlot::Wait {
				rx,
				_edge_guard: edge_guard,
			};
		}

		let id = NEXT_IN_FLIGHT_ID.fetch_add(1, Ordering::Relaxed);
		let (tx, rx) = watch::channel(false);
		graph.slots.insert(type_id, InFlightEntry { id, rx });
		let edge_guard = make_edge_guard(&mut graph);
		RequestResolveSlot::Leader {
			scope_id: inner.id,
			type_id,
			type_name,
			guard: RequestInFlightGuard {
				inner: Arc::downgrade(&inner),
				type_id,
				id,
				tx,
				_edge_guard: edge_guard,
			},
		}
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
	/// Any displaced previous value is dropped after releasing the write lock so
	/// destructors that inspect the singleton scope cannot deadlock.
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
		let type_id = TypeId::of::<T>();
		let displaced = {
			let mut cache = self.cache.write().unwrap_or_else(PoisonError::into_inner);
			cache.insert(type_id, Arc::new(value))
		};
		drop(displaced);
	}

	/// Stores a pre-wrapped `Arc<T>` in the singleton scope cache.
	///
	/// Unlike `set`, this method accepts an already-wrapped Arc value,
	/// avoiding the need to unwrap and re-wrap. This is useful when
	/// the value is produced by a factory that returns `Arc<T>`.
	/// Any displaced previous value is dropped after releasing the write lock so
	/// destructors that inspect the singleton scope cannot deadlock.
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
		let type_id = TypeId::of::<T>();
		let displaced = {
			let mut cache = self.cache.write().unwrap_or_else(PoisonError::into_inner);
			cache.insert(type_id, value)
		};
		drop(displaced);
	}

	/// Inserts a pre-erased `Arc<dyn Any + Send + Sync>` keyed by an explicit
	/// `TypeId`.
	///
	/// This is the type-erased counterpart of [`set_arc`](Self::set_arc) and
	/// is intended for callers (such as the `Middleware::di_registrations`
	/// bridge in `reinhardt-urls`) that have already type-erased the value to
	/// avoid a circular crate dependency on `reinhardt-di`.
	/// Any displaced previous value is dropped after releasing the write lock so
	/// destructors that inspect the singleton scope cannot deadlock.
	pub fn set_arc_any(&self, type_id: TypeId, value: Arc<dyn Any + Send + Sync>) {
		let displaced = {
			let mut cache = self.cache.write().unwrap_or_else(PoisonError::into_inner);
			cache.insert(type_id, value)
		};
		drop(displaced);
	}
}

impl Default for SingletonScope {
	fn default() -> Self {
		Self::new()
	}
}
