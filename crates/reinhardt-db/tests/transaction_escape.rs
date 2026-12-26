//! Transaction escape detection across atomic scopes and pooled connections.
//!
//! Every test changes the process-wide transaction escape policy, so they run
//! serially and restore the previous policy through [`PolicyGuard`].

#![cfg(all(feature = "orm", feature = "postgres", feature = "sqlite"))]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use reinhardt_core::exception::Error;
use reinhardt_db::backends::{
	DatabaseErrorKind, TRANSACTION_ESCAPE_TARGET, TransactionEscapePolicy, in_atomic_scope,
	independent, set_transaction_escape_policy,
};
use reinhardt_db::orm::OrmExecutor;
use reinhardt_db::orm::connection::{
	BackendsConnection, DatabaseConnection, DatabaseConnectionLease,
};
use reinhardt_db::orm::manager::{Manager, ScopedDatabaseRegistration, install_scoped_database};
use reinhardt_db::orm::model::{FieldSelector, Model};
use rstest::{fixture, rstest};
use serde::{Deserialize, Serialize};
use serial_test::serial;
use tempfile::TempDir;
use testcontainers::{
	ContainerAsync, GenericImage, ImageExt,
	core::{IntoContainerPort, WaitFor},
	runners::AsyncRunner,
};
use tracing::field::{Field, Visit};
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::{Layer, Registry};

const CREATE_ENTRIES: &str =
	"CREATE TABLE escape_entries (id INTEGER PRIMARY KEY, label TEXT NOT NULL)";

/// Restores the previous transaction escape policy when dropped.
struct PolicyGuard(TransactionEscapePolicy);

impl PolicyGuard {
	fn set(policy: TransactionEscapePolicy) -> Self {
		Self(set_transaction_escape_policy(policy))
	}
}

impl Drop for PolicyGuard {
	fn drop(&mut self) {
		set_transaction_escape_policy(self.0);
	}
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct EscapeEntry {
	id: Option<i64>,
	label: String,
}

#[derive(Clone)]
struct EscapeEntryFields;

impl FieldSelector for EscapeEntryFields {
	fn with_alias(self, _alias: &str) -> Self {
		self
	}
}

impl Model for EscapeEntry {
	type PrimaryKey = i64;
	type Fields = EscapeEntryFields;
	type Objects = Manager<Self>;

	fn table_name() -> &'static str {
		"escape_entries"
	}

	fn new_fields() -> Self::Fields {
		EscapeEntryFields
	}

	fn primary_key(&self) -> Option<Self::PrimaryKey> {
		self.id
	}

	fn set_primary_key(&mut self, value: Self::PrimaryKey) {
		self.id = Some(value);
	}
}

fn entry(label: &str) -> EscapeEntry {
	EscapeEntry {
		id: None,
		label: label.to_owned(),
	}
}

/// A SQLite database file registered as the global ORM database.
struct SqliteFixture {
	connection: DatabaseConnection,
	_registration: ScopedDatabaseRegistration,
	_directory: TempDir,
}

fn sqlite_database(directory: &TempDir, name: &str) -> String {
	format!("sqlite:///{}", directory.path().join(name).display())
}

#[fixture]
async fn sqlite_fixture() -> SqliteFixture {
	let directory = tempfile::Builder::new()
		.prefix("reinhardt-transaction-escape-")
		.tempdir_in("/tmp")
		.expect("SQLite temporary directory should be created under /tmp");
	let url = sqlite_database(&directory, "escape.sqlite");
	let registration = install_scoped_database(&url)
		.await
		.expect("SQLite database should be registered");
	let connection = registration.connection();
	connection
		.execute(CREATE_ENTRIES, vec![])
		.await
		.expect("schema should be created");
	SqliteFixture {
		connection,
		_registration: registration,
		_directory: directory,
	}
}

async fn labels(connection: &DatabaseConnection) -> Vec<String> {
	connection
		.query("SELECT label FROM escape_entries ORDER BY id", vec![])
		.await
		.expect("entries should be readable")
		.iter()
		.map(|row| row.get::<String>("label").expect("label should be text"))
		.collect()
}

