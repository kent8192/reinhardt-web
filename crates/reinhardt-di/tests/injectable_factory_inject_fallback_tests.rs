//! Regression tests for kent8192/reinhardt-web#4685.
//!
//! `#[injectable]` previously resolved non-wrapper `#[inject]`
//! parameters with `ctx.resolve::<T>()` only — no fallback to
//! `Injectable::inject(ctx)` — so types whose only DI surface is a
//! manual `impl Injectable` (and that are not pre-registered) failed at
//! runtime with `DependencyNotRegistered`, surfacing as a generic 500 to
//! HTTP callers. The fix routes injected parameters through the runtime
//! trait dispatcher, which performs registry-first + `T::inject` fallback
//! for non-wrapper parameters.
//!
//! The tests cover both `#[inject] x: T` and `#[inject] x: KeyedDepends<K, T>`:
//!
//! - **Variant 1** uses a manually-Injectable type that is *not* registered,
//!   so the only way it can resolve is through the new `Injectable::inject`
//!   fallback baked into the runtime resolver.
//! - **Variant 2** uses a keyed *factory-only* type with **no** `impl
//!   Injectable`, registered via the global registry. This is both a runtime
//!   guard (only `resolve_from_registry` can satisfy it) and a compile-time
//!   guard that direct `KeyedDepends<K, T>` parameters do not add a `T:
//!   Injectable` bound.

#![cfg(all(feature = "macros", feature = "testing"))]

use async_trait::async_trait;
use rstest::*;
use serial_test::serial;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use reinhardt_di::{
	DiResult, FactoryOutput, Injectable, InjectableKey, InjectableType, InjectionContext,
	KeyedDepends, KeyedFactoryOutput, SingletonScope, global_registry, injectable,
};

static FRESH_WRAPPER_COUNTER: AtomicU32 = AtomicU32::new(0);

/// Manually-Injectable type that is *not* registered in the global
/// registry — mirrors the framework shape used by `SessionData`,
/// `ServerFnRequest`, `AuthInfo`, etc.
#[derive(Clone, Debug, PartialEq)]
struct ManualSession {
	user_id: i64,
}

struct ManualSessionKey;

impl InjectableKey for ManualSessionKey {}

#[async_trait]
impl Injectable for ManualSession {
	async fn inject(_ctx: &InjectionContext) -> DiResult<Self> {
		Ok(ManualSession { user_id: 7 })
	}

	async fn inject_uncached(ctx: &InjectionContext) -> DiResult<Self> {
		let calls = ctx.get_singleton::<AtomicU32>().unwrap();
		Ok(Self {
			user_id: i64::from(calls.fetch_add(1, Ordering::SeqCst)) + 101,
		})
	}
}

/// Factory output that downstream code reads via `ctx.resolve` — proves
/// the whole factory body executed (the buggy path returned an error
/// before the body ran).
#[derive(Clone, Debug, PartialEq)]
struct DerivedUser {
	user_id: i64,
}

struct DerivedUserKey;

impl InjectableKey for DerivedUserKey {}

#[derive(Clone, Debug, PartialEq)]
struct DerivedDependsUser {
	user_id: i64,
}

struct DerivedDependsUserKey;

impl InjectableKey for DerivedDependsUserKey {}

#[injectable(scope = "transient")]
async fn derived_user_factory(
	#[inject] session: ManualSession,
) -> KeyedFactoryOutput<DerivedUserKey, DerivedUser> {
	KeyedFactoryOutput::new(DerivedUser {
		user_id: session.user_id,
	})
}

#[injectable(scope = "transient")]
async fn derived_depends_user_factory(
	#[inject] session: KeyedDepends<ManualSessionKey, ManualSession>,
) -> KeyedFactoryOutput<DerivedDependsUserKey, DerivedDependsUser> {
	KeyedFactoryOutput::new(DerivedDependsUser {
		user_id: session.user_id,
	})
}

struct FreshUserKey;

impl InjectableKey for FreshUserKey {}

#[injectable(scope = "transient")]
async fn fresh_user_factory(
	#[inject(cache = false)] session: ManualSession,
) -> KeyedFactoryOutput<FreshUserKey, DerivedUser> {
	KeyedFactoryOutput::new(DerivedUser {
		user_id: session.user_id,
	})
}

