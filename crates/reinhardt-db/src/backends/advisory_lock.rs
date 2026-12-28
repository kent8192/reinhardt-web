//! PostgreSQL advisory locks.
//!
//! [`AdvisoryLockExt`] adds advisory lock methods to every
//! [`TransactionExecutor`], including `dyn TransactionExecutor` and the ORM's
//! `AtomicTransaction`. The methods take PostgreSQL transaction-level advisory
//! locks. The database releases such a lock when the transaction commits or
//! rolls back, or when the transaction rolls back to a savepoint taken before
//! the lock. There is no explicit unlock.
//!
//! For exclusion that outlives one transaction, such as a singleton worker,
//! `DatabaseConnection::session_advisory_lock`
//! takes a session-level lock held by an `AdvisoryLockGuard`. The guard keeps
//! its pooled session for as long as it holds the lock and never returns a
//! session that may still hold it to the pool. It requires the `postgres`
//! feature.
//!
//! Keys are [`AdvisoryKey`] values; see that type for the key forms and how
//! named keys are derived. Named keys use `hashtextextended`, which requires
//! PostgreSQL 11 or newer.
//!
//! # Backend support
//!
//! Only PostgreSQL provides these functions. On CockroachDB, MySQL, and SQLite,
//! every method returns a [`DatabaseErrorKind::Unsupported`] error before it
//! sends any SQL.
//!
//! # Self-deadlock
//!
//! An advisory lock conflicts with requests for the same key from every other
//! database session, including sessions that the same task opened. If code
//! holding a lock in this transaction waits for work that runs on another
//! connection, and that work requests a conflicting lock on the same key, the
//! two wait for each other. Examples are a query on a different pooled
//! connection or a session-scoped lock guard. Run the work that needs the lock
//! on the transaction that holds it.
//!
//! # Example
//!
//! ```rust,no_run
//! use reinhardt_db::backends::{
//!     AdvisoryKey, AdvisoryLockExt, AdvisoryLockMode, AdvisoryNamespace, DatabaseConnection,
//! };
//!
//! const ORDER_IMPORT: AdvisoryNamespace = AdvisoryNamespace::new("orders.import");
//!
//! # async fn example(connection: &DatabaseConnection, order_id: i64) -> reinhardt_db::backends::Result<()> {
//! let mut transaction = connection.begin().await?;
//! let key = AdvisoryKey::named(ORDER_IMPORT, order_id);
//! if transaction
//!     .try_advisory_lock(&key, AdvisoryLockMode::Exclusive)
//!     .await?
//! {
//!     // Only one transaction at a time reaches this point for `order_id`.
//! }
//! transaction.commit().await?;
//! # Ok(())
//! # }
//! ```

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub use reinhardt_query::prelude::{AdvisoryKey, AdvisoryNamespace};
use reinhardt_query::prelude::{
	Alias, Expr, Func, IntoIden, PostgresQueryBuilder, Query, SelectStatement, SimpleExpr, Values,
};

use super::error::{DatabaseError, DatabaseErrorKind, Result};
use super::types::{DatabaseType, TransactionExecutor};

#[cfg(feature = "postgres")]
mod session;

#[cfg(feature = "postgres")]
pub use session::AdvisoryLockGuard;
#[cfg(all(feature = "postgres", feature = "orm"))]
pub(crate) use session::PinnedTransaction;
#[cfg(feature = "postgres")]
pub(crate) use session::{lock_session, lock_session_timeout, try_lock_session};

/// Column alias for the result of a non-blocking lock attempt.
const ACQUIRED: &str = "acquired";
/// Column alias for configuration reads and writes.
const SETTING: &str = "setting";
/// PostgreSQL setting that bounds how long a statement waits for a lock.
const LOCK_TIMEOUT: &str = "lock_timeout";
/// Savepoint that confines the shortened `lock_timeout` to one lock attempt.
const TIMEOUT_SAVEPOINT: &str = "reinhardt_advisory_lock_timeout";
/// SQLSTATE `lock_not_available`, raised when `lock_timeout` expires.
const LOCK_NOT_AVAILABLE: &str = "55P03";
/// Largest `lock_timeout` PostgreSQL accepts, in milliseconds.
const MAX_LOCK_TIMEOUT_MILLIS: u128 = i32::MAX as u128;

