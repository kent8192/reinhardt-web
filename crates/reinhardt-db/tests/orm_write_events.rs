//! Write events and transaction events dispatched through a registered
//! connection, observed against a real SQLite database.
#![cfg(all(feature = "orm", feature = "sqlite"))]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use reinhardt_core::exception::{DatabaseErrorKind, Error, Result};
use reinhardt_db::orm::connection::{BackendsConnection, DatabaseConnectionLease};
use reinhardt_db::orm::custom_manager::{CreateWithConnOutcome, CustomManager};
use reinhardt_db::orm::events::{
	MAX_CASCADE_DEPTH, TransactionEventContext, TransactionEventListener, TransactionId,
	WriteEventContext, WriteEventListener,
};
use reinhardt_db::orm::manager::Manager;
use reinhardt_db::orm::model::{FieldSelector, Model};
use reinhardt_db::orm::{DatabaseConnection, QuerySet};
use rstest::{fixture, rstest};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

#[derive(Clone)]
struct NoteFields;

impl FieldSelector for NoteFields {
	fn with_alias(self, _alias: &str) -> Self {
		self
	}
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Note {
	id: Option<i64>,
	title: String,
}

impl Model for Note {
	type PrimaryKey = i64;
	type Fields = NoteFields;
	type Objects = Manager<Self>;

	fn table_name() -> &'static str {
		"notes"
	}

	fn new_fields() -> Self::Fields {
		NoteFields
	}

	fn primary_key(&self) -> Option<Self::PrimaryKey> {
		self.id
	}

	fn set_primary_key(&mut self, value: Self::PrimaryKey) {
		self.id = Some(value);
	}
}

/// A model whose custom manager rewrites the title before saving.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct HookedNote {
	id: Option<i64>,
	title: String,
}

#[derive(Default)]
struct HookedNoteManager;

impl CustomManager for HookedNoteManager {
	type Model = HookedNote;

	fn new() -> Self {
		Self
	}

	fn before_save(&self, model: &mut HookedNote) -> Result<()> {
		model.title = format!("hooked-{}", model.title);
		Ok(())
	}
}

impl Model for HookedNote {
	type PrimaryKey = i64;
	type Fields = NoteFields;
	type Objects = HookedNoteManager;

	fn table_name() -> &'static str {
		"hooked_notes"
	}

	fn new_fields() -> Self::Fields {
		NoteFields
	}

	fn primary_key(&self) -> Option<Self::PrimaryKey> {
		self.id
	}

	fn set_primary_key(&mut self, value: Self::PrimaryKey) {
		self.id = Some(value);
	}
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct AuditEntry {
	id: Option<i64>,
	message: String,
}

impl Model for AuditEntry {
	type PrimaryKey = i64;
	type Fields = NoteFields;
	type Objects = Manager<Self>;

	fn table_name() -> &'static str {
		"audit_entries"
	}

	fn new_fields() -> Self::Fields {
		NoteFields
	}

	fn primary_key(&self) -> Option<Self::PrimaryKey> {
		self.id
	}

	fn set_primary_key(&mut self, value: Self::PrimaryKey) {
		self.id = Some(value);
	}
}

/// An isolated in-memory database; dropping the lease releases it even when
/// an assertion fails.
struct Database {
	_lease: DatabaseConnectionLease,
	connection: DatabaseConnection,
}

#[fixture]
async fn database() -> Database {
	let owner = BackendsConnection::connect("sqlite::memory:")
		.await
		.unwrap();
	let lease = DatabaseConnectionLease::register(owner).unwrap();
	let connection = lease.handle();
	for table in ["notes", "hooked_notes"] {
		connection
			.execute(
				&format!(
					"CREATE TABLE {table} (id INTEGER PRIMARY KEY AUTOINCREMENT, title TEXT NOT NULL)"
				),
				vec![],
			)
			.await
			.unwrap();
	}
	connection
		.execute(
			"CREATE TABLE audit_entries (id INTEGER PRIMARY KEY AUTOINCREMENT, message TEXT NOT NULL)",
			vec![],
		)
		.await
		.unwrap();
	Database {
		_lease: lease,
		connection,
	}
}

