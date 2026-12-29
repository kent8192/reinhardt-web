//! Detection of transaction escapes.
//!
//! An *atomic scope* is the closure run by `DatabaseConnection::atomic`,
//! `atomic_write`, or `atomic_with_isolation`. While it runs, the task holds one
//! open transaction on one database, and work meant for that transaction has to
//! go through the transaction executor the closure receives.
//!
//! A *transaction escape* is database work done inside an atomic scope that
//! reaches the same database through the connection pool instead. It is not part
//! of the transaction: a rollback does not undo it, it does not see the
//! transaction's uncommitted writes, and it can wait on a lock the transaction
//! holds. That wait never ends on its own, because the transaction is waiting for
//! the closure to return, and the database's deadlock detector cannot see a cycle
//! that runs through the application. With a pool of N connections, N tasks that
//! each escape can also starve the pool.
//!
//! Every [`DatabaseConnection`](crate::backends::DatabaseConnection) operation that takes a
//! connection from the pool (`execute*`, `fetch_*`, `fetch_stream*`, `begin*`, and
//! the query builders it creates) checks whether the calling task is inside an
//! atomic scope on the same database. A row stream takes its connection when it
//! is first polled, so `fetch_stream*` checks at that poll rather than when the
//! stream is created. What happens then is decided by the process-wide
//! [`TransactionEscapePolicy`]. Work on another database is not an escape.
//!
//! Work that has to run outside the transaction on purpose, such as an audit
//! record that must survive a rollback, is *independent work*: wrap it in
//! [`independent`].
//!
//! # Not detected
//!
//! - Work in a task spawned from the closure. Task-local state is not inherited
//!   by spawned tasks, so `tokio::spawn(..)` followed by awaiting the handle can
//!   still wait on the transaction's locks.
//! - Raw pool access through a backend's `pool()` accessor, or direct calls on the
//!   [`DatabaseBackend`] trait object.
//! - A second, separately created connection to the same database server, such
//!   as a `backends::DatabaseConnection` registered in DI that was connected on
//!   its own instead of cloned from the connection the ORM uses.
//! - Transactions opened without a closure, such as
//!   [`DatabaseConnection::begin`](crate::backends::DatabaseConnection::begin), which cannot
//!   scope task-local state over the caller's code.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Weak};
use std::task::{Context, Poll};

use futures::Stream;

use super::backend::DatabaseBackend;
use super::error::{DatabaseError, DatabaseErrorKind, Result};
use super::types::{Row, RowStream};

/// The tracing target of transaction escape events.
///
/// Each escape under [`TransactionEscapePolicy::Warn`] or
/// [`TransactionEscapePolicy::Error`] emits one `WARN` event with this target and
/// the fields `database`, `operation`, and `policy`. A `backtrace` field is added
/// when `RUST_BACKTRACE` or `RUST_LIB_BACKTRACE` enables capture. Count these
/// events with a `tracing` layer to monitor escapes.
pub const TRANSACTION_ESCAPE_TARGET: &str = "reinhardt::db::transaction_escape";

/// What to do when a task escapes its atomic scope.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TransactionEscapePolicy {
	/// Run the work without reporting it.
	Off,
	/// Run the work and emit a `WARN` event with target
	/// [`TRANSACTION_ESCAPE_TARGET`].
	#[default]
	Warn,
	/// Emit the event and fail with [`DatabaseErrorKind::TransactionEscape`]
	/// before a pooled connection is taken.
	Error,
}

impl TransactionEscapePolicy {
	fn as_str(self) -> &'static str {
		match self {
			Self::Off => "off",
			Self::Warn => "warn",
			Self::Error => "error",
		}
	}

	fn to_u8(self) -> u8 {
		match self {
			Self::Off => 0,
			Self::Warn => 1,
			Self::Error => 2,
		}
	}

	fn from_u8(value: u8) -> Self {
		match value {
			0 => Self::Off,
			2 => Self::Error,
			_ => Self::Warn,
		}
	}
}

static POLICY: AtomicU8 = AtomicU8::new(1);

