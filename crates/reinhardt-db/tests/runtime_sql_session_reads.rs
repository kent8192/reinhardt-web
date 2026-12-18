//! Session DML retains quoted identifiers, canonical values and transaction ownership.
#![cfg(all(feature = "postgres", feature = "mysql", feature = "sqlite"))]

use reinhardt_core::exception::Error;
use reinhardt_db::orm::connection::{BackendsConnection, DatabaseConnectionLease};
use reinhardt_db::orm::inspection::FieldInfo;
use reinhardt_db::orm::json::Json;
use reinhardt_db::orm::session::{Session, SessionError};
use reinhardt_db::orm::{
	AtomicTransaction, DatabaseArrayType, DatabaseBackend, DatabaseConnection, DatabaseStorageKind,
	DatabaseValue, FieldCodecError, FieldSelector, Manager, Model, OrmExecutor,
};
use reinhardt_query::{
	Expr, ExprTrait, MySqlQueryBuilder, PostgresQueryBuilder, Query, SimpleExpr,
	SqliteQueryBuilder, UpdateStatement, Value,
};
use rstest::rstest;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use testcontainers::{ImageExt, runners::AsyncRunner};

/// Error the write scenario returns so its transaction rolls back.
const ROLLBACK_REQUESTED: &str = "roll back the session write scenario";

#[derive(Clone)]
struct Fields;
impl FieldSelector for Fields {
	fn with_alias(self, _alias: &str) -> Self {
		self
	}
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Record {
	id: i64,
	name: String,
	uid: uuid::Uuid,
	enabled: bool,
	amount: rust_decimal::Decimal,
	payload: Json<serde_json::Value>,
	optional_payload: Option<Json<serde_json::Value>>,
	items: Vec<Option<String>>,
	on_date: chrono::NaiveDate,
	on_time: chrono::NaiveTime,
	at: chrono::DateTime<chrono::Utc>,
	bytes: Vec<u8>,
}

impl Model for Record {
	type PrimaryKey = i64;
	type Fields = Fields;
	type Objects = Manager<Self>;
	fn table_name() -> &'static str {
		"session\"quoted`"
	}
	fn new_fields() -> Self::Fields {
		Fields
	}
	fn primary_key(&self) -> Option<i64> {
		Some(self.id)
	}
	fn set_primary_key(&mut self, id: i64) {
		self.id = id;
	}
	fn field_is_none(&self, field: &str) -> bool {
		field == "optional_payload" && self.optional_payload.is_none()
	}
	fn encode_database_fields(&self) -> Result<BTreeMap<String, DatabaseValue>, FieldCodecError> {
		Ok([
			("id", DatabaseValue::I64(self.id)),
			("name", DatabaseValue::String(self.name.clone())),
			("uid", DatabaseValue::Uuid(self.uid)),
			("enabled", DatabaseValue::Bool(self.enabled)),
			("amount", DatabaseValue::Decimal(self.amount)),
			("payload", DatabaseValue::Json(self.payload.0.clone())),
			(
				"optional_payload",
				self.optional_payload
					.as_ref()
					.map_or(DatabaseValue::Null, |value| {
						DatabaseValue::Json(value.0.clone())
					}),
			),
			(
				"items",
				DatabaseValue::Array {
					element_type: DatabaseArrayType::String,
					values: self
						.items
						.iter()
						.map(|value| {
							value.as_ref().map_or(DatabaseValue::Null, |value| {
								DatabaseValue::String(value.clone())
							})
						})
						.collect(),
				},
			),
			("on_date", DatabaseValue::Date(self.on_date)),
			("on_time", DatabaseValue::Time(self.on_time)),
			("at", DatabaseValue::DateTime(self.at)),
			("bytes", DatabaseValue::Bytes(self.bytes.clone())),
		]
		.into_iter()
		.map(|(name, value)| (name.into(), value))
		.collect())
	}
	fn field_metadata() -> Vec<FieldInfo> {
		[
			("id", "BigIntegerField", DatabaseStorageKind::I64),
			("name", "CharField", DatabaseStorageKind::String),
			("uid", "UUIDField", DatabaseStorageKind::Uuid),
			("enabled", "BooleanField", DatabaseStorageKind::Bool),
			("amount", "DecimalField", DatabaseStorageKind::Decimal),
			("payload", "JsonField", DatabaseStorageKind::Json),
			("optional_payload", "JsonField", DatabaseStorageKind::Json),
			("items", "ArrayField", DatabaseStorageKind::Json),
			("on_date", "DateField", DatabaseStorageKind::Date),
			("on_time", "TimeField", DatabaseStorageKind::Time),
			("at", "DateTimeField", DatabaseStorageKind::DateTime),
			("bytes", "BinaryField", DatabaseStorageKind::Bytes),
		]
		.into_iter()
		.map(|(name, field_type, storage)| FieldInfo {
			name: name.into(),
			field_type: field_type.into(),
			storage_kind: Some(storage),
			domain: None,
			nullable: name == "optional_payload",
			primary_key: name == "id",
			unique: false,
			blank: false,
			editable: true,
			default: None,
			db_default: None,
			db_column: match name {
				"id" => Some("pk\"key`".into()),
				"name" => Some("name\"value`".into()),
				_ => None,
			},
			choices: None,
			attributes: HashMap::new(),
		})
		.collect()
	}
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct MappedKey {
	id: i64,
	name: String,
}
impl Model for MappedKey {
	type PrimaryKey = i64;
	type Fields = Fields;
	type Objects = Manager<Self>;
	fn table_name() -> &'static str {
		"mapped_keys"
	}
	fn new_fields() -> Self::Fields {
		Fields
	}
	fn primary_key(&self) -> Option<i64> {
		Some(self.id - 100)
	}
	fn set_primary_key(&mut self, id: i64) {
		self.id = id + 100;
	}
	fn primary_key_database_value(id: &i64) -> Result<DatabaseValue, FieldCodecError> {
		Ok(DatabaseValue::I64(id + 100))
	}
	fn field_metadata() -> Vec<FieldInfo> {
		Record::field_metadata()
			.into_iter()
			.take(2)
			.map(|mut field| {
				field.db_column = None;
				field
			})
			.collect()
	}
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CaseMarker {
	id: i64,
}
impl Model for CaseMarker {
	type PrimaryKey = i64;
	type Fields = Fields;
	type Objects = Manager<Self>;
	fn table_name() -> &'static str {
		"case_marker"
	}
	fn new_fields() -> Self::Fields {
		Fields
	}
	fn primary_key(&self) -> Option<i64> {
		Some(self.id)
	}
	fn set_primary_key(&mut self, id: i64) {
		self.id = id;
	}
	fn field_metadata() -> Vec<FieldInfo> {
		MappedKey::field_metadata().into_iter().take(1).collect()
	}
}

