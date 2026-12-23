//! Legacy QuerySet arithmetic retains column identity, grouping, and native binds.

#![cfg(native)]

use std::collections::HashMap;
use std::sync::Arc;

use reinhardt_db::backends::backend::DatabaseBackend as NativeBackend;
use reinhardt_db::backends::{MySqlBackend, PostgresBackend, SqliteBackend};
use reinhardt_db::orm::annotation::{AnnotationValue as AV, Expression, Value as Scalar, When};
use reinhardt_db::orm::connection::{BackendsConnection, DatabaseConnectionLease};
use reinhardt_db::orm::expressions::{F, Q};
use reinhardt_db::orm::query::{Filter, FilterOperator, FilterValue, UpdateValue};
use reinhardt_db::orm::query_fields::{TypedExpression, case_when, literal};
use reinhardt_db::orm::session::Session;
use reinhardt_db::orm::{DatabaseBackend, DatabaseConnection, OrmExecutor, QuerySet, QueryValue};
use reinhardt_query::prelude::{
	MySqlQueryBuilder, PostgresQueryBuilder, QueryBuilder, SqliteQueryBuilder, Values,
};
use reinhardt_query::value::Value;
use reinhardt_test::fixtures::{mysql_container, postgres_container};
use rstest::*;
use serde::{Deserialize, Serialize};
use sqlx::mysql::MySqlPoolOptions;
use sqlx::postgres::PgPoolOptions;
use sqlx::sqlite::SqlitePoolOptions;
use testcontainers::{ContainerAsync, GenericImage};

#[reinhardt::model(
	app_label = "arithmetic_regression",
	table_name = "session_insensitive"
)]
#[derive(PartialEq, Serialize, Deserialize)]
struct Item {
	#[field(primary_key = true)]
	id: i64,
}

/// One-connection database, so session settings reach every later statement.
struct ArithmeticDatabase {
	connection: DatabaseConnection,
	_lease: DatabaseConnectionLease,
	_container: Option<ContainerAsync<GenericImage>>,
}

#[fixture]
async fn arithmetic_database(
	#[default(DatabaseBackend::Sqlite)] backend: DatabaseBackend,
) -> ArithmeticDatabase {
	let (native, container): (Arc<dyn NativeBackend>, _) = match backend {
		DatabaseBackend::MySql => {
			let (container, _pool, _port, url) = mysql_container().await;
			let pool = MySqlPoolOptions::new()
				.max_connections(1)
				.connect(&url)
				.await
				.unwrap();
			(Arc::new(MySqlBackend::new(pool)), Some(container))
		}
		DatabaseBackend::Postgres => {
			let (container, _pool, _port, url) = postgres_container().await;
			let pool = PgPoolOptions::new()
				.max_connections(1)
				.connect(&url)
				.await
				.unwrap();
			(Arc::new(PostgresBackend::new(pool)), Some(container))
		}
		DatabaseBackend::Sqlite => {
			let pool = SqlitePoolOptions::new()
				.max_connections(1)
				.connect("sqlite::memory:")
				.await
				.unwrap();
			(Arc::new(SqliteBackend::new(pool)), None)
		}
	};
	let lease = DatabaseConnectionLease::register(BackendsConnection::new(native)).unwrap();
	let database = ArithmeticDatabase {
		connection: lease.handle(),
		_lease: lease,
		_container: container,
	};
	database
		.connection
		.execute(
			"CREATE TABLE session_insensitive (id BIGINT PRIMARY KEY, name TEXT)",
			Vec::new(),
		)
		.await
		.unwrap();
	let insert = match backend {
		DatabaseBackend::Postgres => "INSERT INTO session_insensitive (id, name) VALUES ($1, $2)",
		_ => "INSERT INTO session_insensitive (id, name) VALUES (?, ?)",
	};
	database
		.connection
		.execute(
			insert,
			vec![
				QueryValue::Int(1),
				QueryValue::String("quotes' \\ ? $7 雪".into()),
			],
		)
		.await
		.unwrap();
	database
}

