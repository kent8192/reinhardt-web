//! Live PostgreSQL coverage for session-scoped advisory lock guards.
//!
//! Each test owns a PostgreSQL container. The fixture's pool observes
//! `pg_locks` from a session outside the guards under test, and small pools
//! show whether a guard returned its session to the pool or closed it.

#![cfg(all(feature = "postgres", feature = "orm"))]

use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt as _;
use reinhardt_core::exception::{DatabaseErrorKind, Error};
use reinhardt_db::backends::{
	AdvisoryKey, AdvisoryLockExt, AdvisoryLockMode, AdvisoryNamespace, TransactionExecutor,
};
use reinhardt_db::orm::connection::{
	BackendsConnection, DatabaseConnection, DatabaseConnectionLease,
};
use reinhardt_db::orm::transaction::{AtomicTransaction, IsolationLevel};
use reinhardt_query::prelude::{
	Alias, Expr, ExprTrait, IntoIden, Order, PostgresQueryBuilder, Query, QueryStatementBuilder,
	SimpleExpr,
};
use reinhardt_testkit::fixtures::{ContainerAsync, GenericImage, postgres_container};
use rstest::rstest;
use sqlx::PgPool;
use sqlx::postgres::types::Oid;

type PostgresFixture = (ContainerAsync<GenericImage>, Arc<PgPool>, u16, String);

const JOBS: AdvisoryNamespace = AdvisoryNamespace::new("jobs");
/// Upper bound for each test body, so a lock that never resolves fails the test.
const DEADLINE: Duration = Duration::from_secs(60);

/// Where `pg_locks` reports an advisory key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LockSlot {
	classid: u32,
	objid: u32,
	objsubid: i16,
}

impl LockSlot {
	/// `pg_locks` splits a bigint key into its high and low halves.
	fn integer(key: i64) -> Self {
		Self {
			classid: (key >> 32) as u32,
			objid: key as u32,
			objsubid: 1,
		}
	}

	fn pair(first: i32, second: i32) -> Self {
		Self {
			classid: first as u32,
			objid: second as u32,
			objsubid: 2,
		}
	}
}

/// A granted advisory lock and the backend process that holds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HeldLock {
	pid: i32,
	slot: LockSlot,
	mode: AdvisoryLockMode,
}

async fn held_locks(observer: &PgPool) -> Vec<HeldLock> {
	let sql = Query::select()
		.columns([
			Alias::new("pid"),
			Alias::new("classid"),
			Alias::new("objid"),
			Alias::new("objsubid"),
			Alias::new("mode"),
		])
		.from(Alias::new("pg_locks"))
		.and_where(Expr::col(Alias::new("locktype")).eq("advisory"))
		.and_where(Expr::col(Alias::new("granted")).eq(true))
		.order_by(Alias::new("pid"), Order::Asc)
		.order_by(Alias::new("objsubid"), Order::Asc)
		.order_by(Alias::new("classid"), Order::Asc)
		.order_by(Alias::new("objid"), Order::Asc)
		.to_string(PostgresQueryBuilder);
	sqlx::query_as::<_, (i32, Oid, Oid, i16, String)>(&sql)
		.fetch_all(observer)
		.await
		.expect("inspect advisory locks")
		.into_iter()
		.map(|(pid, classid, objid, objsubid, mode)| HeldLock {
			pid,
			slot: LockSlot {
				classid: classid.0,
				objid: objid.0,
				objsubid,
			},
			mode: match mode.as_str() {
				"ExclusiveLock" => AdvisoryLockMode::Exclusive,
				"ShareLock" => AdvisoryLockMode::Shared,
				other => panic!("unexpected advisory lock mode {other}"),
			},
		})
		.collect()
}

/// Returns the backend process that holds the only granted advisory lock.
async fn single_holder(observer: &PgPool) -> i32 {
	match held_locks(observer).await.as_slice() {
		[lock] => lock.pid,
		other => panic!("expected exactly one advisory lock, found {other:?}"),
	}
}

