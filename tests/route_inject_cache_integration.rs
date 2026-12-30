//! End-to-end registered route and `#[reinhardt_macros::injectable]` struct/fn
//! integration tests verifying `#[inject]`, `#[inject(cache = false)]`, and
//! `#[inject(scope = Singleton)]` against incrementing DI factories across
//! one and two request contexts.

extern crate reinhardt as reinhardt_web;

use bytes::Bytes;
use hyper::{Method, StatusCode};
use reinhardt::di::{
	DependencyRegistry, DependencyScope, DiResult, Injectable, InjectionContext, SingletonScope,
};
use reinhardt::http::{Handler, Request, Response, ViewResult};
use reinhardt::{ServerRouter, get};
use rstest::rstest;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

#[derive(Clone, Debug, PartialEq)]
struct RouteCounterDep {
	seq: u32,
}

#[async_trait::async_trait]
impl Injectable for RouteCounterDep {
	async fn inject(ctx: &InjectionContext) -> DiResult<Self> {
		Ok((*ctx.resolve::<Self>().await?).clone())
	}
}

#[get("/inject-cache-probe", name = "inject-cache-probe")]
async fn route_with_cached_and_uncached_inject(
	#[inject] cached_a: RouteCounterDep,
	#[inject] cached_b: RouteCounterDep,
	#[inject(cache = false)] uncached_a: RouteCounterDep,
	#[inject(cache = false)] uncached_b: RouteCounterDep,
) -> ViewResult<Response> {
	Ok(Response::ok().with_body(format!(
		"{}:{}:{}:{}",
		cached_a.seq, cached_b.seq, uncached_a.seq, uncached_b.seq
	)))
}

#[rstest]
#[tokio::test]
async fn registered_route_honors_cached_and_cache_false_inject_across_requests() {
	// Arrange — isolated per-test registry with an incrementing Request-scoped factory.
	let counter = Arc::new(AtomicU32::new(0));
	let registry = Arc::new(DependencyRegistry::new());
	let counter_clone = Arc::clone(&counter);
	registry.register_async::<RouteCounterDep, _, _>(DependencyScope::Request, move |_ctx| {
		let counter_clone = Arc::clone(&counter_clone);
		async move {
			let seq = counter_clone.fetch_add(1, Ordering::SeqCst) + 1;
			Ok(RouteCounterDep { seq })
		}
	});
	let di_ctx = Arc::new(
		InjectionContext::builder(Arc::new(SingletonScope::new()))
			.with_registry(registry)
			.build(),
	);
	let router: Arc<dyn Handler> = Arc::new(
		ServerRouter::new()
			.with_di_context(di_ctx)
			.endpoint(route_with_cached_and_uncached_inject),
	);

	// Act — execute two independent requests through `dyn Handler`.
	let resp1 = router
		.handle(
			Request::builder()
				.method(Method::GET)
				.uri("/inject-cache-probe")
				.build()
				.unwrap(),
		)
		.await
		.unwrap();
	let resp2 = router
		.handle(
			Request::builder()
				.method(Method::GET)
				.uri("/inject-cache-probe")
				.build()
				.unwrap(),
		)
		.await
		.unwrap();

	// Assert — within request 1: cached_a == cached_b == 1; uncached_a == 2; uncached_b == 3.
	// Within request 2: fresh request scope starts at 4, 4, 5, 6.
	assert_eq!(resp1.status, StatusCode::OK);
	assert_eq!(resp1.body, Bytes::from_static(b"1:1:2:3"));
	assert_eq!(resp2.status, StatusCode::OK);
	assert_eq!(resp2.body, Bytes::from_static(b"4:4:5:6"));
	assert_eq!(counter.load(Ordering::SeqCst), 6);
}

#[derive(Clone, Debug, PartialEq)]
struct IncrementingDep {
	id: u32,
}

#[async_trait::async_trait]
impl Injectable for IncrementingDep {
	async fn inject(ctx: &InjectionContext) -> DiResult<Self> {
		Ok((*ctx.resolve::<Self>().await?).clone())
	}
}

#[derive(Clone, Debug, PartialEq)]
struct SingletonIncrementingDep {
	id: u32,
}

#[async_trait::async_trait]
impl Injectable for SingletonIncrementingDep {
	async fn inject(ctx: &InjectionContext) -> DiResult<Self> {
		Ok((*ctx.resolve::<Self>().await?).clone())
	}
}

#[reinhardt_macros::injectable]
#[derive(Clone, Debug)]
struct RuntimeInjectStruct {
	#[inject]
	cached_req: IncrementingDep,
	#[inject(cache = false)]
	uncached_req: IncrementingDep,
	#[inject(scope = Singleton)]
	singleton_dep: SingletonIncrementingDep,
}

