//! Composite-key reads and writes match only the keyed row and resolve
//! physical column aliases.

#![cfg(feature = "postgres")]

use async_trait::async_trait;
use reinhardt::db::backends::DatabaseConnection as BackendsConnection;
use reinhardt::db::orm::events::{WriteEventContext, WriteEventListener};
use reinhardt::db::orm::{
	DatabaseBackend, DatabaseConnection, DatabaseConnectionLease, Manager, Model, Session,
};
use reinhardt::model;
use reinhardt_query::prelude::{
	ColumnDef, ColumnType, IntoIden, MySqlQueryBuilder, Order, PostgresQueryBuilder, Query,
	QueryStatementBuilder, SqliteQueryBuilder,
};
use reinhardt_test::fixtures::{mysql_container, postgres_container};
use rstest::{fixture, rstest};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};
use testcontainers::{ContainerAsync, GenericImage};

#[model(
	app_label = "composite_update_tests",
	table_name = "composite_update_entries"
)]
#[derive(Serialize, Deserialize)]
struct Entry {
	#[field(primary_key = true, max_length = 64)]
	tenant: String,
	#[field(primary_key = true, max_length = 64)]
	entry: String,
	#[field(max_length = 64)]
	body: String,
}

#[model(
	app_label = "composite_update_tests",
	table_name = "composite_update_entries"
)]
#[derive(Serialize, Deserialize)]
struct AliasedEntry {
	#[field(primary_key = true, max_length = 64, db_column = "tenant")]
	tenant_key: String,
	#[field(primary_key = true, max_length = 64, db_column = "entry")]
	entry_key: String,
	#[field(max_length = 64)]
	body: String,
}

#[derive(Debug, reinhardt_query::prelude::Iden)]
enum CompositeUpdateEntries {
	Table,
	Tenant,
	Entry,
	Body,
}

struct UpdateFixture {
	connection: DatabaseConnection,
	_lease: DatabaseConnectionLease,
	_container: ContainerAsync<GenericImage>,
}

#[fixture]
async fn update_fixture(
	#[future] postgres_container: (ContainerAsync<GenericImage>, Arc<sqlx::PgPool>, u16, String),
) -> UpdateFixture {
	let (container, _pool, _port, url) = postgres_container.await;
	let owner = BackendsConnection::connect(&url).await.unwrap();
	let lease = DatabaseConnectionLease::register(owner).unwrap();
	let connection = lease.handle();
	seed_entries(&connection).await;
	UpdateFixture {
		connection,
		_lease: lease,
		_container: container,
	}
}

#[fixture]
async fn mysql_update_fixture(
	#[future] mysql_container: (
		ContainerAsync<GenericImage>,
		Arc<sqlx::MySqlPool>,
		u16,
		String,
	),
) -> UpdateFixture {
	let (container, _pool, _port, url) = mysql_container.await;
	let owner = BackendsConnection::connect(&url).await.unwrap();
	let lease = DatabaseConnectionLease::register(owner).unwrap();
	let connection = lease.handle();
	seed_entries(&connection).await;
	UpdateFixture {
		connection,
		_lease: lease,
		_container: container,
	}
}

fn render(statement: &impl QueryStatementBuilder, backend: DatabaseBackend) -> String {
	match backend {
		DatabaseBackend::Postgres => statement.to_string(PostgresQueryBuilder),
		DatabaseBackend::MySql => statement.to_string(MySqlQueryBuilder),
		DatabaseBackend::Sqlite => statement.to_string(SqliteQueryBuilder),
	}
}

