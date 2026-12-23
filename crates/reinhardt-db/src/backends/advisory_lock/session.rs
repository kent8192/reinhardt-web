//! Session-scoped advisory locks held by [`AdvisoryLockGuard`].
//!
//! A session-level advisory lock belongs to the database session that took it
//! and outlives transactions. The guard therefore keeps that session out of the
//! pool for as long as the lock may be held. Every path that might leave the
//! lock behind closes the session instead of returning it, so the server
//! releases the lock with the session.

#[cfg(feature = "orm")]
use std::borrow::Cow;
use std::fmt;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;
use std::time::Duration;

use reinhardt_query::prelude::{Alias, Expr, ExprTrait, Func, IntoIden, Query, SimpleExpr, Values};
use sqlx::pool::PoolConnection;
use sqlx::postgres::{PgConnection, PgPool, PgRow};
use sqlx::{Connection, Postgres, Row as _};
#[cfg(feature = "orm")]
use sqlx::{TransactionManager, postgres::PgTransactionManager};
#[cfg(feature = "orm")]
use tokio::sync::oneshot;

use super::{
	ACQUIRED, AdvisoryKey, AdvisoryLockMode, SETTING, build, is_lock_timeout, lock_timeout_setting,
	select, set_lock_timeout_call,
};
use crate::backends::error::{DatabaseError, DatabaseErrorKind, Result, map_sqlx_error};
use crate::backends::events::ConnectionEventHooks;
use crate::backends::transaction_escape::AtomicScopeDatabase;
use crate::backends::types::RowLockCapabilities;
#[cfg(feature = "orm")]
use crate::backends::types::{DatabaseType, IsolationLevel};

/// Column alias for the number of matching `pg_locks` rows.
const HELD: &str = "held";
/// Column alias for the result of `pg_advisory_unlock_all()`.
const RELEASED: &str = "released";

/// A pooled session kept out of the pool while it may hold session locks.
///
/// Dropping it closes the session, so the server releases every lock that the
/// session holds. Only [`PinnedSession::return_to_pool`] puts it back.
pub(crate) struct PinnedSession {
	connection: PoolConnection<Postgres>,
	reusable: bool,
}

impl PinnedSession {
	async fn acquire(pool: &PgPool) -> Result<Self> {
		let connection = pool.acquire().await.map_err(map_sqlx_error)?;
		Ok(Self {
			connection,
			reusable: false,
		})
	}

	/// Returns the session to the pool.
	///
	/// Call this only when the session holds no session-level advisory lock
	/// and no open transaction.
	fn return_to_pool(mut self) {
		self.reusable = true;
	}
}

impl Drop for PinnedSession {
	fn drop(&mut self) {
		if !self.reusable {
			self.connection.close_on_drop();
		}
	}
}

impl Deref for PinnedSession {
	type Target = PgConnection;

	fn deref(&self) -> &PgConnection {
		&self.connection
	}
}

impl DerefMut for PinnedSession {
	fn deref_mut(&mut self) -> &mut PgConnection {
		&mut self.connection
	}
}

/// An open transaction on a guard's pinned session.
///
/// Ending the transaction sends the session back to the guard. Dropping the
/// transaction, a failed rollback, or a failed commit that cannot be rolled
/// back closes the session instead, because it may still be inside the
/// transaction.
#[cfg(feature = "orm")]
pub(crate) struct PinnedTransaction {
	session: PinnedSession,
	home: oneshot::Sender<PinnedSession>,
}

#[cfg(feature = "orm")]
impl PinnedTransaction {
	async fn begin(
		mut session: PinnedSession,
		home: oneshot::Sender<PinnedSession>,
		isolation: Option<IsolationLevel>,
	) -> Result<Self> {
		let statement =
			isolation.map(|level| Cow::Owned(level.begin_transaction_sql(DatabaseType::Postgres)));
		PgTransactionManager::begin(&mut session, statement)
			.await
			.map_err(map_sqlx_error)?;
		Ok(Self { session, home })
	}

	pub(crate) async fn commit(mut self) -> Result<()> {
		match PgTransactionManager::commit(&mut self.session).await {
			Ok(()) => {
				self.send_home();
				Ok(())
			}
			Err(commit_error) => {
				// A COMMIT that the server rejects, for example on a serialization
				// failure or a deferred constraint, already ends the transaction.
				// Rolling back confirms that the session is idle, so it can go back
				// to the guard with its lock; otherwise it drops here and closes.
				if PgTransactionManager::rollback(&mut self.session)
					.await
					.is_ok()
				{
					self.send_home();
				}
				Err(map_sqlx_error(commit_error).into())
			}
		}
	}

