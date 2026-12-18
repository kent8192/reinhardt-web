//! Session text hydration preserves complete text and rejects invalid UTF-8.
#![cfg(not(all(target_family = "wasm", target_os = "unknown")))]

use reinhardt_db::orm::connection::{BackendsConnection, DatabaseConnectionLease};
use reinhardt_db::orm::fields::{BigIntegerField, CharField, Field, TextField};
use reinhardt_db::orm::inspection::FieldInfo;
use reinhardt_db::orm::session::{Session, SessionError};
use reinhardt_db::orm::{
	DatabaseBackend, DatabaseConnection, FieldCodecError, FieldSelector, Manager, Model, QuerySet,
	QueryValue,
};
use reinhardt_test::fixtures::{mysql_container, postgres_container};
use rstest::{fixture, rstest};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use testcontainers::{ContainerAsync, GenericImage};

#[derive(Clone)]
struct TextFields;

impl FieldSelector for TextFields {
	fn with_alias(self, _alias: &str) -> Self {
		self
	}
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct TextRecord {
	id: i64,
	name: String,
	note: Option<String>,
}

impl Model for TextRecord {
	type PrimaryKey = i64;
	type Fields = TextFields;
	type Objects = Manager<Self>;

	fn table_name() -> &'static str {
		"session_text_decoding"
	}

	fn new_fields() -> Self::Fields {
		TextFields
	}

	fn primary_key(&self) -> Option<i64> {
		Some(self.id)
	}

	fn set_primary_key(&mut self, id: i64) {
		self.id = id;
	}

	fn field_metadata() -> Vec<FieldInfo> {
		let mut id = BigIntegerField::new();
		id.base.primary_key = true;
		id.set_attributes_from_name("id");
		let mut name = CharField::new(255);
		name.set_attributes_from_name("name");
		let mut note = TextField::new();
		note.base.null = true;
		note.set_attributes_from_name("note");
		let mut fields = vec![
			FieldInfo::from_field(&id),
			FieldInfo::from_field(&name),
			FieldInfo::from_field(&note),
		];
		fields[1].db_column = Some("stored_name".into());
		fields
	}
}

struct TextDatabase {
	connection: DatabaseConnection,
	_lease: DatabaseConnectionLease,
	// Keep the container alive until all test-owned connections are dropped.
	_container: ContainerAsync<GenericImage>,
}

impl TextDatabase {
	fn new(owner: BackendsConnection, container: ContainerAsync<GenericImage>) -> Self {
		let lease = DatabaseConnectionLease::register(owner).unwrap();
		Self {
			connection: lease.handle(),
			_lease: lease,
			_container: container,
		}
	}
}

#[fixture]
async fn mysql_text_database(
	#[future] mysql_container: (
		ContainerAsync<GenericImage>,
		Arc<sqlx::MySqlPool>,
		u16,
		String,
	),
) -> TextDatabase {
	let (container, _native_pool, _port, url) = mysql_container.await;
	let owner = BackendsConnection::connect_mysql(&url)
		.await
		.expect("Connect MySQL ORM connection");
	let database = TextDatabase::new(owner, container);
	database
		.connection
		.execute(
			"CREATE TABLE session_text_decoding (
			id BIGINT PRIMARY KEY,
			stored_name LONGTEXT NOT NULL,
			note TEXT NULL
		) CHARACTER SET utf8mb4",
			Vec::new(),
		)
		.await
		.expect("Create isolated text table");
	database
}

#[rstest]
#[tokio::test]
async fn mysql_session_reads_complete_text(#[future] mysql_text_database: TextDatabase) {
	let database = mysql_text_database.await;
	exercise_session_reads(&database.connection).await;
}

#[fixture]
async fn postgres_text_database(
	#[future] postgres_container: (ContainerAsync<GenericImage>, Arc<sqlx::PgPool>, u16, String),
) -> TextDatabase {
	let (container, _native_pool, _port, url) = postgres_container.await;
	let owner = BackendsConnection::connect_postgres(&url).await.unwrap();
	let database = TextDatabase::new(owner, container);
	database
		.connection
		.execute(
			"CREATE TABLE session_text_decoding (id BIGINT PRIMARY KEY, stored_name TEXT NOT NULL, note TEXT NULL)",
			Vec::new(),
		)
		.await
		.unwrap();
	database
}