#[rstest]
#[case::request(reinhardt_di::DependencyScope::Request)]
#[case::singleton(reinhardt_di::DependencyScope::Singleton)]
#[serial(di_registry)]
#[tokio::test]
async fn registered_injectable_factory_honors_uncached_override(
	#[case] scope: reinhardt_di::DependencyScope,
) {
	// Arrange
	let registry = Arc::new(reinhardt_di::DependencyRegistry::new());
	registry.register::<ManualSession>(
		scope,
		reinhardt_di::InjectableFactory::<ManualSession>::new(),
	);
	let ctx = InjectionContext::builder(Arc::new(SingletonScope::new()))
		.with_registry(registry)
		.build();
	ctx.set_singleton(AtomicU32::new(0));
	let cached = ctx.resolve::<ManualSession>().await.unwrap();

	// Act
	let first = ctx
		.resolve::<KeyedFactoryOutput<FreshUserKey, DerivedUser>>()
		.await
		.unwrap();
	let second = ctx
		.resolve::<KeyedFactoryOutput<FreshUserKey, DerivedUser>>()
		.await
		.unwrap();

	// Assert
	assert_eq!(cached.user_id, 7);
	assert_eq!(first.as_ref().as_ref().user_id, 101);
	assert_eq!(second.as_ref().as_ref().user_id, 102);
	assert!(Arc::ptr_eq(
		&cached,
		&ctx.resolve::<ManualSession>().await.unwrap()
	));
	assert_eq!(
		ctx.get_singleton::<AtomicU32>()
			.unwrap()
			.load(Ordering::SeqCst),
		2
	);
}

#[rstest]
#[serial(di_registry)]
#[tokio::test]
async fn factory_resolves_non_depends_manual_injectable_via_inject_fallback() {
	// Arrange
	let scope = Arc::new(SingletonScope::new());
	let ctx = InjectionContext::builder(scope).build();
	assert!(
		!global_registry().is_registered::<ManualSession>(),
		"ManualSession must remain unregistered to exercise the inject fallback",
	);

	// Act
	let derived = ctx
		.resolve::<KeyedFactoryOutput<DerivedUserKey, DerivedUser>>()
		.await
		.expect("factory must resolve via Injectable::inject fallback");

	// Assert
	assert_eq!(derived.as_ref().as_ref(), &DerivedUser { user_id: 7 });
}

#[rstest]
#[serial(di_registry)]
#[tokio::test]
async fn factory_resolves_keyed_depends_manual_injectable_via_registry_output() {
	// Arrange
	let registry = global_registry();
	let _guard = registry
		.register_override::<KeyedFactoryOutput<ManualSessionKey, ManualSession>, _, _>(
			reinhardt_di::DependencyScope::Transient,
			|_ctx| async { Ok(KeyedFactoryOutput::new(ManualSession { user_id: 7 })) },
		);
	let scope = Arc::new(SingletonScope::new());
	let ctx = InjectionContext::builder(scope).build();
	assert!(
		!global_registry().is_registered::<ManualSession>(),
		"ManualSession must remain unregistered to exercise keyed KeyedDepends registry resolution",
	);

	// Act
	let derived = ctx
		.resolve::<KeyedFactoryOutput<DerivedDependsUserKey, DerivedDependsUser>>()
		.await
		.expect("KeyedDepends<K, T> parameter must resolve keyed factory output");

	// Assert
	assert_eq!(
		derived.as_ref().as_ref(),
		&DerivedDependsUser { user_id: 7 }
	);
}

/// Variant 2: `KeyedDepends<K, T>` form against a *factory-only* type — i.e. one
/// that deliberately has **no** `impl Injectable`. This is the regression
/// guard the previous revision lacked: if the macro ever switches the
/// `KeyedDepends<K, T>` resolver path back to a fallback that requires `T:
/// Injectable`, `paged_request_factory` below stops compiling.
///
/// At the same time, the only DI surface available for `FactoryOnlyConfig`
/// is the registry, so the runtime path exercised here is unambiguously
/// `KeyedDepends::resolve_from_registry` — exactly the path used by
/// factory-produced types (see
/// `tests/integration/tests/di/ui/pass/factory_depends_in_server_fn.rs`).
#[derive(Clone, Debug, PartialEq)]
struct FactoryOnlyConfig {
	page_size: u32,
}

struct FactoryOnlyConfigKey;

impl InjectableKey for FactoryOnlyConfigKey {}

// NOTE: no `impl Injectable for FactoryOnlyConfig` on purpose. See doc above.

#[derive(Clone, Debug, PartialEq)]
struct PagedRequest {
	page_size: u32,
}

struct PagedRequestKey;

impl InjectableKey for PagedRequestKey {}

#[injectable(scope = "transient")]
async fn paged_request_factory(
	#[inject] config: KeyedDepends<FactoryOnlyConfigKey, FactoryOnlyConfig>,
) -> KeyedFactoryOutput<PagedRequestKey, PagedRequest> {
	KeyedFactoryOutput::new(PagedRequest {
		page_size: config.page_size,
	})
}