async fn seed_entries(connection: &DatabaseConnection) {
	let schema = Query::create_table()
		.table(CompositeUpdateEntries::Table.into_iden())
		.col(
			ColumnDef::new(CompositeUpdateEntries::Tenant)
				.column_type(ColumnType::String(Some(64)))
				.not_null(true),
		)
		.col(
			ColumnDef::new(CompositeUpdateEntries::Entry)
				.column_type(ColumnType::String(Some(64)))
				.not_null(true),
		)
		.col(
			ColumnDef::new(CompositeUpdateEntries::Body)
				.column_type(ColumnType::String(Some(64)))
				.not_null(true),
		)
		.primary_key([
			CompositeUpdateEntries::Tenant,
			CompositeUpdateEntries::Entry,
		])
		.to_owned();
	let schema = match connection.backend() {
		DatabaseBackend::Postgres => schema.to_string(PostgresQueryBuilder),
		DatabaseBackend::MySql => schema.to_string(MySqlQueryBuilder),
		DatabaseBackend::Sqlite => schema.to_string(SqliteQueryBuilder),
	};
	connection.execute(&schema, vec![]).await.unwrap();
	let seed = Query::insert()
		.into_table(CompositeUpdateEntries::Table.into_iden())
		.columns([
			CompositeUpdateEntries::Tenant,
			CompositeUpdateEntries::Entry,
			CompositeUpdateEntries::Body,
		])
		.values_panic(["t", "a", "old-a"])
		.values_panic(["t", "b", "old-b"])
		.values_panic(["u", "a", "other-tenant"])
		.to_owned();
	connection
		.execute(&render(&seed, connection.backend()), vec![])
		.await
		.unwrap();
}

async fn update_entry<M: Model>(connection: &mut DatabaseConnection, model: &M, transaction: bool) {
	let manager = Manager::<M>::new();
	let updated = if transaction {
		connection
			.atomic(async |tx| manager.update_with_conn(tx, model).await)
			.await
	} else {
		manager.update_with_conn(connection, model).await
	}
	.expect("updating a composite key must select exactly one row");
	assert_eq!(
		serde_json::to_value(updated).unwrap(),
		serde_json::to_value(model).unwrap()
	);
}

#[rstest]
#[case::owned(false)]
#[case::atomic(true)]
#[tokio::test]
async fn composite_update_preserves_other_rows(
	#[future] update_fixture: UpdateFixture,
	#[case] transaction: bool,
	#[values(false, true)] aliased: bool,
) {
	let mut fixture = update_fixture.await;
	assert_composite_update(&mut fixture.connection, aliased, transaction).await;
}

#[rstest]
#[case::owned(false)]
#[case::atomic(true)]
#[tokio::test]
async fn mysql_composite_update_reloads_complete_key(
	#[future] mysql_update_fixture: UpdateFixture,
	#[case] transaction: bool,
	#[values(false, true)] aliased: bool,
) {
	let mut fixture = mysql_update_fixture.await;
	assert_composite_update(&mut fixture.connection, aliased, transaction).await;
}

#[rstest]
#[case::owned(false)]
#[case::atomic(true)]
#[tokio::test]
async fn sqlite_composite_update_preserves_other_rows(
	#[values(false, true)] aliased: bool,
	#[case] transaction: bool,
) {
	let (_lease, mut connection) = sqlite_entries().await;
	assert_composite_update(&mut connection, aliased, transaction).await;
}

/// Records the primary key that each delete event carries.
struct DeletedKeys(Arc<Mutex<Vec<serde_json::Value>>>);

#[async_trait]
impl WriteEventListener for DeletedKeys {
	async fn before_delete(
		&self,
		context: &mut WriteEventContext<'_>,
	) -> reinhardt_core::exception::Result<()> {
		self.0
			.lock()
			.unwrap()
			.extend(context.primary_key().cloned());
		Ok(())
	}
}

/// The API a composite-key delete goes through.
#[derive(Clone, Copy)]
enum DeleteVia {
	Manager,
	Model,
	Session,
}

/// Deletes the row keyed `("t", "a")` through `via`.
async fn delete_entry<M: Model + 'static>(
	connection: &mut DatabaseConnection,
	model: M,
	primary_key: M::PrimaryKey,
	via: DeleteVia,
) -> Result<(), String> {
	match via {
		DeleteVia::Manager => Manager::<M>::new()
			.delete_with_conn(connection, primary_key)
			.await
			.map_err(|error| error.to_string()),
		DeleteVia::Model => model
			.delete_with_conn(connection)
			.await
			.map_err(|error| error.to_string()),
		DeleteVia::Session => {
			let mut session = Session::new(*connection);
			session
				.delete(model)
				.await
				.map_err(|error| error.to_string())?;
			session.flush().await.map_err(|error| error.to_string())
		}
	}
}

