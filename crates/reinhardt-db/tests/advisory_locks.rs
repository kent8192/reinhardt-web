//! Live PostgreSQL coverage for transaction-scoped advisory locks.
//!
//! Each test owns a PostgreSQL container. The fixture's pool observes
//! `pg_locks` from a session outside the transactions under test.

#![cfg(all(feature = "postgres", feature = "orm"))]

use std::sync::Arc;
use std::time::{Duration, Instant};

use reinhardt_core::exception::Error;
use reinhardt_db::backends::{
	AdvisoryKey, AdvisoryLockExt, AdvisoryLockMode, AdvisoryNamespace, TransactionExecutor,
};
use reinhardt_db::orm::connection::{
	BackendsConnection, DatabaseConnection, DatabaseConnectionLease,
};
use reinhardt_query::prelude::{
	Alias, Expr, ExprTrait, IntoIden, Order, PostgresQueryBuilder, Query, QueryStatementBuilder,
	SimpleExpr,
};
use reinhardt_testkit::fixtures::{ContainerAsync, GenericImage, postgres_container};
use rstest::rstest;
use sqlx::PgPool;
use sqlx::postgres::types::Oid;

type PostgresFixture = (ContainerAsync<GenericImage>, Arc<PgPool>, u16, String);

const ORDERS: AdvisoryNamespace = AdvisoryNamespace::new("orders");
/// Upper bound for each test body, so a lock that never times out fails the test.
const DEADLINE: Duration = Duration::from_secs(60);

/// A granted advisory lock as `pg_locks` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HeldLock {
	classid: u32,
	objid: u32,
	objsubid: i16,
	mode: &'static str,
}

impl HeldLock {
	/// `pg_locks` splits a bigint key into its high and low halves.
	fn integer(key: i64, mode: AdvisoryLockMode) -> Self {
		Self {
			classid: (key >> 32) as u32,
			objid: key as u32,
			objsubid: 1,
			mode: mode_name(mode),
		}
	}

	fn pair(first: i32, second: i32, mode: AdvisoryLockMode) -> Self {
		Self {
			classid: first as u32,
			objid: second as u32,
			objsubid: 2,
			mode: mode_name(mode),
		}
	}
}

fn mode_name(mode: AdvisoryLockMode) -> &'static str {
	match mode {
		AdvisoryLockMode::Exclusive => "ExclusiveLock",
		AdvisoryLockMode::Shared => "ShareLock",
	}
}

async fn held_locks(observer: &PgPool) -> Vec<HeldLock> {
	let sql = Query::select()
		.columns([
			Alias::new("classid"),
			Alias::new("objid"),
			Alias::new("objsubid"),
			Alias::new("mode"),
		])
		.from(Alias::new("pg_locks"))
		.and_where(Expr::col(Alias::new("locktype")).eq("advisory"))
		.and_where(Expr::col(Alias::new("granted")).eq(true))
		.order_by(Alias::new("objsubid"), Order::Asc)
		.order_by(Alias::new("classid"), Order::Asc)
		.order_by(Alias::new("objid"), Order::Asc)
		.to_string(PostgresQueryBuilder);
	sqlx::query_as::<_, (Oid, Oid, i16, String)>(&sql)
		.fetch_all(observer)
		.await
		.expect("inspect advisory locks")
		.into_iter()
		.map(|(classid, objid, objsubid, mode)| HeldLock {
			classid: classid.0,
			objid: objid.0,
			objsubid,
			mode: match mode.as_str() {
				"ExclusiveLock" => "ExclusiveLock",
				"ShareLock" => "ShareLock",
				other => panic!("unexpected advisory lock mode {other}"),
			},
		})
		.collect()
}

/// Computes the bigint key PostgreSQL derives for `text`.
async fn hashtextextended(observer: &PgPool, text: &str) -> i64 {
	let sql = Query::select()
		.expr(SimpleExpr::FunctionCall(
			"hashtextextended".into_iden(),
			vec![Expr::val(text).into(), Expr::val(0_i64).into()],
		))
		.to_string(PostgresQueryBuilder);
	sqlx::query_scalar(&sql)
		.fetch_one(observer)
		.await
		.expect("derive key with hashtextextended")
}

async fn lock_timeout<E: TransactionExecutor + ?Sized>(executor: &mut E) -> String {
	let built = Query::select()
		.expr_as(
			SimpleExpr::FunctionCall(
				"current_setting".into_iden(),
				vec![Expr::val("lock_timeout").into()],
			),
			Alias::new("setting"),
		)
		.build(PostgresQueryBuilder);
	executor
		.fetch_one_generated(built, None)
		.await
		.expect("read lock_timeout")
		.get::<String>("setting")
		.expect("decode lock_timeout")
}

