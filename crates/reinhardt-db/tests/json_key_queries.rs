#![cfg(all(feature = "postgres", feature = "mysql", feature = "sqlite"))]
// `#[model]` macro expansion references optional feature cfgs that may not be declared on every crate target.
#![allow(unexpected_cfgs)]

//! Multi-backend integration tests for typed JSON key lookups, ordering,
//! containment, grouping, and aggregates across PostgreSQL, MySQL, and SQLite.

use std::time::Duration;

use chrono::{DateTime, TimeZone, Utc};
use reinhardt_core::exception::{DatabaseErrorKind, Error};
use reinhardt_core::macros::model;
use reinhardt_db::backends::DatabaseConnection as BackendsConnection;
use reinhardt_db::backends::types::QueryValue;
use reinhardt_db::orm::Json;
use reinhardt_db::orm::connection::{DatabaseConnection, DatabaseConnectionLease};
use reinhardt_db::orm::func;
use reinhardt_db::orm::query::QuerySet;
use reinhardt_db::orm::query_fields::{AnnotationExpressionKind, LabeledExpression};
use reinhardt_db::orm::{AggregateDateTime, AggregateValue, TypedExpression};
use serde::{Deserialize, Serialize};
use serde_json::json;
use serial_test::serial;
use tempfile::TempDir;
use testcontainers::{
	ContainerAsync, GenericImage, ImageExt,
	core::{IntoContainerPort, WaitFor},
	runners::AsyncRunner,
};

const MAX_CONNECT_RETRIES: u32 = 7;

#[model(app_label = "json_key_queries", table_name = "json_docs")]
#[derive(Clone, Debug, Serialize, Deserialize)]
struct JsonDoc {
	#[field(primary_key = true)]
	id: i64,
	#[field(max_length = 64)]
	category: String,
	data: Option<serde_json::Value>,
	typed_json: Json<serde_json::Value>,
}

enum BackendFixture {
	Postgres {
		connection: DatabaseConnection,
		_lease: DatabaseConnectionLease,
		_container: ContainerAsync<GenericImage>,
	},
	MySql {
		connection: DatabaseConnection,
		_lease: DatabaseConnectionLease,
		_container: ContainerAsync<GenericImage>,
	},
	Sqlite {
		connection: DatabaseConnection,
		_lease: DatabaseConnectionLease,
		_directory: TempDir,
	},
}

impl BackendFixture {
	fn connection(&self) -> DatabaseConnection {
		match self {
			Self::Postgres { connection, .. }
			| Self::MySql { connection, .. }
			| Self::Sqlite { connection, .. } => *connection,
		}
	}

	fn name(&self) -> &'static str {
		match self {
			Self::Postgres { .. } => "postgres",
			Self::MySql { .. } => "mysql",
			Self::Sqlite { .. } => "sqlite",
		}
	}
}

async fn connect_with_retry(url: &str) -> BackendsConnection {
	for attempt in 0..=MAX_CONNECT_RETRIES {
		match BackendsConnection::connect(url).await {
			Ok(connection) => return connection,
			Err(error) if attempt < MAX_CONNECT_RETRIES => {
				eprintln!(
					"json_key_queries connection attempt {} of {} failed: {error}",
					attempt + 1,
					MAX_CONNECT_RETRIES + 1,
				);
				tokio::time::sleep(Duration::from_millis(200 * 2_u64.pow(attempt + 1))).await;
			}
			Err(error) => panic!(
				"json_key_queries connection failed after {} attempts: {error}",
				MAX_CONNECT_RETRIES + 1,
			),
		}
	}
	unreachable!("final attempt either returns or panics")
}

async fn postgres_fixture() -> BackendFixture {
	let container = GenericImage::new("postgres", "16-alpine")
		.with_exposed_port(5432.tcp())
		.with_wait_for(WaitFor::message_on_stderr(
			"database system is ready to accept connections",
		))
		.with_startup_timeout(Duration::from_secs(120))
		.with_env_var("POSTGRES_HOST_AUTH_METHOD", "trust")
		.start()
		.await
		.expect("PostgreSQL 16 container should start");
	let port = container
		.get_host_port_ipv4(5432)
		.await
		.expect("PostgreSQL port should be exposed");
	let owner = connect_with_retry(&format!(
		"postgres://postgres@127.0.0.1:{port}/postgres?sslmode=disable"
	))
	.await;
	let lease = DatabaseConnectionLease::register(owner).expect("PostgreSQL lease should register");
	BackendFixture::Postgres {
		connection: lease.handle(),
		_lease: lease,
		_container: container,
	}
}

async fn mysql_fixture() -> BackendFixture {
	let container = GenericImage::new("mysql", "8.0")
		.with_exposed_port(3306.tcp())
		.with_wait_for(WaitFor::message_on_stderr(
			"port: 3306  MySQL Community Server",
		))
		.with_startup_timeout(Duration::from_secs(180))
		.with_env_var("MYSQL_ROOT_PASSWORD", "test")
		.with_env_var("MYSQL_DATABASE", "json_key_queries")
		.start()
		.await
		.expect("MySQL 8 container should start");
	let port = container
		.get_host_port_ipv4(3306)
		.await
		.expect("MySQL port should be exposed");
	let owner = connect_with_retry(&format!(
		"mysql://root:test@127.0.0.1:{port}/json_key_queries"
	))
	.await;
	let lease = DatabaseConnectionLease::register(owner).expect("MySQL lease should register");
	BackendFixture::MySql {
		connection: lease.handle(),
		_lease: lease,
		_container: container,
	}
}

async fn sqlite_fixture() -> BackendFixture {
	let directory = tempfile::Builder::new()
		.prefix("reinhardt-json-key-queries-")
		.tempdir_in("/tmp")
		.expect("SQLite temporary directory should be created under /tmp");
	let database_path = directory.path().join("json_docs.sqlite");
	let owner =
		BackendsConnection::connect_sqlite(&format!("sqlite:///{}", database_path.display()))
			.await
			.expect("SQLite connection should open");
	let lease = DatabaseConnectionLease::register(owner).expect("SQLite lease should register");
	BackendFixture::Sqlite {
		connection: lease.handle(),
		_lease: lease,
		_directory: directory,
	}
}