/// How an advisory lock shares its key with other holders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AdvisoryLockMode {
	/// Conflicts with every other holder of the same key.
	Exclusive,
	/// Shares the key with other shared holders and conflicts only with
	/// exclusive holders.
	Shared,
}

mod sealed {
	pub trait Sealed {}

	impl<T: super::TransactionExecutor + ?Sized> Sealed for T {}
}

/// Transaction-scoped advisory lock methods for every [`TransactionExecutor`].
///
/// See the [module documentation](self) for lock lifetime, backend support,
/// and self-deadlock hazards. This trait is sealed and implemented for all
/// transaction executors.
pub trait AdvisoryLockExt: TransactionExecutor + sealed::Sealed {
	/// Waits until the lock is granted and holds it until the transaction ends.
	///
	/// The wait is bounded only by the session's `lock_timeout` and
	/// `statement_timeout`. Use [`advisory_lock_timeout`](Self::advisory_lock_timeout)
	/// for a bounded wait.
	///
	/// # Errors
	///
	/// Returns [`DatabaseErrorKind::Unsupported`] on backends other than
	/// PostgreSQL. Returns the database error if the lock statement fails, for
	/// example on deadlock detection or when an existing session timeout expires.
	fn advisory_lock(
		&mut self,
		key: &AdvisoryKey,
		mode: AdvisoryLockMode,
	) -> impl Future<Output = Result<()>> + Send {
		async move {
			ensure_supported(&*self)?;
			wait_for_lock(self, key, mode).await
		}
	}

	/// Takes the lock only if it is free right now.
	///
	/// Returns `Ok(true)` when the lock is granted and held until the
	/// transaction ends, and `Ok(false)` when another session holds a
	/// conflicting lock. Using `?` alone discards this flag, so check it before
	/// running the work that the lock protects.
	///
	/// # Errors
	///
	/// Returns [`DatabaseErrorKind::Unsupported`] on backends other than
	/// PostgreSQL, or the database error if the statement fails.
	#[must_use = "`Ok(false)` means the lock was not acquired"]
	fn try_advisory_lock(
		&mut self,
		key: &AdvisoryKey,
		mode: AdvisoryLockMode,
	) -> impl Future<Output = Result<bool>> + Send {
		async move {
			ensure_supported(&*self)?;
			try_lock(self, key, mode).await
		}
	}

	/// Waits up to `timeout` for the lock.
	///
	/// Returns `Ok(true)` when the lock is granted and held until the
	/// transaction ends, and `Ok(false)` when the wait times out. After a
	/// timeout the transaction stays usable. Using `?` alone discards the flag,
	/// so check it before running the work that the lock protects.
	///
	/// The wait runs inside a savepoint that sets PostgreSQL's `lock_timeout`
	/// for this attempt only. The timeout is rounded up to whole milliseconds
	/// and capped at PostgreSQL's maximum of `i32::MAX` milliseconds.
	/// `Duration::ZERO` does not wait and behaves like
	/// [`try_advisory_lock`](Self::try_advisory_lock).
	///
	/// # Cancellation
	///
	/// This future is not cancel-safe. Dropping it while the timeout savepoint
	/// is open poisons the transaction so further queries and `commit()` fail
	/// and `AtomicTransaction` rolls back instead of continuing with an open
	/// savepoint, a shortened `lock_timeout`, or an aborted PostgreSQL
	/// transaction.
	///
	/// # Errors
	///
	/// Returns [`DatabaseErrorKind::Unsupported`] on backends other than
	/// PostgreSQL. Returns the database error if a statement fails for a
	/// reason other than the lock timeout, after rolling back to the savepoint.
	#[must_use = "`Ok(false)` means the lock was not acquired"]
	fn advisory_lock_timeout(
		&mut self,
		key: &AdvisoryKey,
		mode: AdvisoryLockMode,
		timeout: Duration,
	) -> impl Future<Output = Result<bool>> + Send {
		async move {
			ensure_supported(&*self)?;
			if timeout.is_zero() {
				// PostgreSQL reads `lock_timeout = 0` as "wait forever".
				return try_lock(self, key, mode).await;
			}
			let previous = current_lock_timeout(self).await?;
			let mut cancellation_guard =
				TimeoutSavepointCancellationGuard::new(self.__cancellation_poison());
			if let Err(error) = self.savepoint(TIMEOUT_SAVEPOINT).await {
				cancellation_guard.disarm();
				return Err(error);
			}
			match wait_within(self, key, mode, timeout, &previous).await {
				Ok(()) => {
					self.release_savepoint(TIMEOUT_SAVEPOINT).await?;
					cancellation_guard.disarm();
					Ok(true)
				}
				Err(error) => {
					discard_timeout_savepoint(self, &error).await?;
					cancellation_guard.disarm();
					if is_lock_timeout(&error) {
						Ok(false)
					} else {
						Err(error)
					}
				}
			}
		}
	}
}

