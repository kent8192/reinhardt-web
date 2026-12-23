//! Write events and transaction events dispatched through a registered
//! connection, observed against a real SQLite database.
#![cfg(all(feature = "orm", feature = "sqlite"))]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use reinhardt_core::exception::{DatabaseErrorKind, Error, Result};
use reinhardt_db::orm::connection::{BackendsConnection, DatabaseConnectionLease};
use reinhardt_db::orm::custom_manager::{CreateWithConnOutcome, CustomManager};
use reinhardt_db::orm::events::{
	MAX_CASCADE_DEPTH, RelationChangeContext, RelationChangeListener, TransactionEventContext,
	TransactionEventListener, TransactionId, WriteEventContext, WriteEventListener,
};
use reinhardt_db::orm::expressions::{FieldRef, GeneratedModelField};
use reinhardt_db::orm::inspection::{FieldInfo, RelationInfo};
use reinhardt_db::orm::manager::Manager;
use reinhardt_db::orm::model::{FieldSelector, Model};
use reinhardt_db::orm::relationship::RelationshipType;
use reinhardt_db::orm::upsert::UpsertWrite;
use reinhardt_db::orm::{DatabaseConnection, ManyToManyAccessor, QuerySet};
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

	fn relationship_metadata() -> Vec<RelationInfo> {
		vec![
			RelationInfo::new("tags", RelationshipType::ManyToMany, "Tag")
				.with_through_table("note_tags")
				.with_source_field("note_id")
				.with_target_field("tag_id"),
		]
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

/// A model with a unique label, written through typed upserts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Tag {
	id: Option<i64>,
	label: String,
	rank: i32,
}

/// Scales the rank of every tag an upsert creates by ten, so the values a
/// `before_insert` event carries show whether this hook ran first.
#[derive(Default)]
struct TagManager;

impl CustomManager for TagManager {
	type Model = Tag;

	fn new() -> Self {
		Self
	}

	fn before_upsert_write(&self, write: &mut UpsertWrite<'_, Tag>) -> Result<()> {
		if let UpsertWrite::Create(create) = write
			&& let Some(rank) = create.get(Tag::field_rank())?
		{
			create.set(Tag::field_rank(), rank * 10)?;
		}
		Ok(())
	}
}

impl Model for Tag {
	type PrimaryKey = i64;
	type Fields = NoteFields;
	type Objects = TagManager;

	fn table_name() -> &'static str {
		"tags"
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

	fn field_metadata() -> Vec<FieldInfo> {
		vec![
			tag_field("id", true, false),
			tag_field("label", false, true),
			tag_field("rank", false, false),
		]
	}
}

impl Tag {
	fn field_label() -> FieldRef<Self, String, GeneratedModelField> {
		// SAFETY: the name and type match Tag's declared label field.
		unsafe {
			FieldRef::<Self, _, GeneratedModelField>::from_generated_model_field_with_names(
				"label", "label",
			)
		}
	}

	fn field_rank() -> FieldRef<Self, i32, GeneratedModelField> {
		// SAFETY: the name and type match Tag's declared rank field.
		unsafe {
			FieldRef::<Self, _, GeneratedModelField>::from_generated_model_field_with_names(
				"rank", "rank",
			)
		}
	}
}