#[rstest]
#[serial(di_registry)]
#[tokio::test]
async fn factory_with_depends_factory_only_type_still_uses_registry_only_path() {
	// Arrange — `FactoryOnlyConfig` has no `Injectable` impl, so the only
	// way `KeyedDepends<FactoryOnlyConfigKey, FactoryOnlyConfig>` can resolve is
	// via the registry.
	// Register a factory for it so `resolve_from_registry` succeeds.
	let registry = global_registry();
	let _guard = registry
		.register_override::<KeyedFactoryOutput<FactoryOnlyConfigKey, FactoryOnlyConfig>, _, _>(
			reinhardt_di::DependencyScope::Transient,
			|_ctx| async { Ok(KeyedFactoryOutput::new(FactoryOnlyConfig { page_size: 25 })) },
		);
	let scope = Arc::new(SingletonScope::new());
	let ctx = InjectionContext::builder(scope).build();

	// Act
	let paged = ctx
		.resolve::<KeyedFactoryOutput<PagedRequestKey, PagedRequest>>()
		.await
		.expect("KeyedDepends<K, T> factory parameter must resolve via the registry");

	// Assert — value comes from the registry override (the only DI path
	// available for `FactoryOnlyConfig`).
	assert_eq!(paged.as_ref().as_ref(), &PagedRequest { page_size: 25 });
}

#[derive(Clone, Debug)]
struct Lazy<T>
where
	T: Send + Sync + 'static,
{
	inner: Arc<T>,
}

impl<T> std::ops::Deref for Lazy<T>
where
	T: Send + Sync + 'static,
{
	type Target = T;

	fn deref(&self) -> &Self::Target {
		&self.inner
	}
}

impl<T> InjectableType for Lazy<T>
where
	T: Send + Sync + 'static,
{
	type Inner = T;

	fn from_resolved(inner: Arc<Self::Inner>, _use_cache: bool) -> Self {
		Self { inner }
	}
}

#[derive(Clone, Debug)]
struct FreshFactoryOnlyConfig {
	inner: Arc<FactoryOnlyConfig>,
}

impl std::ops::Deref for FreshFactoryOnlyConfig {
	type Target = FactoryOnlyConfig;

	fn deref(&self) -> &Self::Target {
		&self.inner
	}
}

impl InjectableType for FreshFactoryOnlyConfig {
	type Inner = KeyedFactoryOutput<FactoryOnlyConfigKey, FactoryOnlyConfig>;

	fn from_resolved(inner: Arc<Self::Inner>, _use_cache: bool) -> Self {
		Self {
			inner: Arc::new(inner.as_ref().as_ref().clone()),
		}
	}
}

#[derive(Clone, Debug, PartialEq)]
struct FreshLazyReport {
	page_size: u32,
}

struct FreshLazyReportKey;

impl InjectableKey for FreshLazyReportKey {}

struct CachedLazyReportKey;

impl InjectableKey for CachedLazyReportKey {}

#[injectable(scope = "transient")]
async fn cached_lazy_report_factory(
	#[inject] config: FreshFactoryOnlyConfig,
) -> KeyedFactoryOutput<CachedLazyReportKey, FreshLazyReport> {
	KeyedFactoryOutput::new(FreshLazyReport {
		page_size: config.page_size,
	})
}

#[injectable(scope = "transient")]
async fn fresh_lazy_report_factory(
	#[inject(cache = false)] config: FreshFactoryOnlyConfig,
) -> KeyedFactoryOutput<FreshLazyReportKey, FreshLazyReport> {
	KeyedFactoryOutput::new(FreshLazyReport {
		page_size: config.page_size,
	})
}