async fn set_lock_timeout<E: TransactionExecutor + ?Sized>(executor: &mut E, value: &str) {
	let built = Query::select()
		.expr_as(
			SimpleExpr::FunctionCall(
				"set_config".into_iden(),
				vec![
					Expr::val("lock_timeout").into(),
					Expr::val(value).into(),
					Expr::val(true).into(),
				],
			),
			Alias::new("setting"),
		)
		.build(PostgresQueryBuilder);
	executor
		.execute_generated(built, None)
		.await
		.expect("set lock_timeout");
}

fn orm_connection(owner: BackendsConnection) -> (DatabaseConnectionLease, DatabaseConnection) {
	let lease = DatabaseConnectionLease::register(owner).expect("register ORM connection");
	let handle = lease.handle();
	(lease, handle)
}

#[derive(Debug, Clone, Copy)]
enum KeyForm {
	Integer,
	Pair,
	Named,
}

#[rstest]
#[case::integer_exclusive(KeyForm::Integer, AdvisoryLockMode::Exclusive)]
#[case::pair_shared(KeyForm::Pair, AdvisoryLockMode::Shared)]
#[case::named_exclusive(KeyForm::Named, AdvisoryLockMode::Exclusive)]
#[tokio::test]
async fn lock_is_held_until_the_transaction_ends(
	#[future] postgres_container: PostgresFixture,
	#[case] form: KeyForm,
	#[case] mode: AdvisoryLockMode,
) {
	// Arrange
	let (_container, observer, _port, url) = postgres_container.await;
	let (key, expected) = match form {
		KeyForm::Integer => {
			let key = 0x0000_0001_0000_0002_i64;
			(AdvisoryKey::from_i64(key), HeldLock::integer(key, mode))
		}
		KeyForm::Pair => (AdvisoryKey::pair(-3, 4), HeldLock::pair(-3, 4, mode)),
		KeyForm::Named => {
			let derived = hashtextextended(&observer, "orders:42").await;
			(
				AdvisoryKey::named(ORDERS, 42),
				HeldLock::integer(derived, mode),
			)
		}
	};
	let backends = BackendsConnection::connect_postgres(&url)
		.await
		.expect("connect backends pool");
	let (_lease, orm) = orm_connection(
		BackendsConnection::connect_postgres(&url)
			.await
			.expect("connect ORM pool"),
	);

	tokio::time::timeout(DEADLINE, async {
		// Act: a type-erased executor holds the lock until commit.
		let mut transaction = backends.begin().await.expect("begin");
		transaction
			.advisory_lock(&key, mode)
			.await
			.expect("acquire lock on dyn executor");

		// Assert
		assert_eq!(held_locks(&observer).await, std::slice::from_ref(&expected));
		transaction.commit().await.expect("commit");
		assert_eq!(held_locks(&observer).await, []);

		// Act: the ORM transaction holds the lock until its closure returns.
		let observed = orm
			.atomic(async |transaction| {
				transaction.advisory_lock(&key, mode).await?;
				Ok::<_, Error>(held_locks(&observer).await)
			})
			.await
			.expect("acquire lock in ORM transaction");

		// Assert
		assert_eq!(observed, [expected]);
		assert_eq!(held_locks(&observer).await, []);
	})
	.await
	.expect("test finished before the deadline");
}

#[rstest]
#[tokio::test]
async fn try_lock_conflicts_only_with_incompatible_holders_of_the_same_key(
	#[future] postgres_container: PostgresFixture,
) {
	use AdvisoryLockMode::{Exclusive, Shared};

	// Arrange
	let (_container, _observer, _port, url) = postgres_container.await;
	let connection = BackendsConnection::connect_postgres(&url)
		.await
		.expect("connect backends pool");
	let cases = [
		(
			AdvisoryKey::from_i64(1),
			Exclusive,
			AdvisoryKey::from_i64(1),
			Exclusive,
			false,
		),
		(
			AdvisoryKey::from_i64(2),
			Exclusive,
			AdvisoryKey::from_i64(2),
			Shared,
			false,
		),
		(
			AdvisoryKey::from_i64(3),
			Shared,
			AdvisoryKey::from_i64(3),
			Exclusive,
			false,
		),
		(
			AdvisoryKey::from_i64(4),
			Shared,
			AdvisoryKey::from_i64(4),
			Shared,
			true,
		),
		(
			AdvisoryKey::from_i64(5),
			Exclusive,
			AdvisoryKey::from_i64(6),
			Exclusive,
			true,
		),
		// A bigint key and a key pair never share a key space, even when their
		// bits coincide.
		(
			AdvisoryKey::from_i64(7),
			Exclusive,
			AdvisoryKey::pair(0, 7),
			Exclusive,
			true,
		),
	];

	tokio::time::timeout(DEADLINE, async {
		for (held_key, held_mode, requested_key, requested_mode, expected) in cases {
			let mut holder = connection.begin().await.expect("begin holder");
			holder
				.advisory_lock(&held_key, held_mode)
				.await
				.expect("holder acquires lock");
			let mut requester = connection.begin().await.expect("begin requester");

			// Act
			let acquired = requester
				.try_advisory_lock(&requested_key, requested_mode)
				.await
				.expect("try lock");

			// Assert
			assert_eq!(
				acquired, expected,
				"{held_key:?} {held_mode:?} held, {requested_key:?} {requested_mode:?} requested"
			);
			requester.rollback().await.expect("rollback requester");
			holder.rollback().await.expect("rollback holder");
		}
	})
	.await
	.expect("test finished before the deadline");
}