async fn count(connection: &DatabaseConnection, table: &str) -> i64 {
	connection
		.query_one(&format!("SELECT COUNT(*) AS count FROM {table}"), vec![])
		.await
		.unwrap()
		.get::<i64>("count")
		.unwrap()
}

type EventLog = Arc<Mutex<Vec<String>>>;

/// Records every write event it receives as `event:primary_key:values`.
struct Recorder {
	log: EventLog,
}

impl Recorder {
	fn push(&self, event: &str, context: &WriteEventContext<'_>, values: Option<&JsonValue>) {
		let primary_key = context
			.primary_key()
			.map_or_else(|| "-".to_owned(), JsonValue::to_string);
		let values = values.map_or_else(|| "-".to_owned(), JsonValue::to_string);
		self.log.lock().unwrap().push(format!(
			"{}:{event}:{primary_key}:{values}",
			context.table()
		));
	}
}

#[async_trait]
impl WriteEventListener for Recorder {
	async fn before_insert(
		&self,
		context: &mut WriteEventContext<'_>,
		values: &JsonValue,
	) -> Result<()> {
		self.push("before_insert", context, Some(values));
		Ok(())
	}

	async fn after_insert(
		&self,
		context: &mut WriteEventContext<'_>,
		stored: &JsonValue,
	) -> Result<()> {
		self.push("after_insert", context, Some(stored));
		Ok(())
	}

	async fn before_update(
		&self,
		context: &mut WriteEventContext<'_>,
		values: &JsonValue,
	) -> Result<()> {
		self.push("before_update", context, Some(values));
		Ok(())
	}

	async fn after_update(
		&self,
		context: &mut WriteEventContext<'_>,
		stored: &JsonValue,
	) -> Result<()> {
		self.push("after_update", context, Some(stored));
		Ok(())
	}

	async fn before_delete(&self, context: &mut WriteEventContext<'_>) -> Result<()> {
		self.push("before_delete", context, None);
		Ok(())
	}

	async fn after_delete(&self, context: &mut WriteEventContext<'_>) -> Result<()> {
		self.push("after_delete", context, None);
		Ok(())
	}
}

fn recorder(connection: &DatabaseConnection) -> EventLog {
	let log = EventLog::default();
	connection
		.event_registry()
		.unwrap()
		.register_write_listener::<Note>(Recorder { log: log.clone() });
	log
}

/// Records the write ids of the before and after insert events.
struct WriteIds {
	ids: Arc<Mutex<Vec<uuid::Uuid>>>,
}

#[async_trait]
impl WriteEventListener for WriteIds {
	async fn before_insert(
		&self,
		context: &mut WriteEventContext<'_>,
		_values: &JsonValue,
	) -> Result<()> {
		self.ids.lock().unwrap().push(context.write_id());
		Ok(())
	}

	async fn after_insert(
		&self,
		context: &mut WriteEventContext<'_>,
		_stored: &JsonValue,
	) -> Result<()> {
		self.ids.lock().unwrap().push(context.write_id());
		Ok(())
	}
}

/// Refuses every insert.
struct RefuseInserts;

#[async_trait]
impl WriteEventListener for RefuseInserts {
	async fn before_insert(
		&self,
		_context: &mut WriteEventContext<'_>,
		_values: &JsonValue,
	) -> Result<()> {
		Err(Error::Validation("notes are read-only".into()))
	}
}

/// Fails after every insert.
struct FailAfterInsert;

#[async_trait]
impl WriteEventListener for FailAfterInsert {
	async fn after_insert(
		&self,
		_context: &mut WriteEventContext<'_>,
		_stored: &JsonValue,
	) -> Result<()> {
		Err(Error::Internal("audit sink unavailable".into()))
	}
}

/// Writes one audit row per inserted note through the lent executor.
struct AuditInserts;