fn quoted(backend: DatabaseBackend, name: &str) -> String {
	match backend {
		DatabaseBackend::MySql => format!("`{}`", name.replace('`', "``")),
		_ => format!("\"{}\"", name.replace('"', "\"\"")),
	}
}

fn fixture_value(
	backend: DatabaseBackend,
	value: Value,
	postgres_type: Option<&'static str>,
) -> SimpleExpr {
	let expression = Expr::val(value);
	if backend == DatabaseBackend::Postgres
		&& let Some(name) = postgres_type
	{
		return expression.cast_as(name);
	}
	expression.into_simple_expr()
}

/// Executes one generated statement on the connection outside any transaction.
async fn execute_fixture(
	connection: &DatabaseConnection,
	built: (String, reinhardt_query::Values),
) {
	connection
		.clone()
		.execute_generated(built, None)
		.await
		.unwrap();
}

/// Renders an INSERT with the dialect of `backend`.
fn build_insert(
	backend: DatabaseBackend,
	statement: &reinhardt_query::InsertStatement,
) -> (String, reinhardt_query::Values) {
	match backend {
		DatabaseBackend::Postgres => PostgresQueryBuilder.build_insert_checked(statement),
		DatabaseBackend::MySql => MySqlQueryBuilder.build_insert_checked(statement),
		DatabaseBackend::Sqlite => SqliteQueryBuilder.build_insert_checked(statement),
	}
	.unwrap()
}

/// Renders an UPDATE with the dialect of `backend`.
fn build_update(
	backend: DatabaseBackend,
	statement: &UpdateStatement,
) -> (String, reinhardt_query::Values) {
	match backend {
		DatabaseBackend::Postgres => PostgresQueryBuilder.build_update_checked(statement),
		DatabaseBackend::MySql => MySqlQueryBuilder.build_update_checked(statement),
		DatabaseBackend::Sqlite => SqliteQueryBuilder.build_update_checked(statement),
	}
	.unwrap()
}