#[rstest]
#[tokio::test]
async fn rolling_back_a_nested_atomic_scope_releases_its_lock(
	#[future] postgres_container: PostgresFixture,
) {
	// Arrange
	let (_container, observer, _port, url) = postgres_container.await;
	let (_lease, orm) = orm_connection(
		BackendsConnection::connect_postgres(&url)
			.await
			.expect("connect ORM pool"),
	);
	let discarded = AdvisoryKey::from_i64(11);
	let kept = AdvisoryKey::from_i64(12);
	let mode = AdvisoryLockMode::Exclusive;

	tokio::time::timeout(DEADLINE, async {
		// Act
		let observed = orm
			.atomic(async |outer| {
				let nested_error = outer
					.atomic(async |inner| {
						inner.advisory_lock(&discarded, mode).await?;
						Err::<(), Error>(Error::Validation("discard nested scope".to_string()))
					})
					.await
					.expect_err("the nested scope rolls back");
				let after_rollback = held_locks(&observer).await;
				outer
					.atomic(async |inner| inner.advisory_lock(&kept, mode).await)
					.await?;
				let after_release = held_locks(&observer).await;
				Ok::<_, Error>((nested_error.to_string(), after_rollback, after_release))
			})
			.await
			.expect("outer transaction commits");

		// Assert
		assert_eq!(
			observed,
			(
				"Validation error: discard nested scope".to_string(),
				Vec::new(),
				vec![HeldLock::integer(12, mode)],
			)
		);
		assert_eq!(held_locks(&observer).await, []);
	})
	.await
	.expect("test finished before the deadline");
}

#[rstest]
#[tokio::test]
async fn timed_out_wait_keeps_the_transaction_and_its_lock_timeout(
	#[future] postgres_container: PostgresFixture,
) {
	// Arrange
	let (_container, observer, _port, url) = postgres_container.await;
	let connection = BackendsConnection::connect_postgres(&url)
		.await
		.expect("connect backends pool");
	let key = AdvisoryKey::named(ORDERS, "nightly-import");
	let mode = AdvisoryLockMode::Exclusive;

	tokio::time::timeout(DEADLINE, async {
		let mut holder = connection.begin().await.expect("begin holder");
		holder
			.advisory_lock(&key, mode)
			.await
			.expect("holder acquires lock");
		let mut waiter = connection.begin().await.expect("begin waiter");
		set_lock_timeout(&mut *waiter, "30s").await;

		// Act: both bounded waits give up instead of using the 30s setting.
		let started = Instant::now();
		let timed_out = waiter
			.advisory_lock_timeout(&key, mode, Duration::from_millis(100))
			.await
			.expect("bounded wait");
		let no_wait = waiter
			.advisory_lock_timeout(&key, mode, Duration::ZERO)
			.await
			.expect("zero wait");
		let waited = started.elapsed();

		// Assert: the transaction still runs statements with its own setting.
		assert!(!timed_out);
		assert!(!no_wait);
		assert!(waited < Duration::from_secs(10), "waited {waited:?}");
		assert_eq!(lock_timeout(&mut *waiter).await, "30s");

		// Act: the wait succeeds once the holder commits.
		holder.commit().await.expect("commit holder");
		let acquired = waiter
			.advisory_lock_timeout(&key, mode, Duration::from_secs(5))
			.await
			.expect("bounded wait after release");

		// Assert
		assert!(acquired);
		assert_eq!(lock_timeout(&mut *waiter).await, "30s");
		assert_eq!(held_locks(&observer).await.len(), 1);
		waiter.commit().await.expect("commit waiter");
		assert_eq!(held_locks(&observer).await, []);
	})
	.await
	.expect("test finished before the deadline");
}