/// Executes one generated statement and returns the affected row count.
async fn execute_generated(database: &ArithmeticDatabase, built: (String, Values)) -> u64 {
	database
		.connection
		.clone()
		.execute_generated(built, None)
		.await
		.unwrap()
		.rows_affected
}

fn field() -> Box<AV> {
	Box::new(AV::Field(F::new("id")))
}

fn number(value: i64) -> Box<AV> {
	Box::new(AV::Value(Scalar::Int(value)))
}

fn nested_identity() -> Expression {
	Expression::Subtract(
		Box::new(AV::Expression(Expression::Divide(
			Box::new(AV::Expression(Expression::Multiply(
				Box::new(AV::Expression(Expression::Add(field(), number(7)))),
				number(2),
			))),
			number(2),
		))),
		number(7),
	)
}

fn case_identity() -> Expression {
	Expression::Case {
		whens: vec![When::new(
			Q::empty(),
			AV::Expression(Expression::Add(field(), number(0))),
		)],
		default: Some(number(0)),
	}
}

async fn assert_native_arithmetic(database: &ArithmeticDatabase) {
	// Arrange: each arithmetic node must retain its grouping and typed constants.
	let backend = database.connection.backend();
	let reader = Session::new(database.connection);
	for (expression, expected) in [
		(Expression::Add(field(), number(0)), vec![Item { id: 1 }]),
		(
			Expression::Subtract(field(), number(0)),
			vec![Item { id: 1 }],
		),
		(
			Expression::Multiply(field(), number(1)),
			vec![Item { id: 1 }],
		),
		(Expression::Divide(field(), number(1)), vec![Item { id: 1 }]),
		(nested_identity(), vec![Item { id: 1 }]),
		(case_identity(), vec![Item { id: 1 }]),
		(Expression::Add(field(), number(1)), vec![]),
		(
			Expression::Coalesce(vec![AV::Value(Scalar::Null), *field()]),
			vec![Item { id: 1 }],
		),
	] {
		let queryset = QuerySet::<Item>::new().filter(Filter::new(
			"id",
			FilterOperator::Eq,
			FilterValue::Expression(expression),
		));
		// Act / Assert: Session executes the native backend's generated SELECT.
		assert_eq!(reader.list(&queryset).await.unwrap(), expected);
	}
	let text = QuerySet::<Item>::new().filter(Filter::new(
		"name",
		FilterOperator::Eq,
		FilterValue::Expression(Expression::Coalesce(vec![
			AV::Value(Scalar::Null),
			AV::Value(Scalar::String("quotes' \\ ? $7 雪".into())),
		])),
	));
	assert_eq!(reader.list(&text).await.unwrap(), vec![Item { id: 1 }]);
	let identity: TypedExpression<Item, i64> = Item::field_id().into();
	for expression in [
		identity.clone() + literal::<Item, i64>(0).unwrap(),
		case_when(identity.clone().gt(0_i64), identity).otherwise(literal::<Item, i64>(0).unwrap()),
	] {
		let annotated = QuerySet::<Item>::new()
			.annotate(expression.label("identity").unwrap())
			.unwrap();
		// Annotations are row projections; Session::list accepts model-shaped queries.
		let statement = annotated.select_related_query().unwrap();
		let built = match backend {
			DatabaseBackend::Postgres => PostgresQueryBuilder.build_select(&statement),
			DatabaseBackend::MySql => MySqlQueryBuilder.build_select(&statement),
			DatabaseBackend::Sqlite => SqliteQueryBuilder.build_select(&statement),
		};
		for value in &built.1.0 {
			assert!(
				matches!(value, Value::BigInt(Some(_))),
				"typed arithmetic binds must remain i64: {value:?}"
			);
		}
		let rows = database
			.connection
			.clone()
			.fetch_all_generated(built, None)
			.await
			.unwrap();
		assert_eq!(rows.len(), 1);
		assert_eq!(rows[0].get::<i64>("id").unwrap(), 1);
		assert_eq!(rows[0].get::<i64>("identity").unwrap(), 1);
	}

	for (expression, operands) in [
		(Expression::Add(field(), number(0)), vec![0_i64]),
		(Expression::Subtract(field(), number(0)), vec![0_i64]),
		(Expression::Multiply(field(), number(1)), vec![1_i64]),
		(Expression::Divide(field(), number(1)), vec![1_i64]),
		(nested_identity(), vec![7_i64, 2, 2, 7]),
		(case_identity(), vec![0_i64, 0]),
	] {
		let queryset = QuerySet::<Item>::new().filter(Filter::new(
			"id",
			FilterOperator::Eq,
			FilterValue::Integer(1),
		));
		let statement = queryset
			.update_query(&HashMap::from([(
				"id".into(),
				UpdateValue::Expression(expression),
			)]))
			.unwrap();
		let built = match backend {
			DatabaseBackend::Postgres => PostgresQueryBuilder.build_update(&statement),
			DatabaseBackend::MySql => MySqlQueryBuilder.build_update(&statement),
			DatabaseBackend::Sqlite => SqliteQueryBuilder.build_update(&statement),
		};
		let expected = operands
			.into_iter()
			.chain([1_i64])
			.map(Into::into)
			.collect();
		assert_eq!(built.1, Values(expected));
		// Act / Assert: bind each generated argument once, including the WHERE key.
		assert_eq!(execute_generated(database, built).await, 1);
		assert_eq!(reader.list(&queryset).await.unwrap(), vec![Item { id: 1 }]);
	}
}