const INSERT_INSIDE: &str = "INSERT INTO escape_entries (label) VALUES ('inside')";
const INSERT_ESCAPED: &str = "INSERT INTO escape_entries (label) VALUES ('escaped')";
const INSERT_AUDIT: &str = "INSERT INTO escape_entries (label) VALUES ('audit')";
const INSERT_ELSEWHERE: &str = "INSERT INTO escape_entries (label) VALUES ('elsewhere')";
const INSERT_EXISTING: &str = "INSERT INTO escape_entries (label) VALUES ('existing')";

#[rstest]
#[tokio::test]
#[serial(transaction_escape_policy)]
async fn captured_handle_escape_is_refused_and_the_transaction_rolls_back(
	#[future] sqlite_fixture: SqliteFixture,
) {
	// Arrange
	let fixture = sqlite_fixture.await;
	let _policy = PolicyGuard::set(TransactionEscapePolicy::Error);
	let db = fixture.connection;

	// Act
	let result: Result<(), Error> = db
		.atomic(async |transaction| {
			OrmExecutor::execute(transaction, INSERT_INSIDE, vec![]).await?;
			db.execute(INSERT_ESCAPED, vec![]).await?;
			Ok(())
		})
		.await;

	// Assert
	assert_eq!(
		result
			.expect_err("the escape must be refused")
			.database_kind(),
		Some(DatabaseErrorKind::TransactionEscape)
	);
	assert!(labels(&db).await.is_empty());
}

#[rstest]
#[tokio::test]
#[serial(transaction_escape_policy)]
async fn manager_write_without_the_transaction_is_refused(#[future] sqlite_fixture: SqliteFixture) {
	// Arrange
	let fixture = sqlite_fixture.await;
	let _policy = PolicyGuard::set(TransactionEscapePolicy::Error);
	let db = fixture.connection;

	// Act
	let result: Result<EscapeEntry, Error> = db
		.atomic(async |_transaction| {
			Manager::<EscapeEntry>::new()
				.create(&entry("escaped"))
				.await
		})
		.await;

	// Assert
	assert_eq!(
		result
			.expect_err("the escape must be refused")
			.database_kind(),
		Some(DatabaseErrorKind::TransactionEscape)
	);
	assert!(labels(&db).await.is_empty());
}

#[rstest]
#[tokio::test]
#[serial(transaction_escape_policy)]
async fn manager_write_through_the_transaction_is_not_an_escape(
	#[future] sqlite_fixture: SqliteFixture,
) {
	// Arrange
	let fixture = sqlite_fixture.await;
	let _policy = PolicyGuard::set(TransactionEscapePolicy::Error);
	let db = fixture.connection;

	// Act
	let created: Result<EscapeEntry, Error> = db
		.atomic(async |transaction| {
			let manager = Manager::<EscapeEntry>::new();
			transaction
				.atomic(async |savepoint| {
					manager.create_with_conn(savepoint, &entry("saved")).await
				})
				.await
		})
		.await;

	// Assert
	assert_eq!(
		created.expect("the write joins the transaction").label,
		"saved"
	);
	assert_eq!(labels(&db).await, vec!["saved".to_owned()]);
}

#[rstest]
#[tokio::test]
#[serial(transaction_escape_policy)]
async fn second_top_level_atomic_inside_the_scope_is_refused(
	#[future] sqlite_fixture: SqliteFixture,
) {
	// Arrange
	let fixture = sqlite_fixture.await;
	let _policy = PolicyGuard::set(TransactionEscapePolicy::Error);
	let db = fixture.connection;

	// Act
	let result: Result<(), Error> = db
		.atomic(async |_transaction| db.atomic(async |_inner| Ok::<_, Error>(())).await)
		.await;

	// Assert
	assert_eq!(
		result
			.expect_err("opening a second transaction must be refused")
			.database_kind(),
		Some(DatabaseErrorKind::TransactionEscape)
	);
}