async fn create_schema(connection: &DatabaseConnection, backend: &str) {
	let json_type = match backend {
		"postgres" => "JSONB",
		"mysql" => "JSON",
		"sqlite" => "TEXT",
		_ => unreachable!(),
	};
	connection
		.execute(
			&format!(
				"CREATE TABLE json_docs (id BIGINT PRIMARY KEY, category VARCHAR(64) NOT NULL, data {json_type} NULL, typed_json {json_type} NOT NULL)"
			),
			Vec::new(),
		)
		.await
		.expect("json_docs schema should be created");
}

async fn seed_data(connection: &DatabaseConnection, backend: &str) {
	let insert_sql = match backend {
		"postgres" => {
			"INSERT INTO json_docs (id, category, data, typed_json) VALUES ($1, $2, $3, $4)"
		}
		"mysql" | "sqlite" => {
			"INSERT INTO json_docs (id, category, data, typed_json) VALUES (?, ?, ?, ?)"
		}
		_ => unreachable!(),
	};

	let rows: Vec<(i64, &str, Option<serde_json::Value>, serde_json::Value)> = vec![
		(
			1,
			"billing",
			Some(json!({
				"kind": "invoice",
				"amount": 1500.5,
				"qty": 10,
				"flag": true,
				"ts": "2024-06-01T12:00:00Z",
				"meta": {"tier": "gold", "tags": ["a", "b"]},
				"items": [{"price": 100}, {"price": 200}],
				"a'b": "sq",
				"a\"b": "dq",
				"a\\b": "bs",
				"$.x": "dol",
				"a.b": "dot",
				"": "empty",
				"\"quoted\"": "quoted_val",
				"a.\"b": "dot_q_val",
				"a[\"b": "brk_q_val",
				"a\nb": "nl",
				"leap": "2024-02-29T00:00:00Z",
				"big": 9_223_372_036_854_775_808_u64
			})),
			json!({"tag": "rust", "priority": 1}),
		),
		(
			2,
			"billing",
			Some(json!({
				"kind": "Invoice",
				"amount": 200,
				"qty": 1.0,
				"flag": false,
				"ts": "2024-06-01T14:00:00+02:00",
				"meta": {"tier": "silver", "note": null, "empty": {}},
				"leap": "2023-02-29T00:00:00Z",
				"big": i64::MAX
			})),
			json!({"tag": "orm", "priority": 2}),
		),
		(
			3,
			"mismatch",
			Some(json!({
				"kind": 123,
				"amount": "not-a-number",
				"qty": 1.5,
				"flag": "true",
				"ts": "2024-02-30T00:00:00Z",
				"meta": {"tier": null},
				"leap": "2024-2024-02-29T00:00:00Z"
			})),
			json!({"tag": "rust", "priority": 3}),
		),
		(
			4,
			"nulls",
			Some(json!({
				"kind": null,
				"amount": null,
				"qty": null,
				"flag": null,
				"ts": null
			})),
			json!({"tag": "null", "priority": 4}),
		),
		(
			5,
			"special",
			Some(json!({
				"kind": "100%_\\done",
				"amount": 50.0,
				"qty": "1",
				"flag": 1,
				"ts": "not-a-date",
				"leap": "2000-02-29T00:00:00Z"
			})),
			json!({"tag": "special", "priority": 5}),
		),
		(
			6,
			"missing",
			Some(json!({})),
			json!({"tag": "missing", "priority": 6}),
		),
		(
			7,
			"sql_null",
			None,
			json!({"tag": "sql_null", "priority": 7}),
		),
	];

	for (id, category, data, typed_json) in rows {
		let data_param = match data {
			Some(value) => QueryValue::Json(Some(Box::new(value))),
			None => QueryValue::Null,
		};
		let typed_param = QueryValue::Json(Some(Box::new(typed_json)));
		connection
			.execute(
				insert_sql,
				vec![
					QueryValue::Int(id),
					QueryValue::String(category.to_owned()),
					data_param,
					typed_param,
				],
			)
			.await
			.expect("json_docs row should insert");
	}
}

fn label<M, V, K>(expression: TypedExpression<M, V, K>, name: &str) -> LabeledExpression<M, K>
where
	K: AnnotationExpressionKind,
{
	expression
		.label(name)
		.expect("aggregate label should be valid")
}

async fn query_ids(
	qs: QuerySet<JsonDoc>,
	connection: &mut DatabaseConnection,
	backend: &str,
	scenario: &str,
) -> Vec<i64> {
	let mut ids: Vec<i64> = qs
		.all_with_db(connection)
		.await
		.unwrap_or_else(|err| panic!("{backend} scenario '{scenario}' failed: {err}"))
		.into_iter()
		.map(|doc| doc.id)
		.collect();
	ids.sort_unstable();
	ids
}

async fn query_ordered_ids(
	qs: QuerySet<JsonDoc>,
	connection: &mut DatabaseConnection,
	backend: &str,
	scenario: &str,
) -> Vec<i64> {
	qs.all_with_db(connection)
		.await
		.unwrap_or_else(|err| panic!("{backend} scenario '{scenario}' failed: {err}"))
		.into_iter()
		.map(|doc| doc.id)
		.collect()
}