async fn exercise_reads(connection: DatabaseConnection) {
	let backend = connection.backend();
	// Arrange: test-owned schema and arguments provide an independent stored-value control.
	let (uid, amount, json, items, date, time, timestamp, bytes) = match backend {
		DatabaseBackend::Postgres => (
			"UUID",
			"NUMERIC(30,12)",
			"JSONB",
			"TEXT[]",
			"DATE",
			"TIME(6)",
			"TIMESTAMPTZ",
			"BYTEA",
		),
		DatabaseBackend::MySql => (
			"CHAR(36)",
			"DECIMAL(30,12)",
			"JSON",
			"TEXT",
			"DATE",
			"TIME(6)",
			"DATETIME(6)",
			"BLOB",
		),
		DatabaseBackend::Sqlite => (
			"TEXT", "TEXT", "TEXT", "TEXT", "TEXT", "TEXT", "TEXT", "BLOB",
		),
	};
	let table = quoted(backend, Record::table_name());
	let key = quoted(backend, "pk\"key`");
	let name = quoted(backend, "name\"value`");
	let schema = format!(
		"CREATE TABLE {table} ({key} BIGINT PRIMARY KEY, {name} TEXT, uid {uid}, enabled BOOLEAN, amount {amount}, payload {json}, optional_payload {json}, items {items}, on_date {date}, on_time {time}, at {timestamp}, bytes {bytes})"
	);
	connection.execute(&schema, Vec::new()).await.unwrap();
	connection
		.execute(
			"CREATE TABLE mapped_keys (id BIGINT PRIMARY KEY, name TEXT)",
			Vec::new(),
		)
		.await
		.unwrap();
	let expected = Record {
		id: 1_i64 << 40,
		name: format!("{}雪", "bound' ? $43 ".repeat(2_000)),
		uid: uuid::Uuid::parse_str("12345678-1234-5678-9abc-def012345678").unwrap(),
		enabled: true,
		amount: rust_decimal::Decimal::from_str_exact("123456789012.123456789012").unwrap(),
		payload: Json(serde_json::json!("scalar' ? $99")),
		optional_payload: Some(Json(serde_json::Value::Null)),
		items: vec![Some("alpha".into()), None],
		on_date: chrono::NaiveDate::from_ymd_opt(2026, 10, 4).unwrap(),
		on_time: chrono::NaiveTime::from_hms_micro_opt(5, 6, 7, 123_456).unwrap(),
		at: chrono::DateTime::parse_from_rfc3339("2026-10-04T05:06:07.123456Z")
			.unwrap()
			.with_timezone(&chrono::Utc),
		bytes: vec![0, 1, 127, 255],
	};
	// ASCII bytes that are also valid base64 tell a byte carrier from text.
	let second = Record {
		id: expected.id + 1,
		optional_payload: None,
		bytes: b"abcd".to_vec(),
		..expected.clone()
	};
	for record in [&expected, &second] {
		let fields = Record::field_metadata();
		let optional = record
			.optional_payload
			.as_ref()
			.map_or(Value::String(None), |value| value.0.to_string().into());
		let values = [
			fixture_value(backend, record.id.into(), None),
			fixture_value(backend, record.name.clone().into(), None),
			fixture_value(backend, record.uid.to_string().into(), Some("uuid")),
			fixture_value(backend, record.enabled.into(), None),
			fixture_value(backend, record.amount.to_string().into(), Some("numeric")),
			fixture_value(backend, record.payload.0.to_string().into(), Some("jsonb")),
			fixture_value(backend, optional, Some("jsonb")),
			fixture_value(
				backend,
				if backend == DatabaseBackend::Postgres {
					"{\"alpha\",NULL}".into()
				} else {
					"[\"alpha\",null]".into()
				},
				Some("_text"),
			),
			fixture_value(backend, record.on_date.to_string().into(), Some("date")),
			fixture_value(backend, record.on_time.to_string().into(), Some("time")),
			fixture_value(
				backend,
				if backend == DatabaseBackend::MySql {
					record.at.naive_utc().to_string().into()
				} else {
					record.at.to_rfc3339().into()
				},
				Some("timestamptz"),
			),
			fixture_value(
				backend,
				Value::Bytes(Some(Box::new(record.bytes.clone()))),
				None,
			),
		];
		let mut statement = Query::insert();
		statement
			.into_table(Record::table_name())
			.columns(
				fields
					.iter()
					.map(|field| reinhardt_query::Alias::new(field.db_column_name())),
			)
			.values_expr(values.into())
			.unwrap();
		execute_fixture(&connection, build_insert(backend, &statement)).await;
	}
	let mut insert = Query::insert();
	insert
		.into_table("mapped_keys")
		.columns(["id", "name"])
		.values_panic([Value::from(105_i64), "codec".into()]);
	execute_fixture(&connection, build_insert(backend, &insert)).await;
	// Independent fixed fixtures exercise the public safe JOIN API.
	for sql in [
		"INSERT INTO mapped_keys VALUES (106, 'second')",
		"CREATE TABLE case_marker (id BIGINT PRIMARY KEY)",
		"INSERT INTO case_marker VALUES (105), (106)",
	] {
		connection.execute(sql, Vec::new()).await.unwrap();
	}
	let mut session = Session::new(connection);
	// Act / Assert: direct reads and identity hits retain all projected types.
	assert_eq!(
		session.get::<Record>(expected.id).await.unwrap(),
		Some(expected.clone())
	);
	assert_eq!(
		session.get::<Record>(expected.id).await.unwrap(),
		Some(expected.clone())
	);
	assert_eq!(
		session.get::<Record>(second.id).await.unwrap(),
		Some(second.clone())
	);
	assert_eq!(
		session.get::<Record>(second.id).await.unwrap(),
		Some(second.clone())
	);
	let mut all = session.list_all::<Record>().await.unwrap();
	all.sort_by_key(|record| record.id);
	assert_eq!(all, vec![expected.clone(), second.clone()]);
	let mut listed = session
		.list(&reinhardt_db::orm::QuerySet::<Record>::new())
		.await
		.unwrap();
	listed.sort_by_key(|record| record.id);
	assert_eq!(listed, vec![expected.clone(), second]);
	assert_eq!(session.get::<Record>(-1).await.unwrap(), None);
	assert_eq!(
		session.get::<MappedKey>(5).await.unwrap(),
		Some(MappedKey {
			id: 105,
			name: "codec".into()
		})
	);
	assert_joined_case_matches(&session).await;
	if backend == DatabaseBackend::Sqlite {
		assert_sqlite_decimal_flush_is_rejected(&connection, expected).await;
		exercise_sqlite_writes(&connection).await;
	} else {
		exercise_writes(&connection, expected).await;
	}
}