fn tag_field(name: &str, primary_key: bool, unique: bool) -> FieldInfo {
	FieldInfo {
		name: name.to_owned(),
		field_type: "test".to_owned(),
		nullable: false,
		primary_key,
		unique,
		blank: false,
		editable: true,
		storage_kind: None,
		domain: None,
		default: None,
		db_default: None,
		db_column: None,
		choices: None,
		attributes: HashMap::new(),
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
	connection
		.execute(
			"CREATE TABLE tags (id INTEGER PRIMARY KEY AUTOINCREMENT, label TEXT NOT NULL UNIQUE, rank INTEGER NOT NULL)",
			vec![],
		)
		.await
		.unwrap();
	connection
		.execute(
			"CREATE TABLE note_tags (note_id INTEGER NOT NULL, tag_id INTEGER NOT NULL, PRIMARY KEY (note_id, tag_id))",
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
	record_writes::<Note>(connection)
}

fn record_writes<M: Model>(connection: &DatabaseConnection) -> EventLog {
	let log = EventLog::default();
	connection
		.event_registry()
		.unwrap()
		.register_write_listener::<M>(Recorder { log: log.clone() });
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

/// Inserts the `rust` tag itself before an upsert's INSERT runs, so the
/// upsert loses the insert race to it.
struct ClaimRustTag;

#[async_trait]
impl WriteEventListener for ClaimRustTag {
	async fn before_insert(
		&self,
		context: &mut WriteEventContext<'_>,
		_values: &JsonValue,
	) -> Result<()> {
		context
			.executor()
			.execute_generated(
				(
					"INSERT INTO tags (label, rank) VALUES ('rust', 7)".to_owned(),
					reinhardt_query::Values(Vec::new()),
				),
				None,
			)
			.await?;
		Ok(())
	}
}

/// Records each write event with its write id.
struct EventIds {
	events: Arc<Mutex<Vec<(&'static str, uuid::Uuid)>>>,
}

impl EventIds {
	fn push(&self, event: &'static str, context: &WriteEventContext<'_>) {
		self.events
			.lock()
			.unwrap()
			.push((event, context.write_id()));
	}
}

#[async_trait]
impl WriteEventListener for EventIds {
	async fn before_insert(
		&self,
		context: &mut WriteEventContext<'_>,
		_values: &JsonValue,
	) -> Result<()> {
		self.push("before_insert", context);
		Ok(())
	}

	async fn after_insert(
		&self,
		context: &mut WriteEventContext<'_>,
		_stored: &JsonValue,
	) -> Result<()> {
		self.push("after_insert", context);
		Ok(())
	}

	async fn before_update(
		&self,
		context: &mut WriteEventContext<'_>,
		_values: &JsonValue,
	) -> Result<()> {
		self.push("before_update", context);
		Ok(())
	}

	async fn after_update(
		&self,
		context: &mut WriteEventContext<'_>,
		_stored: &JsonValue,
	) -> Result<()> {
		self.push("after_update", context);
		Ok(())
	}
}

#[rstest]
#[tokio::test]
async fn get_or_create_sends_insert_events_only_when_it_creates(#[future] database: Database) {
	// Arrange
	let database = database.await;
	let log = record_writes::<Tag>(&database.connection);
	let mut connection = database.connection;

	// Act
	let (created, was_created) = Tag::objects()
		.get_or_create()
		.lookup(Tag::field_label(), "rust")
		.default(Tag::field_rank(), 10_i32)
		.execute_with(&mut connection)
		.await
		.unwrap();
	let (found, found_was_created) = Tag::objects()
		.get_or_create()
		.lookup(Tag::field_label(), "rust")
		.default(Tag::field_rank(), 99_i32)
		.execute_with(&mut connection)
		.await
		.unwrap();

	// Assert
	assert!(was_created);
	assert!(!found_was_created);
	assert_eq!(found, created);
	assert_eq!(
		*log.lock().unwrap(),
		vec![
			r#"tags:before_insert:-:{"label":"rust","rank":100}"#.to_owned(),
			r#"tags:after_insert:1:{"id":1,"label":"rust","rank":100}"#.to_owned(),
		]
	);
}

#[rstest]
#[tokio::test]
async fn update_or_create_sends_events_for_the_statements_it_runs(#[future] database: Database) {
	// Arrange
	let database = database.await;
	let log = record_writes::<Tag>(&database.connection);
	let connection = database.connection;

	// Act
	for rank in [1_i32, 2, 2] {
		connection
			.atomic_write(async |transaction| {
				Tag::objects()
					.update_or_create()
					.lookup(Tag::field_label(), "rust")
					.set(Tag::field_rank(), rank)
					.execute_with(transaction)
					.await
			})
			.await
			.unwrap();
	}

	// Assert
	assert_eq!(
		*log.lock().unwrap(),
		vec![
			r#"tags:before_insert:-:{"label":"rust","rank":10}"#.to_owned(),
			r#"tags:after_insert:1:{"id":1,"label":"rust","rank":10}"#.to_owned(),
			r#"tags:before_update:1:{"id":1,"label":"rust","rank":2}"#.to_owned(),
			r#"tags:after_update:1:{"id":1,"label":"rust","rank":2}"#.to_owned(),
		]
	);
}

#[rstest]
#[tokio::test]
async fn get_or_create_that_loses_the_insert_race_sends_no_after_insert(
	#[future] database: Database,
) {
	// Arrange
	let database = database.await;
	let log = record_writes::<Tag>(&database.connection);
	database
		.connection
		.event_registry()
		.unwrap()
		.register_write_listener::<Tag>(ClaimRustTag);
	let mut connection = database.connection;

	// Act
	let (tag, created) = Tag::objects()
		.get_or_create()
		.lookup(Tag::field_label(), "rust")
		.default(Tag::field_rank(), 10_i32)
		.execute_with(&mut connection)
		.await
		.unwrap();

	// Assert
	assert!(!created);
	assert_eq!(tag.rank, 7);
	assert_eq!(count(&connection, "tags").await, 1);
	assert_eq!(
		*log.lock().unwrap(),
		vec![r#"tags:before_insert:-:{"label":"rust","rank":100}"#.to_owned()]
	);
}

#[rstest]
#[tokio::test]
async fn update_or_create_that_loses_the_insert_race_updates_the_winner_as_a_new_write(
	#[future] database: Database,
) {
	// Arrange
	let database = database.await;
	let events = Arc::new(Mutex::new(Vec::new()));
	let registry = database.connection.event_registry().unwrap();
	registry.register_write_listener::<Tag>(EventIds {
		events: events.clone(),
	});
	registry.register_write_listener::<Tag>(ClaimRustTag);
	let connection = database.connection;

	// Act
	let (tag, created) = connection
		.atomic_write(async |transaction| {
			Tag::objects()
				.update_or_create()
				.lookup(Tag::field_label(), "rust")
				.set(Tag::field_rank(), 3_i32)
				.execute_with(transaction)
				.await
		})
		.await
		.unwrap();

	// Assert
	assert!(!created);
	assert_eq!(tag.rank, 3);
	let events = events.lock().unwrap();
	let names = events.iter().map(|(name, _)| *name).collect::<Vec<_>>();
	assert_eq!(
		names,
		vec!["before_insert", "before_update", "after_update"]
	);
	assert_ne!(events[0].1, events[1].1);
	assert_eq!(events[1].1, events[2].1);
}

#[rstest]
#[tokio::test]
async fn vetoed_upsert_insert_writes_nothing(#[future] database: Database) {
	// Arrange
	let database = database.await;
	database
		.connection
		.event_registry()
		.unwrap()
		.register_write_listener::<Tag>(RefuseInserts);
	let mut connection = database.connection;

	// Act
	let error = Tag::objects()
		.get_or_create()
		.lookup(Tag::field_label(), "rust")
		.default(Tag::field_rank(), 10_i32)
		.execute_with(&mut connection)
		.await
		.unwrap_err();

	// Assert
	assert_eq!(error.database_kind(), Some(DatabaseErrorKind::Vetoed));
	assert_eq!(count(&connection, "tags").await, 0);
}

/// Records every relation change event it receives as
/// `through_table:event:source_key:target_key`.
struct RelationRecorder {
	log: EventLog,
}

impl RelationRecorder {
	fn push(&self, event: &str, context: &RelationChangeContext<'_>) {
		let target = context
			.target_key()
			.map_or_else(|| "-".to_owned(), JsonValue::to_string);
		self.log.lock().unwrap().push(format!(
			"{}:{event}:{}:{target}",
			context.through_table(),
			context.source_key()
		));
	}
}

#[async_trait]
impl RelationChangeListener for RelationRecorder {
	async fn before_add(&self, context: &mut RelationChangeContext<'_>) -> Result<()> {
		self.push("before_add", context);
		Ok(())
	}

	async fn after_add(&self, context: &mut RelationChangeContext<'_>) -> Result<()> {
		self.push("after_add", context);
		Ok(())
	}

	async fn before_remove(&self, context: &mut RelationChangeContext<'_>) -> Result<()> {
		self.push("before_remove", context);
		Ok(())
	}

	async fn after_remove(&self, context: &mut RelationChangeContext<'_>) -> Result<()> {
		self.push("after_remove", context);
		Ok(())
	}

	async fn before_clear(&self, context: &mut RelationChangeContext<'_>) -> Result<()> {
		self.push("before_clear", context);
		Ok(())
	}

	async fn after_clear(&self, context: &mut RelationChangeContext<'_>) -> Result<()> {
		self.push("after_clear", context);
		Ok(())
	}
}

fn relation_recorder(connection: &DatabaseConnection) -> EventLog {
	let log = EventLog::default();
	connection
		.event_registry()
		.unwrap()
		.register_relation_listener::<Note>("tags", RelationRecorder { log: log.clone() })
		.unwrap();
	log
}

/// Refuses every link addition.
struct RefuseLinks;

#[async_trait]
impl RelationChangeListener for RefuseLinks {
	async fn before_add(&self, _context: &mut RelationChangeContext<'_>) -> Result<()> {
		Err(Error::Validation("tags are locked".into()))
	}
}

/// Writes one audit row per added link, then fails.
struct AuditThenFailAdd;

#[async_trait]
impl RelationChangeListener for AuditThenFailAdd {
	async fn after_add(&self, context: &mut RelationChangeContext<'_>) -> Result<()> {
		let entry = AuditEntry {
			id: None,
			message: format!("linked {}", context.source_key()),
		};
		Manager::<AuditEntry>::new()
			.create_with_conn(context.executor(), &entry)
			.await?;
		Err(Error::Internal("link audit sink unavailable".into()))
	}
}

fn tagged_note() -> Note {
	Note {
		id: Some(1),
		title: "tagged".to_owned(),
	}
}

fn tag(id: i64) -> Tag {
	Tag {
		id: Some(id),
		label: format!("tag-{id}"),
		rank: 0,
	}
}

#[rstest]
#[tokio::test]
async fn link_changes_send_relation_events_for_the_links_they_change(#[future] database: Database) {
	// Arrange
	let database = database.await;
	let log = relation_recorder(&database.connection);
	let mut connection = database.connection;
	let tags = ManyToManyAccessor::<Note, Tag>::new(&tagged_note(), "tags");

	// Act
	tags.add_with_conn(&mut connection, &tag(1)).await.unwrap();
	tags.add_with_conn(&mut connection, &tag(2)).await.unwrap();
	tags.remove_with_conn(&mut connection, &tag(1))
		.await
		.unwrap();
	tags.remove_with_conn(&mut connection, &tag(1))
		.await
		.unwrap();
	tags.clear_with_conn(&mut connection).await.unwrap();
	tags.clear_with_conn(&mut connection).await.unwrap();

	// Assert
	assert_eq!(
		*log.lock().unwrap(),
		vec![
			"note_tags:before_add:1:1",
			"note_tags:after_add:1:1",
			"note_tags:before_add:1:2",
			"note_tags:after_add:1:2",
			"note_tags:before_remove:1:1",
			"note_tags:after_remove:1:1",
			"note_tags:before_remove:1:1",
			"note_tags:before_clear:1:-",
			"note_tags:after_clear:1:-",
			"note_tags:before_clear:1:-",
		]
	);
	assert_eq!(count(&connection, "note_tags").await, 0);
}

#[rstest]
#[tokio::test]
async fn set_sends_a_clear_then_one_add_per_target(#[future] database: Database) {
	// Arrange
	let database = database.await;
	let mut connection = database.connection;
	let tags = ManyToManyAccessor::<Note, Tag>::new(&tagged_note(), "tags");
	tags.add_with_conn(&mut connection, &tag(1)).await.unwrap();
	let log = relation_recorder(&connection);

	// Act
	tags.set_with_conn(&mut connection, &[tag(2), tag(3)])
		.await
		.unwrap();

	// Assert
	assert_eq!(
		*log.lock().unwrap(),
		vec![
			"note_tags:before_clear:1:-",
			"note_tags:after_clear:1:-",
			"note_tags:before_add:1:2",
			"note_tags:after_add:1:2",
			"note_tags:before_add:1:3",
			"note_tags:after_add:1:3",
		]
	);
	assert_eq!(count(&connection, "note_tags").await, 2);
}

#[rstest]
#[tokio::test]
async fn vetoed_link_addition_adds_nothing(#[future] database: Database) {
	// Arrange
	let database = database.await;
	database
		.connection
		.event_registry()
		.unwrap()
		.register_relation_listener::<Note>("tags", RefuseLinks)
		.unwrap();
	let mut connection = database.connection;
	let tags = ManyToManyAccessor::<Note, Tag>::new(&tagged_note(), "tags");

	// Act
	let error = tags
		.add_with_conn(&mut connection, &tag(1))
		.await
		.unwrap_err();

	// Assert
	assert_eq!(error.database_kind(), Some(DatabaseErrorKind::Vetoed));
	assert_eq!(count(&connection, "note_tags").await, 0);
}

#[rstest]
#[tokio::test]
async fn relation_listener_failure_undoes_the_link_and_its_work(#[future] database: Database) {
	// Arrange
	let database = database.await;
	database
		.connection
		.event_registry()
		.unwrap()
		.register_relation_listener::<Note>("tags", AuditThenFailAdd)
		.unwrap();
	let mut connection = database.connection;
	let tags = ManyToManyAccessor::<Note, Tag>::new(&tagged_note(), "tags");

	// Act
	let error = tags
		.add_with_conn(&mut connection, &tag(1))
		.await
		.unwrap_err();

	// Assert
	assert!(
		matches!(error, Error::Internal(ref message) if message == "link audit sink unavailable")
	);
	assert_eq!(count(&connection, "note_tags").await, 0);
	assert_eq!(count(&connection, "audit_entries").await, 0);
}

#[rstest]
#[tokio::test]
async fn registering_a_listener_for_an_undeclared_relation_fails(#[future] database: Database) {
	// Arrange
	let database = database.await;
	let registry = database.connection.event_registry().unwrap();

	// Act
	let error = registry
		.register_relation_listener::<Note>("authors", RefuseLinks)
		.unwrap_err();

	// Assert
	assert_eq!(error.database_kind(), Some(DatabaseErrorKind::Query));
	assert!(
		error
			.to_string()
			.contains("notes declares no many-to-many relation named `authors`")
	);
}

#[cfg(feature = "associations")]
#[rstest]
#[tokio::test]
async fn association_manager_link_changes_send_relation_events(#[future] database: Database) {
	use reinhardt_db::associations::ManyToManyManager;

	// Arrange
	let database = database.await;
	let log = relation_recorder(&database.connection);
	let mut connection = database.connection;
	let links = ManyToManyManager::<Note, Tag, i64>::new(
		1,
		"note_tags".to_owned(),
		"note_id".to_owned(),
		"tag_id".to_owned(),
	);

	// Act
	links.add_with_db(&mut connection, 2_i64).await.unwrap();
	links.add_with_db(&mut connection, 2_i64).await.unwrap();
	links.remove_with_db(&mut connection, 2_i64).await.unwrap();
	links.add_with_db(&mut connection, 3_i64).await.unwrap();
	links.clear_with_db(&mut connection).await.unwrap();

	// Assert
	assert_eq!(
		*log.lock().unwrap(),
		vec![
			"note_tags:before_add:1:2",
			"note_tags:after_add:1:2",
			"note_tags:before_add:1:2",
			"note_tags:before_remove:1:2",
			"note_tags:after_remove:1:2",
			"note_tags:before_add:1:3",
			"note_tags:after_add:1:3",
			"note_tags:before_clear:1:-",
			"note_tags:after_clear:1:-",
		]
	);
}

#[rstest]
#[tokio::test]
async fn before_commit_veto_marks_atomic_outcome_rolled_back(#[future] database: Database) {
	use reinhardt_db::orm::transaction::AtomicTransactionOutcome;

	// Arrange
	let database = database.await;
	let _log = transaction_recorder(&database.connection, true);
	let connection = database.connection;
	let captured: Arc<Mutex<Option<AtomicTransactionOutcome>>> = Arc::new(Mutex::new(None));
	let captured_in_tx = captured.clone();

	// Act
	let result: Result<()> = connection
		.atomic(async |transaction| {
			*captured_in_tx.lock().unwrap() = Some(transaction.outcome());
			note("vetoed").save_with_conn(transaction).await?;
			Ok(())
		})
		.await;

	// Assert
	assert_eq!(
		result.unwrap_err().database_kind(),
		Some(DatabaseErrorKind::Vetoed)
	);
	let outcome = captured.lock().unwrap().clone().unwrap();
	assert!(outcome.is_rolled_back());
	assert!(!outcome.is_committed());
	assert!(!outcome.is_pending_or_unknown());
}

#[rstest]
#[tokio::test]
async fn rolled_back_savepoint_write_unit_outcome_stays_rolled_back_after_outer_commit(
	#[future] database: Database,
) {
	use reinhardt_db::orm::transaction::AtomicTransactionOutcome;

	struct CaptureOutcome(Arc<Mutex<Option<AtomicTransactionOutcome>>>);

	#[async_trait]
	impl WriteEventListener for CaptureOutcome {
		async fn after_insert(
			&self,
			context: &mut WriteEventContext<'_>,
			_stored: &JsonValue,
		) -> Result<()> {
			*self.0.lock().unwrap() = context.executor().transaction_outcome();
			Ok(())
		}
	}

	struct FailAfterInsert;

	#[async_trait]
	impl WriteEventListener for FailAfterInsert {
		async fn after_insert(
			&self,
			_context: &mut WriteEventContext<'_>,
			_stored: &JsonValue,
		) -> Result<()> {
			Err(Error::Internal("force savepoint rollback".into()))
		}
	}

	// Arrange
	let database = database.await;
	let captured: Arc<Mutex<Option<AtomicTransactionOutcome>>> = Arc::new(Mutex::new(None));
	let registry = database.connection.event_registry().unwrap();
	registry.register_write_listener::<Note>(CaptureOutcome(captured.clone()));
	registry.register_write_listener::<Note>(FailAfterInsert);
	let connection = database.connection;

	// Act: swallow the savepoint write-unit error and commit the enclosing transaction.
	connection
		.atomic(async |transaction| {
			let _ = Manager::<Note>::new()
				.create_with_conn(transaction, &note("rolled-back-savepoint"))
				.await;
			Ok::<_, Error>(())
		})
		.await
		.unwrap();

	// Assert
	let outcome = captured.lock().unwrap().clone().unwrap();
	assert!(outcome.is_rolled_back());
	assert!(!outcome.is_committed());
	assert_eq!(count(&connection, "notes").await, 0);
}

#[rstest]
#[tokio::test]
async fn listener_can_call_orm_apis_with_borrowed_dyn_executor(#[future] database: Database) {
	use reinhardt_db::orm::Session;

	struct DynExecutorListener {
		connection: DatabaseConnection,
	}

	#[async_trait]
	impl WriteEventListener for DynExecutorListener {
		async fn after_insert(
			&self,
			context: &mut WriteEventContext<'_>,
			_stored: &JsonValue,
		) -> Result<()> {
			let mut audit = AuditEntry {
				id: None,
				message: "via-save".to_owned(),
			};
			audit.save_with_conn(context.executor()).await?;
			assert!(
				AuditEntry::objects()
					.all()
					.exists_with_db(context.executor())
					.await?
			);
			assert_eq!(
				AuditEntry::objects()
					.all()
					.count_with_db(context.executor())
					.await?,
				1
			);
			audit.delete_with_conn(context.executor()).await?;

			let tags = ManyToManyAccessor::<Note, Tag>::new(&tagged_note(), "tags");
			tags.add_with_conn(context.executor(), &tag(1)).await?;

			let mut session = Session::new(self.connection);
			session
				.add_new(AuditEntry {
					id: None,
					message: "via-session".to_owned(),
				})
				.await
				.map_err(|error| Error::Internal(error.to_string()))?;
			session
				.flush_with_connection(context.executor())
				.await
				.map_err(|error| Error::Internal(error.to_string()))?;
			Ok(())
		}
	}

	// Arrange
	let database = database.await;
	let connection = database.connection;
	connection
		.event_registry()
		.unwrap()
		.register_write_listener::<Note>(DynExecutorListener { connection });
	let mut conn = connection;

	// Act
	note("trigger").save_with_conn(&mut conn).await.unwrap();

	// Assert
	assert_eq!(count(&connection, "notes").await, 1);
	assert_eq!(count(&connection, "audit_entries").await, 1);
	assert_eq!(count(&connection, "note_tags").await, 1);
}