async fn run_matrix(fixture: BackendFixture) {
	let backend = fixture.name();
	let mut connection = fixture.connection();
	create_schema(&connection, backend).await;
	seed_data(&connection, backend).await;

	// 1. Missing key vs JSON null vs SQL NULL vs type mismatch
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new().filter(JsonDoc::field_data().key("kind").exists()),
			&mut connection,
			backend,
			"exists",
		)
		.await,
		vec![1, 2, 3, 4, 5],
	);
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new().filter(JsonDoc::field_data().key("kind").is_json_null()),
			&mut connection,
			backend,
			"is_json_null",
		)
		.await,
		vec![4],
	);
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new()
				.filter(JsonDoc::field_data().key("kind").as_text().is_null()),
			&mut connection,
			backend,
			"as_text().is_null()",
		)
		.await,
		vec![3, 4, 6, 7],
	);
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new()
				.filter(JsonDoc::field_data().key("kind").as_text().is_not_null()),
			&mut connection,
			backend,
			"as_text().is_not_null()",
		)
		.await,
		vec![1, 2, 5],
	);

	// 2. Scalar extraction and comparison rules
	// as_text eq is case-sensitive across all three backends
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new()
				.filter(JsonDoc::field_data().key("kind").as_text().eq("invoice")),
			&mut connection,
			backend,
			"as_text().eq",
		)
		.await,
		vec![1],
	);
	// as_i64 accepts 10 and 1.0, rejects 1.5 and "1"
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new().filter(JsonDoc::field_data().key("qty").as_i64().eq(1_i64)),
			&mut connection,
			backend,
			"as_i64().eq(1) matches 1.0",
		)
		.await,
		vec![2],
	);
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new().filter(JsonDoc::field_data().key("qty").as_i64().eq(10_i64)),
			&mut connection,
			backend,
			"as_i64().eq(10)",
		)
		.await,
		vec![1],
	);
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new().filter(JsonDoc::field_data().key("qty").as_i64().is_null()),
			&mut connection,
			backend,
			"as_i64().is_null() includes 1.5 and string '1'",
		)
		.await,
		vec![3, 4, 5, 6, 7],
	);

	// as_f64 comparisons & range
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new()
				.filter(JsonDoc::field_data().key("amount").as_f64().gt(100.0)),
			&mut connection,
			backend,
			"as_f64().gt(100.0)",
		)
		.await,
		vec![1, 2],
	);
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new().filter(
				JsonDoc::field_data()
					.key("amount")
					.as_f64()
					.range(40.0, 250.0)
			),
			&mut connection,
			backend,
			"as_f64().range(40.0, 250.0)",
		)
		.await,
		vec![2, 5],
	);

	// as_bool
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new().filter(JsonDoc::field_data().key("flag").as_bool().eq(true)),
			&mut connection,
			backend,
			"as_bool().eq(true)",
		)
		.await,
		vec![1],
	);
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new()
				.filter(JsonDoc::field_data().key("flag").as_bool().eq(false)),
			&mut connection,
			backend,
			"as_bool().eq(false)",
		)
		.await,
		vec![2],
	);

	// as_timestamp (RFC 3339 normalized to UTC + invalid date rejection)
	let utc_noon: DateTime<Utc> = Utc.with_ymd_and_hms(2024, 6, 1, 12, 0, 0).unwrap();
	let utc_earlier: DateTime<Utc> = Utc.with_ymd_and_hms(2024, 6, 1, 11, 0, 0).unwrap();
	let utc_later: DateTime<Utc> = Utc.with_ymd_and_hms(2024, 6, 1, 13, 0, 0).unwrap();
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new()
				.filter(JsonDoc::field_data().key("ts").as_timestamp().eq(utc_noon)),
			&mut connection,
			backend,
			"as_timestamp().eq(utc_noon)",
		)
		.await,
		vec![1, 2],
	);
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new().filter(
				JsonDoc::field_data()
					.key("ts")
					.as_timestamp()
					.range(utc_earlier, utc_later)
			),
			&mut connection,
			backend,
			"as_timestamp().range",
		)
		.await,
		vec![1, 2],
	);
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new().filter(
				JsonDoc::field_data()
					.key("ts")
					.as_timestamp()
					.is_in([utc_noon])
			),
			&mut connection,
			backend,
			"as_timestamp().is_in",
		)
		.await,
		vec![1, 2],
	);
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new()
				.filter(JsonDoc::field_data().key("ts").as_timestamp().is_null()),
			&mut connection,
			backend,
			"as_timestamp().is_null() rejects invalid calendar/malformed dates",
		)
		.await,
		vec![3, 4, 5, 6, 7],
	);
	// Leap days, integers beyond i64, control-character keys, plain `json`
	// columns, and out-of-range numbers.
	Box::pin(run_scalar_edge_checks(&mut connection, backend)).await;

	// 3. Nested object path & array index
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new().filter(
				JsonDoc::field_data()
					.key("meta")
					.key("tier")
					.as_text()
					.eq("gold")
			),
			&mut connection,
			backend,
			"nested key path",
		)
		.await,
		vec![1],
	);
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new().filter(
				JsonDoc::field_data()
					.key("items")
					.index(1)
					.key("price")
					.as_i64()
					.eq(200_i64)
			),
			&mut connection,
			backend,
			"array index path",
		)
		.await,
		vec![1],
	);

	// 4. Dynamic & malicious key names
	for (dynamic_key, expected_val) in [
		("a'b".to_owned(), "sq"),
		(r#"a"b"#.to_owned(), "dq"),
		(r"a\b".to_owned(), "bs"),
		("$.x".to_owned(), "dol"),
		("a.b".to_owned(), "dot"),
		(String::new(), "empty"),
	] {
		assert_eq!(
			query_ids(
				QuerySet::<JsonDoc>::new().filter(
					JsonDoc::field_data()
						.key(dynamic_key.clone())
						.as_text()
						.eq(expected_val)
				),
				&mut connection,
				backend,
				&format!("malicious key {dynamic_key:?}"),
			)
			.await,
			vec![1],
			"{backend} malicious key {dynamic_key:?}",
		);
	}

	// Keys combining `"` with leading `"`, `.`, or `[` succeed on PostgreSQL/MySQL and are rejected on SQLite.
	for (ambiguous_key, expected_val) in [
		(r#""quoted""#, "quoted_val"),
		(r#"a."b"#, "dot_q_val"),
		(r#"a["b"#, "brk_q_val"),
	] {
		let key_qs = QuerySet::<JsonDoc>::new().filter(
			JsonDoc::field_data()
				.key(ambiguous_key)
				.as_text()
				.eq(expected_val),
		);
		let contains_qs = QuerySet::<JsonDoc>::new()
			.filter(JsonDoc::field_data().json_contains(json!({ambiguous_key: expected_val})));
		if backend == "sqlite" {
			let key_err = key_qs
				.all_with_db(&mut connection)
				.await
				.expect_err("SQLite must reject ambiguous quoted key");
			assert_eq!(
				key_err.database_kind(),
				Some(DatabaseErrorKind::Unsupported)
			);
			let contains_err = contains_qs
				.all_with_db(&mut connection)
				.await
				.expect_err("SQLite must reject ambiguous quoted key in json_contains");
			assert_eq!(
				contains_err.database_kind(),
				Some(DatabaseErrorKind::Unsupported)
			);
			let delete_err = key_qs
				.delete_with_conn(&mut connection)
				.await
				.expect_err("SQLite filtered delete with ambiguous quoted key must fail");
			assert_eq!(
				delete_err.database_kind(),
				Some(DatabaseErrorKind::Unsupported)
			);
			let update_err = key_qs
				.update_fields_with_conn(
					&mut connection,
					[JsonDoc::field_category().assign("mutated".to_owned())],
				)
				.await
				.expect_err("SQLite filtered update with ambiguous quoted key must fail");
			assert_eq!(
				update_err.database_kind(),
				Some(DatabaseErrorKind::Unsupported)
			);
		} else {
			assert_eq!(
				query_ids(
					key_qs,
					&mut connection,
					backend,
					&format!("ambiguous quoted key {ambiguous_key:?}"),
				)
				.await,
				vec![1],
			);
			assert_eq!(
				query_ids(
					contains_qs,
					&mut connection,
					backend,
					&format!("ambiguous quoted key json_contains {ambiguous_key:?}"),
				)
				.await,
				vec![1],
			);
		}
	}
	if backend == "sqlite" {
		assert_eq!(
			QuerySet::<JsonDoc>::new()
				.count_with_db(&mut connection)
				.await
				.expect("row count"),
			7,
		);
		let mutated_rows = QuerySet::<JsonDoc>::new()
			.filter(JsonDoc::field_category().eq("mutated".to_owned()))
			.count_with_db(&mut connection)
			.await
			.expect("mutated count");
		assert_eq!(mutated_rows, 0);
	}

	// 5. Membership & string lookups
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new().filter(
				JsonDoc::field_data()
					.key("kind")
					.as_text()
					.is_in(["invoice", "other"])
			),
			&mut connection,
			backend,
			"is_in",
		)
		.await,
		vec![1],
	);
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new().filter(
				JsonDoc::field_data()
					.key("kind")
					.as_text()
					.is_in(Vec::<String>::new())
			),
			&mut connection,
			backend,
			"empty is_in",
		)
		.await,
		Vec::<i64>::new(),
	);
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new().filter(
				JsonDoc::field_data()
					.key("kind")
					.as_text()
					.not_in(["invoice"])
			),
			&mut connection,
			backend,
			"not_in",
		)
		.await,
		vec![2, 5],
	);
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new().filter(
				JsonDoc::field_data()
					.key("kind")
					.as_text()
					.not_in(Vec::<String>::new())
			),
			&mut connection,
			backend,
			"empty not_in",
		)
		.await,
		vec![1, 2, 3, 4, 5, 6, 7],
	);
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new().filter(
				JsonDoc::field_data()
					.key("kind")
					.as_text()
					.contains("100%_\\")
			),
			&mut connection,
			backend,
			"contains escaped metacharacters",
		)
		.await,
		vec![5],
	);
	// LIKE case sensitivity is the backend's: JSON key text is case-sensitive on
	// PostgreSQL and MySQL (utf8mb4_bin), while SQLite's LIKE ignores ASCII case.
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new().filter(
				JsonDoc::field_data()
					.key("kind")
					.as_text()
					.contains("invoice")
			),
			&mut connection,
			backend,
			"contains case sensitivity",
		)
		.await,
		if backend == "sqlite" {
			vec![1, 2]
		} else {
			vec![1]
		},
	);
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new().filter(
				JsonDoc::field_data()
					.key("kind")
					.as_text()
					.icontains("DONE")
			),
			&mut connection,
			backend,
			"icontains",
		)
		.await,
		vec![5],
	);
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new().filter(
				JsonDoc::field_data()
					.key("kind")
					.as_text()
					.startswith("100%_")
			),
			&mut connection,
			backend,
			"startswith",
		)
		.await,
		vec![5],
	);
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new().filter(
				JsonDoc::field_data()
					.key("kind")
					.as_text()
					.istartswith("INV")
			),
			&mut connection,
			backend,
			"istartswith",
		)
		.await,
		vec![1, 2],
	);
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new().filter(
				JsonDoc::field_data()
					.key("kind")
					.as_text()
					.endswith("_\\done")
			),
			&mut connection,
			backend,
			"endswith",
		)
		.await,
		vec![5],
	);
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new().filter(
				JsonDoc::field_data()
					.key("kind")
					.as_text()
					.iendswith("_\\DONE")
			),
			&mut connection,
			backend,
			"iendswith",
		)
		.await,
		vec![5],
	);
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new().filter(
				JsonDoc::field_data()
					.key("kind")
					.as_text()
					.iexact("INVOICE")
			),
			&mut connection,
			backend,
			"iexact",
		)
		.await,
		vec![1, 2],
	);

	// regex / iregex: works on Postgres & MySQL, Unsupported error on SQLite
	let regex_res = QuerySet::<JsonDoc>::new()
		.filter(JsonDoc::field_data().key("kind").as_text().regex("^inv"))
		.all_with_db(&mut connection)
		.await;
	let iregex_res = QuerySet::<JsonDoc>::new()
		.filter(JsonDoc::field_data().key("kind").as_text().iregex("^inv"))
		.all_with_db(&mut connection)
		.await;
	if backend == "sqlite" {
		assert_eq!(
			regex_res
				.expect_err("sqlite regex must fail")
				.database_kind(),
			Some(DatabaseErrorKind::Unsupported)
		);
		assert_eq!(
			iregex_res
				.expect_err("sqlite iregex must fail")
				.database_kind(),
			Some(DatabaseErrorKind::Unsupported)
		);
	} else {
		let mut r_ids: Vec<i64> = regex_res
			.expect("regex succeeds")
			.into_iter()
			.map(|d| d.id)
			.collect();
		r_ids.sort_unstable();
		assert_eq!(r_ids, vec![1], "{backend} regex");
		let mut ir_ids: Vec<i64> = iregex_res
			.expect("iregex succeeds")
			.into_iter()
			.map(|d| d.id)
			.collect();
		ir_ids.sort_unstable();
		assert_eq!(ir_ids, vec![1, 2], "{backend} iregex");
	}

	// 6. Containment
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new().filter(JsonDoc::field_data().json_contains(json!({
				"meta": {"tier": "silver", "note": null, "empty": {}}
			}))),
			&mut connection,
			backend,
			"json_contains nested object + null + empty object",
		)
		.await,
		vec![2],
	);
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new()
				.filter(JsonDoc::field_data().json_contains(json!({"flag": true}))),
			&mut connection,
			backend,
			"json_contains bool distinguishes true from 'true' and 1",
		)
		.await,
		vec![1],
	);
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new().filter(JsonDoc::field_data().json_contains(json!({}))),
			&mut connection,
			backend,
			"json_contains empty object excludes SQL NULL",
		)
		.await,
		vec![1, 2, 3, 4, 5, 6],
	);
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new()
				.filter(JsonDoc::field_typed_json().json_contains(json!({"tag": "orm"}))),
			&mut connection,
			backend,
			"json_contains on Json<T> field",
		)
		.await,
		vec![2],
	);
	// A candidate object or scalar does not match inside a stored array.
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new()
				.filter(JsonDoc::field_data().json_contains(json!({"items": {"price": 100}}))),
			&mut connection,
			backend,
			"json_contains object does not match array element",
		)
		.await,
		Vec::<i64>::new(),
	);
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new()
				.filter(JsonDoc::field_data().json_contains(json!({"meta": {"tags": "a"}}))),
			&mut connection,
			backend,
			"json_contains scalar does not match array element",
		)
		.await,
		Vec::<i64>::new(),
	);
	let invalid_contains = QuerySet::<JsonDoc>::new()
		.filter(JsonDoc::field_data().json_contains(json!({"tags": ["a"]})))
		.all_with_db(&mut connection)
		.await
		.expect_err("array containment must return Validation error");
	assert!(matches!(invalid_contains, Error::Validation(_)));

	// 7. Ordering: missing/NULL rows LAST by default in both asc and desc; nulls_first overrides
	let asc_ids = query_ordered_ids(
		QuerySet::<JsonDoc>::new().order_by(JsonDoc::field_data().key("amount").as_f64().asc()),
		&mut connection,
		backend,
		"order asc default nulls last",
	)
	.await;
	assert_eq!(&asc_ids[..3], &[5, 2, 1], "{backend} asc non-null order");
	assert_eq!(asc_ids.len(), 7);

	let desc_ids = query_ordered_ids(
		QuerySet::<JsonDoc>::new().order_by(JsonDoc::field_data().key("amount").as_f64().desc()),
		&mut connection,
		backend,
		"order desc default nulls last",
	)
	.await;
	assert_eq!(&desc_ids[..3], &[1, 2, 5], "{backend} desc non-null order");
	assert_eq!(desc_ids.len(), 7);

	let nulls_first_ids = query_ordered_ids(
		QuerySet::<JsonDoc>::new().order_by(
			JsonDoc::field_data()
				.key("amount")
				.as_f64()
				.asc()
				.nulls_first(),
		),
		&mut connection,
		backend,
		"order asc nulls_first",
	)
	.await;
	assert_eq!(
		&nulls_first_ids[4..],
		&[5, 2, 1],
		"{backend} nulls_first trailing non-null order"
	);

	// 8. Grouping + select_expr + annotate
	let grouped_rows = QuerySet::<JsonDoc>::new()
		.filter(JsonDoc::field_data().key("kind").as_text().is_not_null())
		.group_by_expr(JsonDoc::field_data().key("kind").as_text())
		.select_expr("kind", JsonDoc::field_data().key("kind").as_text())
		.annotate(
			func::sum(JsonDoc::field_data().key("amount").as_f64())
				.label("total")
				.expect("valid label"),
		)
		.expect("annotate sum")
		.annotate(
			func::count(JsonDoc::field_data().key("amount").as_f64())
				.label("cnt")
				.expect("valid label"),
		)
		.expect("annotate count")
		.order_by(JsonDoc::field_data().key("kind").as_text().asc())
		.rows_with_db(&mut connection)
		.await
		.unwrap_or_else(|err| panic!("{backend} group_by_expr failed: {err}"));

	assert_eq!(grouped_rows.len(), 3, "{backend} grouped row count");
	let mut grouped_summary: Vec<(String, i64, f64)> = grouped_rows
		.iter()
		.map(|row| {
			(
				row.get::<String>("kind").expect("kind string"),
				row.get::<i64>("cnt").expect("cnt i64"),
				row.get::<f64>("total").expect("total f64"),
			)
		})
		.collect();
	grouped_summary.sort_by(|a, b| a.0.cmp(&b.0));
	assert_eq!(
		grouped_summary,
		vec![
			("100%_\\done".to_owned(), 1, 50.0),
			("Invoice".to_owned(), 1, 200.0),
			("invoice".to_owned(), 1, 1500.5),
		],
		"{backend} group_by_expr summary"
	);

	// 8b/8c. Model-shaped JSON annotations and HAVING on timestamp aggregates.
	Box::pin(run_grouping_edge_checks(&mut connection, backend, utc_noon)).await;

	// 9. Terminal aggregates: count, sum, avg, min, max
	let agg = QuerySet::<JsonDoc>::new()
		.aggregate_with_db(
			[
				label(
					func::count(JsonDoc::field_data().key("amount").as_f64()),
					"amount_count",
				),
				label(
					func::sum(JsonDoc::field_data().key("amount").as_f64()),
					"amount_sum",
				),
				label(
					func::avg(JsonDoc::field_data().key("amount").as_f64()),
					"amount_avg",
				),
				label(
					func::min(JsonDoc::field_data().key("amount").as_f64()),
					"amount_min",
				),
				label(
					func::max(JsonDoc::field_data().key("amount").as_f64()),
					"amount_max",
				),
				label(
					func::sum(JsonDoc::field_data().key("qty").as_i64()),
					"qty_sum",
				),
				label(
					func::min(JsonDoc::field_data().key("kind").as_text()),
					"kind_min",
				),
				label(
					func::max(JsonDoc::field_data().key("ts").as_timestamp()),
					"ts_max",
				),
			],
			&mut connection,
		)
		.await
		.unwrap_or_else(|err| panic!("{backend} terminal aggregate failed: {err}"));

	assert_eq!(agg.get_i64("amount_count").unwrap(), 3);
	assert!((agg.get_f64("amount_sum").unwrap() - 1750.5).abs() < 1e-9);
	assert!((agg.get_f64("amount_avg").unwrap() - 583.5).abs() < 1e-9);
	assert!(
		matches!(agg.get("amount_min").unwrap(), AggregateValue::Float(v) if (*v - 50.0).abs() < 1e-9)
	);
	assert!(
		matches!(agg.get("amount_max").unwrap(), AggregateValue::Float(v) if (*v - 1500.5).abs() < 1e-9)
	);
	assert_eq!(agg.get_i64("qty_sum").unwrap(), 11);
	assert!(
		matches!(agg.get("kind_min").unwrap(), AggregateValue::String(s) if s == "100%_\\done")
	);
	assert!(matches!(
		agg.get("ts_max").unwrap(),
		AggregateValue::DateTime(AggregateDateTime::Utc(dt)) if *dt == utc_noon
	));

	// 10. Key vs. index container distinction & SQLite unquoted keys with backslashes/spaces
	Box::pin(run_key_vs_index_and_backslash_checks(
		&mut connection,
		backend,
		utc_noon,
	))
	.await;

	// 11. EXPLAIN / EXPLAIN QUERY PLAN probe (Phase 0 item 4)
	Box::pin(run_explain_probe(&mut connection, backend)).await;
}