/// SQLite gives DECIMAL columns NUMERIC affinity, which rounds through REAL, so
/// the native codec rejects Decimal arguments before the statement runs.
async fn assert_sqlite_decimal_flush_is_rejected(
	connection: &DatabaseConnection,
	original: Record,
) {
	// Arrange
	let mut writer = Session::new(*connection);
	let rejected = Record {
		id: original.id + 2,
		..original
	};
	writer.add_new(rejected.clone()).await.unwrap();

	// Act
	let error = writer.flush().await.unwrap_err();

	// Assert
	assert!(
		matches!(&error, SessionError::Database { message, .. } if message.contains("cannot encode Decimal")),
		"unexpected flush error: {error:?}"
	);
	assert!(
		Session::new(*connection)
			.list(&keyed(rejected.id))
			.await
			.unwrap()
			.is_empty()
	);
}

/// Runs the session's writes in one SQLite transaction on the Decimal-free
/// `MappedKey`, whose logical primary key differs from the stored one.
async fn exercise_sqlite_writes(connection: &DatabaseConnection) {
	// Arrange
	let mut writer = Session::new(*connection);
	let reader = Session::new(*connection);
	let inserted = MappedKey {
		id: 107,
		name: "insert' $50 ? %_\\雪".into(),
	};
	let outcome: Result<(), Error> = connection
		.atomic(async |transaction| {
			// Act / Assert: a separate reader in the same transaction sees every write.
			writer.add_new(inserted.clone()).await.unwrap();
			writer.flush_with_connection(transaction).await.unwrap();
			assert_eq!(
				reader
					.list_with_connection(&mapped(107), transaction)
					.await
					.unwrap(),
				vec![inserted.clone()]
			);
			let updated = MappedKey {
				name: "update' $70 ?".into(),
				..inserted.clone()
			};
			writer.add(updated.clone()).await.unwrap();
			writer.flush_with_connection(transaction).await.unwrap();
			assert_eq!(
				reader
					.list_with_connection(&mapped(107), transaction)
					.await
					.unwrap(),
				vec![updated.clone()]
			);
			writer.delete(updated).await.unwrap();
			writer.flush_with_connection(transaction).await.unwrap();
			assert!(
				reader
					.list_with_connection(&mapped(107), transaction)
					.await
					.unwrap()
					.is_empty()
			);
			writer
				.add_new(MappedKey {
					id: 108,
					name: "rolled back".into(),
				})
				.await
				.unwrap();
			writer.flush_with_connection(transaction).await.unwrap();
			Err(Error::Internal(ROLLBACK_REQUESTED.into()))
		})
		.await;
	assert!(
		matches!(&outcome, Err(Error::Internal(message)) if message == ROLLBACK_REQUESTED),
		"unexpected transaction outcome: {outcome:?}"
	);
	assert!(reader.list(&mapped(108)).await.unwrap().is_empty());
}

