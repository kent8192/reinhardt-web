//! Regression tests for Issue #7050 item 3: DI request-scope cache sharing
//! across factories within a single request vs detached `InjectionContext::clone`,
//! cycle-free drop semantics, `set_request()` sibling visibility, and symmetric
//! `RESOLVE_CTX` behavior across `AsyncFactory` and `InjectableFactory`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Weak};

use reinhardt_di::registry::{DependencyRegistry, DependencyScope, InjectableFactory};
use reinhardt_di::resolve_context::{ContextLevel, get_di_context, try_get_di_context};
use reinhardt_di::{
	DiError, DiResult, Injectable, InjectionContext, OverrideRegistry, SingletonScope,
};
use rstest::rstest;

/// Runs a synchronous operation on its own thread so that a lock re-entry
/// deadlock fails the test instead of hanging the runtime. A Tokio timeout
/// cannot interrupt a blocked poll.
fn assert_completes_without_deadlock(operation: impl FnOnce() + Send + 'static) {
	let (done_tx, done_rx) = std::sync::mpsc::channel();
	std::thread::spawn(move || {
		operation();
		let _ = done_tx.send(());
	});
	done_rx
		.recv_timeout(std::time::Duration::from_secs(5))
		.expect("displaced values must be dropped after releasing the write lock");
}

#[derive(Debug)]
struct SharedLeaf {
	id: usize,
}

#[derive(Debug)]
struct ProviderA {
	leaf: Arc<SharedLeaf>,
}

#[derive(Debug)]
struct ProviderB {
	leaf: Arc<SharedLeaf>,
}

#[derive(Debug)]
struct TransientLeaf {
	id: usize,
}

#[derive(Debug)]
struct TransientConsumerA {
	leaf: Arc<TransientLeaf>,
}

#[derive(Debug)]
struct TransientConsumerB {
	leaf: Arc<TransientLeaf>,
}

#[derive(Debug)]
struct InjectableLeaf {
	id: usize,
}

#[derive(Debug)]
struct InjectableProviderA {
	leaf: Arc<InjectableLeaf>,
}

#[async_trait::async_trait]
impl Injectable for InjectableProviderA {
	async fn inject(_ctx: &InjectionContext) -> DiResult<Self> {
		// Resolve through task-local RESOLVE_CTX.current (get_di_context)
		let current = get_di_context(ContextLevel::Current);
		let leaf = current.resolve::<InjectableLeaf>().await?;
		Ok(Self { leaf })
	}
}

#[derive(Debug)]
struct InjectableProviderB {
	leaf: Arc<InjectableLeaf>,
}

#[async_trait::async_trait]
impl Injectable for InjectableProviderB {
	async fn inject(ctx: &InjectionContext) -> DiResult<Self> {
		let leaf = ctx.resolve::<InjectableLeaf>().await?;
		Ok(Self { leaf })
	}
}

struct DropTracker {
	drops: Arc<AtomicUsize>,
}

impl Drop for DropTracker {
	fn drop(&mut self) {
		self.drops.fetch_add(1, Ordering::SeqCst);
	}
}

struct CtxRetainingProvider {
	_ctx: Arc<InjectionContext>,
	_tracker: DropTracker,
}

struct SiblingCachedValue {
	_tracker: DropTracker,
}

struct CtxRetainingInjectable {
	_ctx: Arc<InjectionContext>,
	_tracker: DropTracker,
}