/// Poisons the transaction if `advisory_lock_timeout` is dropped or fails to
/// clean up after opening its internal timeout savepoint.
struct TimeoutSavepointCancellationGuard {
	poisoned: Option<Arc<AtomicBool>>,
	armed: bool,
}

impl TimeoutSavepointCancellationGuard {
	fn new(poisoned: Option<Arc<AtomicBool>>) -> Self {
		Self {
			poisoned,
			armed: true,
		}
	}

	fn disarm(&mut self) {
		self.armed = false;
	}
}

impl Drop for TimeoutSavepointCancellationGuard {
	fn drop(&mut self) {
		if self.armed
			&& let Some(poisoned) = &self.poisoned
		{
			poisoned.store(true, Ordering::Release);
		}
	}
}

impl<T: TransactionExecutor + ?Sized> AdvisoryLockExt for T {}

fn ensure_supported<E: TransactionExecutor + ?Sized>(executor: &E) -> Result<()> {
	let backend = match executor.backend() {
		DatabaseType::Postgres if executor.is_cockroachdb() => "CockroachDB",
		DatabaseType::Postgres => return Ok(()),
		DatabaseType::Mysql => "MySQL",
		DatabaseType::Sqlite => "SQLite",
	};
	Err(DatabaseError::new(
		DatabaseErrorKind::Unsupported,
		format!("PostgreSQL advisory locks are not supported by {backend}"),
	)
	.into())
}

async fn wait_for_lock<E: TransactionExecutor + ?Sized>(
	executor: &mut E,
	key: &AdvisoryKey,
	mode: AdvisoryLockMode,
) -> Result<()> {
	let call = match mode {
		AdvisoryLockMode::Exclusive => Func::pg_advisory_xact_lock(key),
		AdvisoryLockMode::Shared => Func::pg_advisory_xact_lock_shared(key),
	};
	// The blocking functions return `void`, so the result row is not decoded.
	executor
		.execute_generated(select(call, ACQUIRED)?, None)
		.await?;
	Ok(())
}

async fn try_lock<E: TransactionExecutor + ?Sized>(
	executor: &mut E,
	key: &AdvisoryKey,
	mode: AdvisoryLockMode,
) -> Result<bool> {
	let call = match mode {
		AdvisoryLockMode::Exclusive => Func::pg_try_advisory_xact_lock(key),
		AdvisoryLockMode::Shared => Func::pg_try_advisory_xact_lock_shared(key),
	};
	let row = executor
		.fetch_one_generated(select(call, ACQUIRED)?, None)
		.await?;
	Ok(row.get::<bool>(ACQUIRED)?)
}

/// Waits for the lock under a shortened `lock_timeout`, then restores `previous`.
///
/// Restoring inside the savepoint means a failed restore is undone by the
/// caller's rollback together with the lock and the shortened timeout.
async fn wait_within<E: TransactionExecutor + ?Sized>(
	executor: &mut E,
	key: &AdvisoryKey,
	mode: AdvisoryLockMode,
	timeout: Duration,
	previous: &str,
) -> Result<()> {
	set_lock_timeout(executor, &lock_timeout_setting(timeout)).await?;
	wait_for_lock(executor, key, mode).await?;
	set_lock_timeout(executor, previous).await
}