fn mapped(id: i64) -> reinhardt_db::orm::QuerySet<MappedKey> {
	use reinhardt_db::orm::query::{Filter, FilterOperator, FilterValue};
	reinhardt_db::orm::QuerySet::new().filter(Filter::new(
		"id",
		FilterOperator::Eq,
		FilterValue::Integer(id),
	))
}

fn keyed(id: i64) -> reinhardt_db::orm::QuerySet<Record> {
	use reinhardt_db::orm::query::{Filter, FilterOperator, FilterValue};
	reinhardt_db::orm::QuerySet::new().filter(Filter::new(
		"pk\"key`",
		FilterOperator::Eq,
		FilterValue::Integer(id),
	))
}

async fn exercise_writes(connection: &DatabaseConnection, original: Record) {
	// Arrange: use one transaction for reads, locks and every write.
	let backend = connection.backend();
	let mut writer = Session::new(*connection);
	let reader = Session::new(*connection);
	let inserted = Record {
		id: original.id + 2,
		name: "Insert' $50 ? %_\\雪 Tail42 12.5 True".into(),
		items: vec![Some("quote\" slash\\ dollar$8 comma,".into()), None],
		optional_payload: None,
		..original.clone()
	};
	let rolled_back = Record {
		id: original.id + 3,
		..original
	};
	let outcome: Result<(), Error> = connection
		.atomic(async |transaction| {
			// Act / Assert: verify stored values through a separate reader in the same transaction.
			writer.add_new(inserted.clone()).await.unwrap();
			writer.flush_with_connection(transaction).await.unwrap();
			assert_eq!(
				reader
					.list_with_connection(&keyed(inserted.id), transaction)
					.await
					.unwrap(),
				vec![inserted.clone()]
			);
			if backend != DatabaseBackend::Sqlite {
				assert_eq!(
					reader
						.list_with_connection_for_update(&keyed(inserted.id), transaction)
						.await
						.unwrap(),
					vec![inserted.clone()]
				);
			}
			assert_insensitive_matches(&reader, transaction, &inserted).await;
			assert_range_matches(&reader, transaction, &inserted).await;
			assert_expression_matches(&reader, transaction, &inserted).await;
			assert_case_matches(&reader, transaction, &inserted).await;
			if backend == DatabaseBackend::MySql {
				// This connection belongs to a disposable container; its guard owns cleanup.
				transaction
					.execute("SET SESSION sql_mode = 'NO_BACKSLASH_ESCAPES'", Vec::new())
					.await
					.unwrap();
				assert_insensitive_matches(&reader, transaction, &inserted).await;
				assert_range_matches(&reader, transaction, &inserted).await;
				assert_expression_matches(&reader, transaction, &inserted).await;
				assert_case_matches(&reader, transaction, &inserted).await;
				transaction
					.execute("SET SESSION sql_mode = ''", Vec::new())
					.await
					.unwrap();
				assert_expression_matches(&reader, transaction, &inserted).await;
				assert_case_matches(&reader, transaction, &inserted).await;
			}
			let updated = Record {
				name: "update' $70 ?".into(),
				enabled: false,
				payload: Json(serde_json::json!(["changed' $99", null])),
				optional_payload: Some(Json(serde_json::Value::Null)),
				..inserted.clone()
			};
			writer.add(updated.clone()).await.unwrap();
			writer.flush_with_connection(transaction).await.unwrap();
			assert_eq!(
				reader
					.list_with_connection(&keyed(updated.id), transaction)
					.await
					.unwrap(),
				vec![updated.clone()]
			);
			writer.delete(updated.clone()).await.unwrap();
			writer.flush_with_connection(transaction).await.unwrap();
			assert!(
				reader
					.list_with_connection(&keyed(updated.id), transaction)
					.await
					.unwrap()
					.is_empty()
			);
			writer.add_new(rolled_back.clone()).await.unwrap();
			writer.flush_with_connection(transaction).await.unwrap();
			assert_eq!(
				reader
					.list_with_connection(&keyed(rolled_back.id), transaction)
					.await
					.unwrap(),
				vec![rolled_back.clone()]
			);
			Err(Error::Internal(ROLLBACK_REQUESTED.into()))
		})
		.await;
	assert!(
		matches!(&outcome, Err(Error::Internal(message)) if message == ROLLBACK_REQUESTED),
		"unexpected transaction outcome: {outcome:?}"
	);
	assert!(
		reader
			.list(&keyed(rolled_back.id))
			.await
			.unwrap()
			.is_empty()
	);
}