#[derive(Clone, Debug, PartialEq)]
struct RuntimeInjectFnOutput {
	cached_req: u32,
	uncached_req: u32,
	singleton_dep: u32,
}

#[reinhardt_macros::injectable]
fn runtime_inject_fn(
	#[inject] cached_req: IncrementingDep,
	#[inject(cache = false)] uncached_req: IncrementingDep,
	#[inject(scope = Singleton)] singleton_dep: SingletonIncrementingDep,
) -> RuntimeInjectFnOutput {
	RuntimeInjectFnOutput {
		cached_req: cached_req.id,
		uncached_req: uncached_req.id,
		singleton_dep: singleton_dep.id,
	}
}

#[rstest]
#[tokio::test]
async fn injectable_struct_and_fn_honor_cache_false_and_singleton_across_requests() {
	// Arrange — isolated per-test registry with incrementing Request and Singleton factories.
	let req_counter = Arc::new(AtomicU32::new(0));
	let singleton_counter = Arc::new(AtomicU32::new(0));
	let registry = Arc::new(DependencyRegistry::new());
	let req_counter_clone = Arc::clone(&req_counter);
	registry.register_async::<IncrementingDep, _, _>(DependencyScope::Request, move |_ctx| {
		let req_counter_clone = Arc::clone(&req_counter_clone);
		async move {
			let id = req_counter_clone.fetch_add(1, Ordering::SeqCst) + 1;
			Ok(IncrementingDep { id })
		}
	});
	let singleton_counter_clone = Arc::clone(&singleton_counter);
	registry.register_async::<SingletonIncrementingDep, _, _>(
		DependencyScope::Singleton,
		move |_ctx| {
			let singleton_counter_clone = Arc::clone(&singleton_counter_clone);
			async move {
				let id = singleton_counter_clone.fetch_add(1, Ordering::SeqCst) + 1;
				Ok(SingletonIncrementingDep { id })
			}
		},
	);

	let singleton = Arc::new(SingletonScope::new());
	let req1 = InjectionContext::builder(Arc::clone(&singleton))
		.with_registry(Arc::clone(&registry))
		.build();
	let req2 = InjectionContext::builder(Arc::clone(&singleton))
		.with_registry(Arc::clone(&registry))
		.build();

	// Act — first request resolves struct twice and fn once.
	let s1 = RuntimeInjectStruct::inject(&req1).await.unwrap();
	let s2 = RuntimeInjectStruct::inject(&req1).await.unwrap();
	let f1 = RuntimeInjectFnOutput::inject(&req1).await.unwrap();

	// Second request shares SingletonScope but has a fresh RequestScope.
	let s3 = RuntimeInjectStruct::inject(&req2).await.unwrap();
	let f2 = RuntimeInjectFnOutput::inject(&req2).await.unwrap();

	// Assert — cached_req is shared within req1 (1) and fresh in req2 (5);
	// uncached_req increments on every call (2, 3, 4 in req1; 6, 7 in req2)
	// without overwriting the cached request entry;
	// singleton_dep is constructed once (1) and shared across both requests.
	assert_eq!(s1.cached_req.id, 1);
	assert_eq!(s2.cached_req.id, 1);
	assert_eq!(f1.cached_req, 1);
	assert_eq!(s3.cached_req.id, 5);
	assert_eq!(f2.cached_req, 5);

	assert_eq!(s1.uncached_req.id, 2);
	assert_eq!(s2.uncached_req.id, 3);
	assert_eq!(f1.uncached_req, 4);
	assert_eq!(s3.uncached_req.id, 6);
	assert_eq!(f2.uncached_req, 7);
	assert_eq!(req_counter.load(Ordering::SeqCst), 7);

	assert_eq!(s1.singleton_dep.id, 1);
	assert_eq!(s2.singleton_dep.id, 1);
	assert_eq!(f1.singleton_dep, 1);
	assert_eq!(s3.singleton_dep.id, 1);
	assert_eq!(f2.singleton_dep, 1);
	assert_eq!(singleton_counter.load(Ordering::SeqCst), 1);
}

#[derive(Clone, Debug)]
struct UnregisteredCounterState(Arc<AtomicU32>);

#[derive(Clone, Debug, PartialEq)]
struct HandWrittenUncachedDep {
	id: u32,
}

#[async_trait::async_trait]
impl Injectable for HandWrittenUncachedDep {
	async fn inject(ctx: &InjectionContext) -> DiResult<Self> {
		if let Some(existing) = ctx.get_request::<Self>() {
			return Ok((*existing).clone());
		}
		if let Some(existing) = ctx.get_singleton::<Self>() {
			return Ok((*existing).clone());
		}
		let fresh = Self::inject_uncached(ctx).await?;
		ctx.set_request(fresh.clone());
		Ok(fresh)
	}