#[rstest]
#[tokio::test]
async fn postgres_session_reads_complete_text(#[future] postgres_text_database: TextDatabase) {
	let database = postgres_text_database.await;
	exercise_session_reads(&database.connection).await;
}

async fn exercise_session_reads(connection: &DatabaseConnection) {
	// Arrange: raw-query controls protect against truncation before the Session reads.
	let backend = connection.backend();
	let names = [
		"stored' ? $55 日本語 🦀".to_owned(),
		"長い文章' ? $55 🦀".repeat(12_000),
		String::new(),
	];
	let mut expected = Vec::new();
	for (index, name) in names.into_iter().enumerate() {
		let id = i64::try_from(index).unwrap() + 1;
		let note = match index {
			0 => Some("本文' ? $55 🦀".repeat(3_000)),
			1 => None,
			_ => Some(String::new()),
		};
		let (insert, select) = match backend {
			DatabaseBackend::Postgres => (
				"INSERT INTO session_text_decoding (id, stored_name, note) VALUES ($1, $2, $3)",
				"SELECT stored_name, note FROM session_text_decoding WHERE id = $1",
			),
			_ => (
				"INSERT INTO session_text_decoding (id, stored_name, note) VALUES (?, ?, ?)",
				"SELECT stored_name, note FROM session_text_decoding WHERE id = ?",
			),
		};
		connection
			.execute(
				insert,
				vec![
					QueryValue::Int(id),
					QueryValue::String(name.clone()),
					note.clone().map_or(QueryValue::Null, QueryValue::String),
				],
			)
			.await
			.unwrap();
		let row = connection
			.query_one(select, vec![QueryValue::Int(id)])
			.await
			.unwrap();
		assert_eq!(row.get::<String>("stored_name"), Some(name.clone()));
		assert_eq!(row.get::<Option<String>>("note"), Some(note.clone()));
		expected.push(TextRecord { id, name, note });
	}
	let mut session = Session::new(*connection);

	// Act
	let mut listed = session.list(&QuerySet::<TextRecord>::new()).await.unwrap();
	let mut all = session.list_all::<TextRecord>().await.unwrap();
	let mut found = Vec::new();
	for record in &expected {
		found.push(session.get::<TextRecord>(record.id).await.unwrap());
	}

	// Assert
	listed.sort_by_key(|record| record.id);
	all.sort_by_key(|record| record.id);
	assert_eq!(listed, expected);
	assert_eq!(all, expected);
	assert_eq!(
		found,
		expected.iter().cloned().map(Some).collect::<Vec<_>>()
	);
	assert_eq!(session.get::<TextRecord>(1).await.unwrap(), found[0]);
}

#[rstest]
#[tokio::test]
async fn session_rejects_invalid_utf8_with_field_context(
	#[future] mysql_text_database: TextDatabase,
) {
	// Arrange: BLOB input models the byte representation without server conversion.
	let database = mysql_text_database.await;
	let connection = &database.connection;
	connection
		.execute(
			"ALTER TABLE session_text_decoding MODIFY stored_name BLOB NOT NULL",
			Vec::new(),
		)
		.await
		.unwrap();
	connection
		.execute(
			"INSERT INTO session_text_decoding (id, stored_name) VALUES (?, ?)",
			vec![QueryValue::Int(1), QueryValue::Bytes(vec![0xff, 0xfe])],
		)
		.await
		.unwrap();
	let mut session = Session::new(*connection);

	// Act
	let list_error = session
		.list(&QuerySet::<TextRecord>::new())
		.await
		.unwrap_err();
	let get_error = session.get::<TextRecord>(1).await.unwrap_err();

	// Assert: bytes that are not UTF-8 never hydrate a text field lossily.
	for error in [list_error, get_error] {
		let SessionError::FieldCodec(FieldCodecError::Serialization(message)) = &error else {
			panic!("Expected a text decoding error: {error}");
		};
		assert!(
			message.starts_with(
				"table `session_text_decoding`, field `name`, column `stored_name`: invalid UTF-8"
			),
			"{message}"
		);
	}
}