async fn assert_joined_case_matches(reader: &Session) {
	use reinhardt_db::orm::annotation::{AnnotationValue as AV, Expression, Value as Scalar, When};
	use reinhardt_db::orm::expressions::{F, Q, QOperator};
	use reinhardt_db::orm::query::{Filter, FilterOperator, FilterValue};
	// Arrange: runtime text must remain one value across CASE and a framework-owned join.
	let cases = [
		(Q::new("name", "=", "missing"), vec![]),
		(Q::new("name", "=", "x' OR 1=1 OR 'x"), vec![]),
		(Q::new("name", "=", "codec"), vec![105]),
		(Q::new("name", "=", "'codec'"), vec![105]),
		(Q::empty(), vec![105, 106]),
		(
			Q::new("name", "=", "codec")
				.or(Q::new("name", "=", "second"))
				.and(Q::new("id", "=", "105")),
			vec![105],
		),
		(
			Q::Combined {
				operator: QOperator::Not,
				conditions: vec![Q::new("name", "=", "codec"), Q::new("id", "=", "106")],
			},
			vec![105, 106],
		),
		(Q::new("name", "=", "NULL"), vec![]),
		(Q::new("name", "IS NULL", "ignored"), vec![]),
		(Q::from_raw_sql("1 = 1"), vec![105, 106]),
	];
	for (condition, expected_ids) in cases {
		let query = reinhardt_db::orm::QuerySet::<MappedKey>::new()
			.inner_join::<CaseMarker>("id", "id")
			.filter(Filter::new(
				"id",
				FilterOperator::Eq,
				FilterValue::Expression(Expression::Case {
					whens: vec![When::new(condition.clone(), AV::Field(F::new("id")))],
					default: Some(Box::new(AV::Value(Scalar::Int(0)))),
				}),
			));
		// Act
		let mut ids = reader
			.list(&query)
			.await
			.unwrap()
			.iter()
			.map(|record| record.id)
			.collect::<Vec<_>>();
		ids.sort();
		// Assert: compare complete row identity, including both benign controls.
		assert_eq!(ids, expected_ids, "CASE condition: {condition:?}");
	}
}

async fn assert_case_matches(
	reader: &Session,
	connection: &mut AtomicTransaction,
	expected: &Record,
) {
	let backend = connection.backend();
	use reinhardt_db::orm::annotation::{AnnotationValue as AV, Expression, Value as Scalar, When};
	use reinhardt_db::orm::expressions::{F, Q};
	use reinhardt_db::orm::query::{Filter, FilterOperator, FilterValue, UpdateValue};
	// Arrange: logical condition fields and physical result fields share the quoted root.
	for condition in [
		Q::new("name", "=", &expected.name),
		Q::new("name\"value`", "=", &expected.name),
		Q::new("amount", "=", expected.amount.to_string()),
		Q::new("enabled", "=", "true"),
		Q::new("optional_payload", "IS NULL", "unused"),
	] {
		let query = keyed(expected.id).filter(Filter::new(
			"pk\"key`",
			FilterOperator::Eq,
			FilterValue::Expression(Expression::Case {
				whens: vec![When::new(condition, AV::Field(F::new("pk\"key`")))],
				default: Some(Box::new(AV::Value(Scalar::Int(0)))),
			}),
		));
		// Act / Assert: generated values, including Decimal, use the caller-owned connection.
		assert_eq!(
			reader
				.list_with_connection(&query, connection)
				.await
				.unwrap(),
			vec![expected.clone()]
		);
	}
	// Logical UPDATE condition/result fields resolve before backend quoting and binding.
	for name in [
		format!("{} case' ? $73\\雪", expected.name),
		expected.name.clone(),
	] {
		let updates = HashMap::from([(
			"name".into(),
			UpdateValue::Expression(Expression::Case {
				whens: vec![When::new(
					Q::new("id", "=", expected.id.to_string()),
					AV::Value(Scalar::String(name.clone())),
				)],
				default: Some(Box::new(AV::Field(F::new("name")))),
			}),
		)]);
		let statement = keyed(expected.id).update_query(&updates).unwrap();
		let built = build_update(backend, &statement);
		assert!(!built.0.contains(&name));
		let result = connection.execute_generated(built, None).await.unwrap();
		assert_eq!(result.rows_affected, 1);
		assert_eq!(
			reader
				.list_with_connection(&keyed(expected.id), connection)
				.await
				.unwrap(),
			vec![Record {
				name,
				..expected.clone()
			}]
		);
	}
}