	async fn inject_uncached(ctx: &InjectionContext) -> DiResult<Self> {
		let state = ctx
			.get_singleton::<UnregisteredCounterState>()
			.expect("counter state singleton must be seeded");
		let id = state.0.fetch_add(1, Ordering::SeqCst) + 101;
		Ok(Self { id })
	}
}

#[reinhardt_macros::injectable]
#[derive(Clone, Debug)]
struct HandWrittenUncachedConsumerStruct {
	#[inject]
	cached: HandWrittenUncachedDep,
	#[inject(cache = false)]
	uncached_first: HandWrittenUncachedDep,
	#[inject(cache = false)]
	uncached_second: HandWrittenUncachedDep,
}

#[derive(Clone, Debug, PartialEq)]
struct HandWrittenUncachedConsumerFnOut {
	cached: u32,
	uncached: u32,
}

#[reinhardt_macros::injectable]
fn hand_written_uncached_consumer_fn(
	#[inject] cached: HandWrittenUncachedDep,
	#[inject(cache = false)] uncached: HandWrittenUncachedDep,
) -> HandWrittenUncachedConsumerFnOut {
	HandWrittenUncachedConsumerFnOut {
		cached: cached.id,
		uncached: uncached.id,
	}
}

#[get("/unregistered-preseeded-probe", name = "unregistered-preseeded-probe")]
async fn route_with_unregistered_preseeded_dep(
	#[inject] cached: HandWrittenUncachedDep,
	#[inject(cache = false)] uncached_a: HandWrittenUncachedDep,
	#[inject(cache = false)] uncached_b: HandWrittenUncachedDep,
) -> ViewResult<Response> {
	Ok(Response::ok().with_body(format!("{}:{}:{}", cached.id, uncached_a.id, uncached_b.id)))
}

#[rstest]
#[tokio::test]
async fn unregistered_hand_written_injectable_invokes_inject_uncached_despite_preseeded_value() {
	// Arrange — isolated empty registry (NO registered factory for HandWrittenUncachedDep),
	// with a pre-seeded instance (`id: 1`) for cached consumers and a custom
	// `inject_uncached` override that allocates fresh IDs starting at 101.
	let uncached_calls = Arc::new(AtomicU32::new(0));
	let registry = Arc::new(DependencyRegistry::new());
	let singleton = Arc::new(SingletonScope::new());
	singleton.set(UnregisteredCounterState(Arc::clone(&uncached_calls)));

	// Case 1: Request-scope pre-seeded value on `#[injectable]` struct and fn.
	let req_ctx = InjectionContext::builder(Arc::clone(&singleton))
		.with_registry(Arc::clone(&registry))
		.build();
	req_ctx.set_request(HandWrittenUncachedDep { id: 1 });

	// Act
	let s = HandWrittenUncachedConsumerStruct::inject(&req_ctx)
		.await
		.unwrap();
	let f = HandWrittenUncachedConsumerFnOut::inject(&req_ctx)
		.await
		.unwrap();

	// Assert — cached consumer receives pre-seeded id=1 without mutation;
	// every `cache = false` consumer invokes `inject_uncached` directly.
	assert_eq!(s.cached.id, 1);
	assert_eq!(s.uncached_first.id, 101);
	assert_eq!(s.uncached_second.id, 102);
	assert_eq!(f.cached, 1);
	assert_eq!(f.uncached, 103);
	assert_eq!(
		req_ctx.get_request::<HandWrittenUncachedDep>().unwrap().id,
		1
	);
	assert_eq!(uncached_calls.load(Ordering::SeqCst), 3);

	// Case 2: Singleton-scope pre-seeded value through a registered `dyn Handler` route.
	singleton.set(HandWrittenUncachedDep { id: 7 });
	let root_ctx = Arc::new(
		InjectionContext::builder(Arc::clone(&singleton))
			.with_registry(registry)
			.build(),
	);
	let router: Arc<dyn Handler> = Arc::new(
		ServerRouter::new()
			.with_di_context(root_ctx)
			.endpoint(route_with_unregistered_preseeded_dep),
	);
	let resp = router
		.handle(
			Request::builder()
				.method(Method::GET)
				.uri("/unregistered-preseeded-probe")
				.build()
				.unwrap(),
		)
		.await
		.unwrap();

	assert_eq!(resp.status, StatusCode::OK);
	assert_eq!(resp.body, Bytes::from_static(b"7:104:105"));
	assert_eq!(singleton.get::<HandWrittenUncachedDep>().unwrap().id, 7);
	assert_eq!(uncached_calls.load(Ordering::SeqCst), 5);
}