async fn run_grouping_edge_checks(
	connection: &mut DatabaseConnection,
	backend: &str,
	utc_noon: DateTime<Utc>,
) {
	// 8b. A JSON key scalar annotation plus an aggregate, without an explicit
	// GROUP BY, keeps rows model-shaped.
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new()
				.annotate(label(
					JsonDoc::field_data().key("kind").as_text(),
					"kind_label",
				))
				.expect("annotate JSON key")
				.annotate(label(func::count_all(), "row_count"))
				.expect("annotate count_all"),
			connection,
			backend,
			"JSON key annotation with aggregate stays model-shaped",
		)
		.await,
		vec![1, 2, 3, 4, 5, 6, 7],
	);

	// 8c. HAVING on MAX of a timestamp compares instants, not strings.
	let ts_groups = QuerySet::<JsonDoc>::new()
		.filter(JsonDoc::field_data().key("kind").as_text().is_not_null())
		.group_by_expr(JsonDoc::field_data().key("kind").as_text())
		.select_expr("kind", JsonDoc::field_data().key("kind").as_text())
		.annotate(label(
			func::max(JsonDoc::field_data().key("ts").as_timestamp()),
			"ts_max",
		))
		.expect("annotate max timestamp")
		.having(func::max(JsonDoc::field_data().key("ts").as_timestamp()).eq(utc_noon))
		.rows_with_db(connection)
		.await
		.unwrap_or_else(|err| panic!("{backend} HAVING max timestamp failed: {err}"));
	let mut ts_kinds: Vec<String> = ts_groups
		.iter()
		.map(|row| row.get::<String>("kind").expect("kind string"))
		.collect();
	ts_kinds.sort();
	assert_eq!(
		ts_kinds,
		vec!["Invoice".to_owned(), "invoice".to_owned()],
		"{backend} HAVING max(ts) = utc_noon"
	);
}