async fn assert_case_conditions_bind(database: &ArithmeticDatabase) {
	// Arrange: CASE predicates must compare runtime text with the stored name as data.
	let backend = database.connection.backend();
	let reader = Session::new(database.connection);
	let stored = "quotes' \\ ? $7 雪";
	for (condition, expected) in [
		(Q::new("name", "=", "missing"), vec![]),
		(Q::new("name", "=", "x' OR 1=1 OR 'x"), vec![]),
		(Q::new("name", "=", stored), vec![Item { id: 1 }]),
		(Q::new("name", "!=", stored), vec![]),
		(
			Q::new("name", "IN", format!("(missing, {stored})")),
			vec![Item { id: 1 }],
		),
		(Q::empty(), vec![Item { id: 1 }]),
		(Q::from_raw_sql("1 = 1"), vec![Item { id: 1 }]),
	] {
		let queryset = QuerySet::<Item>::new().filter(Filter::new(
			"id",
			FilterOperator::Eq,
			FilterValue::Expression(Expression::Case {
				// Typed arithmetic keeps the THEN column backend-quoted, as in case_identity().
				whens: vec![When::new(
					condition.clone(),
					AV::Expression(Expression::Add(field(), number(0))),
				)],
				default: Some(number(0)),
			}),
		));
		// Act / Assert: compare the complete result, including the rejected payload.
		assert_eq!(
			reader.list(&queryset).await.unwrap(),
			expected,
			"CASE condition: {condition:?}"
		);
	}

	// A plain field reference as the CASE result, the advisory's shape, must
	// select the column on every backend rather than the ANSI-quoted text.
	let queryset = QuerySet::<Item>::new().filter(Filter::new(
		"id",
		FilterOperator::Eq,
		FilterValue::Expression(Expression::Case {
			whens: vec![When::new(Q::new("name", "=", stored), *field())],
			default: Some(number(0)),
		}),
	));
	assert_eq!(
		reader.list(&queryset).await.unwrap(),
		vec![Item { id: 1 }],
		"CASE field result"
	);

	// CASE result text in UPDATE binds too; the second pass restores the fixture.
	for name in [format!("{stored} case"), stored.to_owned()] {
		let statement = QuerySet::<Item>::new()
			.filter(Filter::new(
				"id",
				FilterOperator::Eq,
				FilterValue::Integer(1),
			))
			.update_query(&HashMap::from([(
				"name".into(),
				UpdateValue::Expression(Expression::Case {
					whens: vec![When::new(
						Q::new("id", "=", "1"),
						AV::Value(Scalar::String(name.clone())),
					)],
					default: None,
				}),
			)]))
			.expect("CASE update statement should build");
		let built = match backend {
			DatabaseBackend::Postgres => PostgresQueryBuilder.build_update(&statement),
			DatabaseBackend::MySql => MySqlQueryBuilder.build_update(&statement),
			DatabaseBackend::Sqlite => SqliteQueryBuilder.build_update(&statement),
		};
		let texts = built
			.1
			.0
			.iter()
			.filter(|value| matches!(value, Value::String(_)))
			.cloned()
			.collect::<Vec<_>>();
		assert_eq!(texts, vec![Value::from(name.clone())], "{}", built.0);
		for value in &built.1.0 {
			assert!(
				matches!(value, Value::BigInt(Some(_)) | Value::String(Some(_))),
				"unexpected CASE argument: {value:?}"
			);
		}
		// Act
		let affected = execute_generated(database, built).await;
		// Assert: the stored text equals the bound result exactly.
		assert_eq!(affected, 1);
		let renamed = QuerySet::<Item>::new().filter(Filter::new(
			"name",
			FilterOperator::Eq,
			FilterValue::String(name.clone()),
		));
		assert_eq!(reader.list(&renamed).await.unwrap(), vec![Item { id: 1 }]);
	}
}