#[async_trait]
impl WriteEventListener for AuditInserts {
	async fn after_insert(
		&self,
		context: &mut WriteEventContext<'_>,
		stored: &JsonValue,
	) -> Result<()> {
		let entry = AuditEntry {
			id: None,
			message: format!("inserted {}", stored["title"].as_str().unwrap_or_default()),
		};
		Manager::<AuditEntry>::new()
			.create_with_conn(context.executor(), &entry)
			.await?;
		Ok(())
	}
}

/// Inserts another note for every note inserted, forever.
struct EndlessCascade;

#[async_trait]
impl WriteEventListener for EndlessCascade {
	async fn after_insert(
		&self,
		context: &mut WriteEventContext<'_>,
		_stored: &JsonValue,
	) -> Result<()> {
		let note = Note {
			id: None,
			title: "again".to_owned(),
		};
		Manager::<Note>::new()
			.create_with_conn(context.executor(), &note)
			.await?;
		Ok(())
	}
}

fn note(title: &str) -> Note {
	Note {
		id: None,
		title: title.to_owned(),
	}
}

#[rstest]
#[tokio::test]
async fn manager_create_dispatches_insert_events(#[future] database: Database) {
	// Arrange
	let database = database.await;
	let log = recorder(&database.connection);
	let mut connection = database.connection;

	// Act
	let created = Manager::<Note>::new()
		.create_with_conn(&mut connection, &note("first"))
		.await
		.unwrap();

	// Assert
	assert_eq!(created.id, Some(1));
	assert_eq!(
		*log.lock().unwrap(),
		vec![
			r#"notes:before_insert:-:{"id":null,"title":"first"}"#.to_owned(),
			r#"notes:after_insert:1:{"id":1,"title":"first"}"#.to_owned(),
		]
	);
}

#[rstest]
#[tokio::test]
async fn before_and_after_events_of_one_write_share_its_write_id(#[future] database: Database) {
	// Arrange
	let database = database.await;
	let ids = Arc::new(Mutex::new(Vec::new()));
	database
		.connection
		.event_registry()
		.unwrap()
		.register_write_listener::<Note>(WriteIds { ids: ids.clone() });
	let mut connection = database.connection;

	// Act
	let mut first = note("first");
	first.save_with_conn(&mut connection).await.unwrap();
	let mut second = note("second");
	second.save_with_conn(&mut connection).await.unwrap();

	// Assert
	let ids = ids.lock().unwrap();
	assert_eq!(ids.len(), 4);
	assert_eq!(ids[0], ids[1]);
	assert_eq!(ids[2], ids[3]);
	assert_ne!(ids[0], ids[2]);
}

#[rstest]
#[tokio::test]
async fn model_save_dispatches_each_event_exactly_once(#[future] database: Database) {
	// Arrange
	let database = database.await;
	let log = recorder(&database.connection);
	let mut connection = database.connection;
	let mut saved = note("draft");

	// Act
	saved.save_with_conn(&mut connection).await.unwrap();
	saved.title = "final".to_owned();
	saved.save_with_conn(&mut connection).await.unwrap();
	saved.delete_with_conn(&mut connection).await.unwrap();

	// Assert
	assert_eq!(
		*log.lock().unwrap(),
		vec![
			r#"notes:before_insert:-:{"id":null,"title":"draft"}"#.to_owned(),
			r#"notes:after_insert:1:{"id":1,"title":"draft"}"#.to_owned(),
			r#"notes:before_update:1:{"id":1,"title":"final"}"#.to_owned(),
			r#"notes:after_update:1:{"id":1,"title":"final"}"#.to_owned(),
			"notes:before_delete:1:-".to_owned(),
			"notes:after_delete:1:-".to_owned(),
		]
	);
}

#[rstest]
#[tokio::test]
async fn deleting_a_missing_row_emits_only_the_before_event(#[future] database: Database) {
	// Arrange
	let database = database.await;
	let log = recorder(&database.connection);
	let mut connection = database.connection;

	// Act
	let result = Manager::<Note>::new()
		.delete_with_conn(&mut connection, 42)
		.await;

	// Assert
	assert!(result.is_ok());
	assert_eq!(
		*log.lock().unwrap(),
		vec!["notes:before_delete:42:-".to_owned()]
	);
}