	pub(crate) async fn rollback(mut self) -> Result<()> {
		PgTransactionManager::rollback(&mut self.session)
			.await
			.map_err(map_sqlx_error)?;
		self.send_home();
		Ok(())
	}

	fn send_home(self) {
		// The guard stops waiting only when its `atomic` future is dropped; the
		// session that `send` hands back then drops here and closes.
		let _ = self.home.send(self.session);
	}
}

#[cfg(feature = "orm")]
impl Deref for PinnedTransaction {
	type Target = PgConnection;

	fn deref(&self) -> &PgConnection {
		&self.session
	}
}

#[cfg(feature = "orm")]
impl DerefMut for PinnedTransaction {
	fn deref_mut(&mut self) -> &mut PgConnection {
		&mut self.session
	}
}

/// Where `pg_locks` reports a granted advisory lock.
///
/// PostgreSQL splits a bigint key into its high and low halves in `classid`
/// and `objid` with `objsubid = 1`, and reports a key pair as `classid`,
/// `objid` with `objsubid = 2`. Both columns are unsigned `oid` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LockIdentity {
	classid: i64,
	objid: i64,
	objsubid: i32,
}

impl LockIdentity {
	fn bigint(key: i64) -> Self {
		let bits = key as u64;
		Self {
			classid: (bits >> 32) as i64,
			objid: (bits & u64::from(u32::MAX)) as i64,
			objsubid: 1,
		}
	}

	fn pair(first: i32, second: i32) -> Self {
		Self {
			classid: i64::from(first as u32),
			objid: i64::from(second as u32),
			objsubid: 2,
		}
	}
}

/// Holds a PostgreSQL session-level advisory lock on a dedicated session.
///
/// Created by [`DatabaseConnection::session_advisory_lock`] and its `try_` and
/// bounded-wait variants. The guard keeps one pooled session for as long as
/// the lock is held:
///
/// - [`release`](Self::release) unlocks every session-level advisory lock on
///   that session and returns it to the pool.
/// - Dropping the guard without releasing it closes the session, and the
///   server releases its locks.
/// - [`ensure_held`](Self::ensure_held) confirms through `pg_locks` that the
///   session still holds the lock.
/// - `atomic` (requires the `orm` feature) runs a transaction on the guard's
///   session, so the protected work does not need a second pooled connection.
///
/// Once the session ends, for example because the connection dropped or an
/// `atomic` scope was cancelled, the lock is lost. Further calls then return a
/// [`DatabaseErrorKind::LockLost`] error.
///
/// [`DatabaseConnection::session_advisory_lock`]: crate::backends::DatabaseConnection::session_advisory_lock
#[must_use = "dropping the guard closes its session and releases the lock"]
pub struct AdvisoryLockGuard {
	/// `None` once the session has ended and the lock is lost.
	session: Option<PinnedSession>,
	key: AdvisoryKey,
	mode: AdvisoryLockMode,
	identity: LockIdentity,
	/// Server row-lock capabilities for transactions run through the guard.
	#[cfg(feature = "orm")]
	row_lock_capabilities: Option<RowLockCapabilities>,
	/// Connection event hooks for transactions run through the guard.
	#[cfg(feature = "orm")]
	event_hooks: Option<Arc<dyn ConnectionEventHooks>>,
	/// Owning database tracked for transaction-escape detection during `atomic*`.
	#[cfg(feature = "orm")]
	atomic_scope_database: AtomicScopeDatabase,
}

impl AdvisoryLockGuard {
	async fn new(
		mut session: PinnedSession,
		key: &AdvisoryKey,
		mode: AdvisoryLockMode,
		row_lock_capabilities: Option<RowLockCapabilities>,
		event_hooks: Option<Arc<dyn ConnectionEventHooks>>,
		atomic_scope_database: AtomicScopeDatabase,
	) -> Result<Self> {
		// On failure the session drops and closes, which releases the lock.
		let identity = lock_identity(&mut session, key).await?;
		// Only atomic scopes, which need the `orm` feature, use these fields.
		#[cfg(not(feature = "orm"))]
		let _ = (row_lock_capabilities, event_hooks, atomic_scope_database);
		Ok(Self {
			session: Some(session),
			key: key.clone(),
			mode,
			identity,
			#[cfg(feature = "orm")]
			row_lock_capabilities,
			#[cfg(feature = "orm")]
			event_hooks,
			#[cfg(feature = "orm")]
			atomic_scope_database,
		})
	}