#[rstest]
#[case::mysql(DatabaseBackend::MySql)]
#[case::postgres(DatabaseBackend::Postgres)]
#[case::sqlite(DatabaseBackend::Sqlite)]
#[tokio::test]
async fn legacy_case_conditions_execute_with_bound_runtime_values(
	#[case] backend: DatabaseBackend,
	#[with(backend)]
	#[future]
	arithmetic_database: ArithmeticDatabase,
) {
	// Arrange: the fixture owns the disposable database and its single-connection pool.
	let database = arithmetic_database.await;
	// Act / Assert
	assert_case_conditions_bind(&database).await;
	if backend == DatabaseBackend::MySql {
		// Fixed modes affect only this RAII-owned container and connection.
		for mode in [
			"SET SESSION sql_mode = 'NO_BACKSLASH_ESCAPES'",
			"SET SESSION sql_mode = ''",
		] {
			database.connection.execute(mode, Vec::new()).await.unwrap();
			assert_case_conditions_bind(&database).await;
		}
	}
}

#[rstest]
#[case::mysql(DatabaseBackend::MySql)]
#[case::postgres(DatabaseBackend::Postgres)]
#[case::sqlite(DatabaseBackend::Sqlite)]
#[tokio::test]
async fn legacy_arithmetic_executes_with_native_quotes_and_binds(
	#[case] backend: DatabaseBackend,
	#[with(backend)]
	#[future]
	arithmetic_database: ArithmeticDatabase,
) {
	// Arrange: the fixture owns the disposable database and its single-connection pool.
	let database = arithmetic_database.await;
	let control = database
		.connection
		.query_one(
			"SELECT id FROM session_insensitive WHERE id = (id + 0)",
			Vec::new(),
		)
		.await
		.unwrap();
	assert_eq!(control.get::<i64>("id"), Some(1));
	// Act / Assert
	assert_native_arithmetic(&database).await;
	if backend == DatabaseBackend::MySql {
		let mode = database
			.connection
			.query_one("SELECT @@SESSION.sql_mode AS sql_mode", Vec::new())
			.await
			.unwrap();
		assert!(mode.get::<String>("sql_mode").unwrap().contains("STRICT_"));
		// Fixed modes affect only this RAII-owned container and connection.
		for mode in [
			"SET SESSION sql_mode = 'NO_BACKSLASH_ESCAPES'",
			"SET SESSION sql_mode = ''",
		] {
			database.connection.execute(mode, Vec::new()).await.unwrap();
			assert_native_arithmetic(&database).await;
		}
	}
}