async fn current_lock_timeout<E: TransactionExecutor + ?Sized>(executor: &mut E) -> Result<String> {
	let call = SimpleExpr::FunctionCall(
		"current_setting".into_iden(),
		vec![Expr::val(LOCK_TIMEOUT).into()],
	);
	let row = executor
		.fetch_one_generated(select(call, SETTING)?, None)
		.await?;
	Ok(row.get::<String>(SETTING)?)
}

async fn set_lock_timeout<E: TransactionExecutor + ?Sized>(
	executor: &mut E,
	value: &str,
) -> Result<()> {
	executor
		.execute_generated(select(set_lock_timeout_call(value), SETTING)?, None)
		.await?;
	Ok(())
}

/// Sets `lock_timeout` to `value` until the current transaction ends.
///
/// `SET LOCAL` cannot take bind parameters; `set_config(..., true)` is its
/// parameterized, transaction-local equivalent.
fn set_lock_timeout_call(value: &str) -> SimpleExpr {
	SimpleExpr::FunctionCall(
		"set_config".into_iden(),
		vec![
			Expr::val(LOCK_TIMEOUT).into(),
			Expr::val(value).into(),
			Expr::val(true).into(),
		],
	)
}

/// Rolls back to and releases the timeout savepoint after a failed attempt.
///
/// Rolling back undoes the shortened `lock_timeout` and any lock taken inside
/// the savepoint. Releasing removes the savepoint, which rolling back keeps.
async fn discard_timeout_savepoint<E: TransactionExecutor + ?Sized>(
	executor: &mut E,
	cause: &reinhardt_core::exception::Error,
) -> Result<()> {
	let cleanup = match executor.rollback_to_savepoint(TIMEOUT_SAVEPOINT).await {
		Ok(()) => executor.release_savepoint(TIMEOUT_SAVEPOINT).await,
		Err(error) => Err(error),
	};
	if let Err(cleanup_error) = &cleanup {
		tracing::error!(
			lock_error = %cause,
			cleanup_error = %cleanup_error,
			"Advisory lock attempt and savepoint cleanup both failed"
		);
	}
	cleanup
}

fn is_lock_timeout(error: &reinhardt_core::exception::Error) -> bool {
	error.database_error().and_then(DatabaseError::code) == Some(LOCK_NOT_AVAILABLE)
}

/// Formats `timeout` as a `lock_timeout` value in whole milliseconds.
///
/// Callers pass a non-zero duration, so rounding up never yields `0ms`, which
/// PostgreSQL would read as "no timeout".
fn lock_timeout_setting(timeout: Duration) -> String {
	let millis = timeout
		.as_nanos()
		.div_ceil(1_000_000)
		.min(MAX_LOCK_TIMEOUT_MILLIS);
	format!("{millis}ms")
}

fn select(expression: SimpleExpr, alias: &str) -> Result<(String, Values)> {
	build(
		&Query::select()
			.expr_as(expression, Alias::new(alias))
			.to_owned(),
	)
}

fn build(statement: &SelectStatement) -> Result<(String, Values)> {
	PostgresQueryBuilder
		.build_select_checked(statement)
		.map_err(|error| DatabaseError::new(DatabaseErrorKind::Query, error.to_string()).into())
}

#[cfg(test)]
mod tests {
	use rstest::rstest;

	use super::*;
	use crate::backends::types::{QueryResult, QueryValue, Row};

	const KEY: i64 = 7;
	const PREVIOUS_LOCK_TIMEOUT: &str = "5s";
	const CURRENT_SETTING_SQL: &str = r#"SELECT current_setting($1) AS "setting""#;
	const SET_CONFIG_SQL: &str = r#"SELECT set_config($1, $2, $3) AS "setting""#;
	const LOCK_SQL: &str = r#"SELECT pg_advisory_xact_lock($1) AS "acquired""#;
	const TRY_LOCK_SQL: &str = r#"SELECT pg_try_advisory_xact_lock($1) AS "acquired""#;