	/// Returns the key this guard locks.
	pub fn key(&self) -> &AdvisoryKey {
		&self.key
	}

	/// Returns the mode this guard holds its key in.
	pub fn mode(&self) -> AdvisoryLockMode {
		self.mode
	}

	/// Confirms that the guard's session still holds the lock.
	///
	/// The check reads `pg_locks` for a granted lock on this key and mode held
	/// by the session's own `pg_backend_pid()`, so it also notices a lock that
	/// raw SQL released. When the check fails, the guard closes its session and
	/// every later call reports the lost lock.
	///
	/// # Errors
	///
	/// Returns [`DatabaseErrorKind::LockLost`] if the lock is no longer held or
	/// the check itself fails; in the second case the underlying error is the
	/// source.
	pub async fn ensure_held(&mut self) -> Result<()> {
		let Some(session) = self.session.as_mut() else {
			return Err(lock_lost());
		};
		let held = is_held(session, self.identity, self.mode).await;
		match held {
			Ok(true) => Ok(()),
			Ok(false) => {
				self.session = None;
				Err(lock_lost())
			}
			Err(error) => {
				self.session = None;
				Err(lock_lost_because(error))
			}
		}
	}

	/// Releases the lock and returns the session to the pool.
	///
	/// This unlocks every session-level advisory lock on the session, not just
	/// the guard's key, so a lock that raw SQL took on the same session does not
	/// stay behind in the pool.
	///
	/// # Errors
	///
	/// Returns [`DatabaseErrorKind::LockLost`] if the lock was already lost,
	/// meaning the work the guard protected may have run without it. Returns the
	/// database error if unlocking fails. In both cases the session is closed
	/// instead of being returned.
	pub async fn release(mut self) -> Result<()> {
		let Some(mut session) = self.session.take() else {
			return Err(lock_lost());
		};
		match is_held(&mut session, self.identity, self.mode).await {
			Ok(true) => {}
			Ok(false) => return Err(lock_lost()),
			Err(error) => return Err(lock_lost_because(error)),
		}
		let unlock_all = SimpleExpr::FunctionCall("pg_advisory_unlock_all".into_iden(), Vec::new());
		execute(&mut session, select(unlock_all, RELEASED)?).await?;
		session.return_to_pool();
		Ok(())
	}
}