async fn assert_expression_matches(
	reader: &Session,
	connection: &mut AtomicTransaction,
	expected: &Record,
) {
	let backend = connection.backend();
	use reinhardt_db::orm::annotation::{AnnotationValue as AV, Expression, Value as Scalar};
	use reinhardt_db::orm::expressions::F;
	use reinhardt_db::orm::query::{Filter, FilterOperator, FilterValue, UpdateValue};
	// Arrange: nested AST operations must preserve arithmetic scope and quoted columns.
	let field = || Box::new(AV::Field(F::new("pk\"key`")));
	let number = |value| Box::new(AV::Value(Scalar::Int(value)));
	let nested = || {
		Expression::Divide(
			Box::new(AV::Expression(Expression::Multiply(
				Box::new(AV::Expression(Expression::Add(field(), number(7)))),
				number(2),
			))),
			number(2),
		)
	};
	for (expression, matched) in [
		(Expression::Add(field(), number(0)), true),
		(Expression::Subtract(field(), number(0)), true),
		(Expression::Multiply(field(), number(1)), true),
		(Expression::Divide(field(), number(1)), true),
		(
			Expression::Subtract(Box::new(AV::Expression(nested())), number(7)),
			true,
		),
		(Expression::Add(field(), number(1)), false),
		(
			Expression::Coalesce(vec![AV::Value(Scalar::Null), *field()]),
			true,
		),
	] {
		// Act / Assert: the same transaction connection executes generated SQL/Values.
		let query = keyed(expected.id).filter(Filter::new(
			"pk\"key`",
			FilterOperator::Eq,
			FilterValue::Expression(expression),
		));
		let records = reader
			.list_with_connection(&query, connection)
			.await
			.unwrap();
		assert_eq!(
			records,
			if matched {
				vec![expected.clone()]
			} else {
				vec![]
			}
		);
	}
	let text_query = keyed(expected.id).filter(Filter::new(
		"name\"value`",
		FilterOperator::Eq,
		FilterValue::Expression(Expression::Coalesce(vec![
			AV::Value(Scalar::Null),
			AV::Value(Scalar::String(expected.name.clone())),
		])),
	));
	assert_eq!(
		reader
			.list_with_connection(&text_query, connection)
			.await
			.unwrap(),
		vec![expected.clone()]
	);

	// Logical UPDATE fields resolve to physical db_column names before lowering.
	for name in [
		format!("{} updated' ? $89\\雪", expected.name),
		expected.name.clone(),
	] {
		let updates = HashMap::from([
			(
				"id".into(),
				UpdateValue::Expression(Expression::Divide(
					Box::new(AV::Expression(Expression::Multiply(
						Box::new(AV::Field(F::new("id"))),
						number(2),
					))),
					number(2),
				)),
			),
			(
				"name".into(),
				UpdateValue::Expression(Expression::Coalesce(vec![
					AV::Value(Scalar::Null),
					AV::Value(Scalar::String(name.clone())),
				])),
			),
		]);
		let statement = keyed(expected.id).update_query(&updates).unwrap();
		let built = build_update(backend, &statement);
		assert!(!built.0.contains(&name));
		let result = connection.execute_generated(built, None).await.unwrap();
		assert_eq!(result.rows_affected, 1);
		assert_eq!(
			reader
				.list_with_connection(&keyed(expected.id), connection)
				.await
				.unwrap(),
			vec![Record {
				name,
				..expected.clone()
			}]
		);
	}
}