#[rstest]
#[tokio::test]
async fn before_event_veto_fails_the_write_and_writes_nothing(#[future] database: Database) {
	// Arrange
	let database = database.await;
	database
		.connection
		.event_registry()
		.unwrap()
		.register_write_listener::<Note>(RefuseInserts);
	let mut connection = database.connection;

	// Act
	let error = note("blocked")
		.save_with_conn(&mut connection)
		.await
		.unwrap_err();

	// Assert
	assert_eq!(error.database_kind(), Some(DatabaseErrorKind::Vetoed));
	let source = std::error::Error::source(error.database_error().unwrap())
		.and_then(|source| source.downcast_ref::<Error>())
		.unwrap();
	assert!(matches!(source, Error::Validation(message) if message == "notes are read-only"));
	assert_eq!(count(&connection, "notes").await, 0);
}

#[rstest]
#[tokio::test]
async fn after_event_failure_undoes_the_write(#[future] database: Database) {
	// Arrange
	let database = database.await;
	database
		.connection
		.event_registry()
		.unwrap()
		.register_write_listener::<Note>(FailAfterInsert);
	let mut connection = database.connection;

	// Act
	let error = Manager::<Note>::new()
		.create_with_conn(&mut connection, &note("lost"))
		.await
		.unwrap_err();

	// Assert
	assert!(matches!(error, Error::Internal(ref message) if message == "audit sink unavailable"));
	assert_eq!(count(&connection, "notes").await, 0);
}

#[rstest]
#[tokio::test]
async fn listener_writes_take_effect_with_the_write(#[future] database: Database) {
	// Arrange
	let database = database.await;
	database
		.connection
		.event_registry()
		.unwrap()
		.register_write_listener::<Note>(AuditInserts);
	let mut connection = database.connection;

	// Act
	note("kept").save_with_conn(&mut connection).await.unwrap();

	// Assert
	assert_eq!(count(&connection, "notes").await, 1);
	let audit = connection
		.query_one("SELECT message FROM audit_entries", vec![])
		.await
		.unwrap();
	assert_eq!(
		audit.get::<String>("message").as_deref(),
		Some("inserted kept")
	);
}

#[rstest]
#[tokio::test]
async fn listener_writes_are_undone_with_a_failed_write(#[future] database: Database) {
	// Arrange
	let database = database.await;
	let registry = database.connection.event_registry().unwrap();
	registry.register_write_listener::<Note>(AuditInserts);
	registry.register_write_listener::<Note>(FailAfterInsert);
	let mut connection = database.connection;

	// Act
	let result = note("undone").save_with_conn(&mut connection).await;

	// Assert
	assert!(result.is_err());
	assert_eq!(count(&connection, "notes").await, 0);
	assert_eq!(count(&connection, "audit_entries").await, 0);
}

#[rstest]
#[tokio::test]
async fn writes_in_a_caller_transaction_roll_back_with_it(#[future] database: Database) {
	// Arrange
	let database = database.await;
	database
		.connection
		.event_registry()
		.unwrap()
		.register_write_listener::<Note>(AuditInserts);
	let connection = database.connection;

	// Act
	let result: Result<()> = connection
		.atomic(async |transaction| {
			note("in transaction").save_with_conn(transaction).await?;
			Err(Error::Internal("caller gives up".into()))
		})
		.await;

	// Assert
	assert!(result.is_err());
	assert_eq!(count(&connection, "notes").await, 0);
	assert_eq!(count(&connection, "audit_entries").await, 0);
}