	#[derive(Debug, Clone, PartialEq)]
	enum Call {
		Execute(String, Vec<QueryValue>),
		FetchOne(String, Vec<QueryValue>),
		Savepoint(String),
		Release(String),
		RollbackTo(String),
	}

	/// Records every statement and fails the blocking lock with `lock_error`.
	struct RecordingExecutor {
		backend: DatabaseType,
		cockroachdb: bool,
		lock_error: Option<&'static str>,
		calls: Vec<Call>,
	}

	impl RecordingExecutor {
		fn new(backend: DatabaseType, cockroachdb: bool) -> Self {
			Self {
				backend,
				cockroachdb,
				lock_error: None,
				calls: Vec::new(),
			}
		}

		fn postgres() -> Self {
			Self::new(DatabaseType::Postgres, false)
		}

		fn failing_lock(code: &'static str) -> Self {
			Self {
				lock_error: Some(code),
				..Self::postgres()
			}
		}
	}

	#[async_trait::async_trait]
	impl TransactionExecutor for RecordingExecutor {
		fn event_hooks(&self) -> Option<Arc<dyn crate::backends::events::ConnectionEventHooks>> {
			None
		}

		fn backend(&self) -> DatabaseType {
			self.backend
		}

		fn is_cockroachdb(&self) -> bool {
			self.cockroachdb
		}

		async fn execute(&mut self, sql: &str, params: Vec<QueryValue>) -> Result<QueryResult> {
			self.calls.push(Call::Execute(sql.to_owned(), params));
			if let (Some(code), LOCK_SQL) = (self.lock_error, sql) {
				return Err(DatabaseError::new(DatabaseErrorKind::Query, "lock failed")
					.with_code(code)
					.into());
			}
			Ok(QueryResult {
				rows_affected: 1,
				last_insert_id: None,
			})
		}

		async fn fetch_one(&mut self, sql: &str, params: Vec<QueryValue>) -> Result<Row> {
			self.calls.push(Call::FetchOne(sql.to_owned(), params));
			let mut row = Row::new();
			match sql {
				CURRENT_SETTING_SQL => row.insert(
					SETTING.to_owned(),
					QueryValue::String(PREVIOUS_LOCK_TIMEOUT.to_owned()),
				),
				TRY_LOCK_SQL => row.insert(ACQUIRED.to_owned(), QueryValue::Bool(true)),
				other => panic!("unexpected fetch: {other}"),
			}
			Ok(row)
		}

		async fn fetch_all(&mut self, sql: &str, _params: Vec<QueryValue>) -> Result<Vec<Row>> {
			panic!("unexpected fetch_all: {sql}")
		}

		async fn fetch_optional(
			&mut self,
			sql: &str,
			_params: Vec<QueryValue>,
		) -> Result<Option<Row>> {
			panic!("unexpected fetch_optional: {sql}")
		}

		async fn commit(self: Box<Self>) -> Result<()> {
			Ok(())
		}

		async fn rollback(self: Box<Self>) -> Result<()> {
			Ok(())
		}

		async fn savepoint(&mut self, name: &str) -> Result<()> {
			self.calls.push(Call::Savepoint(name.to_owned()));
			Ok(())
		}

		async fn release_savepoint(&mut self, name: &str) -> Result<()> {
			self.calls.push(Call::Release(name.to_owned()));
			Ok(())
		}

		async fn rollback_to_savepoint(&mut self, name: &str) -> Result<()> {
			self.calls.push(Call::RollbackTo(name.to_owned()));
			Ok(())
		}
	}

	fn read_lock_timeout() -> Call {
		Call::FetchOne(
			CURRENT_SETTING_SQL.to_owned(),
			vec![QueryValue::String(LOCK_TIMEOUT.to_owned())],
		)
	}

	fn set_lock_timeout_to(value: &str) -> Call {
		Call::Execute(
			SET_CONFIG_SQL.to_owned(),
			vec![
				QueryValue::String(LOCK_TIMEOUT.to_owned()),
				QueryValue::String(value.to_owned()),
				QueryValue::Bool(true),
			],
		)
	}

	fn wait_for_key() -> Call {
		Call::Execute(LOCK_SQL.to_owned(), vec![QueryValue::Int(KEY)])
	}