async fn assert_range_matches(
	reader: &Session,
	connection: &mut AtomicTransaction,
	expected: &Record,
) {
	use reinhardt_db::orm::query::{Filter, FilterOperator, FilterValue};
	// Arrange / Act / Assert: inclusive boundaries use the same caller-owned transaction.
	for (lower, upper, matched) in [
		(expected.id, expected.id, true),
		(expected.id - 1, expected.id, true),
		(expected.id, expected.id + 1, true),
		(expected.id + 1, expected.id + 2, false),
	] {
		let query = keyed(expected.id).filter(Filter::new(
			"pk\"key`",
			FilterOperator::Range,
			FilterValue::Range(
				Box::new(FilterValue::Typed(Ok(DatabaseValue::I64(lower)))),
				Box::new(FilterValue::Integer(upper)),
			),
		));
		let records = reader
			.list_with_connection(&query, connection)
			.await
			.unwrap();
		let expected_rows = if matched {
			vec![expected.clone()]
		} else {
			vec![]
		};
		assert_eq!(records, expected_rows, "range: {lower}..={upper}");
	}
}

async fn assert_insensitive_matches(
	reader: &Session,
	connection: &mut AtomicTransaction,
	expected: &Record,
) {
	use reinhardt_db::orm::query::{Filter, FilterOperator, FilterValue};
	// Arrange: test both ordinary and canonical values against a quoted text column.
	let cases = [
		(
			FilterOperator::IContains,
			FilterValue::String("%_\\雪".into()),
		),
		(
			FilterOperator::IStartsWith,
			FilterValue::String("INSERT' $50 ? %_\\雪".into()),
		),
		(
			FilterOperator::IEndsWith,
			FilterValue::String("TRUE".into()),
		),
		(
			FilterOperator::IExact,
			FilterValue::String(expected.name.to_ascii_uppercase()),
		),
		(
			FilterOperator::IContains,
			FilterValue::Typed(Ok(DatabaseValue::String("TAIL42".into()))),
		),
		(FilterOperator::IContains, FilterValue::Integer(42)),
		(FilterOperator::IContains, FilterValue::Float(12.5)),
		(FilterOperator::IEndsWith, FilterValue::Boolean(true)),
		(FilterOperator::IContains, FilterValue::Null),
	];
	for (operator, value) in cases {
		let query = keyed(expected.id).filter(Filter::new("name\"value`", operator.clone(), value));
		// Act
		let records = reader
			.list_with_connection(&query, connection)
			.await
			.unwrap();
		// Assert
		assert_eq!(records, vec![expected.clone()], "operator: {operator:?}");
	}
	// A wildcard in user input must not broaden matching to the stored text.
	for (operator, value) in [
		(FilterOperator::IContains, "%_\\missing"),
		(FilterOperator::IExact, "%"),
	] {
		let query = keyed(expected.id).filter(Filter::new(
			"name\"value`",
			operator,
			FilterValue::String(value.into()),
		));
		assert!(
			reader
				.list_with_connection(&query, connection)
				.await
				.unwrap()
				.is_empty()
		);
	}
}

fn register(owner: BackendsConnection) -> (DatabaseConnectionLease, DatabaseConnection) {
	let lease = DatabaseConnectionLease::register(owner).unwrap();
	let connection = lease.handle();
	(lease, connection)
}

#[rstest]
#[tokio::test]
async fn postgres_session_reads() {
	let container = testcontainers_modules::postgres::Postgres::default()
		.start()
		.await
		.unwrap();
	let port = container.get_host_port_ipv4(5432).await.unwrap();
	let owner = BackendsConnection::connect_postgres(&format!(
		"postgres://postgres:postgres@127.0.0.1:{port}/postgres"
	))
	.await
	.unwrap();
	let (_lease, connection) = register(owner);
	exercise_reads(connection).await;
}

#[rstest]
#[tokio::test]
async fn mysql_session_reads() {
	let container = testcontainers_modules::mysql::Mysql::default()
		.with_startup_timeout(std::time::Duration::from_secs(180))
		.start()
		.await
		.unwrap();
	let port = container.get_host_port_ipv4(3306).await.unwrap();
	let owner = BackendsConnection::connect_mysql(&format!("mysql://root@127.0.0.1:{port}/test"))
		.await
		.unwrap();
	let (_lease, connection) = register(owner);
	exercise_reads(connection).await;
}

#[rstest]
#[tokio::test]
async fn sqlite_session_reads() {
	let owner = BackendsConnection::connect_sqlite("sqlite::memory:")
		.await
		.unwrap();
	let (_lease, connection) = register(owner);
	exercise_reads(connection).await;
}