#[cfg(feature = "orm")]
impl AdvisoryLockGuard {
	/// Runs `f` in a transaction on the guard's session.
	///
	/// Behaves like [`DatabaseConnection::atomic`](crate::orm::DatabaseConnection::atomic):
	/// a successful callback commits, a callback error rolls back, and a
	/// callback panic rolls back before it resumes. The lock is kept in all of
	/// these cases. A transaction-scoped advisory lock on the guard's own key
	/// is granted at once, because it is requested by the same session.
	///
	/// A COMMIT that the server rejects, for example on a deferred constraint or
	/// a serialization failure, returns that error and keeps the lock, because
	/// the guard confirms with a rollback that the session left the transaction.
	///
	/// # Cancellation
	///
	/// If this future is dropped before the transaction ends, or the session
	/// cannot be confirmed idle after a failed commit or rollback, the guard
	/// closes its session rather than leave it inside a transaction. The lock is
	/// then lost, and [`ensure_held`](Self::ensure_held) and
	/// [`release`](Self::release) report [`DatabaseErrorKind::LockLost`].
	///
	/// # Errors
	///
	/// Returns [`DatabaseErrorKind::LockLost`] if the lock was already lost, the
	/// error from beginning or ending the transaction, or the callback's error.
	pub async fn atomic<F, T, E>(&mut self, f: F) -> std::result::Result<T, E>
	where
		F: for<'txn> std::ops::AsyncFnOnce(
				&'txn mut crate::orm::transaction::AtomicTransaction,
			) -> std::result::Result<T, E>,
		E: std::error::Error + From<reinhardt_core::exception::Error>,
	{
		self.run_atomic(None, false, f).await
	}

	/// Runs `f` in a transaction on the guard's session that acquires write
	/// intent before reading.
	///
	/// See [`atomic`](Self::atomic) for commit, rollback, and cancellation
	/// behavior.
	///
	/// # Errors
	///
	/// Same as [`atomic`](Self::atomic).
	pub async fn atomic_write<F, T, E>(&mut self, f: F) -> std::result::Result<T, E>
	where
		F: for<'txn> std::ops::AsyncFnOnce(
				&'txn mut crate::orm::transaction::AtomicTransaction,
			) -> std::result::Result<T, E>,
		E: std::error::Error + From<reinhardt_core::exception::Error>,
	{
		self.run_atomic(Some(IsolationLevel::ReadCommitted), true, f)
			.await
	}

	/// Runs `f` in a transaction on the guard's session at `level`.
	///
	/// See [`atomic`](Self::atomic) for commit, rollback, and cancellation
	/// behavior.
	///
	/// # Errors
	///
	/// Same as [`atomic`](Self::atomic).
	pub async fn atomic_with_isolation<F, T, E>(
		&mut self,
		level: crate::orm::transaction::IsolationLevel,
		f: F,
	) -> std::result::Result<T, E>
	where
		F: for<'txn> std::ops::AsyncFnOnce(
				&'txn mut crate::orm::transaction::AtomicTransaction,
			) -> std::result::Result<T, E>,
		E: std::error::Error + From<reinhardt_core::exception::Error>,
	{
		self.run_atomic(Some(level.to_backends_level()), false, f)
			.await
	}

	async fn run_atomic<F, T, E>(
		&mut self,
		isolation: Option<IsolationLevel>,
		write_intent: bool,
		f: F,
	) -> std::result::Result<T, E>
	where
		F: for<'txn> std::ops::AsyncFnOnce(
				&'txn mut crate::orm::transaction::AtomicTransaction,
			) -> std::result::Result<T, E>,
		E: std::error::Error + From<reinhardt_core::exception::Error>,
	{
		use crate::orm::transaction::AtomicTransaction;

		let session = self.session.take().ok_or_else(|| E::from(lock_lost()))?;
		let row_lock_capabilities = self.row_lock_capabilities;
		let event_hooks = self.event_hooks.clone();
		let atomic_scope_database = self.atomic_scope_database.clone();
		let (home, returned) = oneshot::channel();
		// Runs on every exit, including unwinding from a callback panic, so the
		// session that the transaction sent home is never left behind.
		let _homecoming = Homecoming {
			slot: &mut self.session,
			returned,
		};
		let transaction = PinnedTransaction::begin(session, home, isolation)
			.await
			.map_err(E::from)?;
		let (executor, commit_rolled_back) = crate::backends::connection::open_pinned_transaction(
			Box::new(
				crate::backends::dialect::postgres::PgTransactionExecutor::pinned(transaction),
			),
			false,
			row_lock_capabilities,
			event_hooks,
			atomic_scope_database.clone(),
		)
		.await
		.map_err(E::from)?;
		let atomic = if write_intent {
			AtomicTransaction::new_write(executor)
		} else {
			AtomicTransaction::new(executor)
		}
		.on_database(atomic_scope_database)
		.with_commit_rolled_back(commit_rolled_back);
		atomic.run(f).await
	}
}

impl fmt::Debug for AdvisoryLockGuard {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter
			.debug_struct("AdvisoryLockGuard")
			.field("key", &self.key)
			.field("mode", &self.mode)
			.field("session_open", &self.session.is_some())
			.finish()
	}
}

/// Puts the session that a guard transaction sent home back into the guard.
///
/// If the transaction ended without sending it, the session was closed and the
/// guard's slot stays empty.
#[cfg(feature = "orm")]
struct Homecoming<'guard> {
	slot: &'guard mut Option<PinnedSession>,
	returned: oneshot::Receiver<PinnedSession>,
}

#[cfg(feature = "orm")]
impl Drop for Homecoming<'_> {
	fn drop(&mut self) {
		*self.slot = self.returned.try_recv().ok();
	}
}