/// Sets the process-wide transaction escape policy and returns the previous one.
///
/// The default is [`TransactionEscapePolicy::Warn`] in every build profile.
///
/// # Examples
///
/// ```
/// use reinhardt_db::backends::{TransactionEscapePolicy, set_transaction_escape_policy};
///
/// let previous = set_transaction_escape_policy(TransactionEscapePolicy::Error);
/// assert_eq!(previous, TransactionEscapePolicy::Warn);
/// ```
pub fn set_transaction_escape_policy(policy: TransactionEscapePolicy) -> TransactionEscapePolicy {
	TransactionEscapePolicy::from_u8(POLICY.swap(policy.to_u8(), Ordering::Relaxed))
}

/// Returns the process-wide transaction escape policy.
pub fn transaction_escape_policy() -> TransactionEscapePolicy {
	TransactionEscapePolicy::from_u8(POLICY.load(Ordering::Relaxed))
}

/// The database an atomic scope holds a transaction on.
///
/// It holds a weak reference to the backend that opened the transaction. A weak
/// reference keeps the allocation from being reused while the scope lasts, so a
/// different backend can never be mistaken for this one.
#[derive(Clone)]
pub(crate) struct AtomicScopeDatabase(Weak<dyn DatabaseBackend>);

impl std::fmt::Debug for AtomicScopeDatabase {
	fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		formatter.debug_tuple("AtomicScopeDatabase").finish()
	}
}

impl AtomicScopeDatabase {
	// Matches its callers: the ORM transaction scopes and the PostgreSQL session locks.
	#[cfg(any(test, feature = "orm", feature = "postgres"))]
	pub(crate) fn of(backend: &Arc<dyn DatabaseBackend>) -> Self {
		Self(Arc::downgrade(backend))
	}

	fn is(&self, backend: &Arc<dyn DatabaseBackend>) -> bool {
		std::ptr::addr_eq(self.0.as_ptr(), Arc::as_ptr(backend))
	}
}

/// The atomic scopes the current task is inside.
#[derive(Clone, Default)]
struct AtomicScopes {
	/// The databases with an open transaction, outermost first.
	databases: Vec<AtomicScopeDatabase>,
	/// Whether the task is inside an atomic scope at all. A scope whose database
	/// is unknown sets this flag without adding to `databases`.
	active: bool,
}

tokio::task_local! {
	static ATOMIC_SCOPES: AtomicScopes;
}

/// Runs `future` as an atomic scope on `database`.
///
/// Scopes nest: work inside an inner scope is still checked against the
/// databases of the outer scopes.
pub(crate) async fn within_atomic_scope<F: Future>(
	database: Option<AtomicScopeDatabase>,
	future: F,
) -> F::Output {
	let mut scopes = ATOMIC_SCOPES.try_with(Clone::clone).unwrap_or_default();
	scopes.active = true;
	scopes.databases.extend(database);
	ATOMIC_SCOPES.scope(scopes, future).await
}

/// Runs `future` as independent work: outside every atomic scope of the
/// current task.
///
/// Use it for work that must not join the open transaction, such as an audit
/// record that has to survive a rollback. It takes its own pooled connection
/// and is not reported as a transaction escape. An atomic block opened inside
/// it starts a new atomic scope.
///
/// # Examples
///
/// ```no_run
/// # async fn example(
/// #     db: reinhardt_db::DatabaseConnection,
/// # ) -> reinhardt_core::exception::Result<()> {
/// use reinhardt_db::backends::independent;
///
/// db.atomic(async |transaction| {
///     // ... work through `transaction` ...
///     independent(db.execute("INSERT INTO audit_log (event) VALUES ('attempt')", vec![]))
///         .await?;
///     Ok::<_, reinhardt_core::exception::Error>(())
/// })
/// .await
/// # }
/// ```
pub async fn independent<F: Future>(future: F) -> F::Output {
	ATOMIC_SCOPES.scope(AtomicScopes::default(), future).await
}

/// Returns whether the current task is inside an atomic scope.
///
/// It is `false` inside [`independent`] and inside transactions opened without
/// a closure, such as [`DatabaseConnection::begin`](crate::backends::DatabaseConnection::begin).
/// Use it to apply the same rule to other work that must not wait while a
/// transaction is open, such as calls to external services.
///
/// # Examples
///
/// ```
/// use reinhardt_db::backends::in_atomic_scope;
///
/// assert!(!in_atomic_scope());
/// ```
pub fn in_atomic_scope() -> bool {
	ATOMIC_SCOPES
		.try_with(|scopes| scopes.active)
		.unwrap_or(false)
}

