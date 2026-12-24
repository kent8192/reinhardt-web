//! Regression tests for Issue #7050 item 3: DI request-scope cache sharing
//! across factories within a single request vs detached `InjectionContext::clone`,
//! cycle-free drop semantics, `set_request()` sibling visibility, and symmetric
//! `RESOLVE_CTX` behavior across `AsyncFactory` and `InjectableFactory`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Weak};

use reinhardt_di::registry::{DependencyRegistry, DependencyScope, InjectableFactory};
use reinhardt_di::resolve_context::{ContextLevel, get_di_context, try_get_di_context};
use reinhardt_di::{DiError, DiResult, Injectable, InjectionContext, SingletonScope};
use rstest::rstest;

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
