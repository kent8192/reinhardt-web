//! Native Session regressions for portable escaped case-insensitive lookups.
#![cfg(all(
	feature = "orm",
	feature = "postgres",
	feature = "mysql",
	feature = "sqlite",
	not(all(target_family = "wasm", target_os = "unknown"))
))]

use reinhardt_db::backends::backend::DatabaseBackend as NativeBackend;
use reinhardt_db::backends::{MySqlBackend, PostgresBackend, SqliteBackend};
use reinhardt_db::orm::connection::{BackendsConnection, DatabaseConnectionLease};
use reinhardt_db::orm::inspection::FieldInfo;
use reinhardt_db::orm::session::Session;
use reinhardt_db::orm::{
	DatabaseBackend, DatabaseConnection, FieldSelector, Filter, FilterOperator, FilterValue,
	Manager, Model, QuerySet, QueryValue,
};
use rstest::{fixture, rstest};
use serde::{Deserialize, Serialize};
use sqlx::mysql::MySqlPoolOptions;
use sqlx::postgres::PgPoolOptions;
use sqlx::sqlite::SqlitePoolOptions;
use std::{collections::HashMap, sync::Arc, time::Duration};
use testcontainers::{ContainerAsync, ImageExt, runners::AsyncRunner};
use testcontainers_modules::{mysql::Mysql, postgres::Postgres};

#[derive(Clone)]
struct Fields;

impl FieldSelector for Fields {
	fn with_alias(self, _alias: &str) -> Self {
		self
	}
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Record {
	id: i64,
	#[serde(rename = "na\"me`")]
	name: String,
}

impl Model for Record {
	type PrimaryKey = i64;
	type Fields = Fields;
	type Objects = Manager<Self>;

	fn table_name() -> &'static str {
		"case\"lookup`"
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
		[("id", "BigIntegerField"), ("na\"me`", "CharField")]
			.into_iter()
			.map(|(name, field_type)| FieldInfo {
				name: name.into(),
				field_type: field_type.into(),
				nullable: false,
				primary_key: name == "id",
				unique: false,
				blank: false,
				editable: true,
				default: None,
				db_default: None,
				db_column: None,
				choices: None,
				attributes: HashMap::new(),
				domain: None,
				storage_kind: None,
			})
			.collect()
	}
}

/// A registered one-connection database; the lease keeps the handle valid.
struct Database {
	_lease: DatabaseConnectionLease,
	connection: DatabaseConnection,
}

fn register(backend: Arc<dyn NativeBackend>) -> Database {
	let lease = DatabaseConnectionLease::register(BackendsConnection::new(backend)).unwrap();
	Database {
		connection: lease.handle(),
		_lease: lease,
	}
}

#[fixture]
async fn sqlite_database() -> Database {
	let pool = SqlitePoolOptions::new()
		.max_connections(1)
		.connect("sqlite::memory:")
		.await
		.unwrap();
	register(Arc::new(SqliteBackend::new(pool)))
}

#[fixture]
async fn postgres_database() -> (ContainerAsync<Postgres>, Database) {
	let container = Postgres::default()
		.with_tag("16-alpine")
		.start()
		.await
		.unwrap();
	let port = container.get_host_port_ipv4(5432).await.unwrap();
	let host = container.get_host().await.unwrap();
	let pool = PgPoolOptions::new()
		.max_connections(1)
		.connect(&format!(
			"postgres://postgres:postgres@{host}:{port}/postgres"
		))
		.await
		.unwrap();
	(container, register(Arc::new(PostgresBackend::new(pool))))
}

#[fixture]
async fn mysql_container() -> (ContainerAsync<Mysql>, String) {
	// First-time initialization can exceed the default minute on loaded Docker hosts.
	let container = Mysql::default()
		.with_tag("8.0")
		.with_startup_timeout(Duration::from_secs(180))
		.start()
		.await
		.unwrap();
	let port = container.get_host_port_ipv4(3306).await.unwrap();
	let host = container.get_host().await.unwrap();
	(container, format!("mysql://root@{host}:{port}/test"))
}

/// Connects one MySQL connection whose session runs in `sql_mode`.
///
/// Each mode gets its own connection, so no statement prepared under another
/// mode is reused.
async fn mysql_database(url: &str, sql_mode: &'static str) -> Database {
	let pool = MySqlPoolOptions::new()
		.max_connections(1)
		.after_connect(move |connection, _| {
			Box::pin(async move {
				sqlx::query("SET SESSION sql_mode = ?")
					.bind(sql_mode)
					.execute(connection)
					.await?;
				Ok(())
			})
		})
		.connect(url)
		.await
		.unwrap();
	register(Arc::new(MySqlBackend::new(pool)))
}