/// Waits until the session lock is granted.
pub(crate) async fn lock_session(
	pool: &PgPool,
	row_lock_capabilities: Option<RowLockCapabilities>,
	event_hooks: Option<Arc<dyn ConnectionEventHooks>>,
	atomic_scope_database: AtomicScopeDatabase,
	key: &AdvisoryKey,
	mode: AdvisoryLockMode,
) -> Result<AdvisoryLockGuard> {
	let mut session = PinnedSession::acquire(pool).await?;
	execute(
		&mut session,
		select(session_lock_call(key, mode), ACQUIRED)?,
	)
	.await?;
	AdvisoryLockGuard::new(
		session,
		key,
		mode,
		row_lock_capabilities,
		event_hooks,
		atomic_scope_database,
	)
	.await
}

/// Takes the session lock only if it is free right now.
pub(crate) async fn try_lock_session(
	pool: &PgPool,
	row_lock_capabilities: Option<RowLockCapabilities>,
	event_hooks: Option<Arc<dyn ConnectionEventHooks>>,
	atomic_scope_database: AtomicScopeDatabase,
	key: &AdvisoryKey,
	mode: AdvisoryLockMode,
) -> Result<Option<AdvisoryLockGuard>> {
	let mut session = PinnedSession::acquire(pool).await?;
	let row = fetch_one(
		&mut session,
		select(session_try_lock_call(key, mode), ACQUIRED)?,
	)
	.await?;
	if !row.try_get::<bool, _>(ACQUIRED).map_err(map_sqlx_error)? {
		session.return_to_pool();
		return Ok(None);
	}
	AdvisoryLockGuard::new(
		session,
		key,
		mode,
		row_lock_capabilities,
		event_hooks,
		atomic_scope_database,
	)
	.await
	.map(Some)
}

/// Waits up to `timeout` for the session lock.
pub(crate) async fn lock_session_timeout(
	pool: &PgPool,
	row_lock_capabilities: Option<RowLockCapabilities>,
	event_hooks: Option<Arc<dyn ConnectionEventHooks>>,
	atomic_scope_database: AtomicScopeDatabase,
	key: &AdvisoryKey,
	mode: AdvisoryLockMode,
	timeout: Duration,
) -> Result<Option<AdvisoryLockGuard>> {
	if timeout.is_zero() {
		// PostgreSQL reads `lock_timeout = 0` as "wait forever".
		return try_lock_session(
			pool,
			row_lock_capabilities,
			event_hooks,
			atomic_scope_database,
			key,
			mode,
		)
		.await;
	}
	let mut session = PinnedSession::acquire(pool).await?;
	if !wait_within(&mut session, key, mode, timeout).await? {
		session.return_to_pool();
		return Ok(None);
	}
	AdvisoryLockGuard::new(
		session,
		key,
		mode,
		row_lock_capabilities,
		event_hooks,
		atomic_scope_database,
	)
	.await
	.map(Some)
}

/// Requests the session lock in a transaction with a local `lock_timeout`.
///
/// A session-level lock outlives the transaction that requested it, while the
/// shortened timeout ends with that transaction, so nothing leaks into the
/// pooled session. Returns `false` when the wait times out.
async fn wait_within(
	session: &mut PgConnection,
	key: &AdvisoryKey,
	mode: AdvisoryLockMode,
	timeout: Duration,
) -> Result<bool> {
	let mut transaction = session.begin().await.map_err(map_sqlx_error)?;
	let attempt = async {
		execute(
			&mut transaction,
			select(
				set_lock_timeout_call(&lock_timeout_setting(timeout)),
				SETTING,
			)?,
		)
		.await?;
		execute(
			&mut transaction,
			select(session_lock_call(key, mode), ACQUIRED)?,
		)
		.await
	}
	.await;
	match attempt {
		Ok(()) => {
			transaction.commit().await.map_err(map_sqlx_error)?;
			Ok(true)
		}
		Err(error) => {
			if is_lock_timeout(&error) {
				transaction.rollback().await.map_err(map_sqlx_error)?;
				Ok(false)
			} else {
				Err(error)
			}
		}
	}
}

fn session_lock_call(key: &AdvisoryKey, mode: AdvisoryLockMode) -> SimpleExpr {
	let function = match mode {
		AdvisoryLockMode::Exclusive => "pg_advisory_lock",
		AdvisoryLockMode::Shared => "pg_advisory_lock_shared",
	};
	SimpleExpr::FunctionCall(function.into_iden(), key.__lock_arguments())
}