/// The kind of pool operation a transaction escape attempted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EscapeOperation {
	/// A statement run for its affected-row count.
	Execute,
	/// A query run for its rows, including row streams.
	Fetch,
	/// A new transaction.
	Begin,
}

impl EscapeOperation {
	fn as_str(self) -> &'static str {
		match self {
			Self::Execute => "execute",
			Self::Fetch => "fetch",
			Self::Begin => "begin",
		}
	}
}

/// Applies the process-wide policy if `backend` is the database of an atomic
/// scope the current task is inside.
pub(crate) fn check(backend: &Arc<dyn DatabaseBackend>, operation: EscapeOperation) -> Result<()> {
	if !is_escape(backend) {
		return Ok(());
	}
	report(transaction_escape_policy(), backend.as_ref(), operation)
}

/// Defers the transaction escape check for `rows` until the stream yields its
/// first `Poll::Ready`, retaining the check across `Poll::Pending` polls (such
/// as waiting for a saturated pool slot).
pub(crate) fn check_stream_on_poll<'a>(
	backend: &'a Arc<dyn DatabaseBackend>,
	rows: RowStream<'a>,
) -> RowStream<'a> {
	Box::pin(TransactionEscapeStream {
		backend,
		inner: Some(rows),
		started: false,
		reported_escape: false,
	})
}

struct TransactionEscapeStream<'a> {
	backend: &'a Arc<dyn DatabaseBackend>,
	inner: Option<RowStream<'a>>,
	started: bool,
	reported_escape: bool,
}

impl Stream for TransactionEscapeStream<'_> {
	type Item = Result<Row>;

	fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
		let this = self.get_mut();
		let Some(inner) = this.inner.as_mut() else {
			return Poll::Ready(None);
		};
		if !this.started && !this.reported_escape && is_escape(this.backend) {
			let policy = transaction_escape_policy();
			if let Err(error) = report(policy, this.backend.as_ref(), EscapeOperation::Fetch) {
				// Drop the inner stream immediately so any pending pool checkout is cancelled.
				this.inner = None;
				return Poll::Ready(Some(Err(error)));
			}
			if policy == TransactionEscapePolicy::Warn {
				this.reported_escape = true;
			}
		}
		match inner.as_mut().poll_next(cx) {
			Poll::Pending => Poll::Pending,
			Poll::Ready(item) => {
				this.started = true;
				if item.is_none() {
					this.inner = None;
				}
				Poll::Ready(item)
			}
		}
	}
}

/// Returns whether work on `backend` would escape an enclosing atomic scope.
fn is_escape(backend: &Arc<dyn DatabaseBackend>) -> bool {
	ATOMIC_SCOPES
		.try_with(|scopes| scopes.databases.iter().any(|database| database.is(backend)))
		.unwrap_or(false)
}

fn report(
	policy: TransactionEscapePolicy,
	backend: &dyn DatabaseBackend,
	operation: EscapeOperation,
) -> Result<()> {
	if policy == TransactionEscapePolicy::Off {
		return Ok(());
	}
	let database = database_label(backend);
	let backtrace = std::backtrace::Backtrace::capture();
	if backtrace.status() == std::backtrace::BacktraceStatus::Captured {
		tracing::warn!(
			target: TRANSACTION_ESCAPE_TARGET,
			database = %database,
			operation = operation.as_str(),
			policy = policy.as_str(),
			backtrace = %backtrace,
			"{ESCAPE_MESSAGE}"
		);
	} else {
		tracing::warn!(
			target: TRANSACTION_ESCAPE_TARGET,
			database = %database,
			operation = operation.as_str(),
			policy = policy.as_str(),
			"{ESCAPE_MESSAGE}"
		);
	}
	if policy == TransactionEscapePolicy::Error {
		return Err(DatabaseError::new(
			DatabaseErrorKind::TransactionEscape,
			format!(
				"{ESCAPE_MESSAGE} (database: {database}, operation: {})",
				operation.as_str()
			),
		)
		.into());
	}
	Ok(())
}

const ESCAPE_MESSAGE: &str = "Database work reached the connection pool while an atomic \
	transaction on the same database is open; run it through the transaction executor, or \
	wrap deliberate out-of-transaction work in `independent(..)`";

