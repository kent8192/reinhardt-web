//! Native Session range regressions for backend quoting and inclusive endpoints.
#![cfg(all(feature = "orm", feature = "mysql", feature = "sqlite"))]
#![cfg(not(all(target_family = "wasm", target_os = "unknown")))]

use std::{collections::HashMap, sync::Arc, time::Duration};

use reinhardt_db::backends::backend::DatabaseBackend as NativeBackend;
use reinhardt_db::backends::{MySqlBackend, SqliteBackend};
use reinhardt_db::orm::connection::{BackendsConnection, DatabaseConnectionLease};
use reinhardt_db::orm::inspection::FieldInfo;
use reinhardt_db::orm::query::Filter;
use reinhardt_db::orm::session::Session;
use reinhardt_db::orm::{
	DatabaseBackend, DatabaseConnection, FieldSelector, FilterOperator, FilterValue, Manager,
	Model, QuerySet, QueryValue,
};
use rstest::{fixture, rstest};
use serde::{Deserialize, Serialize};
use sqlx::mysql::MySqlPoolOptions;
use sqlx::sqlite::SqlitePoolOptions;
use testcontainers::{ContainerAsync, ImageExt, runners::AsyncRunner};
use testcontainers_modules::mysql::Mysql;

#[derive(Clone)]
struct Fields;

impl FieldSelector for Fields {
	fn with_alias(self, _alias: &str) -> Self {
		self
	}
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct RangeRow {
	id: i64,
}

impl Model for RangeRow {
	type PrimaryKey = i64;
	type Fields = Fields;
	type Objects = Manager<Self>;

	fn table_name() -> &'static str {
		"range_rows"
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
		vec![FieldInfo {
			name: "id".into(),
			field_type: "reinhardt.orm.models.BigIntegerField".into(),
			nullable: false,
			primary_key: true,
			unique: true,
			blank: false,
			editable: true,
			default: None,
			db_default: None,
			db_column: Some("quoted\"id`".into()),
			choices: None,
			attributes: HashMap::new(),
			domain: None,
			storage_kind: None,
		}]
	}
}

struct RangeDatabase {
	_lease: DatabaseConnectionLease,
	connection: DatabaseConnection,
	_container: Option<ContainerAsync<Mysql>>,
}

#[fixture]
async fn range_database(
	#[default(DatabaseBackend::Sqlite)] backend: DatabaseBackend,
	#[default(false)] no_backslash_escapes: bool,
) -> RangeDatabase {
	let (native, container, quoted_column): (Arc<dyn NativeBackend>, _, _) = match backend {
		DatabaseBackend::MySql => {
			let image = Mysql::default()
				.with_tag("8.0")
				.with_startup_timeout(Duration::from_secs(180));
			let container = if no_backslash_escapes {
				image.with_cmd(["--sql-mode=NO_BACKSLASH_ESCAPES"])
			} else {
				image
			}
			.start()
			.await
			.unwrap();
			let url = format!(
				"mysql://root@{}:{}/test",
				container.get_host().await.unwrap(),
				container.get_host_port_ipv4(3306).await.unwrap(),
			);
			let pool = MySqlPoolOptions::new()
				.max_connections(1)
				.connect(&url)
				.await
				.unwrap();
			(
				Arc::new(MySqlBackend::new(pool)),
				Some(container),
				"`quoted\"id```",
			)
		}
		DatabaseBackend::Sqlite => {
			let pool = SqlitePoolOptions::new()
				.max_connections(1)
				.connect("sqlite::memory:")
				.await
				.unwrap();
			(
				Arc::new(SqliteBackend::new(pool)),
				None,
				"\"quoted\"\"id`\"",
			)
		}
		DatabaseBackend::Postgres => panic!("this fixture covers MySQL and SQLite"),
	};
	let lease = DatabaseConnectionLease::register(BackendsConnection::new(native)).unwrap();
	let database = RangeDatabase {
		connection: lease.handle(),
		_lease: lease,
		_container: container,
	};
	database
		.connection
		.execute(
			&format!("CREATE TABLE range_rows ({quoted_column} BIGINT PRIMARY KEY)"),
			Vec::new(),
		)
		.await
		.unwrap();
	for id in [1_i64, 9_007_199_254_740_993] {
		database
			.connection
			.execute(
				&format!("INSERT INTO range_rows ({quoted_column}) VALUES (?)"),
				vec![QueryValue::Int(id)],
			)
			.await
			.unwrap();
	}
	database
}

#[rstest]
#[case::mysql(DatabaseBackend::MySql, false)]
#[case::mysql_no_backslash_escapes(DatabaseBackend::MySql, true)]
#[case::sqlite(DatabaseBackend::Sqlite, false)]
#[tokio::test]
async fn session_range_includes_each_boundary_and_preserves_wide_integers(
	#[case] backend: DatabaseBackend,
	#[case] no_backslash_escapes: bool,
	#[with(backend, no_backslash_escapes)]
	#[future]
	range_database: RangeDatabase,
) {
	// Arrange
	let database = range_database.await;
	let session = Session::new(database.connection);
	if backend == DatabaseBackend::MySql {
		let rows = database
			.connection
			.query("SELECT @@SESSION.sql_mode AS sql_mode", Vec::new())
			.await
			.unwrap();
		let mode: String = rows[0].get("sql_mode").unwrap();
		assert!(!mode.split(',').any(|mode| mode == "ANSI_QUOTES"));
		assert_eq!(
			mode.split(',').any(|mode| mode == "NO_BACKSLASH_ESCAPES"),
			no_backslash_escapes,
		);
	}

	for id in [1_i64, 9_007_199_254_740_993] {
		for (lower, upper, included) in [
			(id, id, true),
			(id - 1, id, true),
			(id, id + 1, true),
			(id - 2, id - 1, false),
			(id + 1, id + 2, false),
		] {
			let queryset = QuerySet::<RangeRow>::new().filter(Filter::new(
				"quoted\"id`",
				FilterOperator::Range,
				FilterValue::Range(
					Box::new(FilterValue::Integer(lower)),
					Box::new(FilterValue::Int(upper)),
				),
			));

			// Act
			let rows = session.list(&queryset).await.unwrap();

			// Assert
			let expected = if included {
				vec![RangeRow { id }]
			} else {
				vec![]
			};
			assert_eq!(rows, expected, "range: {lower}..={upper}");
		}
	}
}