#[async_trait::async_trait]
impl Injectable for CtxRetainingInjectable {
	async fn inject(_ctx: &InjectionContext) -> DiResult<Self> {
		let current = get_di_context(ContextLevel::Current);
		let counter = current
			.get_singleton::<AtomicUsize>()
			.expect("drop counter registered in singleton scope");
		Ok(Self {
			_ctx: current,
			_tracker: DropTracker { drops: counter },
		})
	}
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ManualTag(&'static str);

#[derive(Debug)]
struct WriterProvider;

#[derive(Debug)]
struct ReaderProvider {
	observed: Option<ManualTag>,
}

#[rstest]
#[tokio::test]
async fn async_factory_providers_share_request_scoped_dependency_within_one_request() {
	// Arrange
	let leaf_constructions = Arc::new(AtomicUsize::new(0));
	let registry = Arc::new(DependencyRegistry::new());

	let counter = Arc::clone(&leaf_constructions);
	registry.register_async::<SharedLeaf, _, _>(DependencyScope::Request, move |_ctx| {
		let counter = Arc::clone(&counter);
		async move {
			let id = counter.fetch_add(1, Ordering::SeqCst) + 1;
			Ok(SharedLeaf { id })
		}
	});
	registry.register_async::<ProviderA, _, _>(DependencyScope::Request, |ctx| async move {
		let leaf = ctx.resolve::<SharedLeaf>().await?;
		Ok(ProviderA { leaf })
	});
	registry.register_async::<ProviderB, _, _>(DependencyScope::Request, |ctx| async move {
		let leaf = ctx.resolve::<SharedLeaf>().await?;
		Ok(ProviderB { leaf })
	});

	let singleton = Arc::new(SingletonScope::new());
	let root = InjectionContext::builder(singleton)
		.with_registry(registry)
		.build();

	// Act — Request 1: A -> C, then B -> C
	let req1 = root.fork();
	let a1 = req1.resolve::<ProviderA>().await.unwrap();
	let b1 = req1.resolve::<ProviderB>().await.unwrap();

	// Act — Request 2: fresh request fork must construct a fresh C
	let req2 = root.fork();
	let a2 = req2.resolve::<ProviderA>().await.unwrap();
	let b2 = req2.resolve::<ProviderB>().await.unwrap();

	// Assert — within request 1: constructed once, identical Arc identity
	assert_eq!(a1.leaf.id, 1);
	assert_eq!(b1.leaf.id, 1);
	assert!(Arc::ptr_eq(&a1.leaf, &b1.leaf));

	// Assert — across requests: fresh instance in request 2, shared within request 2
	assert_eq!(a2.leaf.id, 2);
	assert_eq!(b2.leaf.id, 2);
	assert!(Arc::ptr_eq(&a2.leaf, &b2.leaf));
	assert!(!Arc::ptr_eq(&a1.leaf, &a2.leaf));
	assert_eq!(leaf_constructions.load(Ordering::SeqCst), 2);
}

#[rstest]
#[tokio::test]
async fn injectable_factory_get_di_context_shares_request_scope_with_sibling_providers() {
	// Arrange
	let leaf_constructions = Arc::new(AtomicUsize::new(0));
	let registry = Arc::new(DependencyRegistry::new());

	let counter = Arc::clone(&leaf_constructions);
	registry.register_async::<InjectableLeaf, _, _>(DependencyScope::Request, move |_ctx| {
		let counter = Arc::clone(&counter);
		async move {
			let id = counter.fetch_add(1, Ordering::SeqCst) + 1;
			Ok(InjectableLeaf { id })
		}
	});
	registry.register::<InjectableProviderA>(
		DependencyScope::Request,
		InjectableFactory::<InjectableProviderA>::new(),
	);
	registry.register::<InjectableProviderB>(
		DependencyScope::Request,
		InjectableFactory::<InjectableProviderB>::new(),
	);

	let singleton = Arc::new(SingletonScope::new());
	let root = InjectionContext::builder(singleton)
		.with_registry(registry)
		.build();

	// Act — A resolves InjectableLeaf via get_di_context(Current); B resolves via ctx
	let req1 = root.fork();
	let a1 = req1.resolve::<InjectableProviderA>().await.unwrap();
	let b1 = req1.resolve::<InjectableProviderB>().await.unwrap();

	// Assert
	assert_eq!(a1.leaf.id, 1);
	assert_eq!(b1.leaf.id, 1);
	assert!(Arc::ptr_eq(&a1.leaf, &b1.leaf));
	assert_eq!(leaf_constructions.load(Ordering::SeqCst), 1);
}

#[rstest]
#[tokio::test]
async fn transient_dependencies_are_never_shared_across_providers() {
	// Arrange
	let constructions = Arc::new(AtomicUsize::new(0));
	let registry = Arc::new(DependencyRegistry::new());

	let counter = Arc::clone(&constructions);
	registry.register_async::<TransientLeaf, _, _>(DependencyScope::Transient, move |_ctx| {
		let counter = Arc::clone(&counter);
		async move {
			let id = counter.fetch_add(1, Ordering::SeqCst) + 1;
			Ok(TransientLeaf { id })
		}
	});
	registry.register_async::<TransientConsumerA, _, _>(
		DependencyScope::Request,
		|ctx| async move {
			let leaf = ctx.resolve::<TransientLeaf>().await?;
			Ok(TransientConsumerA { leaf })
		},
	);
	registry.register_async::<TransientConsumerB, _, _>(
		DependencyScope::Request,
		|ctx| async move {
			let leaf = ctx.resolve::<TransientLeaf>().await?;
			Ok(TransientConsumerB { leaf })
		},
	);

	let singleton = Arc::new(SingletonScope::new());
	let req = InjectionContext::builder(singleton)
		.with_registry(registry)
		.build();

	// Act
	let a = req.resolve::<TransientConsumerA>().await.unwrap();
	let b = req.resolve::<TransientConsumerB>().await.unwrap();

	// Assert
	assert_eq!(a.leaf.id, 1);
	assert_eq!(b.leaf.id, 2);
	assert!(!Arc::ptr_eq(&a.leaf, &b.leaf));
	assert_eq!(constructions.load(Ordering::SeqCst), 2);
}

#[rstest]
#[tokio::test]
async fn uncached_depends_resolution_bypasses_cache_without_overwriting_cached_entry() {
	// Arrange
	let constructions = Arc::new(AtomicUsize::new(0));
	let registry = Arc::new(DependencyRegistry::new());

	let counter = Arc::clone(&constructions);
	registry.register_async::<reinhardt_di::KeyedFactoryOutput<reinhardt_di::SelfKey<SharedLeaf>, SharedLeaf>, _, _>(
		DependencyScope::Request,
		move |_ctx| {
			let counter = Arc::clone(&counter);
			async move {
				let id = counter.fetch_add(1, Ordering::SeqCst) + 1;
				Ok(reinhardt_di::KeyedFactoryOutput::new(SharedLeaf { id }))
			}
		},
	);

	let singleton = Arc::new(SingletonScope::new());
	let req = InjectionContext::builder(singleton)
		.with_registry(registry)
		.build();

	// Act
	let cached_first = reinhardt_di::Depends::<SharedLeaf>::builder()
		.resolve(&req)
		.await
		.unwrap();
	let uncached = reinhardt_di::Depends::<SharedLeaf>::builder_no_cache()
		.resolve(&req)
		.await
		.unwrap();
	let cached_second = reinhardt_di::Depends::<SharedLeaf>::builder()
		.resolve(&req)
		.await
		.unwrap();

	// Assert
	assert_eq!(cached_first.id, 1);
	assert_eq!(uncached.id, 2);
	assert_eq!(cached_second.id, 1);
	assert!(Arc::ptr_eq(cached_first.as_arc(), cached_second.as_arc()));
	assert!(!Arc::ptr_eq(cached_first.as_arc(), uncached.as_arc()));
	assert_eq!(constructions.load(Ordering::SeqCst), 2);
}

#[rstest]
fn public_clone_preserves_detached_request_scope_semantics() {
	// Arrange
	let singleton = Arc::new(SingletonScope::new());
	let original = InjectionContext::builder(singleton).build();
	original.set_request(10u32);

	// Act
	let cloned = original.clone();
	cloned.set_request(20i64);
	original.set_request(30u64);

	// Assert — existing entry copied, subsequent insertions stay isolated
	assert_eq!(cloned.get_request::<u32>().as_deref(), Some(&10u32));
	assert_eq!(cloned.get_request::<i64>().as_deref(), Some(&20i64));
	assert!(original.get_request::<i64>().is_none());
	assert_eq!(original.get_request::<u64>().as_deref(), Some(&30u64));
	assert!(cloned.get_request::<u64>().is_none());
}

#[rstest]
#[tokio::test]
async fn request_scoped_provider_retaining_async_factory_ctx_does_not_leak_on_request_drop() {
	// Arrange
	let provider_drops = Arc::new(AtomicUsize::new(0));
	let sibling_drops = Arc::new(AtomicUsize::new(0));
	let registry = Arc::new(DependencyRegistry::new());

	let p_drops = Arc::clone(&provider_drops);
	registry.register_async::<CtxRetainingProvider, _, _>(DependencyScope::Request, move |ctx| {
		let p_drops = Arc::clone(&p_drops);
		async move {
			// Retain the factory's Arc<InjectionContext> inside the cached request-scoped value.
			Ok(CtxRetainingProvider {
				_ctx: ctx,
				_tracker: DropTracker { drops: p_drops },
			})
		}
	});
	let s_drops = Arc::clone(&sibling_drops);
	registry.register_async::<SiblingCachedValue, _, _>(DependencyScope::Request, move |_ctx| {
		let s_drops = Arc::clone(&s_drops);
		async move {
			Ok(SiblingCachedValue {
				_tracker: DropTracker { drops: s_drops },
			})
		}
	});

	let singleton = Arc::new(SingletonScope::new());
	let root = InjectionContext::builder(singleton)
		.with_registry(registry)
		.build();

	// Act
	let weak_provider: Weak<CtxRetainingProvider>;
	let weak_sibling: Weak<SiblingCachedValue>;
	{
		let req = root.fork();
		let p = req.resolve::<CtxRetainingProvider>().await.unwrap();
		let s = req.resolve::<SiblingCachedValue>().await.unwrap();
		weak_provider = Arc::downgrade(&p);
		weak_sibling = Arc::downgrade(&s);
		assert!(weak_provider.upgrade().is_some());
		assert!(weak_sibling.upgrade().is_some());
	}

	// Assert — non-owning RequestScope handle prevents strong-reference cycles
	assert!(weak_provider.upgrade().is_none());
	assert!(weak_sibling.upgrade().is_none());
	assert_eq!(provider_drops.load(Ordering::SeqCst), 1);
	assert_eq!(sibling_drops.load(Ordering::SeqCst), 1);
}

#[rstest]
#[tokio::test]
async fn request_scoped_provider_retaining_get_di_context_current_does_not_leak_on_request_drop() {
	// Arrange
	let drops = Arc::new(AtomicUsize::new(0));
	let singleton = Arc::new(SingletonScope::new());
	singleton.set_arc(Arc::clone(&drops));

	let registry = Arc::new(DependencyRegistry::new());
	registry.register::<CtxRetainingInjectable>(
		DependencyScope::Request,
		InjectableFactory::<CtxRetainingInjectable>::new(),
	);

	let root = InjectionContext::builder(singleton)
		.with_registry(registry)
		.build();

	// Act
	let weak: Weak<CtxRetainingInjectable>;
	{
		let req = root.fork();
		let inst = req.resolve::<CtxRetainingInjectable>().await.unwrap();
		weak = Arc::downgrade(&inst);
		assert!(weak.upgrade().is_some());
	}

	// Assert
	assert!(weak.upgrade().is_none());
	assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[rstest]
#[tokio::test]
async fn factory_set_request_is_visible_to_sibling_provider_and_isolated_across_requests() {
	// Arrange
	let registry = Arc::new(DependencyRegistry::new());
	registry.register_async::<WriterProvider, _, _>(DependencyScope::Request, |ctx| async move {
		ctx.set_request(ManualTag("written-by-sibling"));
		Ok(WriterProvider)
	});
	registry.register_async::<ReaderProvider, _, _>(DependencyScope::Request, |ctx| async move {
		let observed = ctx.get_request::<ManualTag>().map(|arc| (*arc).clone());
		Ok(ReaderProvider { observed })
	});

	let singleton = Arc::new(SingletonScope::new());
	let root = InjectionContext::builder(singleton)
		.with_registry(registry)
		.build();

	// Act — Request 1: Writer sets ManualTag, sibling Reader observes it
	let req1 = root.fork();
	let _w = req1.resolve::<WriterProvider>().await.unwrap();
	let r1 = req1.resolve::<ReaderProvider>().await.unwrap();

	// Act — Request 2: Reader alone must not observe Request 1's tag
	let req2 = root.fork();
	let r2 = req2.resolve::<ReaderProvider>().await.unwrap();

	// Assert
	assert_eq!(r1.observed, Some(ManualTag("written-by-sibling")));
	assert_eq!(r2.observed, None);
}

#[rstest]
#[tokio::test]
async fn async_factory_sets_and_restores_resolve_ctx_symmetrically_including_on_error() {
	// Arrange
	struct FailingChild;
	struct NestedParent {
		saw_current_before: bool,
		saw_same_root_in_child: bool,
		saw_current_after_error: bool,
	}

	let registry = Arc::new(DependencyRegistry::new());
	registry.register_async::<FailingChild, _, _>(DependencyScope::Transient, |_ctx| async move {
		// Inside nested AsyncFactory, RESOLVE_CTX must be active
		assert!(try_get_di_context(ContextLevel::Current).is_some());
		Err(DiError::Internal {
			message: "intentional failure".to_string(),
		})
	});
	registry.register_async::<SharedLeaf, _, _>(DependencyScope::Request, |_ctx| async move {
		Ok(SharedLeaf { id: 77 })
	});
	registry.register_async::<NestedParent, _, _>(DependencyScope::Request, |ctx| async move {
		let before_cur = get_di_context(ContextLevel::Current);
		let before_root = get_di_context(ContextLevel::Root);

		// Child resolution via `get_di_context(Current)` must share the same live request scope
		let leaf = before_cur.resolve::<SharedLeaf>().await?;
		assert_eq!(leaf.id, 77);
		assert_eq!(ctx.get_request::<SharedLeaf>().map(|l| l.id), Some(77));

		// Failing nested factory must restore outer RESOLVE_CTX cleanly
		let err = ctx.resolve::<FailingChild>().await;
		assert!(err.is_err());

		let after_cur = get_di_context(ContextLevel::Current);
		let after_root = get_di_context(ContextLevel::Root);
		Ok(NestedParent {
			saw_current_before: Arc::ptr_eq(&before_cur, &after_cur),
			saw_same_root_in_child: Arc::ptr_eq(&before_root, &after_root),
			saw_current_after_error: try_get_di_context(ContextLevel::Current).is_some(),
		})
	});

	let singleton = Arc::new(SingletonScope::new());
	let root = InjectionContext::builder(singleton)
		.with_registry(registry)
		.build();

	// Act
	assert!(try_get_di_context(ContextLevel::Current).is_none());
	let req = root.fork();
	let parent = req.resolve::<NestedParent>().await.unwrap();

	// Assert — restored to None outside factory
	assert!(parent.saw_current_before);
	assert!(parent.saw_same_root_in_child);
	assert!(parent.saw_current_after_error);
	assert!(try_get_di_context(ContextLevel::Current).is_none());
}

#[cfg(feature = "params")]
#[rstest]
#[tokio::test]
async fn fork_for_request_http_route_shares_request_scope_and_drops_request_cleanly() {
	// Arrange
	let req_ext_drops = Arc::new(AtomicUsize::new(0));
	let leaf_constructions = Arc::new(AtomicUsize::new(0));
	let registry = Arc::new(DependencyRegistry::new());

	let counter = Arc::clone(&leaf_constructions);
	registry.register_async::<SharedLeaf, _, _>(DependencyScope::Request, move |ctx| {
		let counter = Arc::clone(&counter);
		async move {
			// Ensure HTTP request is accessible from shared factory context
			assert!(ctx.get_http_request().is_some());
			let id = counter.fetch_add(1, Ordering::SeqCst) + 1;
			Ok(SharedLeaf { id })
		}
	});
	registry.register_async::<ProviderA, _, _>(DependencyScope::Request, |ctx| async move {
		let leaf = ctx.resolve::<SharedLeaf>().await?;
		Ok(ProviderA { leaf })
	});
	registry.register_async::<ProviderB, _, _>(DependencyScope::Request, |ctx| async move {
		let leaf = ctx.resolve::<SharedLeaf>().await?;
		Ok(ProviderB { leaf })
	});
	registry.register_async::<CtxRetainingProvider, _, _>(
		DependencyScope::Request,
		|ctx| async move {
			Ok(CtxRetainingProvider {
				_ctx: ctx,
				_tracker: DropTracker {
					drops: Arc::new(AtomicUsize::new(0)),
				},
			})
		},
	);

	let singleton = Arc::new(SingletonScope::new());
	let root = InjectionContext::builder(singleton)
		.with_registry(registry)
		.build();

	// Act
	{
		let request = reinhardt_di::Request::builder()
			.method(hyper::Method::GET)
			.uri("/items/42")
			.build()
			.unwrap();
		request.extensions.insert(DropTracker {
			drops: Arc::clone(&req_ext_drops),
		});

		let req_ctx = root.fork_for_request(request);
		let a = req_ctx.resolve::<ProviderA>().await.unwrap();
		let b = req_ctx.resolve::<ProviderB>().await.unwrap();
		let _retainer = req_ctx.resolve::<CtxRetainingProvider>().await.unwrap();

		assert!(Arc::ptr_eq(&a.leaf, &b.leaf));
		assert_eq!(a.leaf.id, 1);
	}

	// Assert — leaf built once AND HttpRequest + extensions dropped cleanly with no cycle
	assert_eq!(leaf_constructions.load(Ordering::SeqCst), 1);
	assert_eq!(req_ext_drops.load(Ordering::SeqCst), 1);
}

#[rstest]
#[tokio::test]
async fn async_factory_installs_resolve_ctx_before_synchronous_prologue() {
	// Arrange — both top-level and nested factories read `get_di_context(Current)`
	// synchronously BEFORE returning their `async move` future.
	struct InnerPrologue {
		matched_current: bool,
		matched_root: bool,
	}
	struct OuterPrologue {
		outer_matched_current: bool,
		inner: Arc<InnerPrologue>,
	}
	struct FailingPrologue;

	let registry = Arc::new(DependencyRegistry::new());
	registry.register_async::<InnerPrologue, _, _>(DependencyScope::Request, |ctx| {
		// Synchronous prologue — must see `Current == ctx` and outer `Root`.
		let current = reinhardt_di::get_di_context(reinhardt_di::ContextLevel::Current);
		let root = reinhardt_di::get_di_context(reinhardt_di::ContextLevel::Root);
		let matched_current = Arc::ptr_eq(&current, &ctx);
		let matched_root = !Arc::ptr_eq(&root, &ctx);
		async move {
			Ok(InnerPrologue {
				matched_current,
				matched_root,
			})
		}
	});
	registry.register_async::<OuterPrologue, _, _>(DependencyScope::Request, |ctx| {
		// Synchronous prologue at top-level — must not panic and must see `ctx`.
		let current = reinhardt_di::get_di_context(reinhardt_di::ContextLevel::Current);
		let outer_matched_current = Arc::ptr_eq(&current, &ctx);
		async move {
			let inner = ctx.resolve::<InnerPrologue>().await?;
			// Current context must be restored to outer after nested factory completes.
			let restored = reinhardt_di::get_di_context(reinhardt_di::ContextLevel::Current);
			assert!(Arc::ptr_eq(&restored, &ctx));
			Ok(OuterPrologue {
				outer_matched_current,
				inner,
			})
		}
	});
	registry.register_async::<FailingPrologue, _, _>(DependencyScope::Request, |ctx| {
		let current = reinhardt_di::get_di_context(reinhardt_di::ContextLevel::Current);
		assert!(Arc::ptr_eq(&current, &ctx));
		async move {
			Err(reinhardt_di::DiError::Internal {
				message: "boom".to_string(),
			})
		}
	});

	let singleton = Arc::new(SingletonScope::new());
	let req = InjectionContext::builder(singleton)
		.with_registry(registry)
		.build();

	// Act
	let outer = req.resolve::<OuterPrologue>().await.unwrap();
	let err = req.resolve::<FailingPrologue>().await;

	// Assert
	assert!(outer.outer_matched_current);
	assert!(outer.inner.matched_current);
	assert!(outer.inner.matched_root);
	assert!(err.is_err());
	assert!(
		reinhardt_di::try_get_di_context(reinhardt_di::ContextLevel::Current).is_none(),
		"task-local context must be restored after both success and error"
	);
}

#[rstest]
#[tokio::test]
async fn replacing_cached_value_that_reads_request_scope_in_drop_does_not_deadlock() {
	// Arrange — a cached value retaining the factory's `Arc<InjectionContext>`
	// reads `get_request` inside `Drop`. Replacing it via `set_request` must
	// drop the displaced value outside the write lock.
	struct DropReadsScope {
		ctx: Arc<InjectionContext>,
		marker: usize,
		drop_saw_value: Arc<AtomicUsize>,
	}

	impl Drop for DropReadsScope {
		fn drop(&mut self) {
			if let Some(v) = self.ctx.get_request::<usize>() {
				self.drop_saw_value.store(*v, Ordering::SeqCst);
			}
		}
	}

	let drop_saw_value = Arc::new(AtomicUsize::new(0));
	let registry = Arc::new(DependencyRegistry::new());
	let saw_clone = Arc::clone(&drop_saw_value);
	registry.register_async::<DropReadsScope, _, _>(DependencyScope::Request, move |ctx| {
		let saw = Arc::clone(&saw_clone);
		async move {
			ctx.set_request(99_usize);
			Ok(DropReadsScope {
				ctx,
				marker: 1,
				drop_saw_value: saw,
			})
		}
	});

	let singleton = Arc::new(SingletonScope::new());
	let req = InjectionContext::builder(singleton)
		.with_registry(registry)
		.build();

	// Act — populate via factory, then displace the cached entry via `set_request`.
	let initial = req.resolve::<DropReadsScope>().await.unwrap();
	assert_eq!(initial.marker, 1);
	drop(initial);

	let replacement = DropReadsScope {
		ctx: Arc::new(InjectionContext::builder(Arc::new(SingletonScope::new())).build()),
		marker: 2,
		drop_saw_value: Arc::new(AtomicUsize::new(0)),
	};
	let req = Arc::new(req);
	let req_for_replace = Arc::clone(&req);
	assert_completes_without_deadlock(move || req_for_replace.set_request(replacement));

	// Assert
	assert_eq!(drop_saw_value.load(Ordering::SeqCst), 99);
	assert_eq!(req.get_request::<DropReadsScope>().unwrap().marker, 2);
}

#[rstest]
#[case::set(|scope: &SingletonScope, value| scope.set(value))]
#[case::set_arc(|scope: &SingletonScope, value| scope.set_arc(Arc::new(value)))]
#[case::set_arc_any(|scope: &SingletonScope, value: DropReadsSingleton| {
	scope.set_arc_any(std::any::TypeId::of::<DropReadsSingleton>(), Arc::new(value));
})]
fn replacing_singleton_that_reads_singleton_scope_in_drop_does_not_deadlock(
	#[case] replace: fn(&SingletonScope, DropReadsSingleton),
) {
	// Arrange
	let observed = Arc::new(AtomicUsize::new(0));
	let scope = Arc::new(SingletonScope::new());
	scope.set(99_usize);
	scope.set(DropReadsSingleton {
		scope: Arc::downgrade(&scope),
		observed: Arc::clone(&observed),
	});
	let replacement = DropReadsSingleton {
		scope: Weak::new(),
		observed: Arc::new(AtomicUsize::new(0)),
	};

	// Act
	let scope_for_replace = Arc::clone(&scope);
	assert_completes_without_deadlock(move || replace(&scope_for_replace, replacement));

	// Assert
	assert_eq!(observed.load(Ordering::SeqCst), 99);
}