#[rstest]
#[serial(di_registry)]
#[tokio::test]
async fn factory_cache_false_bypasses_custom_wrapper_inner_cache() {
	// Arrange — prewarm the inner request-scoped dependency in `ctx` BEFORE
	// calling the outer factories so `#[inject(cache = false)]` is strictly
	// discriminated from hardcoded `true` even on bases where factory contexts
	// snapshot the request cache on clone.
	FRESH_WRAPPER_COUNTER.store(0, Ordering::SeqCst);
	let registry = global_registry();
	let _guard = registry
		.register_override::<KeyedFactoryOutput<FactoryOnlyConfigKey, FactoryOnlyConfig>, _, _>(
			reinhardt_di::DependencyScope::Request,
			|_ctx| async {
				let page_size = FRESH_WRAPPER_COUNTER.fetch_add(1, Ordering::SeqCst) + 1;
				Ok(KeyedFactoryOutput::new(FactoryOnlyConfig { page_size }))
			},
		);
	let scope = Arc::new(SingletonScope::new());
	let ctx = InjectionContext::builder(scope).build();

	// Prewarm the request cache (counter: 0 -> 1).
	let prewarmed = ctx
		.resolve::<KeyedFactoryOutput<FactoryOnlyConfigKey, FactoryOnlyConfig>>()
		.await
		.expect("prewarm resolution must succeed");
	assert_eq!(
		prewarmed.as_ref().as_ref(),
		&FactoryOnlyConfig { page_size: 1 }
	);
	assert_eq!(FRESH_WRAPPER_COUNTER.load(Ordering::SeqCst), 1);

	// Act — cached control receives prewarmed value (counter stays 1), while
	// cache=false bypasses the prewarmed entry twice (counter: 1 -> 2 -> 3)
	// without overwriting the cached entry.
	let cached_control = ctx
		.resolve::<KeyedFactoryOutput<CachedLazyReportKey, FreshLazyReport>>()
		.await
		.expect("cached control factory must reuse prewarmed value");
	let first_uncached = ctx
		.resolve::<KeyedFactoryOutput<FreshLazyReportKey, FreshLazyReport>>()
		.await
		.expect("cache=false custom wrapper parameter must resolve");
	let second_uncached = ctx
		.resolve::<KeyedFactoryOutput<FreshLazyReportKey, FreshLazyReport>>()
		.await
		.expect("cache=false custom wrapper parameter must resolve again");
	let cached_after = ctx
		.resolve::<KeyedFactoryOutput<FactoryOnlyConfigKey, FactoryOnlyConfig>>()
		.await
		.expect("prewarmed cached entry must remain intact");

	// Assert
	assert_eq!(
		cached_control.as_ref().as_ref(),
		&FreshLazyReport { page_size: 1 }
	);
	assert_eq!(
		first_uncached.as_ref().as_ref(),
		&FreshLazyReport { page_size: 2 }
	);
	assert_eq!(
		second_uncached.as_ref().as_ref(),
		&FreshLazyReport { page_size: 3 }
	);
	assert_eq!(
		cached_after.as_ref().as_ref(),
		&FactoryOnlyConfig { page_size: 1 }
	);
	assert_eq!(FRESH_WRAPPER_COUNTER.load(Ordering::SeqCst), 3);
}

#[derive(Clone, Debug, PartialEq)]
struct LazyRequest {
	page_size: u32,
}

struct LazyRequestKey;

impl InjectableKey for LazyRequestKey {}

#[injectable(scope = "transient")]
async fn lazy_request_factory(
	#[inject] config: Lazy<FactoryOnlyConfig>,
) -> KeyedFactoryOutput<LazyRequestKey, LazyRequest> {
	KeyedFactoryOutput::new(LazyRequest {
		page_size: config.page_size,
	})
}

#[rstest]
#[serial(di_registry)]
#[tokio::test]
async fn factory_accepts_custom_injectable_type_wrapper_without_name_matching() {
	// Arrange — `Lazy<T>` is not named `KeyedDepends`, so this only works when
	// `#[injectable]` delegates wrapper detection to `InjectableType`.
	let registry = global_registry();
	let _guard = registry.register_override::<FactoryOnlyConfig, _, _>(
		reinhardt_di::DependencyScope::Transient,
		|_ctx| async { Ok(FactoryOnlyConfig { page_size: 50 }) },
	);
	let scope = Arc::new(SingletonScope::new());
	let ctx = InjectionContext::builder(scope).build();

	// Act
	let lazy = ctx
		.resolve::<KeyedFactoryOutput<LazyRequestKey, LazyRequest>>()
		.await
		.expect("custom InjectableType wrapper must resolve via the registry");

	// Assert
	assert_eq!(lazy.as_ref().as_ref(), &LazyRequest { page_size: 50 });
}

#[derive(Clone, Debug, PartialEq)]
struct DualConfig {
	source: &'static str,
}

#[derive(Clone, Debug)]
struct DualMode {
	inner: Arc<DualConfig>,
}

impl std::ops::Deref for DualMode {
	type Target = DualConfig;

	fn deref(&self) -> &Self::Target {
		&self.inner
	}
}

impl InjectableType for DualMode {
	type Inner = DualConfig;

	fn from_resolved(inner: Arc<Self::Inner>, _use_cache: bool) -> Self {
		Self { inner }
	}
}

#[async_trait]
impl Injectable for DualMode {
	async fn inject(_ctx: &InjectionContext) -> DiResult<Self> {
		Ok(Self {
			inner: Arc::new(DualConfig {
				source: "injectable",
			}),
		})
	}
}