#[rstest]
#[tokio::test]
#[serial(transaction_escape_policy)]
async fn independent_work_survives_the_rollback(#[future] sqlite_fixture: SqliteFixture) {
	// Arrange
	let fixture = sqlite_fixture.await;
	let _policy = PolicyGuard::set(TransactionEscapePolicy::Error);
	let db = fixture.connection;

	// Act
	let result: Result<(), Error> = db
		.atomic(async |transaction| {
			// SQLite allows one writer, so the independent write runs before the
			// transaction takes its write lock.
			independent(db.execute(INSERT_AUDIT, vec![])).await?;
			OrmExecutor::execute(transaction, INSERT_INSIDE, vec![]).await?;
			Err(Error::Internal("abort after auditing".to_owned()))
		})
		.await;

	// Assert
	assert!(matches!(result, Err(Error::Internal(message)) if message == "abort after auditing"));
	assert_eq!(labels(&db).await, vec!["audit".to_owned()]);
}

#[rstest]
#[tokio::test]
#[serial(transaction_escape_policy)]
async fn work_on_another_database_is_not_an_escape(#[future] sqlite_fixture: SqliteFixture) {
	// Arrange
	let fixture = sqlite_fixture.await;
	let _policy = PolicyGuard::set(TransactionEscapePolicy::Error);
	let db = fixture.connection;
	let other_directory = tempfile::Builder::new()
		.prefix("reinhardt-transaction-escape-other-")
		.tempdir_in("/tmp")
		.expect("SQLite temporary directory should be created under /tmp");
	let other_url = sqlite_database(&other_directory, "other.sqlite");
	let other_lease = DatabaseConnectionLease::register(
		BackendsConnection::connect_sqlite(&other_url)
			.await
			.expect("second database should open"),
	)
	.expect("second database should register");
	let other = other_lease.handle();
	other
		.execute(CREATE_ENTRIES, vec![])
		.await
		.expect("schema should be created");

	// Act
	let result: Result<(), Error> = db
		.atomic(async |transaction| {
			OrmExecutor::execute(transaction, INSERT_INSIDE, vec![]).await?;
			other.execute(INSERT_ELSEWHERE, vec![]).await?;
			Ok(())
		})
		.await;

	// Assert
	result.expect("work on another database must run");
	assert_eq!(labels(&db).await, vec!["inside".to_owned()]);
	assert_eq!(labels(&other).await, vec!["elsewhere".to_owned()]);
}

#[rstest]
#[tokio::test]
#[serial(transaction_escape_policy)]
async fn in_atomic_scope_follows_the_closure(#[future] sqlite_fixture: SqliteFixture) {
	// Arrange
	let fixture = sqlite_fixture.await;
	let db = fixture.connection;

	// Act
	let before = in_atomic_scope();
	let (inside, inside_independent) = db
		.atomic(async |_transaction| {
			Ok::<_, Error>((
				in_atomic_scope(),
				independent(async { in_atomic_scope() }).await,
			))
		})
		.await
		.expect("the transaction should commit");
	let after = in_atomic_scope();

	// Assert
	assert!(!before);
	assert!(inside);
	assert!(!inside_independent);
	assert!(!after);
}

const SELECT_LABELS: &str = "SELECT label FROM escape_entries";

/// A SQLite database reached through an ORM handle and through a `backends`
/// connection that shares its pool.
struct SharedSqliteFixture {
	orm: DatabaseConnection,
	raw: BackendsConnection,
	_lease: DatabaseConnectionLease,
	_directory: TempDir,
}

#[fixture]
async fn shared_sqlite_fixture() -> SharedSqliteFixture {
	let directory = tempfile::Builder::new()
		.prefix("reinhardt-transaction-escape-shared-")
		.tempdir_in("/tmp")
		.expect("SQLite temporary directory should be created under /tmp");
	let url = sqlite_database(&directory, "shared.sqlite");
	let raw = BackendsConnection::connect_sqlite(&url)
		.await
		.expect("SQLite database should open");
	raw.execute(CREATE_ENTRIES, vec![])
		.await
		.expect("schema should be created");
	raw.execute(INSERT_EXISTING, vec![])
		.await
		.expect("seed row should be written");
	let lease =
		DatabaseConnectionLease::register(raw.clone()).expect("SQLite database should register");
	SharedSqliteFixture {
		orm: lease.handle(),
		raw,
		_lease: lease,
		_directory: directory,
	}
}