struct DropReadsSingleton {
	scope: Weak<SingletonScope>,
	observed: Arc<AtomicUsize>,
}

impl Drop for DropReadsSingleton {
	fn drop(&mut self) {
		if let Some(value) = self.scope.upgrade().and_then(|scope| scope.get::<usize>()) {
			self.observed.store(*value, Ordering::SeqCst);
		}
	}
}

const DROPPING_OVERRIDE_KEY: usize = 1;
const READ_OVERRIDE_KEY: usize = 2;

#[rstest]
#[case::set(|registry: &OverrideRegistry| registry.set(DROPPING_OVERRIDE_KEY, 0_usize), 1)]
#[case::remove(|registry: &OverrideRegistry| registry.remove(DROPPING_OVERRIDE_KEY), 1)]
#[case::clear(|registry: &OverrideRegistry| registry.clear(), 0)]
fn displacing_override_that_reads_registry_in_drop_does_not_deadlock(
	#[case] displace: fn(&OverrideRegistry),
	#[case] expected_visible_entries: usize,
) {
	// Arrange
	#[derive(Clone)]
	struct DropReadsOverrides {
		registry: Weak<OverrideRegistry>,
		visible_entries: Arc<AtomicUsize>,
	}

	impl Drop for DropReadsOverrides {
		fn drop(&mut self) {
			if let Some(registry) = self.registry.upgrade() {
				let visible = usize::from(registry.has(READ_OVERRIDE_KEY));
				self.visible_entries.store(visible, Ordering::SeqCst);
			}
		}
	}

	let visible_entries = Arc::new(AtomicUsize::new(usize::MAX));
	let registry = Arc::new(OverrideRegistry::new());
	registry.set(READ_OVERRIDE_KEY, 7_usize);
	registry.set(
		DROPPING_OVERRIDE_KEY,
		DropReadsOverrides {
			registry: Arc::downgrade(&registry),
			visible_entries: Arc::clone(&visible_entries),
		},
	);

	// Act
	let registry_for_displace = Arc::clone(&registry);
	assert_completes_without_deadlock(move || displace(&registry_for_displace));

	// Assert
	assert_eq!(
		visible_entries.load(Ordering::SeqCst),
		expected_visible_entries
	);
}