#[rstest]
#[case::manager(DeleteVia::Manager)]
#[case::model(DeleteVia::Model)]
#[case::session(DeleteVia::Session)]
#[tokio::test]
async fn sqlite_composite_delete_removes_only_the_keyed_row(
	#[case] via: DeleteVia,
	#[values(false, true)] aliased: bool,
) {
	// Arrange
	let (_lease, mut connection) = sqlite_entries().await;
	let deleted_keys = Arc::new(Mutex::new(Vec::new()));
	let registry = connection.event_registry().unwrap();
	if aliased {
		registry.register_write_listener::<AliasedEntry>(DeletedKeys(deleted_keys.clone()));
	} else {
		registry.register_write_listener::<Entry>(DeletedKeys(deleted_keys.clone()));
	}

	// Act
	let deleted = if aliased {
		let model = AliasedEntry::build()
			.tenant_key("t")
			.entry_key("a")
			.body("old-a")
			.finish();
		let primary_key = AliasedEntryCompositePk::new("t".to_owned(), "a".to_owned());
		delete_entry(&mut connection, model, primary_key, via).await
	} else {
		let model = Entry::build().tenant("t").entry("a").body("old-a").finish();
		let primary_key = EntryCompositePk::new("t".to_owned(), "a".to_owned());
		delete_entry(&mut connection, model, primary_key, via).await
	};

	// Assert: neither sharing the tenant nor sharing the entry is enough to match.
	deleted.expect("deleting a composite key must succeed");
	assert_eq!(
		stored_entries(&connection).await,
		vec![
			serde_json::json!({"tenant": "t", "entry": "b", "body": "old-b"}),
			serde_json::json!({"tenant": "u", "entry": "a", "body": "other-tenant"}),
		]
	);
	assert_eq!(
		*deleted_keys.lock().unwrap(),
		vec![serde_json::json!({"tenant": "t", "entry": "a"})]
	);
}

#[rstest]
#[tokio::test]
async fn sqlite_composite_get_selects_the_keyed_row(#[values(false, true)] aliased: bool) {
	// Arrange
	let (_lease, mut connection) = sqlite_entries().await;

	// Act: ("u", "a") shares its entry with ("t", "a").
	let found = if aliased {
		Manager::<AliasedEntry>::new()
			.get(AliasedEntryCompositePk::new("u".to_owned(), "a".to_owned()))
			.first_with_db(&mut connection)
			.await
			.unwrap()
			.map(|row| (row.tenant_key, row.entry_key, row.body))
	} else {
		Manager::<Entry>::new()
			.get(EntryCompositePk::new("u".to_owned(), "a".to_owned()))
			.first_with_db(&mut connection)
			.await
			.unwrap()
			.map(|row| (row.tenant, row.entry, row.body))
	};

	// Assert
	assert_eq!(
		found,
		Some(("u".to_owned(), "a".to_owned(), "other-tenant".to_owned()))
	);
}

/// Opens an in-memory SQLite database holding the seeded entries.
async fn sqlite_entries() -> (DatabaseConnectionLease, DatabaseConnection) {
	let owner = BackendsConnection::connect_sqlite("sqlite::memory:")
		.await
		.unwrap();
	let lease = DatabaseConnectionLease::register(owner).unwrap();
	let connection = lease.handle();
	seed_entries(&connection).await;
	(lease, connection)
}

/// Reads every stored entry ordered by its key.
async fn stored_entries(connection: &DatabaseConnection) -> Vec<serde_json::Value> {
	let select = Query::select()
		.from(CompositeUpdateEntries::Table.into_iden())
		.columns([
			CompositeUpdateEntries::Tenant,
			CompositeUpdateEntries::Entry,
			CompositeUpdateEntries::Body,
		])
		.order_by(CompositeUpdateEntries::Tenant, Order::Asc)
		.order_by(CompositeUpdateEntries::Entry, Order::Asc)
		.to_owned();
	connection
		.query(&render(&select, connection.backend()), vec![])
		.await
		.unwrap()
		.into_iter()
		.map(|row| row.data)
		.collect()
}

