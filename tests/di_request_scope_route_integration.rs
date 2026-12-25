//! End-to-end routed HTTP `Handler` integration tests for Item 3 shared active
//! request scope across sibling factories (`A -> C`, `B -> C`), `#[inject(cache = false)]`,
//! mixed `Path` + `Json` extractors, two-request isolation, and drop controls.

extern crate reinhardt as reinhardt_web;

use bytes::Bytes;
use hyper::{Method, StatusCode, header};
use reinhardt::di::params::{Json, Path};
use reinhardt::di::{
	DependencyRegistry, DependencyScope, Depends, InjectionContext, KeyedFactoryOutput, SelfKey,
	SingletonScope,
};
use reinhardt::http::{Handler, Request, Response, ViewResult};
use reinhardt::{ServerRouter, post};
use rstest::rstest;
use serde::Deserialize;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, Weak};

#[derive(Debug)]
struct SharedResourceC {
	seq: u32,
}

type SharedResourceCOutput = KeyedFactoryOutput<SelfKey<SharedResourceC>, SharedResourceC>;

#[derive(Clone, Debug)]
struct SiblingServiceA {
	c: Arc<SharedResourceCOutput>,
}

#[derive(Clone, Debug)]
struct SiblingServiceB {
	c: Arc<SharedResourceCOutput>,
}

#[derive(Clone, Debug, Deserialize)]
struct OrderPayload {
	sku: String,
}

#[post("/orders/{order_id}", name = "di-request-scope-order")]
async fn create_order(
	#[inject] svc_a: Depends<SiblingServiceA>,
	#[inject] svc_b: Depends<SiblingServiceB>,
	#[inject(cache = false)] uncached: Depends<SharedResourceC>,
	Path(order_id): Path<i64>,
	Json(payload): Json<OrderPayload>,
) -> ViewResult<Response> {
	let same_ptr = Arc::ptr_eq(&svc_a.c, &svc_b.c);
	Ok(Response::ok().with_body(format!(
		"order={order_id}:sku={}:a={}:b={}:same={same_ptr}:uncached={}",
		payload.sku,
		svc_a.c.as_ref().as_ref().seq,
		svc_b.c.as_ref().as_ref().seq,
		uncached.seq
	)))
}

#[rstest]
#[tokio::test]
async fn routed_handler_shares_request_scoped_dependency_across_siblings_isolates_requests_and_drops()
 {
	// Arrange — isolated per-test registry with request-scoped C, A -> C, B -> C.
	let constructions = Arc::new(AtomicU32::new(0));
	let weaks: Arc<Mutex<Vec<Weak<SharedResourceCOutput>>>> = Arc::new(Mutex::new(Vec::new()));

	let registry = Arc::new(DependencyRegistry::new());
	let c_counter = Arc::clone(&constructions);
	registry.register_async::<SharedResourceCOutput, _, _>(DependencyScope::Request, move |_ctx| {
		let c_counter = Arc::clone(&c_counter);
		async move {
			let seq = c_counter.fetch_add(1, Ordering::SeqCst) + 1;
			Ok(KeyedFactoryOutput::new(SharedResourceC { seq }))
		}
	});
	let weaks_for_a = Arc::clone(&weaks);
	registry.register_async::<KeyedFactoryOutput<SelfKey<SiblingServiceA>, SiblingServiceA>, _, _>(
		DependencyScope::Request,
		move |ctx| {
			let weaks_for_a = Arc::clone(&weaks_for_a);
			async move {
				let c = ctx.resolve::<SharedResourceCOutput>().await?;
				weaks_for_a.lock().unwrap().push(Arc::downgrade(&c));
				Ok(KeyedFactoryOutput::new(SiblingServiceA { c }))
			}
		},
	);
	registry.register_async::<KeyedFactoryOutput<SelfKey<SiblingServiceB>, SiblingServiceB>, _, _>(
		DependencyScope::Request,
		|ctx| async move {
			let c = ctx.resolve::<SharedResourceCOutput>().await?;
			Ok(KeyedFactoryOutput::new(SiblingServiceB { c }))
		},
	);

	let di_ctx = Arc::new(
		InjectionContext::builder(Arc::new(SingletonScope::new()))
			.with_registry(registry)
			.build(),
	);
	let router: Arc<dyn Handler> = Arc::new(
		ServerRouter::new()
			.with_di_context(di_ctx)
			.endpoint(create_order),
	);

	// Act — request 1
	let req1 = Request::builder()
		.method(Method::POST)
		.uri("/orders/101")
		.header(header::CONTENT_TYPE, "application/json")
		.body(Bytes::from_static(br#"{"sku":"bolt"}"#))
		.build()
		.unwrap();
	let resp1 = router.handle(req1).await.unwrap();

	// Act — request 2
	let req2 = Request::builder()
		.method(Method::POST)
		.uri("/orders/202")
		.header(header::CONTENT_TYPE, "application/json")
		.body(Bytes::from_static(br#"{"sku":"nut"}"#))
		.build()
		.unwrap();
	let resp2 = router.handle(req2).await.unwrap();

	// Assert — request 1 constructed C once for A+B (seq=1, same=true) and once for
	// `#[inject(cache = false)]` (seq=2). Request 2 got a fresh request scope
	// (seq=3, same=true) and uncached (seq=4).
	assert_eq!(resp1.status, StatusCode::OK);
	assert_eq!(
		resp1.body,
		Bytes::from_static(b"order=101:sku=bolt:a=1:b=1:same=true:uncached=2")
	);
	assert_eq!(resp2.status, StatusCode::OK);
	assert_eq!(
		resp2.body,
		Bytes::from_static(b"order=202:sku=nut:a=3:b=3:same=true:uncached=4")
	);
	assert_eq!(constructions.load(Ordering::SeqCst), 4);

	// Assert drop control — both per-request C instances were freed after their
	// requests completed (no reference cycle or leaked request cache).
	let recorded = weaks.lock().unwrap();
	assert_eq!(recorded.len(), 2);
	for (idx, weak) in recorded.iter().enumerate() {
		assert!(
			weak.upgrade().is_none(),
			"request #{idx} SharedResourceC must be dropped after request completes"
		);
	}
}