fn session_try_lock_call(key: &AdvisoryKey, mode: AdvisoryLockMode) -> SimpleExpr {
	let function = match mode {
		AdvisoryLockMode::Exclusive => "pg_try_advisory_lock",
		AdvisoryLockMode::Shared => "pg_try_advisory_lock_shared",
	};
	SimpleExpr::FunctionCall(function.into_iden(), key.__lock_arguments())
}

/// Evaluates the key on the session to find where `pg_locks` reports it.
///
/// PostgreSQL's advisory lock functions take either one bigint key or two
/// integer keys, so the argument count selects the key space.
async fn lock_identity(session: &mut PgConnection, key: &AdvisoryKey) -> Result<LockIdentity> {
	let arguments = key.__lock_arguments();
	let count = arguments.len();
	let mut statement = Query::select();
	for (index, argument) in arguments.into_iter().enumerate() {
		statement.expr_as(argument, Alias::new(format!("key{index}")));
	}
	let row = fetch_one(session, build(&statement)?).await?;
	match count {
		1 => Ok(LockIdentity::bigint(
			row.try_get::<i64, _>("key0").map_err(map_sqlx_error)?,
		)),
		2 => Ok(LockIdentity::pair(
			row.try_get::<i32, _>("key0").map_err(map_sqlx_error)?,
			row.try_get::<i32, _>("key1").map_err(map_sqlx_error)?,
		)),
		_ => Err(DatabaseError::new(
			DatabaseErrorKind::Query,
			format!("advisory lock keys take one or two arguments, not {count}"),
		)
		.into()),
	}
}

async fn is_held(
	session: &mut PgConnection,
	identity: LockIdentity,
	mode: AdvisoryLockMode,
) -> Result<bool> {
	let mode = match mode {
		AdvisoryLockMode::Exclusive => "ExclusiveLock",
		AdvisoryLockMode::Shared => "ShareLock",
	};
	let statement = Query::select()
		.expr_as(
			Func::count(Expr::asterisk().into_simple_expr()),
			Alias::new(HELD),
		)
		.from(Alias::new("pg_locks"))
		.and_where(Expr::col(Alias::new("locktype")).eq("advisory"))
		.and_where(Expr::col(Alias::new("granted")).eq(true))
		.and_where(Expr::col(Alias::new("pid")).eq(SimpleExpr::FunctionCall(
			"pg_backend_pid".into_iden(),
			Vec::new(),
		)))
		.and_where(
			Expr::col(Alias::new("classid"))
				.cast_as_signed_integer()
				.eq(identity.classid),
		)
		.and_where(
			Expr::col(Alias::new("objid"))
				.cast_as_signed_integer()
				.eq(identity.objid),
		)
		.and_where(Expr::col(Alias::new("objsubid")).eq(identity.objsubid))
		.and_where(Expr::col(Alias::new("mode")).eq(mode))
		.to_owned();
	let row = fetch_one(session, build(&statement)?).await?;
	Ok(row.try_get::<i64, _>(HELD).map_err(map_sqlx_error)? > 0)
}

async fn execute(connection: &mut PgConnection, (sql, values): (String, Values)) -> Result<()> {
	let arguments = crate::backends::generated::postgres::arguments(values)?;
	crate::backends::generated::uncached_postgres_query(connection, &sql, arguments)
		.await
		.map_err(map_sqlx_error)?
		.execute(&mut *connection)
		.await
		.map_err(map_sqlx_error)?;
	Ok(())
}

async fn fetch_one(
	connection: &mut PgConnection,
	(sql, values): (String, Values),
) -> Result<PgRow> {
	let arguments = crate::backends::generated::postgres::arguments(values)?;
	crate::backends::generated::uncached_postgres_query(connection, &sql, arguments)
		.await
		.map_err(map_sqlx_error)?
		.fetch_one(&mut *connection)
		.await
		.map_err(|error| map_sqlx_error(error).into())
}

fn lock_lost() -> reinhardt_core::exception::Error {
	DatabaseError::new(
		DatabaseErrorKind::LockLost,
		"the session that held the advisory lock has ended or released it",
	)
	.into()
}

fn lock_lost_because(cause: reinhardt_core::exception::Error) -> reinhardt_core::exception::Error {
	DatabaseError::new(
		DatabaseErrorKind::LockLost,
		"could not confirm that the advisory lock is still held",
	)
	.with_source(cause)
	.into()
}