async fn exercise_lookups(database: &Database) {
	let backend = database.connection.backend();
	// Arrange: native schemas include both identifier quotes and literal pattern data.
	let (create, insert) = match backend {
		DatabaseBackend::MySql => (
			"CREATE TABLE `case\"lookup``` (`id` BIGINT PRIMARY KEY, `na\"me``` VARCHAR(255) COLLATE utf8mb4_0900_as_cs)",
			"INSERT INTO `case\"lookup``` (`id`, `na\"me```) VALUES (?, ?)",
		),
		DatabaseBackend::Postgres => (
			r#"CREATE TABLE "case""lookup`" ("id" BIGINT PRIMARY KEY, "na""me`" TEXT)"#,
			r#"INSERT INTO "case""lookup`" ("id", "na""me`") VALUES ($1, $2)"#,
		),
		DatabaseBackend::Sqlite => (
			r#"CREATE TABLE "case""lookup`" ("id" BIGINT PRIMARY KEY, "na""me`" TEXT)"#,
			r#"INSERT INTO "case""lookup`" ("id", "na""me`") VALUES (?, ?)"#,
		),
	};
	database
		.connection
		.execute(create, Vec::new())
		.await
		.unwrap();
	for (index, name) in [
		r"stored' ? $55:%_\",
		"prefix stored suffix",
		"%",
		r"stored' ? $55:XX\",
		"42",
		"true",
		"3.5",
	]
	.into_iter()
	.enumerate()
	{
		database
			.connection
			.execute(
				insert,
				vec![
					QueryValue::Int(i64::try_from(index + 1).unwrap()),
					QueryValue::String(name.to_owned()),
				],
			)
			.await
			.unwrap();
	}
	let session = Session::new(database.connection);
	let cases = [
		(FilterOperator::IContains, "STORED", vec![1, 2, 4]),
		(FilterOperator::IStartsWith, "STORED", vec![1, 4]),
		(FilterOperator::IEndsWith, r"%_\", vec![1]),
		(FilterOperator::IExact, r"STORED' ? $55:%_\", vec![1]),
		(FilterOperator::IContains, r"%_\", vec![1]),
		(FilterOperator::IStartsWith, r"STORED' ? $55:%_\", vec![1]),
		(FilterOperator::IExact, "%", vec![3]),
	];
	for (operator, pattern, expected) in cases {
		let query = QuerySet::<Record>::new().filter(Filter::new(
			"na\"me`",
			operator,
			FilterValue::String(pattern.into()),
		));
		// Act
		let records = session.list(&query).await.unwrap();
		let mut ids: Vec<_> = records.iter().map(|record| record.id).collect();
		ids.sort_unstable();
		// Assert: wildcard input cannot broaden the matching rows.
		assert_eq!(ids, expected, "{backend:?}, pattern {pattern:?}");
	}
	for operator in [
		FilterOperator::IContains,
		FilterOperator::IStartsWith,
		FilterOperator::IEndsWith,
	] {
		for (value, expected) in [
			(FilterValue::Integer(42), 5),
			(FilterValue::Int(42), 5),
			(FilterValue::Boolean(true), 6),
			(FilterValue::Bool(true), 6),
			(FilterValue::Float(3.5), 7),
		] {
			let query =
				QuerySet::<Record>::new().filter(Filter::new("na\"me`", operator.clone(), value));
			let records = session.list(&query).await.unwrap();
			assert_eq!(
				records.iter().map(|record| record.id).collect::<Vec<_>>(),
				vec![expected]
			);
		}
		let query =
			QuerySet::<Record>::new().filter(Filter::new("na\"me`", operator, FilterValue::Null));
		let records = session.list(&query).await.unwrap();
		let mut ids: Vec<_> = records.iter().map(|record| record.id).collect();
		ids.sort_unstable();
		assert_eq!(ids, vec![1, 2, 3, 4, 5, 6, 7]);
	}
	// Reset the schema between MySQL modes; fixture guards own cleanup on failure.
	let drop = match backend {
		DatabaseBackend::MySql => "DROP TABLE `case\"lookup```",
		_ => r#"DROP TABLE "case""lookup`""#,
	};
	database.connection.execute(drop, Vec::new()).await.unwrap();
}

#[rstest]
#[tokio::test]
async fn sqlite_case_insensitive_filters(#[future] sqlite_database: Database) {
	exercise_lookups(&sqlite_database.await).await;
}

#[rstest]
#[tokio::test]
async fn postgres_case_insensitive_filters(
	#[future] postgres_database: (ContainerAsync<Postgres>, Database),
) {
	let (_container, database) = postgres_database.await;
	exercise_lookups(&database).await;
}

#[rstest]
#[tokio::test]
async fn mysql_case_insensitive_filters(
	#[future] mysql_container: (ContainerAsync<Mysql>, String),
) {
	let (_container, url) = mysql_container.await;
	for mode in ["", "NO_BACKSLASH_ESCAPES"] {
		let database = mysql_database(&url, mode).await;
		exercise_lookups(&database).await;
	}
}