async fn run_scalar_edge_checks(connection: &mut DatabaseConnection, backend: &str) {
	// Feb 29 is valid only in leap years, and the year appears once.
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new().filter(
				JsonDoc::field_data()
					.key("leap")
					.as_timestamp()
					.is_not_null()
			),
			connection,
			backend,
			"as_timestamp() accepts Feb 29 only in leap years",
		)
		.await,
		vec![1, 5],
	);

	// Integers outside i64 read as NULL through as_i64 but stay numbers for as_f64.
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new()
				.filter(JsonDoc::field_data().key("big").as_i64().is_not_null()),
			connection,
			backend,
			"as_i64() rejects integers above i64::MAX",
		)
		.await,
		vec![2],
	);
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new()
				.filter(JsonDoc::field_data().key("big").as_i64().eq(i64::MAX)),
			connection,
			backend,
			"as_i64() reads i64::MAX",
		)
		.await,
		vec![2],
	);
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new()
				.filter(JsonDoc::field_data().key("big").as_f64().is_not_null()),
			connection,
			backend,
			"as_f64() reads integers beyond i64",
		)
		.await,
		vec![1, 2],
	);

	// A key containing a control character is addressable on every backend.
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new().filter(JsonDoc::field_data().key("a\nb").as_text().eq("nl")),
			connection,
			backend,
			"key with a newline",
		)
		.await,
		vec![1],
	);

	// Plain `json` columns, which `FieldType::Json` migrations create on
	// PostgreSQL, use the same typed lookups and containment.
	if backend == "postgres" {
		connection
			.execute(
				"ALTER TABLE json_docs ALTER COLUMN typed_json TYPE json",
				Vec::new(),
			)
			.await
			.expect("typed_json should convert to json");
	}
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new()
				.filter(JsonDoc::field_typed_json().key("tag").as_text().eq("rust")),
			connection,
			backend,
			"typed key lookup on Json<T> field",
		)
		.await,
		vec![1, 3],
	);
	assert_eq!(
		query_ids(
			QuerySet::<JsonDoc>::new()
				.filter(JsonDoc::field_typed_json().json_contains(json!({"tag": "orm"}))),
			connection,
			backend,
			"json_contains on Json<T> field",
		)
		.await,
		vec![2],
	);
	if backend == "postgres" {
		// Later grouping scenarios GROUP BY every model column, and `json` has
		// no equality operator.
		connection
			.execute(
				"ALTER TABLE json_docs ALTER COLUMN typed_json TYPE jsonb",
				Vec::new(),
			)
			.await
			.expect("typed_json should convert back to jsonb");
	}

	if backend == "postgres" {
		// jsonb keeps numbers beyond f64; as_f64 reads them as NULL instead of
		// failing the whole query.
		connection
			.execute(
				r#"UPDATE json_docs SET data = data || '{"huge": 1e309}'::jsonb WHERE id = 1"#,
				Vec::new(),
			)
			.await
			.expect("huge number should store in jsonb");
		// Select only `id`: `serde_json::Value` cannot decode 1e309.
		let mut huge_ids: Vec<i64> = QuerySet::<JsonDoc>::new()
			.only(&["id"])
			.filter(JsonDoc::field_data().key("huge").as_f64().is_null())
			.rows_with_db(connection)
			.await
			.unwrap_or_else(|err| panic!("{backend} out-of-range as_f64 failed: {err}"))
			.iter()
			.map(|row| row.get::<i64>("id").expect("id"))
			.collect();
		huge_ids.sort_unstable();
		assert_eq!(huge_ids, vec![1, 2, 3, 4, 5, 6, 7]);
		connection
			.execute(
				"UPDATE json_docs SET data = data - 'huge' WHERE id = 1",
				Vec::new(),
			)
			.await
			.expect("huge number should be removed");
	}
}