/// Names a database by backend, host, and database name, without credentials.
fn database_label(backend: &dyn DatabaseBackend) -> String {
	#[cfg(feature = "postgres")]
	if let Some(postgres) = backend
		.as_any()
		.downcast_ref::<super::dialect::PostgresBackend>()
	{
		let options = postgres.pool().connect_options();
		return format!(
			"postgres {}:{}/{}",
			options.get_host(),
			options.get_port(),
			options.get_database().unwrap_or_default()
		);
	}
	#[cfg(feature = "mysql")]
	if let Some(mysql) = backend
		.as_any()
		.downcast_ref::<super::dialect::MySqlBackend>()
	{
		let options = mysql.pool().connect_options();
		return format!(
			"mysql {}:{}/{}",
			options.get_host(),
			options.get_port(),
			options.get_database().unwrap_or_default()
		);
	}
	#[cfg(feature = "sqlite")]
	if let Some(sqlite) = backend
		.as_any()
		.downcast_ref::<super::dialect::SqliteBackend>()
	{
		return format!(
			"sqlite {}",
			sqlite.pool().connect_options().get_filename().display()
		);
	}
	format!("{:?}", backend.database_type()).to_lowercase()
}

#[cfg(test)]
mod tests {
	use std::sync::Mutex;

	use rstest::rstest;
	use tracing::field::{Field, Visit};
	use tracing_subscriber::layer::{Context, SubscriberExt};
	use tracing_subscriber::{Layer, Registry};

	use super::*;
	use crate::backends::types::{DatabaseType, QueryResult, QueryValue, Row, TransactionExecutor};

	struct NoopBackend;

	#[async_trait::async_trait]
	impl DatabaseBackend for NoopBackend {
		fn database_type(&self) -> DatabaseType {
			DatabaseType::Sqlite
		}

		fn placeholder(&self, index: usize) -> String {
			format!("?{index}")
		}

		fn supports_returning(&self) -> bool {
			false
		}

		fn supports_on_conflict(&self) -> bool {
			false
		}

		async fn execute(&self, _sql: &str, _params: Vec<QueryValue>) -> Result<QueryResult> {
			unreachable!("the escape check never runs statements")
		}

		async fn fetch_one(&self, _sql: &str, _params: Vec<QueryValue>) -> Result<Row> {
			unreachable!("the escape check never runs statements")
		}

		async fn fetch_all(&self, _sql: &str, _params: Vec<QueryValue>) -> Result<Vec<Row>> {
			unreachable!("the escape check never runs statements")
		}

		async fn fetch_optional(
			&self,
			_sql: &str,
			_params: Vec<QueryValue>,
		) -> Result<Option<Row>> {
			unreachable!("the escape check never runs statements")
		}

		async fn begin(&self) -> Result<Box<dyn TransactionExecutor>> {
			unreachable!("the escape check never opens transactions")
		}

		fn as_any(&self) -> &dyn std::any::Any {
			self
		}
	}

	fn backend() -> Arc<dyn DatabaseBackend> {
		Arc::new(NoopBackend)
	}

	#[derive(Debug, Default, Clone, PartialEq, Eq)]
	struct EscapeEvent {
		database: String,
		operation: String,
		policy: String,
	}

	impl Visit for EscapeEvent {
		fn record_str(&mut self, field: &Field, value: &str) {
			self.record_debug(field, &value);
		}

		fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
			let value = format!("{value:?}").trim_matches('"').to_owned();
			match field.name() {
				"database" => self.database = value,
				"operation" => self.operation = value,
				"policy" => self.policy = value,
				_ => {}
			}
		}
	}

	#[derive(Clone, Default)]
	struct EscapeEvents(Arc<Mutex<Vec<EscapeEvent>>>);

	impl<S: tracing::Subscriber> Layer<S> for EscapeEvents {
		fn on_event(&self, event: &tracing::Event<'_>, _context: Context<'_, S>) {
			if event.metadata().target() == TRANSACTION_ESCAPE_TARGET {
				let mut escape = EscapeEvent::default();
				event.record(&mut escape);
				self.0.lock().unwrap().push(escape);
			}
		}
	}

	impl EscapeEvents {
		fn recorded(&self) -> Vec<EscapeEvent> {
			self.0.lock().unwrap().clone()
		}
	}

	#[rstest]
	#[tokio::test]
	async fn in_atomic_scope_is_true_only_inside_a_scope() {
		// Arrange
		let database = AtomicScopeDatabase::of(&backend());

		// Act
		let outside = in_atomic_scope();
		let (inside, inside_independent, nested_in_independent) =
			within_atomic_scope(Some(database), async {
				let inside = in_atomic_scope();
				let (inside_independent, nested) = independent(async {
					(
						in_atomic_scope(),
						within_atomic_scope(None, async { in_atomic_scope() }).await,
					)
				})
				.await;
				(inside, inside_independent, nested)
			})
			.await;

		// Assert
		assert!(!outside);
		assert!(inside);
		assert!(!inside_independent);
		assert!(nested_in_independent);
	}

	#[rstest]
	#[tokio::test]
	async fn spawned_tasks_do_not_inherit_the_scope() {
		// Arrange
		let database = AtomicScopeDatabase::of(&backend());

		// Act
		let in_spawned_task = within_atomic_scope(Some(database), async {
			tokio::spawn(async { in_atomic_scope() }).await.unwrap()
		})
		.await;

		// Assert
		assert!(!in_spawned_task);
	}

	#[rstest]
	#[tokio::test]
	async fn only_the_databases_of_enclosing_scopes_are_escapes() {
		// Arrange
		let outer = backend();
		let inner = backend();
		let unrelated = backend();

		// Act
		let (outer_escape, inner_escape, unrelated_escape, independent_escape) =
			within_atomic_scope(Some(AtomicScopeDatabase::of(&outer)), async {
				within_atomic_scope(Some(AtomicScopeDatabase::of(&inner)), async {
					(
						is_escape(&outer),
						is_escape(&inner),
						is_escape(&unrelated),
						independent(async { is_escape(&outer) }).await,
					)
				})
				.await
			})
			.await;
		let after_scope = is_escape(&outer);

		// Assert
		assert!(outer_escape);
		assert!(inner_escape);
		assert!(!unrelated_escape);
		assert!(!independent_escape);
		assert!(!after_scope);
	}

	#[rstest]
	#[tokio::test]
	async fn a_scope_with_an_unknown_database_flags_nothing() {
		// Arrange
		let backend = backend();

		// Act
		let (active, escape) =
			within_atomic_scope(None, async { (in_atomic_scope(), is_escape(&backend)) }).await;

		// Assert
		assert!(active);
		assert!(!escape);
	}

	#[rstest]
	#[case::off(TransactionEscapePolicy::Off, false, Vec::new())]
	#[case::warn(TransactionEscapePolicy::Warn, false, vec!["warn"])]
	#[case::error(TransactionEscapePolicy::Error, true, vec!["error"])]
	fn report_applies_the_policy(
		#[case] policy: TransactionEscapePolicy,
		#[case] refused: bool,
		#[case] reported_policies: Vec<&str>,
	) {
		// Arrange
		let events = EscapeEvents::default();
		let subscriber = Registry::default().with(events.clone());
		let backend = NoopBackend;

		// Act
		let result = tracing::subscriber::with_default(subscriber, || {
			report(policy, &backend, EscapeOperation::Begin)
		});

		// Assert
		assert_eq!(result.is_err(), refused);
		let expected: Vec<EscapeEvent> = reported_policies
			.into_iter()
			.map(|policy| EscapeEvent {
				database: "sqlite".to_owned(),
				operation: "begin".to_owned(),
				policy: policy.to_owned(),
			})
			.collect();
		assert_eq!(events.recorded(), expected);
	}

	#[rstest]
	fn refusal_names_the_database_and_operation() {
		// Arrange
		let backend = NoopBackend;

		// Act
		let error = report(
			TransactionEscapePolicy::Error,
			&backend,
			EscapeOperation::Execute,
		)
		.expect_err("the error policy refuses");

		// Assert
		assert_eq!(
			error.database_kind(),
			Some(DatabaseErrorKind::TransactionEscape)
		);
		assert!(
			error
				.to_string()
				.ends_with("(database: sqlite, operation: execute)"),
			"unexpected message: {error}"
		);
	}
}