/// Polls until no session holds an advisory lock.
///
/// A closed pooled session ends on a background task, so the server releases
/// its locks shortly after the guard drops.
async fn wait_until_released(observer: &PgPool) {
	while !held_locks(observer).await.is_empty() {
		tokio::time::sleep(Duration::from_millis(50)).await;
	}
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

/// Terminates a backend and waits up to ten seconds for it to exit.
async fn terminate(observer: &PgPool, pid: i32) {
	let sql = Query::select()
		.expr(SimpleExpr::FunctionCall(
			"pg_terminate_backend".into_iden(),
			vec![Expr::val(pid).into(), Expr::val(10_000_i64).into()],
		))
		.to_string(PostgresQueryBuilder);
	let terminated: bool = sqlx::query_scalar(&sql)
		.fetch_one(observer)
		.await
		.expect("terminate the guard session");
	assert!(terminated, "backend {pid} was not running");
}

async fn backend_pid<E: TransactionExecutor + ?Sized>(executor: &mut E) -> i32 {
	let built = Query::select()
		.expr_as(
			SimpleExpr::FunctionCall("pg_backend_pid".into_iden(), Vec::new()),
			Alias::new("pid"),
		)
		.build(PostgresQueryBuilder);
	executor
		.fetch_one_generated(built, None)
		.await
		.expect("read pg_backend_pid")
		.get::<i32>("pid")
		.expect("decode pg_backend_pid")
}

/// Reports which backend process the pool hands out next.
async fn pooled_backend_pid(connection: &BackendsConnection) -> i32 {
	let mut transaction = connection.begin().await.expect("begin");
	let pid = backend_pid(&mut *transaction).await;
	transaction.rollback().await.expect("rollback");
	pid
}

async fn current_setting<E: TransactionExecutor + ?Sized>(executor: &mut E, name: &str) -> String {
	let built = Query::select()
		.expr_as(
			SimpleExpr::FunctionCall("current_setting".into_iden(), vec![Expr::val(name).into()]),
			Alias::new("setting"),
		)
		.build(PostgresQueryBuilder);
	executor
		.fetch_one_generated(built, None)
		.await
		.unwrap_or_else(|error| panic!("read {name}: {error}"))
		.get::<String>("setting")
		.unwrap_or_else(|error| panic!("decode {name}: {error}"))
}

/// Reads `lock_timeout` on the session the pool hands out next.
async fn pooled_lock_timeout(connection: &BackendsConnection) -> String {
	let mut transaction = connection.begin().await.expect("begin");
	let setting = current_setting(&mut *transaction, "lock_timeout").await;
	transaction.rollback().await.expect("rollback");
	setting
}

fn orm_connection(owner: BackendsConnection) -> (DatabaseConnectionLease, DatabaseConnection) {
	let lease = DatabaseConnectionLease::register(owner).expect("register ORM connection");
	let handle = lease.handle();
	(lease, handle)
}

fn kind_of(error: &Error) -> DatabaseErrorKind {
	error
		.database_error()
		.unwrap_or_else(|| panic!("expected a database error, got {error}"))
		.kind()
}

/// Fails to compile unless the future can move between Tokio worker threads.
fn assert_send<F: Future + Send>(future: F) -> F {
	future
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
async fn release_unlocks_and_returns_the_session_to_the_pool(
	#[future] postgres_container: PostgresFixture,
	#[case] form: KeyForm,
	#[case] mode: AdvisoryLockMode,
) {
	// Arrange: negative halves check that unsigned `oid` columns still match.
	let (_container, observer, _port, url) = postgres_container.await;
	let (key, slot) = match form {
		KeyForm::Integer => (AdvisoryKey::from_i64(-2), LockSlot::integer(-2)),
		KeyForm::Pair => (AdvisoryKey::pair(-3, 4), LockSlot::pair(-3, 4)),
		KeyForm::Named => {
			let derived = hashtextextended(&observer, "jobs:nightly").await;
			(
				AdvisoryKey::named(JOBS, "nightly"),
				LockSlot::integer(derived),
			)
		}
	};
	let connection = BackendsConnection::connect_postgres_with_pool_size(&url, Some(1))
		.await
		.expect("connect single-session pool");

	tokio::time::timeout(DEADLINE, async {
		// Act
		let mut guard = connection
			.session_advisory_lock(&key, mode)
			.await
			.expect("acquire session lock");
		let held = held_locks(&observer).await;
		let confirmed = guard.ensure_held().await;
		guard.release().await.expect("release session lock");
		let after_release = held_locks(&observer).await;
		let next_session = pooled_backend_pid(&connection).await;

		// Assert
		let [held] = held.as_slice() else {
			panic!("expected one advisory lock, found {held:?}");
		};
		assert_eq!((held.slot, held.mode), (slot, mode));
		assert!(confirmed.is_ok(), "{confirmed:?}");
		assert_eq!(after_release, []);
		assert_eq!(next_session, held.pid);
	})
	.await
	.expect("test finished before the deadline");
}

#[rstest]
#[tokio::test]
async fn release_also_unlocks_other_session_locks_on_the_guard_session(
	#[future] postgres_container: PostgresFixture,
) {
	// Arrange
	let (_container, observer, _port, url) = postgres_container.await;
	let connection = BackendsConnection::connect_postgres_with_pool_size(&url, Some(1))
		.await
		.expect("connect single-session pool");
	let key = AdvisoryKey::from_i64(71);
	let raw_key = 72_i64;

	tokio::time::timeout(DEADLINE, async {
		let mut guard = connection
			.session_advisory_lock(&key, AdvisoryLockMode::Exclusive)
			.await
			.expect("acquire session lock");
		let holder = single_holder(&observer).await;
		guard
			.atomic(async |transaction| {
				let lock = Query::select()
					.expr(SimpleExpr::FunctionCall(
						"pg_advisory_lock".into_iden(),
						vec![Expr::val(raw_key).into()],
					))
					.build(PostgresQueryBuilder);
				transaction.execute_generated(lock, None).await?;
				Ok::<_, Error>(())
			})
			.await
			.expect("take a second session lock on the guard session");
		let before_release = held_locks(&observer).await;

		// Act
		guard.release().await.expect("release session lock");
		let after_release = held_locks(&observer).await;
		let next_session = pooled_backend_pid(&connection).await;

		// Assert
		let exclusive = |slot| HeldLock {
			pid: holder,
			slot,
			mode: AdvisoryLockMode::Exclusive,
		};
		assert_eq!(
			before_release,
			[
				exclusive(LockSlot::integer(71)),
				exclusive(LockSlot::integer(raw_key))
			]
		);
		assert_eq!(after_release, []);
		assert_eq!(next_session, holder);
	})
	.await
	.expect("test finished before the deadline");
}

#[rstest]
#[tokio::test]
async fn dropping_the_guard_closes_its_session(#[future] postgres_container: PostgresFixture) {
	// Arrange
	let (_container, observer, _port, url) = postgres_container.await;
	let connection = BackendsConnection::connect_postgres_with_pool_size(&url, Some(1))
		.await
		.expect("connect single-session pool");
	let key = AdvisoryKey::from_i64(11);

	tokio::time::timeout(DEADLINE, async {
		let guard = connection
			.session_advisory_lock(&key, AdvisoryLockMode::Exclusive)
			.await
			.expect("acquire session lock");
		let holder = single_holder(&observer).await;

		// Act
		drop(guard);
		wait_until_released(&observer).await;
		let next_session = pooled_backend_pid(&connection).await;

		// Assert: the pool opened a new session instead of reusing the old one.
		assert_ne!(next_session, holder);
	})
	.await
	.expect("test finished before the deadline");
}

#[derive(Debug, Clone, Copy)]
enum Loss {
	SessionTerminated,
	UnlockedBySql,
}

#[rstest]
#[case::session_terminated(Loss::SessionTerminated)]
#[case::unlocked_by_sql(Loss::UnlockedBySql)]
#[tokio::test]
async fn a_lost_lock_is_reported_as_lock_lost(
	#[future] postgres_container: PostgresFixture,
	#[case] loss: Loss,
) {
	// Arrange
	let (_container, observer, _port, url) = postgres_container.await;
	let connection = BackendsConnection::connect_postgres(&url)
		.await
		.expect("connect backends pool");
	let key_value = 21_i64;
	let key = AdvisoryKey::from_i64(key_value);

	tokio::time::timeout(DEADLINE, async {
		let mut guard = connection
			.session_advisory_lock(&key, AdvisoryLockMode::Exclusive)
			.await
			.expect("acquire session lock");
		let holder = single_holder(&observer).await;
		match loss {
			Loss::SessionTerminated => terminate(&observer, holder).await,
			Loss::UnlockedBySql => guard
				.atomic(async |transaction| {
					let unlock = Query::select()
						.expr(SimpleExpr::FunctionCall(
							"pg_advisory_unlock".into_iden(),
							vec![Expr::val(key_value).into()],
						))
						.build(PostgresQueryBuilder);
					transaction.execute_generated(unlock, None).await?;
					Ok::<_, Error>(())
				})
				.await
				.expect("unlock through the guard session"),
		}

		// Act
		let checked = guard.ensure_held().await;
		let released = guard.release().await;

		// Assert
		let checked = checked.expect_err("the lock is gone");
		let released = released.expect_err("a lost lock cannot be released");
		assert_eq!(kind_of(&checked), DatabaseErrorKind::LockLost);
		assert_eq!(kind_of(&released), DatabaseErrorKind::LockLost);
		wait_until_released(&observer).await;
	})
	.await
	.expect("test finished before the deadline");
}

#[rstest]
#[tokio::test]
async fn atomic_runs_on_the_guard_session(#[future] postgres_container: PostgresFixture) {
	// Arrange: one pooled session, so a second acquisition would time out.
	let (_container, observer, _port, url) = postgres_container.await;
	let (_lease, orm) = orm_connection(
		BackendsConnection::connect_postgres_with_pool_size(&url, Some(1))
			.await
			.expect("connect single-session pool"),
	);
	let key = AdvisoryKey::named(JOBS, "reindex");

	tokio::time::timeout(DEADLINE, async {
		let mut guard = orm
			.session_advisory_lock(&key, AdvisoryLockMode::Exclusive)
			.await
			.expect("acquire session lock");
		let holder = single_holder(&observer).await;

		// Act: the session that holds the lock is granted its own key again.
		let (session, reentered) = assert_send(guard.atomic(async |transaction| {
			let session = backend_pid(transaction).await;
			let reentered = transaction
				.try_advisory_lock(&key, AdvisoryLockMode::Exclusive)
				.await?;
			Ok::<_, Error>((session, reentered))
		}))
		.await
		.expect("run a transaction on the guard session");
		let confirmed = guard.ensure_held().await;
		let held = held_locks(&observer).await;
		guard.release().await.expect("release session lock");

		// Assert
		assert_eq!(session, holder);
		assert!(reentered);
		assert!(confirmed.is_ok(), "{confirmed:?}");
		assert_eq!(
			held.iter().map(|lock| lock.pid).collect::<Vec<_>>(),
			[holder]
		);
	})
	.await
	.expect("test finished before the deadline");
}

#[derive(Debug, Clone, Copy)]
enum Scope {
	Write,
	Isolation(IsolationLevel),
}

#[rstest]
#[case::write(Scope::Write, "read committed")]
#[case::serializable(Scope::Isolation(IsolationLevel::Serializable), "serializable")]
#[tokio::test]
async fn guard_transactions_use_the_requested_isolation_level(
	#[future] postgres_container: PostgresFixture,
	#[case] scope: Scope,
	#[case] expected: &str,
) {
	// Arrange
	let (_container, observer, _port, url) = postgres_container.await;
	let connection = BackendsConnection::connect_postgres_with_pool_size(&url, Some(1))
		.await
		.expect("connect single-session pool");
	let key = AdvisoryKey::from_i64(61);

	tokio::time::timeout(DEADLINE, async {
		let mut guard = connection
			.session_advisory_lock(&key, AdvisoryLockMode::Exclusive)
			.await
			.expect("acquire session lock");
		let holder = single_holder(&observer).await;

		// Act
		let observe = async |transaction: &mut AtomicTransaction| {
			let isolation = current_setting(transaction, "transaction_isolation").await;
			Ok::<_, Error>((backend_pid(transaction).await, isolation))
		};
		let (session, isolation) = match scope {
			Scope::Write => guard.atomic_write(observe).await,
			Scope::Isolation(level) => guard.atomic_with_isolation(level, observe).await,
		}
		.expect("run a transaction on the guard session");
		guard.release().await.expect("release session lock");

		// Assert
		assert_eq!(session, holder);
		assert_eq!(isolation, expected);
	})
	.await
	.expect("test finished before the deadline");
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Failure {
	Error,
	Panic,
}

#[rstest]
#[case::error(Failure::Error)]
#[case::panic(Failure::Panic)]
#[tokio::test]
async fn a_failed_atomic_scope_keeps_the_lock(
	#[future] postgres_container: PostgresFixture,
	#[case] failure: Failure,
) {
	// Arrange
	let (_container, observer, _port, url) = postgres_container.await;
	let owner = BackendsConnection::connect_postgres_with_pool_size(&url, Some(1))
		.await
		.expect("connect single-session pool");
	let (_lease, orm) = orm_connection(owner.clone());
	let key = AdvisoryKey::from_i64(31);

	tokio::time::timeout(DEADLINE, async {
		let mut guard = orm
			.session_advisory_lock(&key, AdvisoryLockMode::Exclusive)
			.await
			.expect("acquire session lock");
		let holder = single_holder(&observer).await;

		// Act
		let outcome = AssertUnwindSafe(guard.atomic(async |_transaction| {
			if failure == Failure::Panic {
				panic!("callback panicked");
			}
			Err::<(), Error>(Error::Validation("callback failed".to_string()))
		}))
		.catch_unwind()
		.await;
		let confirmed = guard.ensure_held().await;
		guard.release().await.expect("release session lock");
		let next_session = pooled_backend_pid(&owner).await;

		// Assert
		match failure {
			Failure::Error => assert!(
				matches!(&outcome, Ok(Err(Error::Validation(message))) if message == "callback failed"),
				"{outcome:?}"
			),
			Failure::Panic => assert!(outcome.is_err(), "the panic resumes"),
		}
		assert!(confirmed.is_ok(), "{confirmed:?}");
		assert_eq!(next_session, holder);
	})
	.await
	.expect("test finished before the deadline");
}

#[cfg(feature = "migrations")]
#[rstest]
#[tokio::test]
async fn a_rejected_commit_keeps_the_lock(#[future] postgres_container: PostgresFixture) {
	use reinhardt_db::migrations::{
		ColumnDefinition, Constraint, DeferrableOption, FieldType, ForeignKeyAction, Operation,
		SqlDialect,
	};

	// Arrange: a deferred foreign key is checked only at COMMIT.
	let (_container, observer, _port, url) = postgres_container.await;
	let parents = Operation::CreateTable {
		name: "parents".to_string(),
		columns: vec![ColumnDefinition::new("id", FieldType::Integer).with_primary_key(true)],
		constraints: Vec::new(),
		without_rowid: None,
		interleave_in_parent: None,
		partition: None,
	};
	let children = Operation::CreateTable {
		name: "children".to_string(),
		columns: vec![
			ColumnDefinition::new("id", FieldType::Integer).with_primary_key(true),
			ColumnDefinition::new("parent_id", FieldType::Integer).with_not_null(true),
		],
		constraints: vec![Constraint::ForeignKey {
			name: "children_parent_fk".to_string(),
			columns: vec!["parent_id".to_string()],
			referenced_table: "parents".to_string(),
			referenced_columns: vec!["id".to_string()],
			on_delete: ForeignKeyAction::NoAction,
			on_update: ForeignKeyAction::NoAction,
			deferrable: Some(DeferrableOption::Deferred),
		}],
		without_rowid: None,
		interleave_in_parent: None,
		partition: None,
	};
	for operation in [parents, children] {
		let sql = operation
			.try_to_sql(&SqlDialect::Postgres)
			.expect("render CREATE TABLE");
		sqlx::raw_sql(&sql)
			.execute(observer.as_ref())
			.await
			.expect("create table");
	}
	let connection = BackendsConnection::connect_postgres_with_pool_size(&url, Some(1))
		.await
		.expect("connect single-session pool");
	let key = AdvisoryKey::from_i64(41);

	tokio::time::timeout(DEADLINE, async {
		let mut guard = connection
			.session_advisory_lock(&key, AdvisoryLockMode::Exclusive)
			.await
			.expect("acquire session lock");
		let holder = single_holder(&observer).await;

		// Act
		let committed = guard
			.atomic(async |transaction| {
				let orphan = Query::insert()
					.into_table(Alias::new("children"))
					.columns([Alias::new("id"), Alias::new("parent_id")])
					.values_panic([1_i32, 999_i32])
					.build(PostgresQueryBuilder);
				transaction.execute_generated(orphan, None).await?;
				Ok::<_, Error>(())
			})
			.await;
		let confirmed = guard.ensure_held().await;
		guard.release().await.expect("release session lock");
		let next_session = pooled_backend_pid(&connection).await;

		// Assert
		let committed = committed.expect_err("the deferred foreign key rejects COMMIT");
		assert_eq!(kind_of(&committed), DatabaseErrorKind::ForeignKeyViolation);
		assert!(confirmed.is_ok(), "{confirmed:?}");
		assert_eq!(next_session, holder);
	})
	.await
	.expect("test finished before the deadline");
}

#[rstest]
#[tokio::test]
async fn cancelling_atomic_closes_the_session_and_loses_the_lock(
	#[future] postgres_container: PostgresFixture,
) {
	// Arrange
	let (_container, observer, _port, url) = postgres_container.await;
	let connection = BackendsConnection::connect_postgres(&url)
		.await
		.expect("connect backends pool");
	let key = AdvisoryKey::from_i64(51);

	tokio::time::timeout(DEADLINE, async {
		let mut guard = connection
			.session_advisory_lock(&key, AdvisoryLockMode::Exclusive)
			.await
			.expect("acquire session lock");

		// Act
		let cancelled = tokio::time::timeout(
			Duration::from_millis(200),
			guard.atomic(async |_transaction| {
				tokio::time::sleep(DEADLINE).await;
				Ok::<_, Error>(())
			}),
		)
		.await;
		let reused = guard.atomic(async |_transaction| Ok::<_, Error>(())).await;
		let checked = guard.ensure_held().await;

		// Assert
		assert!(cancelled.is_err(), "the scope was still running");
		let reused = reused.expect_err("a closed session cannot run another scope");
		let checked = checked.expect_err("the cancelled scope closed the session");
		assert_eq!(kind_of(&reused), DatabaseErrorKind::LockLost);
		assert_eq!(kind_of(&checked), DatabaseErrorKind::LockLost);
		wait_until_released(&observer).await;
	})
	.await
	.expect("test finished before the deadline");
}

#[rstest]
#[tokio::test]
async fn refused_attempts_return_their_session_and_waiters_get_the_lock(
	#[future] postgres_container: PostgresFixture,
) {
	use AdvisoryLockMode::{Exclusive, Shared};

	// Arrange: two shared holders leave one of three sessions for everyone else.
	let (_container, observer, _port, url) = postgres_container.await;
	let connection = BackendsConnection::connect_postgres_with_pool_size(&url, Some(3))
		.await
		.expect("connect three-session pool");
	let key = AdvisoryKey::named(JOBS, "reports");

	tokio::time::timeout(DEADLINE, async {
		let first = connection
			.session_advisory_lock(&key, Shared)
			.await
			.expect("first shared holder");
		let second = connection
			.try_session_advisory_lock(&key, Shared)
			.await
			.expect("try shared lock")
			.expect("shared holders coexist");

		// Act: each refused attempt must give the last session back to the pool.
		let refused = [
			connection
				.try_session_advisory_lock(&key, Exclusive)
				.await
				.expect("try exclusive lock")
				.is_none(),
			connection
				.session_advisory_lock_timeout(&key, Exclusive, Duration::from_millis(100))
				.await
				.expect("bounded wait")
				.is_none(),
			connection
				.session_advisory_lock_timeout(&key, Exclusive, Duration::ZERO)
				.await
				.expect("zero wait")
				.is_none(),
			connection
				.try_session_advisory_lock(&key, Exclusive)
				.await
				.expect("try exclusive lock again")
				.is_none(),
		];
		let setting = pooled_lock_timeout(&connection).await;

		// Act: a bounded waiter gets the lock once both shared holders release.
		let waiter = tokio::spawn({
			let connection = connection.clone();
			let key = key.clone();
			async move {
				connection
					.session_advisory_lock_timeout(&key, Exclusive, Duration::from_secs(30))
					.await
			}
		});
		tokio::time::sleep(Duration::from_millis(200)).await;
		let waiting = !waiter.is_finished();
		first.release().await.expect("release first shared holder");
		second
			.release()
			.await
			.expect("release second shared holder");
		let exclusive = waiter
			.await
			.expect("waiter task")
			.expect("bounded wait")
			.expect("granted after the shared holders released");
		let held = held_locks(&observer).await;
		exclusive.release().await.expect("release exclusive lock");

		// Assert
		assert_eq!(refused, [true; 4]);
		assert_eq!(setting, "0");
		assert!(waiting, "the waiter must block while shared holders remain");
		assert_eq!(
			held.iter().map(|lock| lock.mode).collect::<Vec<_>>(),
			[Exclusive]
		);
		assert_eq!(held_locks(&observer).await, []);
	})
	.await
	.expect("test finished before the deadline");
}

#[rstest]
#[tokio::test]
#[serial_test::serial(transaction_escape_policy)]
async fn guard_atomic_and_session_lock_honor_transaction_escape_policy(
	#[future] postgres_container: PostgresFixture,
) {
	use reinhardt_db::backends::{
		TransactionEscapePolicy, independent, set_transaction_escape_policy,
	};
	use reinhardt_db::orm::OrmExecutor;

	struct PolicyGuard(TransactionEscapePolicy);
	impl Drop for PolicyGuard {
		fn drop(&mut self) {
			set_transaction_escape_policy(self.0);
		}
	}

	// Arrange
	let (_container, observer, _port, url) = postgres_container.await;
	let _policy = PolicyGuard(set_transaction_escape_policy(
		TransactionEscapePolicy::Error,
	));
	sqlx::raw_sql("CREATE TABLE escape_guard_items (id INTEGER PRIMARY KEY)")
		.execute(observer.as_ref())
		.await
		.expect("create table");
	let owner = BackendsConnection::connect_postgres_with_pool_size(&url, Some(1))
		.await
		.expect("connect single-session pool");
	let (_lease, db) = orm_connection(owner.clone());
	let key = AdvisoryKey::from_i64(77);

	tokio::time::timeout(DEADLINE, async {
		// Act 1: escaping from guard.atomic via captured pool handle fails immediately
		// (even with pool size 1) and rolls back the transaction write.
		let mut guard = db
			.session_advisory_lock(&key, AdvisoryLockMode::Exclusive)
			.await
			.expect("acquire session lock");
		let guard_escape = guard
			.atomic(async |transaction| {
				OrmExecutor::execute(
					transaction,
					"INSERT INTO escape_guard_items (id) VALUES (1)",
					vec![],
				)
				.await?;
				db.execute("INSERT INTO escape_guard_items (id) VALUES (2)", vec![])
					.await?;
				Ok::<_, Error>(())
			})
			.await
			.expect_err("pool access inside guard.atomic must fail with TransactionEscape");
		assert_eq!(
			guard_escape.database_kind(),
			Some(DatabaseErrorKind::TransactionEscape)
		);
		let count_after_rollback: i64 =
			sqlx::query_scalar("SELECT COUNT(*) FROM escape_guard_items")
				.fetch_one(observer.as_ref())
				.await
				.expect("count rows");
		assert_eq!(count_after_rollback, 0);

		// Transaction-scoped work through the guard still succeeds.
		guard
			.atomic(async |transaction| {
				OrmExecutor::execute(
					transaction,
					"INSERT INTO escape_guard_items (id) VALUES (10)",
					vec![],
				)
				.await?;
				Ok::<_, Error>(())
			})
			.await
			.expect("transaction-scoped guard work commits");
		guard.release().await.expect("release session lock");

		// Act 2: all three session advisory lock acquisitions inside db.atomic fail
		// promptly with TransactionEscape before touching the pool.
		db.atomic(async |_transaction| {
			let lock_err = db
				.session_advisory_lock(&key, AdvisoryLockMode::Exclusive)
				.await
				.expect_err("session_advisory_lock inside db.atomic must fail");
			assert_eq!(
				lock_err.database_kind(),
				Some(DatabaseErrorKind::TransactionEscape)
			);

			let try_err = db
				.try_session_advisory_lock(&key, AdvisoryLockMode::Exclusive)
				.await
				.expect_err("try_session_advisory_lock inside db.atomic must fail");
			assert_eq!(
				try_err.database_kind(),
				Some(DatabaseErrorKind::TransactionEscape)
			);

			let timeout_err = db
				.session_advisory_lock_timeout(
					&key,
					AdvisoryLockMode::Exclusive,
					Duration::from_millis(50),
				)
				.await
				.expect_err("session_advisory_lock_timeout inside db.atomic must fail");
			assert_eq!(
				timeout_err.database_kind(),
				Some(DatabaseErrorKind::TransactionEscape)
			);
			Ok::<_, Error>(())
		})
		.await
		.expect("atomic scope completes cleanly");

		// `independent(..)` explicitly opts out of the atomic scope when pool has capacity.
		let pool_two = BackendsConnection::connect_postgres_with_pool_size(&url, Some(2))
			.await
			.expect("connect two-session pool");
		let (_lease_two, db_two) = orm_connection(pool_two);
		db_two
			.atomic(async |_transaction| {
				let independent_guard =
					independent(db_two.session_advisory_lock(&key, AdvisoryLockMode::Exclusive))
						.await?;
				independent_guard.release().await?;
				Ok::<_, Error>(())
			})
			.await
			.expect("independent session lock acquisition succeeds");
	})
	.await
	.expect("test finished before the deadline");
}