#[rstest]
#[tokio::test]
async fn vetoed_write_inside_a_transaction_keeps_earlier_work(#[future] database: Database) {
	// Arrange
	let database = database.await;
	let registry = database.connection.event_registry().unwrap();
	registry.register_write_listener::<Note>(AuditInserts);
	registry.register_write_listener::<Note>(FailAfterInsert);
	let connection = database.connection;

	// Act
	let result: Result<()> = connection
		.atomic(async |transaction| {
			AuditEntry {
				id: None,
				message: "before".to_owned(),
			}
			.save_with_conn(transaction)
			.await?;
			let failed = note("undone").save_with_conn(transaction).await;
			assert!(failed.is_err());
			Ok(())
		})
		.await;

	// Assert
	result.unwrap();
	assert_eq!(count(&connection, "notes").await, 0);
	assert_eq!(count(&connection, "audit_entries").await, 1);
}

#[rstest]
#[tokio::test]
async fn manager_hook_runs_before_write_events(#[future] database: Database) {
	// Arrange
	let database = database.await;
	let log = EventLog::default();
	database
		.connection
		.event_registry()
		.unwrap()
		.register_write_listener::<HookedNote>(Recorder { log: log.clone() });
	let mut connection = database.connection;
	let mut model = HookedNote {
		id: None,
		title: "plain".to_owned(),
	};

	// Act
	model.save_with_conn(&mut connection).await.unwrap();
	let created = QuerySet::<HookedNote>::new()
		.create_with_conn(
			&mut connection,
			HookedNote {
				id: None,
				title: "queryset".to_owned(),
			},
		)
		.await
		.unwrap();

	// Assert
	assert_eq!(model.title, "hooked-plain");
	assert_eq!(created.title, "hooked-queryset");
	assert_eq!(
		*log.lock().unwrap(),
		vec![
			r#"hooked_notes:before_insert:-:{"id":null,"title":"hooked-plain"}"#.to_owned(),
			r#"hooked_notes:after_insert:1:{"id":1,"title":"hooked-plain"}"#.to_owned(),
			r#"hooked_notes:before_insert:-:{"id":null,"title":"hooked-queryset"}"#.to_owned(),
			r#"hooked_notes:after_insert:2:{"id":2,"title":"hooked-queryset"}"#.to_owned(),
		]
	);
}

#[rstest]
#[tokio::test]
async fn executor_writes_dispatch_events(#[future] database: Database) {
	// Arrange
	let database = database.await;
	let log = recorder(&database.connection);
	let connection = database.connection;

	// Act
	let saved: Result<Note> = connection
		.atomic(async |transaction| {
			let mut model = note("executor");
			model
				.save_with_executor(transaction)
				.await
				.map_err(Error::from)?;
			model
				.delete_with_executor(transaction)
				.await
				.map_err(Error::from)?;
			Ok(model)
		})
		.await;

	// Assert
	assert_eq!(saved.unwrap().id, Some(1));
	assert_eq!(
		*log.lock().unwrap(),
		vec![
			r#"notes:before_insert:-:{"id":null,"title":"executor"}"#.to_owned(),
			r#"notes:after_insert:1:{"id":1,"title":"executor"}"#.to_owned(),
			"notes:before_delete:1:-".to_owned(),
			"notes:after_delete:1:-".to_owned(),
		]
	);
}

#[rstest]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn events_reach_listeners_from_any_runtime_thread(#[future] database: Database) {
	// Arrange
	let database = database.await;
	let log = recorder(&database.connection);
	let connection = database.connection;

	// Act
	let tasks = (0..4).map(|index| {
		tokio::spawn(async move {
			let mut connection = connection;
			note(&format!("task-{index}"))
				.save_with_conn(&mut connection)
				.await
		})
	});
	for task in tasks.collect::<Vec<_>>() {
		task.await.unwrap().unwrap();
	}

	// Assert
	let log = log.lock().unwrap();
	assert_eq!(log.len(), 8);
	assert_eq!(
		log.iter()
			.filter(|event| event.contains(":after_insert:"))
			.count(),
		4
	);
}