	fn savepoint_call(constructor: fn(String) -> Call) -> Call {
		constructor(TIMEOUT_SAVEPOINT.to_owned())
	}

	#[rstest]
	#[case::mysql(DatabaseType::Mysql, false, "MySQL")]
	#[case::sqlite(DatabaseType::Sqlite, false, "SQLite")]
	#[case::cockroachdb(DatabaseType::Postgres, true, "CockroachDB")]
	#[tokio::test]
	async fn other_backends_are_rejected_before_any_sql(
		#[case] backend: DatabaseType,
		#[case] cockroachdb: bool,
		#[case] name: &str,
	) {
		// Arrange
		let mut executor = RecordingExecutor::new(backend, cockroachdb);
		let key = AdvisoryKey::from_i64(KEY);
		let mode = AdvisoryLockMode::Exclusive;

		// Act
		let errors = [
			executor.advisory_lock(&key, mode).await.unwrap_err(),
			executor.try_advisory_lock(&key, mode).await.unwrap_err(),
			executor
				.advisory_lock_timeout(&key, mode, Duration::from_secs(1))
				.await
				.unwrap_err(),
		];

		// Assert
		let expected = format!("PostgreSQL advisory locks are not supported by {name}");
		for error in errors {
			let error = error.database_error().expect("structured database error");
			assert_eq!(error.kind(), DatabaseErrorKind::Unsupported);
			assert_eq!(error.message(), expected);
		}
		assert_eq!(executor.calls, []);
	}

	#[rstest]
	#[case::sub_millisecond(Duration::from_nanos(1), "1ms")]
	#[case::fraction_rounds_up(Duration::from_micros(1_500), "2ms")]
	#[case::whole_milliseconds(Duration::from_secs(3), "3000ms")]
	#[case::capped(Duration::MAX, "2147483647ms")]
	fn lock_timeout_is_whole_milliseconds_within_postgres_range(
		#[case] timeout: Duration,
		#[case] expected: &str,
	) {
		// Act
		let setting = lock_timeout_setting(timeout);

		// Assert
		assert_eq!(setting, expected);
	}

	#[rstest]
	#[tokio::test]
	async fn granted_wait_restores_the_previous_timeout_before_release() {
		// Arrange
		let mut executor = RecordingExecutor::postgres();

		// Act
		let acquired = executor
			.advisory_lock_timeout(
				&AdvisoryKey::from_i64(KEY),
				AdvisoryLockMode::Exclusive,
				Duration::from_millis(250),
			)
			.await
			.unwrap();

		// Assert
		assert!(acquired);
		assert_eq!(
			executor.calls,
			[
				read_lock_timeout(),
				savepoint_call(Call::Savepoint),
				set_lock_timeout_to("250ms"),
				wait_for_key(),
				set_lock_timeout_to(PREVIOUS_LOCK_TIMEOUT),
				savepoint_call(Call::Release),
			]
		);
	}

	#[rstest]
	#[tokio::test]
	async fn expired_wait_rolls_back_and_reports_not_acquired() {
		// Arrange
		let mut executor = RecordingExecutor::failing_lock(LOCK_NOT_AVAILABLE);

		// Act
		let acquired = executor
			.advisory_lock_timeout(
				&AdvisoryKey::from_i64(KEY),
				AdvisoryLockMode::Exclusive,
				Duration::from_millis(250),
			)
			.await
			.unwrap();

		// Assert
		assert!(!acquired);
		assert_eq!(
			executor.calls,
			[
				read_lock_timeout(),
				savepoint_call(Call::Savepoint),
				set_lock_timeout_to("250ms"),
				wait_for_key(),
				savepoint_call(Call::RollbackTo),
				savepoint_call(Call::Release),
			]
		);
	}