#[rstest]
#[tokio::test]
async fn concurrent_sibling_tasks_construct_request_dependency_once_without_cache_poisoning() {
	// Arrange — deterministic gate inside `SharedLeaf` factory:
	// attempt 1 fails, attempt 2 is cancelled mid-flight, attempt 3 succeeds and
	// must be shared by two concurrent `tokio::spawn` sibling tasks.
	let constructions = Arc::new(AtomicUsize::new(0));
	let entered_gate = Arc::new(tokio::sync::Notify::new());
	let release_gate = Arc::new(tokio::sync::Notify::new());
	let mode = Arc::new(AtomicUsize::new(0)); // 0=fail, 1=block-for-cancel, 2=block-then-ok, 3=fast-ok

	let registry = Arc::new(DependencyRegistry::new());
	let c_constructions = Arc::clone(&constructions);
	let c_entered = Arc::clone(&entered_gate);
	let c_release = Arc::clone(&release_gate);
	let c_mode = Arc::clone(&mode);
	registry.register_async::<SharedLeaf, _, _>(DependencyScope::Request, move |_ctx| {
		let constructions = Arc::clone(&c_constructions);
		let entered = Arc::clone(&c_entered);
		let release = Arc::clone(&c_release);
		let mode = Arc::clone(&c_mode);
		async move {
			let attempt = constructions.fetch_add(1, Ordering::SeqCst) + 1;
			match mode.load(Ordering::SeqCst) {
				0 => Err(reinhardt_di::DiError::Internal {
					message: "transient failure".to_string(),
				}),
				1 => {
					entered.notify_one();
					release.notified().await;
					Ok(SharedLeaf { id: attempt })
				}
				2 => {
					entered.notify_one();
					release.notified().await;
					Ok(SharedLeaf { id: attempt })
				}
				_ => Ok(SharedLeaf { id: attempt }),
			}
		}
	});

	let singleton = Arc::new(SingletonScope::new());
	let req1 = Arc::new(
		InjectionContext::builder(Arc::clone(&singleton))
			.with_registry(Arc::clone(&registry))
			.build(),
	);

	// Act 1: failing attempt does NOT poison the cache.
	assert!(req1.resolve::<SharedLeaf>().await.is_err());
	assert_eq!(constructions.load(Ordering::SeqCst), 1);

	// Act 2: cancelled leader does NOT poison the cache or strand waiters.
	mode.store(1, Ordering::SeqCst);
	let r_cancel = Arc::clone(&req1);
	let cancel_task = tokio::spawn(async move { r_cancel.resolve::<SharedLeaf>().await });
	entered_gate.notified().await;
	cancel_task.abort();
	let _ = cancel_task.await;
	assert_eq!(constructions.load(Ordering::SeqCst), 2);

	// Act 3: two concurrent sibling tasks share the same owning `Arc<InjectionContext>`.
	mode.store(2, Ordering::SeqCst);
	let r_t1 = Arc::clone(&req1);
	let r_t2 = Arc::clone(&req1);
	let t1 = tokio::spawn(async move { r_t1.resolve::<SharedLeaf>().await.unwrap() });
	entered_gate.notified().await;
	// Task 1 is now the active in-flight leader; spawn Task 2 while Task 1 is blocked.
	let t2 = tokio::spawn(async move { r_t2.resolve::<SharedLeaf>().await.unwrap() });
	tokio::task::yield_now().await;
	release_gate.notify_waiters();

	let (leaf1, leaf2) = tokio::time::timeout(std::time::Duration::from_secs(2), async {
		(t1.await.unwrap(), t2.await.unwrap())
	})
	.await
	.expect("concurrent resolution must complete without deadlock");

	// Assert 1: single construction during concurrent pair and identical Arc identity.
	assert!(Arc::ptr_eq(&leaf1, &leaf2));
	assert_eq!(leaf1.id, 3);
	assert_eq!(constructions.load(Ordering::SeqCst), 3);

	// Act 4: fresh second request constructs a fresh instance.
	mode.store(3, Ordering::SeqCst);
	let req2 = InjectionContext::builder(Arc::clone(&singleton))
		.with_registry(Arc::clone(&registry))
		.build();
	let leaf_req2 = req2.resolve::<SharedLeaf>().await.unwrap();
	assert!(!Arc::ptr_eq(&leaf1, &leaf_req2));
	assert_eq!(leaf_req2.id, 4);
	assert_eq!(constructions.load(Ordering::SeqCst), 4);
}