#[rstest]
#[tokio::test]
async fn listener_cascades_fail_beyond_the_depth_limit(#[future] database: Database) {
	// Arrange
	let database = database.await;
	database
		.connection
		.event_registry()
		.unwrap()
		.register_write_listener::<Note>(EndlessCascade);
	let mut connection = database.connection;

	// Act
	let error = note("seed")
		.save_with_conn(&mut connection)
		.await
		.unwrap_err();

	// Assert
	assert_eq!(error.database_kind(), Some(DatabaseErrorKind::Transaction));
	assert!(
		error
			.to_string()
			.contains(&format!("exceeded {MAX_CASCADE_DEPTH} nested writes"))
	);
	assert_eq!(count(&connection, "notes").await, 0);
}

/// Records the transaction lifecycle and optionally refuses commits.
struct TransactionRecorder {
	log: EventLog,
	refuse_commit: bool,
}

#[async_trait]
impl TransactionEventListener for TransactionRecorder {
	async fn after_begin(&self, _context: &mut TransactionEventContext<'_>) -> Result<()> {
		self.log.lock().unwrap().push("after_begin".to_owned());
		Ok(())
	}

	async fn before_commit(&self, _context: &mut TransactionEventContext<'_>) -> Result<()> {
		self.log.lock().unwrap().push("before_commit".to_owned());
		if self.refuse_commit {
			return Err(Error::Validation("not today".into()));
		}
		Ok(())
	}

	async fn after_commit(&self, _transaction_id: TransactionId) -> Result<()> {
		self.log.lock().unwrap().push("after_commit".to_owned());
		Ok(())
	}

	async fn after_rollback(&self, _transaction_id: TransactionId) -> Result<()> {
		self.log.lock().unwrap().push("after_rollback".to_owned());
		Ok(())
	}
}

fn transaction_recorder(connection: &DatabaseConnection, refuse_commit: bool) -> EventLog {
	let log = EventLog::default();
	connection
		.event_registry()
		.unwrap()
		.register_transaction_listener(TransactionRecorder {
			log: log.clone(),
			refuse_commit,
		});
	log
}

#[rstest]
#[tokio::test]
async fn application_transactions_report_their_lifecycle(#[future] database: Database) {
	// Arrange
	let database = database.await;
	let log = transaction_recorder(&database.connection, false);
	let connection = database.connection;

	// Act
	let committed: Result<()> = connection
		.atomic(async |transaction| {
			note("committed").save_with_conn(transaction).await?;
			Ok(())
		})
		.await;
	let rolled_back: Result<()> = connection
		.atomic(async |_transaction| Err(Error::Internal("abandon".into())))
		.await;

	// Assert
	committed.unwrap();
	assert!(rolled_back.is_err());
	assert_eq!(
		*log.lock().unwrap(),
		vec![
			"after_begin",
			"before_commit",
			"after_commit",
			"after_begin",
			"after_rollback"
		]
	);
}

#[rstest]
#[tokio::test]
async fn write_units_report_no_transaction_events(#[future] database: Database) {
	// Arrange
	let database = database.await;
	let log = transaction_recorder(&database.connection, false);
	database
		.connection
		.event_registry()
		.unwrap()
		.register_write_listener::<Note>(AuditInserts);
	let mut connection = database.connection;

	// Act
	note("unit").save_with_conn(&mut connection).await.unwrap();

	// Assert
	assert!(log.lock().unwrap().is_empty());
	assert_eq!(count(&connection, "audit_entries").await, 1);
}

#[rstest]
#[tokio::test]
async fn before_commit_veto_rolls_the_transaction_back(#[future] database: Database) {
	// Arrange
	let database = database.await;
	let log = transaction_recorder(&database.connection, true);
	let connection = database.connection;

	// Act
	let result: Result<()> = connection
		.atomic(async |transaction| {
			note("refused").save_with_conn(transaction).await?;
			Ok(())
		})
		.await;

	// Assert
	assert_eq!(
		result.unwrap_err().database_kind(),
		Some(DatabaseErrorKind::Vetoed)
	);
	assert_eq!(count(&connection, "notes").await, 0);
	assert_eq!(
		*log.lock().unwrap(),
		vec!["after_begin", "before_commit", "after_rollback"]
	);
}