	#[rstest]
	#[tokio::test]
	async fn other_lock_errors_are_returned_after_rollback() {
		// Arrange: SQLSTATE 40P01 is deadlock_detected.
		let mut executor = RecordingExecutor::failing_lock("40P01");

		// Act
		let error = executor
			.advisory_lock_timeout(
				&AdvisoryKey::from_i64(KEY),
				AdvisoryLockMode::Exclusive,
				Duration::from_millis(250),
			)
			.await
			.unwrap_err();

		// Assert
		assert_eq!(
			error.database_error().and_then(DatabaseError::code),
			Some("40P01")
		);
		assert_eq!(
			executor.calls,
			[
				read_lock_timeout(),
				savepoint_call(Call::Savepoint),
				set_lock_timeout_to("250ms"),
				wait_for_key(),
				savepoint_call(Call::RollbackTo),
				savepoint_call(Call::Release),
			]
		);
	}

	#[rstest]
	#[tokio::test]
	async fn zero_timeout_tries_once_without_a_savepoint() {
		// Arrange
		let mut executor = RecordingExecutor::postgres();

		// Act
		let acquired = executor
			.advisory_lock_timeout(
				&AdvisoryKey::from_i64(KEY),
				AdvisoryLockMode::Exclusive,
				Duration::ZERO,
			)
			.await
			.unwrap();

		// Assert
		assert!(acquired);
		assert_eq!(
			executor.calls,
			[Call::FetchOne(
				TRY_LOCK_SQL.to_owned(),
				vec![QueryValue::Int(KEY)]
			)]
		);
	}

	#[rstest]
	#[tokio::test]
	async fn cancelling_bounded_wait_poisons_transaction() {
		struct PendingLockExecutor {
			poisoned: Arc<AtomicBool>,
		}

		#[async_trait::async_trait]
		impl TransactionExecutor for PendingLockExecutor {
			fn event_hooks(
				&self,
			) -> Option<Arc<dyn crate::backends::events::ConnectionEventHooks>> {
				None
			}

			fn backend(&self) -> DatabaseType {
				DatabaseType::Postgres
			}

			fn __cancellation_poison(&self) -> Option<Arc<AtomicBool>> {
				Some(self.poisoned.clone())
			}

			async fn execute(
				&mut self,
				sql: &str,
				_params: Vec<QueryValue>,
			) -> Result<QueryResult> {
				if sql == LOCK_SQL {
					std::future::pending::<()>().await;
				}
				Ok(QueryResult {
					rows_affected: 1,
					last_insert_id: None,
				})
			}

			async fn fetch_one(&mut self, sql: &str, _params: Vec<QueryValue>) -> Result<Row> {
				assert_eq!(sql, CURRENT_SETTING_SQL);
				let mut row = Row::new();
				row.insert(
					SETTING.to_owned(),
					QueryValue::String(PREVIOUS_LOCK_TIMEOUT.to_owned()),
				);
				Ok(row)
			}

			async fn fetch_all(
				&mut self,
				_sql: &str,
				_params: Vec<QueryValue>,
			) -> Result<Vec<Row>> {
				unreachable!()
			}

			async fn fetch_optional(
				&mut self,
				_sql: &str,
				_params: Vec<QueryValue>,
			) -> Result<Option<Row>> {
				unreachable!()
			}

			async fn commit(self: Box<Self>) -> Result<()> {
				Ok(())
			}

			async fn rollback(self: Box<Self>) -> Result<()> {
				Ok(())
			}

			async fn savepoint(&mut self, _name: &str) -> Result<()> {
				Ok(())
			}

			async fn release_savepoint(&mut self, _name: &str) -> Result<()> {
				Ok(())
			}

			async fn rollback_to_savepoint(&mut self, _name: &str) -> Result<()> {
				Ok(())
			}
		}

		// Arrange
		let poisoned = Arc::new(AtomicBool::new(false));
		let mut executor = PendingLockExecutor {
			poisoned: poisoned.clone(),
		};

		// Act: poll until the lock wait suspends, then drop the future.
		{
			let key = AdvisoryKey::from_i64(KEY);
			let mut future = std::pin::pin!(executor.advisory_lock_timeout(
				&key,
				AdvisoryLockMode::Exclusive,
				Duration::from_millis(250),
			));
			let waker = std::task::Waker::noop();
			let mut cx = std::task::Context::from_waker(waker);
			assert!(future.as_mut().poll(&mut cx).is_pending());
		}

		// Assert
		assert!(poisoned.load(Ordering::Acquire));
	}
}