async fn assert_composite_update(
	connection: &mut DatabaseConnection,
	aliased: bool,
	transaction: bool,
) {
	// Act
	if aliased {
		let model = AliasedEntry::build()
			.tenant_key("t")
			.entry_key("a")
			.body("new-a")
			.finish();
		update_entry(connection, &model, transaction).await;
	} else {
		let model = Entry::build().tenant("t").entry("a").body("new-a").finish();
		update_entry(connection, &model, transaction).await;
	}

	// Assert: neither sharing the tenant nor sharing the entry is enough to match.
	assert_eq!(
		stored_entries(connection).await,
		vec![
			serde_json::json!({"tenant": "t", "entry": "a", "body": "new-a"}),
			serde_json::json!({"tenant": "t", "entry": "b", "body": "old-b"}),
			serde_json::json!({"tenant": "u", "entry": "a", "body": "other-tenant"}),
		]
	);
}

#[rstest]
#[tokio::test]
async fn mysql_composite_insert_reloads_exact_row_via_manager_and_session(
	#[future] mysql_update_fixture: UpdateFixture,
) {
	struct InsertedEvents(Arc<Mutex<Vec<(Option<serde_json::Value>, serde_json::Value)>>>);

	#[async_trait]
	impl WriteEventListener for InsertedEvents {
		async fn after_insert(
			&self,
			context: &mut WriteEventContext<'_>,
			stored: &serde_json::Value,
		) -> reinhardt_core::exception::Result<()> {
			self.0
				.lock()
				.unwrap()
				.push((context.primary_key().cloned(), stored.clone()));
			Ok(())
		}
	}

	// Arrange: seeded rows already contain ("t", "a", "old-a") and ("t", "b", "old-b").
	let mut fixture = mysql_update_fixture.await;
	let events = Arc::new(Mutex::new(Vec::new()));
	fixture
		.connection
		.event_registry()
		.unwrap()
		.register_write_listener::<Entry>(InsertedEvents(events.clone()));

	let created_entry = Entry::build().tenant("t").entry("c").body("new-c").finish();
	let session_entry = Entry::build().tenant("t").entry("d").body("new-d").finish();
	let aliased_entry = AliasedEntry::build()
		.tenant_key("t")
		.entry_key("e")
		.body("new-e")
		.finish();

	// Act
	let reloaded_manager = Manager::<Entry>::new()
		.create_with_conn(&mut fixture.connection, &created_entry)
		.await
		.unwrap();
	let mut session = Session::new(fixture.connection);
	session.add_new(session_entry.clone()).await.unwrap();
	session.flush().await.unwrap();
	let reloaded_aliased = Manager::<AliasedEntry>::new()
		.create_with_conn(&mut fixture.connection, &aliased_entry)
		.await
		.unwrap();

	// Assert
	assert_eq!(reloaded_manager.tenant, "t");
	assert_eq!(reloaded_manager.entry, "c");
	assert_eq!(reloaded_manager.body, "new-c");
	assert_eq!(reloaded_aliased.tenant_key, "t");
	assert_eq!(reloaded_aliased.entry_key, "e");
	assert_eq!(reloaded_aliased.body, "new-e");
	assert_eq!(
		*events.lock().unwrap(),
		vec![
			(
				Some(serde_json::json!({"tenant": "t", "entry": "c"})),
				serde_json::json!({"tenant": "t", "entry": "c", "body": "new-c"}),
			),
			(
				Some(serde_json::json!({"tenant": "t", "entry": "d"})),
				serde_json::json!({"tenant": "t", "entry": "d", "body": "new-d"}),
			),
			(
				Some(serde_json::json!({"tenant": "t", "entry": "e"})),
				serde_json::json!({"tenant_key": "t", "entry_key": "e", "body": "new-e"}),
			),
		]
	);
}