#[derive(Clone, Debug, PartialEq)]
struct DualModeReport {
	source: &'static str,
}

struct DualModeReportKey;

impl InjectableKey for DualModeReportKey {}

#[injectable(scope = "transient")]
async fn dual_mode_report_factory(
	#[inject] mode: DualMode,
) -> KeyedFactoryOutput<DualModeReportKey, DualModeReport> {
	KeyedFactoryOutput::new(DualModeReport {
		source: mode.source,
	})
}

#[rstest]
#[serial(di_registry)]
#[tokio::test]
async fn factory_prefers_injectable_type_wrapper_over_injectable_fallback() {
	// Arrange — `DualMode` implements both traits. The resolved value must come
	// from the registry-backed `InjectableType` path, not `Injectable::inject`.
	let registry = global_registry();
	let _guard = registry.register_override::<DualConfig, _, _>(
		reinhardt_di::DependencyScope::Transient,
		|_ctx| async { Ok(DualConfig { source: "registry" }) },
	);
	let scope = Arc::new(SingletonScope::new());
	let ctx = InjectionContext::builder(scope).build();

	// Act
	let report = ctx
		.resolve::<KeyedFactoryOutput<DualModeReportKey, DualModeReport>>()
		.await
		.expect("InjectableType must take precedence over Injectable fallback");

	// Assert
	assert_eq!(
		report.as_ref().as_ref(),
		&DualModeReport { source: "registry" }
	);
}

#[derive(Clone, Debug, PartialEq)]
struct MutableConfig {
	touches: u32,
}

impl MutableConfig {
	fn touch(&mut self) {
		self.touches += 1;
	}
}

#[async_trait]
impl Injectable for MutableConfig {
	async fn inject(_ctx: &InjectionContext) -> DiResult<Self> {
		Ok(Self { touches: 0 })
	}
}

#[derive(Clone, Debug)]
struct MutableWrapper<T> {
	inner: Arc<T>,
}

impl<T> InjectableType for MutableWrapper<T>
where
	T: Send + Sync + 'static,
{
	type Inner = T;

	fn from_resolved(inner: Arc<Self::Inner>, _use_cache: bool) -> Self {
		Self { inner }
	}
}

#[derive(Clone, Debug, PartialEq)]
struct MutableOutput {
	touches: u32,
}

struct MutableOutputKey;

impl InjectableKey for MutableOutputKey {}

#[derive(Clone, Debug, PartialEq)]
struct WrappedMutableOutput {
	touches: u32,
}

struct WrappedMutableOutputKey;

impl InjectableKey for WrappedMutableOutputKey {}

#[injectable(scope = "transient")]
async fn mutable_provider(
	#[inject] mut config: MutableConfig,
) -> FactoryOutput<MutableOutputKey, MutableOutput> {
	config.touch();
	FactoryOutput::new(MutableOutput {
		touches: config.touches,
	})
}

#[injectable(scope = "transient")]
async fn wrapped_mutable_provider(
	#[inject] MutableWrapper {
		inner: mut __reinhardt_injected_0,
	}: MutableWrapper<MutableConfig>,
) -> FactoryOutput<WrappedMutableOutputKey, WrappedMutableOutput> {
	Arc::make_mut(&mut __reinhardt_injected_0).touch();
	FactoryOutput::new(WrappedMutableOutput {
		touches: __reinhardt_injected_0.touches,
	})
}

#[rstest]
#[serial(di_registry)]
#[tokio::test]
async fn factory_forwards_mutable_and_destructured_injected_parameters() {
	// Arrange
	let registry = global_registry();
	let _guard = registry.register_override::<MutableConfig, _, _>(
		reinhardt_di::DependencyScope::Transient,
		|_ctx| async { Ok(MutableConfig { touches: 0 }) },
	);
	let scope = Arc::new(SingletonScope::new());
	let ctx = InjectionContext::builder(scope).build();

	// Act
	let mutable = ctx
		.resolve::<FactoryOutput<MutableOutputKey, MutableOutput>>()
		.await
		.expect("mutable injected parameter must be forwarded");
	let wrapped = ctx
		.resolve::<FactoryOutput<WrappedMutableOutputKey, WrappedMutableOutput>>()
		.await
		.expect("destructured injected parameter must be forwarded");

	// Assert
	assert_eq!(mutable.as_ref().as_ref(), &MutableOutput { touches: 1 });
	assert_eq!(
		wrapped.as_ref().as_ref(),
		&WrappedMutableOutput { touches: 1 }
	);
}