#[rstest]
#[tokio::test]
async fn cross_task_mutual_request_factories_detect_circular_dependency_without_deadlock() {
	// Arrange — two distinct request-scoped factories (`CrossCycleA` -> `CrossCycleB`
	// and `CrossCycleB` -> `CrossCycleA`) concurrently entered on two spawned tasks
	// sharing one request `InjectionContext`. Synchronize ONLY the first entry of
	// each factory via a one-shot barrier so a retry after cycle detection never
	// blocks on an unpartnered barrier wait.
	#[derive(Debug)]
	struct CrossCycleA(#[allow(dead_code)] Arc<CrossCycleB>);
	#[derive(Debug)]
	struct CrossCycleB(#[allow(dead_code)] Arc<CrossCycleA>);
	#[derive(Debug)]
	struct UnrelatedAfterCycle(usize);

	let first_entry_barrier = Arc::new(tokio::sync::Barrier::new(2));
	let a_entered_once = Arc::new(std::sync::atomic::AtomicBool::new(false));
	let b_entered_once = Arc::new(std::sync::atomic::AtomicBool::new(false));
	let unrelated_calls = Arc::new(AtomicUsize::new(0));

	let registry = Arc::new(DependencyRegistry::new());
	let barrier_a = Arc::clone(&first_entry_barrier);
	let entered_a = Arc::clone(&a_entered_once);
	registry.register_async::<CrossCycleA, _, _>(DependencyScope::Request, move |ctx| {
		let barrier = Arc::clone(&barrier_a);
		let entered = Arc::clone(&entered_a);
		async move {
			if !entered.swap(true, Ordering::SeqCst) {
				barrier.wait().await;
			}
			let b = ctx.resolve::<CrossCycleB>().await?;
			Ok(CrossCycleA(b))
		}
	});

	let barrier_b = Arc::clone(&first_entry_barrier);
	let entered_b = Arc::clone(&b_entered_once);
	registry.register_async::<CrossCycleB, _, _>(DependencyScope::Request, move |ctx| {
		let barrier = Arc::clone(&barrier_b);
		let entered = Arc::clone(&entered_b);
		async move {
			if !entered.swap(true, Ordering::SeqCst) {
				barrier.wait().await;
			}
			let a = ctx.resolve::<CrossCycleA>().await?;
			Ok(CrossCycleB(a))
		}
	});

	let u_calls = Arc::clone(&unrelated_calls);
	registry.register_async::<UnrelatedAfterCycle, _, _>(DependencyScope::Request, move |_ctx| {
		let u_calls = Arc::clone(&u_calls);
		async move {
			let n = u_calls.fetch_add(1, Ordering::SeqCst) + 1;
			Ok(UnrelatedAfterCycle(n))
		}
	});

	let singleton = Arc::new(SingletonScope::new());
	let req_ctx = Arc::new(
		InjectionContext::builder(singleton)
			.with_registry(registry)
			.build(),
	);

	// Act — spawn T1 resolving A and T2 resolving B simultaneously.
	let ctx_t1 = Arc::clone(&req_ctx);
	let ctx_t2 = Arc::clone(&req_ctx);
	let t1 = tokio::spawn(async move { ctx_t1.resolve::<CrossCycleA>().await });
	let t2 = tokio::spawn(async move { ctx_t2.resolve::<CrossCycleB>().await });

	let (res1, res2) = tokio::time::timeout(std::time::Duration::from_secs(2), async {
		(t1.await.unwrap(), t2.await.unwrap())
	})
	.await
	.expect("cross-task A <-> B singleflight cycle must terminate without hanging");

	// Assert — both tasks fail with `DiError::CircularDependency`, no stale wait
	// edges or poisoned slots remain, and unrelated request-scoped resolution works.
	assert!(
		matches!(res1, Err(reinhardt_di::DiError::CircularDependency(_))),
		"expected CircularDependency on task 1, got {res1:?}"
	);
	assert!(
		matches!(res2, Err(reinhardt_di::DiError::CircularDependency(_))),
		"expected CircularDependency on task 2, got {res2:?}"
	);

	let u1 = req_ctx.resolve::<UnrelatedAfterCycle>().await.unwrap();
	let u2 = req_ctx.resolve::<UnrelatedAfterCycle>().await.unwrap();
	assert!(Arc::ptr_eq(&u1, &u2));
	assert_eq!(u1.0, 1);
	assert_eq!(unrelated_calls.load(Ordering::SeqCst), 1);
}

#[rstest]
#[tokio::test]
async fn concurrently_polled_sibling_join_dag_succeeds_without_false_cycle() {
	// Arrange — exact acyclic DAG `A -> B`, `A -> C`, `C -> B` with deterministic
	// oneshot coordination (no sleeps):
	// 1. Task T2 starts leading `C` first and pauses until `A`'s `tokio::join!`
	//    has both suspended leaf `B` (as leader on T1) and entered `resolve::<C>()`
	//    (as waiter on T1).
	// 2. When `C` then calls `ctx.resolve::<B>()`, the wait graph must carry
	//    `A -> C` (NOT a false `B -> C` from `B`'s suspended poll!), so `C -> B`
	//    is accepted as an acyclic wait and `B` is constructed once and shared.
	#[derive(Debug)]
	struct LeafB(usize);
	#[derive(Debug)]
	struct MidC(Arc<LeafB>);
	#[derive(Debug)]
	struct TopA {
		b: Arc<LeafB>,
		c: Arc<MidC>,
	}

	let b_constructions = Arc::new(AtomicUsize::new(0));
	let (c_led_tx, c_led_rx) = tokio::sync::oneshot::channel::<()>();
	let (a_waiting_c_tx, a_waiting_c_rx) = tokio::sync::oneshot::channel::<()>();
	let (c_entered_b_tx, c_entered_b_rx) = tokio::sync::oneshot::channel::<()>();
	let (b_release_tx, b_release_rx) = tokio::sync::oneshot::channel::<()>();

	let c_led_tx = Arc::new(std::sync::Mutex::new(Some(c_led_tx)));
	let a_waiting_c_rx = Arc::new(std::sync::Mutex::new(Some(a_waiting_c_rx)));
	let a_waiting_c_tx = Arc::new(std::sync::Mutex::new(Some(a_waiting_c_tx)));
	let c_entered_b_tx = Arc::new(std::sync::Mutex::new(Some(c_entered_b_tx)));
	let b_release_rx = Arc::new(std::sync::Mutex::new(Some(b_release_rx)));

	let registry = Arc::new(DependencyRegistry::new());
	let b_count = Arc::clone(&b_constructions);
	let b_rx_slot = Arc::clone(&b_release_rx);
	registry.register_async::<LeafB, _, _>(DependencyScope::Request, move |_ctx| {
		let b_count = Arc::clone(&b_count);
		let rx = b_rx_slot.lock().unwrap().take();
		async move {
			if let Some(rx) = rx {
				let _ = rx.await;
			}
			let id = b_count.fetch_add(1, Ordering::SeqCst) + 1;
			Ok(LeafB(id))
		}
	});

	let c_led_slot = Arc::clone(&c_led_tx);
	let a_wait_rx_slot = Arc::clone(&a_waiting_c_rx);
	let c_entered_b_slot = Arc::clone(&c_entered_b_tx);
	registry.register_async::<MidC, _, _>(DependencyScope::Request, move |ctx| {
		let led_tx = c_led_slot.lock().unwrap().take();
		let wait_rx = a_wait_rx_slot.lock().unwrap().take();
		let entered_b_tx = c_entered_b_slot.lock().unwrap().take();
		async move {
			if let Some(tx) = led_tx {
				let _ = tx.send(());
			}
			if let Some(rx) = wait_rx {
				let _ = rx.await;
			}
			// Begin `resolve::<LeafB>()` and signal after `begin_or_wait` has
			// registered `C -> B` (without rejecting as a false cycle) and is
			// awaiting `B`'s singleflight completion.
			let mut b_fut = std::pin::pin!(ctx.resolve::<LeafB>());
			let mut signaled = entered_b_tx;
			let b = std::future::poll_fn(|cx| {
				let poll = b_fut.as_mut().poll(cx);
				if poll.is_pending()
					&& let Some(tx) = signaled.take()
				{
					let _ = tx.send(());
				}
				poll
			})
			.await?;
			Ok(MidC(b))
		}
	});

	let a_wait_tx_slot = Arc::clone(&a_waiting_c_tx);
	registry.register_async::<TopA, _, _>(DependencyScope::Request, move |ctx| {
		let wait_tx = a_wait_tx_slot.lock().unwrap().take();
		async move {
			let mut wait_tx = wait_tx;
			let b_branch = ctx.resolve::<LeafB>();
			let c_branch = async {
				let mut c_fut = std::pin::pin!(ctx.resolve::<MidC>());
				std::future::poll_fn(|cx| {
					let poll = c_fut.as_mut().poll(cx);
					if poll.is_pending()
						&& let Some(tx) = wait_tx.take()
					{
						let _ = tx.send(());
					}
					poll
				})
				.await
			};
			let (b_res, c_res) = tokio::join!(b_branch, c_branch);
			Ok(TopA {
				b: b_res?,
				c: c_res?,
			})
		}
	});

	let singleton = Arc::new(SingletonScope::new());
	let req_ctx = Arc::new(
		InjectionContext::builder(singleton)
			.with_registry(registry)
			.build(),
	);

	// Act — T2 leads `MidC` first; once led, T1 resolves `TopA` (`join!(B, C)`),
	// and `LeafB` is released only after `MidC` has entered `resolve::<LeafB>()`.
	let ctx_t2 = Arc::clone(&req_ctx);
	let t2 = tokio::spawn(async move { ctx_t2.resolve::<MidC>().await });
	c_led_rx.await.unwrap();

	let ctx_t1 = Arc::clone(&req_ctx);
	let t1 = tokio::spawn(async move { ctx_t1.resolve::<TopA>().await });

	tokio::time::timeout(std::time::Duration::from_secs(2), async {
		c_entered_b_rx.await.unwrap();
		let _ = b_release_tx.send(());
	})
	.await
	.expect("MidC must enter LeafB wait without failing on a false cycle");

	let (a, c) = tokio::time::timeout(std::time::Duration::from_secs(2), async {
		(t1.await.unwrap().unwrap(), t2.await.unwrap().unwrap())
	})
	.await
	.expect("acyclic sibling join! DAG must complete cleanly");

	// Assert — single LeafB construction shared across TopA and MidC.
	assert_eq!(b_constructions.load(Ordering::SeqCst), 1);
	assert_eq!(a.b.0, 1);
	assert!(Arc::ptr_eq(&a.b, &c.0));
	assert!(Arc::ptr_eq(&a.c, &c));
}