#[rstest]
#[tokio::test]
#[serial(transaction_escape_policy)]
async fn stream_created_before_the_scope_is_refused_when_polled_inside_it(
	#[future] shared_sqlite_fixture: SharedSqliteFixture,
) {
	// Arrange
	let fixture = shared_sqlite_fixture.await;
	let _policy = PolicyGuard::set(TransactionEscapePolicy::Error);
	let mut rows = fixture
		.raw
		.fetch_stream(SELECT_LABELS.to_owned(), vec![], 16)
		.expect("creating the stream takes no pooled connection");

	// Act
	let first_item = fixture
		.orm
		.atomic(async |_transaction| Ok::<_, Error>(rows.next().await))
		.await
		.expect("the transaction should commit");

	// Assert
	assert_eq!(
		first_item
			.expect("the stream should yield an item")
			.expect_err("polling inside the scope must be refused")
			.database_kind(),
		Some(DatabaseErrorKind::TransactionEscape)
	);
}

#[rstest]
#[tokio::test]
#[serial(transaction_escape_policy)]
async fn stream_created_inside_the_scope_and_drained_after_it_is_not_an_escape(
	#[future] shared_sqlite_fixture: SharedSqliteFixture,
) {
	// Arrange
	let fixture = shared_sqlite_fixture.await;
	let _policy = PolicyGuard::set(TransactionEscapePolicy::Error);
	let raw = &fixture.raw;

	// Act
	let rows = fixture
		.orm
		.atomic(async |_transaction| raw.fetch_stream(SELECT_LABELS.to_owned(), vec![], 16))
		.await
		.expect("creating a stream inside the scope takes no pooled connection");
	let drained: Vec<String> = rows
		.map(|row| {
			row.expect("draining after the scope is not an escape")
				.get::<String>("label")
				.expect("label should be text")
		})
		.collect()
		.await;

	// Assert
	assert_eq!(drained, vec!["existing".to_owned()]);
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct EscapeEvent {
	operation: String,
	policy: String,
}

impl Visit for EscapeEvent {
	fn record_str(&mut self, field: &Field, value: &str) {
		match field.name() {
			"operation" => self.operation = value.to_owned(),
			"policy" => self.policy = value.to_owned(),
			_ => {}
		}
	}

	fn record_debug(&mut self, _field: &Field, _value: &dyn std::fmt::Debug) {}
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

#[rstest]
#[tokio::test(flavor = "current_thread")]
#[serial(transaction_escape_policy)]
async fn warn_policy_runs_the_escape_and_reports_it(#[future] sqlite_fixture: SqliteFixture) {
	// Arrange
	let fixture = sqlite_fixture.await;
	let _policy = PolicyGuard::set(TransactionEscapePolicy::Warn);
	let db = fixture.connection;
	db.execute(INSERT_EXISTING, vec![])
		.await
		.expect("seed row should be written");
	let events = EscapeEvents::default();
	let _subscriber = tracing::subscriber::set_default(Registry::default().with(events.clone()));

	// Act
	let escaped_rows = db
		.atomic(async |_transaction| {
			db.query("SELECT label FROM escape_entries", vec![])
				.await
				.map(|rows| rows.len())
		})
		.await;

	// Assert
	assert_eq!(escaped_rows.expect("the escape still runs"), 1);
	assert_eq!(
		events.0.lock().unwrap().clone(),
		vec![EscapeEvent {
			operation: "fetch".to_owned(),
			policy: "warn".to_owned(),
		}]
	);
}

struct PostgresFixture {
	connection: DatabaseConnection,
	_lease: DatabaseConnectionLease,
	_container: ContainerAsync<GenericImage>,
}

/// Looks up the mapped port, retrying while Docker publishes it.
async fn postgres_port(container: &ContainerAsync<GenericImage>) -> u16 {
	let mut last_error = None;
	for attempt in 0..8 {
		match container.get_host_port_ipv4(5432).await {
			Ok(port) => return port,
			Err(error) => {
				last_error = Some(error);
				tokio::time::sleep(Duration::from_millis(200 * 2_u64.pow(attempt))).await;
			}
		}
	}
	panic!("PostgreSQL port should be mapped: {last_error:?}");
}

#[fixture]
async fn postgres_fixture() -> PostgresFixture {
	let container = GenericImage::new("postgres", "16-alpine")
		.with_exposed_port(5432.tcp())
		.with_wait_for(WaitFor::message_on_stderr(
			"database system is ready to accept connections",
		))
		.with_startup_timeout(Duration::from_secs(120))
		.with_env_var("POSTGRES_HOST_AUTH_METHOD", "trust")
		.start()
		.await
		.expect("PostgreSQL container should start");
	let port = postgres_port(&container).await;
	let url = format!("postgres://postgres@127.0.0.1:{port}/postgres?sslmode=disable");
	let mut last_error = None;
	for _ in 0..8 {
		match BackendsConnection::connect_postgres(&url).await {
			Ok(owner) => {
				let lease = DatabaseConnectionLease::register(owner)
					.expect("PostgreSQL connection should register");
				return PostgresFixture {
					connection: lease.handle(),
					_lease: lease,
					_container: container,
				};
			}
			Err(error) => {
				last_error = Some(error);
				tokio::time::sleep(Duration::from_millis(500)).await;
			}
		}
	}
	panic!("PostgreSQL should accept connections: {last_error:?}");
}

#[rstest]
#[tokio::test]
#[serial(transaction_escape_policy)]
async fn update_of_a_row_the_transaction_locked_is_refused_instead_of_waiting(
	#[future] postgres_fixture: PostgresFixture,
) {
	// Arrange
	let fixture = postgres_fixture.await;
	let _policy = PolicyGuard::set(TransactionEscapePolicy::Error);
	let db = fixture.connection;
	db.execute(
		"CREATE TABLE escape_locks (id BIGINT PRIMARY KEY, value BIGINT NOT NULL)",
		vec![],
	)
	.await
	.expect("schema should be created");
	db.execute("INSERT INTO escape_locks (id, value) VALUES (1, 1)", vec![])
		.await
		.expect("row should be inserted");

	// Act
	let result = tokio::time::timeout(
		Duration::from_secs(30),
		db.atomic(async |transaction| {
			OrmExecutor::fetch_all(
				transaction,
				"SELECT id FROM escape_locks WHERE id = 1 FOR UPDATE",
				vec![],
			)
			.await?;
			db.execute("UPDATE escape_locks SET value = 2 WHERE id = 1", vec![])
				.await?;
			Ok::<_, Error>(())
		}),
	)
	.await
	.expect("the escape must be refused instead of waiting on the transaction's own lock");

	// Assert
	assert_eq!(
		result
			.expect_err("the escape must be refused")
			.database_kind(),
		Some(DatabaseErrorKind::TransactionEscape)
	);
	let rows = db
		.query("SELECT value FROM escape_locks WHERE id = 1", vec![])
		.await
		.expect("row should be readable");
	assert_eq!(
		rows[0]
			.get::<i64>("value")
			.expect("value should be an integer"),
		1
	);
}

async fn saturated_sqlite_fixture() -> (
	sqlx::SqlitePool,
	BackendsConnection,
	DatabaseConnection,
	DatabaseConnectionLease,
	TempDir,
) {
	use std::str::FromStr;

	let directory = tempfile::Builder::new()
		.prefix("reinhardt-transaction-escape-pending-")
		.tempdir_in("/tmp")
		.expect("SQLite temporary directory should be created under /tmp");
	let url = sqlite_database(&directory, "pending.sqlite");
	let options = sqlx::sqlite::SqliteConnectOptions::from_str(&url)
		.expect("SQLite connect options should parse")
		.create_if_missing(true);
	let pool = sqlx::sqlite::SqlitePoolOptions::new()
		.max_connections(2)
		.connect_with(options)
		.await
		.expect("SQLite pool should open");
	let raw = BackendsConnection::from_sqlite_pool(pool.clone());
	raw.execute(CREATE_ENTRIES, vec![])
		.await
		.expect("schema should be created");
	raw.execute(INSERT_EXISTING, vec![])
		.await
		.expect("seed row should be written");
	let lease =
		DatabaseConnectionLease::register(raw.clone()).expect("SQLite database should register");
	let orm = lease.handle();
	(pool, raw, orm, lease, directory)
}

#[rstest]
#[tokio::test]
#[serial(transaction_escape_policy)]
async fn pending_stream_polled_before_scope_is_refused_when_resumed_inside_scope() {
	use futures::Stream;
	use std::task::{Context, Poll, Waker};

	// Arrange
	let (pool, raw, orm, _lease, _directory) = saturated_sqlite_fixture().await;
	let _policy = PolicyGuard::set(TransactionEscapePolicy::Error);
	let hold_1 = pool.acquire().await.expect("first slot should be acquired");
	let hold_2 = pool
		.acquire()
		.await
		.expect("second slot should be acquired");
	let mut rows = raw
		.fetch_stream(SELECT_LABELS.to_owned(), vec![], 16)
		.expect("creating the stream takes no pooled connection");
	let mut cx = Context::from_waker(Waker::noop());
	assert!(matches!(rows.as_mut().poll_next(&mut cx), Poll::Pending));
	drop((hold_1, hold_2));

	// Act
	let (first_item, after_error) = orm
		.atomic(async |_transaction| Ok::<_, Error>((rows.next().await, rows.next().await)))
		.await
		.expect("the transaction should commit");

	// Assert
	assert_eq!(
		first_item
			.expect("resumed stream should yield an error item")
			.expect_err("resumed stream inside scope must be refused")
			.database_kind(),
		Some(DatabaseErrorKind::TransactionEscape)
	);
	assert!(after_error.is_none());
}

#[rstest]
#[tokio::test(flavor = "current_thread")]
#[serial(transaction_escape_policy)]
async fn pending_stream_resumed_inside_scope_under_warn_emits_one_event() {
	use futures::Stream;
	use std::task::{Context, Poll, Waker};

	// Arrange
	let (pool, raw, orm, _lease, _directory) = saturated_sqlite_fixture().await;
	let _policy = PolicyGuard::set(TransactionEscapePolicy::Warn);
	let events = EscapeEvents::default();
	let _subscriber = tracing::subscriber::set_default(Registry::default().with(events.clone()));
	let hold_1 = pool.acquire().await.expect("first slot should be acquired");
	let hold_2 = pool
		.acquire()
		.await
		.expect("second slot should be acquired");
	let mut rows = raw
		.fetch_stream(SELECT_LABELS.to_owned(), vec![], 16)
		.expect("creating the stream takes no pooled connection");
	let mut cx = Context::from_waker(Waker::noop());
	assert!(matches!(rows.as_mut().poll_next(&mut cx), Poll::Pending));
	drop((hold_1, hold_2));

	// Act
	let label = orm
		.atomic(async |_transaction| {
			let row = rows
				.next()
				.await
				.expect("stream should yield the seeded row")
				.expect("warn policy allows the query to run");
			Ok::<_, Error>(row.get::<String>("label").expect("label should be text"))
		})
		.await
		.expect("the transaction should commit");

	// Assert
	assert_eq!(label, "existing");
	assert_eq!(
		events.0.lock().unwrap().clone(),
		vec![EscapeEvent {
			operation: "fetch".to_owned(),
			policy: "warn".to_owned(),
		}]
	);
}

#[rstest]
#[tokio::test]
#[serial(transaction_escape_policy)]
async fn write_event_listener_escape_is_refused(#[future] sqlite_fixture: SqliteFixture) {
	use async_trait::async_trait;
	use reinhardt_db::orm::events::{WriteEventContext, WriteEventListener};
	use serde_json::Value as JsonValue;

	struct EscapingListener(DatabaseConnection);

	#[async_trait]
	impl WriteEventListener for EscapingListener {
		async fn after_insert(
			&self,
			_context: &mut WriteEventContext<'_>,
			_stored: &JsonValue,
		) -> reinhardt_core::exception::Result<()> {
			self.0.execute(INSERT_ESCAPED, vec![]).await?;
			Ok(())
		}
	}

	// Arrange
	let fixture = sqlite_fixture.await;
	let _policy = PolicyGuard::set(TransactionEscapePolicy::Error);
	let db = fixture.connection;
	db.event_registry()
		.expect("registered connection should have an event registry")
		.register_write_listener::<EscapeEntry>(EscapingListener(db));

	// Act
	let error = Manager::<EscapeEntry>::new()
		.create(&entry("trigger"))
		.await
		.expect_err("escaping from a write-event listener must be refused");

	// Assert
	assert_eq!(
		error.database_kind(),
		Some(DatabaseErrorKind::TransactionEscape)
	);
	assert!(labels(&db).await.is_empty());
}