async fn run_key_vs_index_and_backslash_checks(
	connection: &mut DatabaseConnection,
	backend: &str,
	utc_noon: DateTime<Utc>,
) {
	let insert_extra_sql = match backend {
		"postgres" => {
			"INSERT INTO json_docs (id, category, data, typed_json) VALUES ($1, $2, $3, $4)"
		}
		"mysql" | "sqlite" => {
			"INSERT INTO json_docs (id, category, data, typed_json) VALUES (?, ?, ?, ?)"
		}
		_ => unreachable!(),
	};
	for (id, cat, doc) in [
		(
			8_i64,
			"edge_array",
			json!(["arr_zero", 42, true, "2024-06-01T12:00:00Z"]),
		),
		(
			9_i64,
			"edge_object",
			json!({
				"0": "obj_zero",
				"items": {"0": "nested_obj_zero"},
				r#"a"\b"#: "v_bs",
				r#"a"\\"#: "v_dbs",
				r#"a"b\"#: "v_trail",
				r#"a" b"#: "v_space",
				"other": "trap"
			}),
		),
		(10_i64, "edge_scalar", json!("scalar_root")),
	] {
		connection
			.execute(
				insert_extra_sql,
				vec![
					QueryValue::Int(id),
					QueryValue::String(cat.to_owned()),
					QueryValue::Json(Some(Box::new(doc))),
					QueryValue::Json(Some(Box::new(json!({})))),
				],
			)
			.await
			.expect("extra edge row should insert");
	}

	let edge_scope = || QuerySet::<JsonDoc>::new().filter(JsonDoc::field_id().gte(8_i64));
	// (a) .key("0") matches ONLY object member (row 9), never array row 8 or scalar row 10
	assert_eq!(
		query_ids(
			edge_scope().filter(JsonDoc::field_data().key("0").exists()),
			connection,
			backend,
			"edge key(0) exists matches only object",
		)
		.await,
		vec![9],
	);
	assert_eq!(
		query_ids(
			edge_scope().filter(JsonDoc::field_data().key("0").is_json_null()),
			connection,
			backend,
			"edge key(0) is_json_null empty",
		)
		.await,
		Vec::<i64>::new(),
	);
	assert_eq!(
		query_ids(
			edge_scope().filter(JsonDoc::field_data().key("0").as_text().eq("obj_zero")),
			connection,
			backend,
			"edge key(0) as_text eq",
		)
		.await,
		vec![9],
	);
	assert_eq!(
		query_ids(
			edge_scope().filter(JsonDoc::field_data().key("0").as_text().is_null()),
			connection,
			backend,
			"edge key(0) as_text is_null excludes object row 9",
		)
		.await,
		vec![8, 10],
	);
	for (scenario, pred) in [
		(
			"edge key(0) as_i64 is_not_null",
			JsonDoc::field_data().key("0").as_i64().is_not_null(),
		),
		(
			"edge key(0) as_f64 is_not_null",
			JsonDoc::field_data().key("0").as_f64().is_not_null(),
		),
		(
			"edge key(0) as_bool is_not_null",
			JsonDoc::field_data().key("0").as_bool().is_not_null(),
		),
		(
			"edge key(0) as_timestamp is_not_null",
			JsonDoc::field_data().key("0").as_timestamp().is_not_null(),
		),
	] {
		assert_eq!(
			query_ids(edge_scope().filter(pred), connection, backend, scenario).await,
			Vec::<i64>::new(),
		);
	}

	// (b) & (c) .index(0) matches ONLY array row 8, never object row 9 or scalar row 10
	assert_eq!(
		query_ids(
			edge_scope().filter(JsonDoc::field_data().index(0).exists()),
			connection,
			backend,
			"edge index(0) exists matches only array",
		)
		.await,
		vec![8],
	);
	assert_eq!(
		query_ids(
			edge_scope().filter(JsonDoc::field_data().index(0).is_json_null()),
			connection,
			backend,
			"edge index(0) is_json_null empty",
		)
		.await,
		Vec::<i64>::new(),
	);
	assert_eq!(
		query_ids(
			edge_scope().filter(JsonDoc::field_data().index(0).as_text().eq("arr_zero")),
			connection,
			backend,
			"edge index(0) as_text eq",
		)
		.await,
		vec![8],
	);
	assert_eq!(
		query_ids(
			edge_scope().filter(JsonDoc::field_data().index(0).as_text().is_null()),
			connection,
			backend,
			"edge index(0) as_text is_null includes object and scalar",
		)
		.await,
		vec![9, 10],
	);
	for (scenario, pred, expected) in [
		(
			"edge index(1) as_i64",
			JsonDoc::field_data().index(1).as_i64().eq(42_i64),
			vec![8],
		),
		(
			"edge index(1) as_f64",
			JsonDoc::field_data().index(1).as_f64().eq(42.0_f64),
			vec![8],
		),
		(
			"edge index(2) as_bool",
			JsonDoc::field_data().index(2).as_bool().eq(true),
			vec![8],
		),
		(
			"edge index(3) as_timestamp",
			JsonDoc::field_data().index(3).as_timestamp().eq(utc_noon),
			vec![8],
		),
		(
			"nested object items with .index(0) does not exist",
			JsonDoc::field_data().key("items").index(0).exists(),
			Vec::new(),
		),
		(
			"nested object items with .index(0).as_text() is null",
			JsonDoc::field_data()
				.key("items")
				.index(0)
				.as_text()
				.is_not_null(),
			Vec::new(),
		),
		(
			"root non-array/non-int scalar index(0) as_i64 is null",
			JsonDoc::field_data().index(0).as_i64().is_not_null(),
			Vec::new(),
		),
		(
			"root non-array/non-bool index(0) as_bool is null",
			JsonDoc::field_data().index(0).as_bool().is_not_null(),
			Vec::new(),
		),
		(
			"root non-array/non-ts index(0) as_timestamp is null",
			JsonDoc::field_data().index(0).as_timestamp().is_not_null(),
			Vec::new(),
		),
	] {
		assert_eq!(
			query_ids(edge_scope().filter(pred), connection, backend, scenario).await,
			expected,
		);
	}

	// Item 2: SQLite unquoted keys with backslashes and spaces across all 3 backends
	for (key_name, expected_val) in [
		(r#"a"\b"#, "v_bs"),
		(r#"a"\\"#, "v_dbs"),
		(r#"a"b\"#, "v_trail"),
		(r#"a" b"#, "v_space"),
	] {
		assert_eq!(
			query_ids(
				edge_scope().filter(
					JsonDoc::field_data()
						.key(key_name)
						.as_text()
						.eq(expected_val)
				),
				connection,
				backend,
				&format!("backslash/space key {key_name:?}"),
			)
			.await,
			vec![9],
		);
		assert_eq!(
			query_ids(
				edge_scope().filter(JsonDoc::field_data().key(key_name).as_text().eq("trap")),
				connection,
				backend,
				&format!("backslash/space key {key_name:?} must not read other key"),
			)
			.await,
			Vec::<i64>::new(),
		);
	}
}

async fn run_explain_probe(connection: &mut DatabaseConnection, backend: &str) {
	// Populate enough rows so planners consider indexes rather than tiny-table seq scans.
	match backend {
		"postgres" => {
			connection
				.execute(
					"CREATE INDEX idx_json_docs_data_gin ON json_docs USING GIN (data jsonb_path_ops)",
					Vec::new(),
				)
				.await
				.expect("PG GIN index should create");
			connection
				.execute(
					"CREATE INDEX idx_json_docs_kind_expr ON json_docs ((CASE WHEN jsonb_typeof(data) = 'object' AND jsonb_typeof(data #> ARRAY['kind']::text[]) = 'string' THEN data #>> ARRAY['kind']::text[] END))",
					Vec::new(),
				)
				.await
				.expect("PG expression index should create");
			connection
				.execute(
					"INSERT INTO json_docs (id, category, data, typed_json) SELECT g, 'bulk', jsonb_build_object('kind', 'bulk_' || g), '{}'::jsonb FROM generate_series(100, 5100) AS g",
					Vec::new(),
				)
				.await
				.expect("PG bulk seed");
			connection
				.execute("ANALYZE json_docs", Vec::new())
				.await
				.expect("PG analyze");

			let expr_bound_plan = connection
				.query(
					"EXPLAIN SELECT id FROM json_docs WHERE (CASE WHEN jsonb_typeof(data) = 'object' AND jsonb_typeof(data #> $1::text[]) = 'string' THEN data #>> $2::text[] END) = $3",
					vec![
						QueryValue::StringArray(vec!["kind".to_owned()]),
						QueryValue::StringArray(vec!["kind".to_owned()]),
						QueryValue::String("bulk_500".to_owned()),
					],
				)
				.await
				.expect("PG explain bound expr");
			let contains_plan = connection
				.query(
					"EXPLAIN SELECT id FROM json_docs WHERE data @> $1::jsonb",
					vec![QueryValue::Json(Some(Box::new(
						json!({"kind": "bulk_500"}),
					)))],
				)
				.await
				.expect("PG explain contains");
			eprintln!("[EXPLAIN postgres contains]: {contains_plan:?}");
			eprintln!("[EXPLAIN postgres bound expr]: {expr_bound_plan:?}");
		}
		"mysql" => {
			connection
				.execute(
					"ALTER TABLE json_docs ADD COLUMN kind_gen VARCHAR(255) COLLATE utf8mb4_bin GENERATED ALWAYS AS (CASE WHEN JSON_TYPE(JSON_EXTRACT(data, '$.\"kind\"')) = 'STRING' THEN JSON_UNQUOTE(JSON_EXTRACT(data, '$.\"kind\"')) COLLATE utf8mb4_bin END) VIRTUAL, ADD INDEX idx_json_docs_kind_gen (kind_gen)",
					Vec::new(),
				)
				.await
				.expect("MySQL generated column index should create");
			for g in 100..=600 {
				connection
					.execute(
						"INSERT INTO json_docs (id, category, data, typed_json) VALUES (?, 'bulk', ?, '{}')",
						vec![
							QueryValue::Int(g),
							QueryValue::String(format!(r#"{{"kind":"bulk_{g}"}}"#)),
						],
					)
					.await
					.expect("MySQL bulk seed");
			}
			let bulk_rows = QuerySet::<JsonDoc>::new()
				.only(&["id"])
				.filter(JsonDoc::field_data().key("kind").as_text().eq("bulk_500"))
				.rows_with_db(connection)
				.await
				.expect("MySQL query against bulk table with generated column index");
			assert_eq!(bulk_rows.len(), 1);
			assert_eq!(bulk_rows[0].get::<i64>("id").unwrap(), 500);
		}
		"sqlite" => {
			connection
				.execute(
					"CREATE INDEX idx_json_docs_kind_expr ON json_docs (CASE WHEN json_type(data, '$.\"kind\"') = 'text' THEN json_extract(data, '$.\"kind\"') END)",
					Vec::new(),
				)
				.await
				.expect("SQLite expression index should create");
			for g in 100..=600 {
				connection
					.execute(
						"INSERT INTO json_docs (id, category, data, typed_json) VALUES (?, 'bulk', ?, '{}')",
						vec![
							QueryValue::Int(g),
							QueryValue::String(format!(r#"{{"kind":"bulk_{g}"}}"#)),
						],
					)
					.await
					.expect("SQLite bulk seed");
			}
			connection
				.execute("ANALYZE", Vec::new())
				.await
				.expect("SQLite analyze");
			let expr_bound_plan = connection
				.query(
					"EXPLAIN QUERY PLAN SELECT id FROM json_docs WHERE (CASE WHEN json_type(data, ?) = 'text' THEN json_extract(data, ?) END) = ?",
					vec![
						QueryValue::String("$.\"kind\"".to_owned()),
						QueryValue::String("$.\"kind\"".to_owned()),
						QueryValue::String("bulk_500".to_owned()),
					],
				)
				.await
				.expect("SQLite explain bound expr");
			let expr_literal_plan = connection
				.query(
					"EXPLAIN QUERY PLAN SELECT id FROM json_docs WHERE (CASE WHEN json_type(data, '$.\"kind\"') = 'text' THEN json_extract(data, '$.\"kind\"') END) = ?",
					vec![QueryValue::String("bulk_500".to_owned())],
				)
				.await
				.expect("SQLite explain literal expr");
			eprintln!("[EXPLAIN QUERY PLAN sqlite bound expr]: {expr_bound_plan:?}");
			eprintln!("[EXPLAIN QUERY PLAN sqlite literal expr]: {expr_literal_plan:?}");
		}
		_ => unreachable!(),
	}
}

#[rstest::rstest]
#[case::postgres("postgres")]
#[case::mysql("mysql")]
#[case::sqlite("sqlite")]
#[tokio::test]
#[serial(json_key_queries)]
async fn json_key_queries_postgres_mysql_and_sqlite_matrix(#[case] target: &str) {
	let fixture = match target {
		"postgres" => postgres_fixture().await,
		"mysql" => mysql_fixture().await,
		"sqlite" => sqlite_fixture().await,
		_ => unreachable!(),
	};
	run_matrix(fixture).await;
}