#[rstest]
#[tokio::test]
async fn set_writes_emit_no_write_events(#[future] database: Database) {
	// Arrange
	let database = database.await;
	let log = recorder(&database.connection);
	let mut connection = database.connection;

	// Act
	let created = Manager::<Note>::new()
		.bulk_create_with_conn(
			&mut connection,
			vec![note("one"), note("two")],
			None,
			false,
			false,
		)
		.await
		.unwrap();

	// Assert
	assert_eq!(created.len(), 2);
	assert_eq!(count(&connection, "notes").await, 2);
	assert!(log.lock().unwrap().is_empty());
}

#[rstest]
#[tokio::test]
async fn clones_made_before_registration_share_the_registry() {
	// Arrange
	let owner = BackendsConnection::connect("sqlite::memory:")
		.await
		.unwrap();
	let early_clone = owner.clone();
	let lease = DatabaseConnectionLease::register(owner).unwrap();
	let connection = lease.handle();
	connection
		.execute(
			"CREATE TABLE notes (id INTEGER PRIMARY KEY AUTOINCREMENT, title TEXT NOT NULL)",
			vec![],
		)
		.await
		.unwrap();
	let writes = recorder(&connection);
	let transactions = transaction_recorder(&connection, false);

	// Act
	let mut transaction = early_clone.begin().await.unwrap();
	note("clone")
		.save_with_executor(&mut *transaction)
		.await
		.unwrap();
	transaction.commit().await.unwrap();

	// Assert
	assert_eq!(writes.lock().unwrap().len(), 2);
	assert_eq!(
		*transactions.lock().unwrap(),
		vec!["after_begin", "before_commit", "after_commit"]
	);
	assert_eq!(count(&connection, "notes").await, 1);
}

/// Stores titles in an integer column, so a numeric title reads back as a
/// number that does not decode into the model's `String` field.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct MistypedNote {
	id: Option<i64>,
	title: String,
}

impl Model for MistypedNote {
	type PrimaryKey = i64;
	type Fields = NoteFields;
	type Objects = Manager<Self>;

	fn table_name() -> &'static str {
		"mistyped_notes"
	}

	fn new_fields() -> Self::Fields {
		NoteFields
	}

	fn primary_key(&self) -> Option<Self::PrimaryKey> {
		self.id
	}

	fn set_primary_key(&mut self, value: Self::PrimaryKey) {
		self.id = Some(value);
	}
}

struct IgnoreWrites;

#[async_trait]
impl WriteEventListener for IgnoreWrites {}

#[rstest]
#[case::without_listeners(false, 1)]
#[case::with_listeners(true, 0)]
#[tokio::test]
async fn an_undone_insert_is_reported_as_failed_before_insert(
	#[future] database: Database,
	#[case] listened: bool,
	#[case] rows_after: i64,
) {
	// Arrange
	let database = database.await;
	let mut connection = database.connection;
	connection
		.execute(
			"CREATE TABLE mistyped_notes (id INTEGER PRIMARY KEY AUTOINCREMENT, title INTEGER NOT NULL)",
			vec![],
		)
		.await
		.unwrap();
	if listened {
		connection
			.event_registry()
			.unwrap()
			.register_write_listener::<MistypedNote>(IgnoreWrites);
	}
	let model = MistypedNote {
		id: None,
		title: "123".to_owned(),
	};

	// Act
	let outcome = Manager::<MistypedNote>::new()
		.create_with_conn_outcome(&mut connection, &model)
		.await;

	// Assert
	match outcome {
		CreateWithConnOutcome::FailedBeforeInsert(_) => assert!(listened),
		CreateWithConnOutcome::FailedAfterInsert(_) => assert!(!listened),
		CreateWithConnOutcome::Created(created) => panic!("unexpected decode success: {created:?}"),
	}
	assert_eq!(count(&connection, "mistyped_notes").await, rows_after);
}
