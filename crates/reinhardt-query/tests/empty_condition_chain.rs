//! Regression coverage for empty condition chains (#6963).
//!
//! An empty all-chain is the identity of AND and an empty any-chain is the
//! identity of OR, wherever the chain appears. An identity term leaves the
//! statement unchanged, and a chain that has to stand on its own renders as the
//! matching `TRUE` or `FALSE` literal, so every statement stays valid SQL.

use std::sync::Arc;

use reinhardt_query::{
	ColumnDef, Condition, Expr, ExprTrait, JoinType, MySqlQueryBuilder, OnConflict, Order,
	PostgresQueryBuilder, Query, QueryStatementBuilder, SimpleExpr, SqliteQueryBuilder, Value,
	Values,
};
use rstest::*;
use sqlx::{Connection, Row};

mod common;
use common::{MySqlContainer, PgContainer, mysql_container, postgres_container};

#[derive(Debug, Clone, Copy)]
enum Backend {
	Postgres,
	MySql,
	Sqlite,
}

impl Backend {
	fn to_string<S: QueryStatementBuilder>(self, statement: &S) -> String {
		match self {
			Self::Postgres => statement.to_string(PostgresQueryBuilder),
			Self::MySql => statement.to_string(MySqlQueryBuilder),
			Self::Sqlite => statement.to_string(SqliteQueryBuilder),
		}
	}

	/// Quote identifiers and adapt constant boolean literals in an expected SQL
	/// template written with backticks and `TRUE`/`FALSE`.
	fn quote(self, template: &str) -> String {
		match self {
			Self::MySql => template.to_owned(),
			Self::Postgres => template.replace('`', "\""),
			Self::Sqlite => template
				.replace('`', "\"")
				.replace("TRUE", "1")
				.replace("FALSE", "0"),
		}
	}
}

#[derive(Debug, Clone, Copy)]
enum Position {
	First,
	Middle,
	Last,
}

/// The statement reported in #6963, with an empty all-chain at `position`.
fn reported_statement(position: Position) -> reinhardt_query::SelectStatement {
	let mut query = Query::select();
	query.column("result").from("core_operations");
	if matches!(position, Position::First) {
		query.cond_where(Condition::all());
	}
	query.and_where(Expr::col("id").eq(1));
	if matches!(position, Position::Middle) {
		query.cond_where(Condition::all());
	}
	query.and_where(Expr::cust("x = 2"));
	if matches!(position, Position::Last) {
		query.cond_where(Condition::all());
	}
	query
}

#[rstest]
fn empty_all_chain_leaves_where_unchanged(
	#[values(Position::First, Position::Middle, Position::Last)] position: Position,
	#[values(Backend::Postgres, Backend::MySql, Backend::Sqlite)] backend: Backend,
) {
	// Arrange
	let query = reported_statement(position);

	// Act
	let sql = backend.to_string(&query);

	// Assert
	assert_eq!(
		sql,
		backend.quote("SELECT `result` FROM `core_operations` WHERE `id` = 1 AND (x = 2)")
	);
}

#[rstest]
fn dropped_identity_keeps_placeholders_contiguous() {
	// Arrange
	let query = Query::select()
		.column("id")
		.from("documents")
		.and_where(Expr::col("id").eq(1_i64))
		.cond_where(Condition::all())
		.and_where(Expr::col("tenant_id").eq(2_i64))
		.to_owned();

	// Act
	let (sql, values) = query.build(PostgresQueryBuilder);

	// Assert
	assert_eq!(
		sql,
		r#"SELECT "id" FROM "documents" WHERE "id" = $1 AND "tenant_id" = $2"#
	);
	assert_eq!(values, Values(vec![1_i64.into(), 2_i64.into()]));
}

#[rstest]
#[case::lone_empty_all(Condition::all(), "")]
#[case::lone_empty_any(Condition::any(), " WHERE FALSE")]
#[case::negated_empty_all(Condition::all().not(), " WHERE FALSE")]
#[case::negated_empty_any(Condition::any().not(), "")]
#[case::identity_inside_all(
	Condition::all().add(Expr::col("tenant_id").eq(1)).add(Condition::all()),
	" WHERE `tenant_id` = 1"
)]
#[case::identity_inside_any(
	Condition::any().add(Expr::col("tenant_id").eq(1)).add(Condition::any()),
	" WHERE `tenant_id` = 1"
)]
#[case::false_inside_all(
	Condition::all().add(Expr::col("tenant_id").eq(1)).add(Condition::any()),
	" WHERE (`tenant_id` = 1 AND FALSE)"
)]
#[case::true_inside_any(
	Condition::any().add(Expr::col("tenant_id").eq(1)).add(Condition::all()),
	" WHERE (`tenant_id` = 1 OR TRUE)"
)]
#[case::only_identities(
	Condition::all().add(Condition::all()).add(Condition::any().not()),
	""
)]
#[case::negated_only_identities(Condition::all().add(Condition::all()).not(), " WHERE FALSE")]
#[case::negated_with_identity(
	Condition::any().add(Expr::col("id").eq(2)).add(Condition::any()).not(),
	" WHERE NOT (`id` = 2)"
)]
fn empty_chain_renders_operator_identity(
	#[case] condition: Condition,
	#[case] expected_where: &str,
	#[values(Backend::Postgres, Backend::MySql, Backend::Sqlite)] backend: Backend,
) {
	// Arrange
	let query = Query::select()
		.column("id")
		.from("documents")
		.cond_where(condition)
		.to_owned();

	// Act
	let sql = backend.to_string(&query);

	// Assert
	assert_eq!(
		sql,
		backend.quote(&format!("SELECT `id` FROM `documents`{expected_where}"))
	);
}

#[rstest]
#[case::empty_all(Condition::all(), " HAVING `tenant_id` > 0")]
#[case::empty_any(Condition::any(), " HAVING `tenant_id` > 0 AND FALSE")]
fn having_treats_empty_chain_as_identity(
	#[case] condition: Condition,
	#[case] expected_having: &str,
	#[values(Backend::Postgres, Backend::MySql, Backend::Sqlite)] backend: Backend,
) {
	// Arrange
	let query = Query::select()
		.column("tenant_id")
		.from("documents")
		.group_by("tenant_id")
		.and_having(Expr::col("tenant_id").gt(0))
		.cond_having(condition)
		.to_owned();

	// Act
	let sql = backend.to_string(&query);

	// Assert
	assert_eq!(
		sql,
		backend.quote(&format!(
			"SELECT `tenant_id` FROM `documents` GROUP BY `tenant_id`{expected_having}"
		))
	);
}

#[rstest]
#[case::empty_all(Condition::all(), "TRUE")]
#[case::empty_any(Condition::any(), "FALSE")]
fn join_on_empty_chain_renders_literal(
	#[case] condition: Condition,
	#[case] expected_literal: &str,
	#[values(Backend::Postgres, Backend::MySql, Backend::Sqlite)] backend: Backend,
) {
	// Arrange
	let query = Query::select()
		.column(("documents", "id"))
		.from("documents")
		.join(JoinType::InnerJoin, "tenants", condition)
		.to_owned();

	// Act
	let sql = backend.to_string(&query);

	// Assert
	assert_eq!(
		sql,
		backend.quote(&format!(
			"SELECT `documents`.`id` FROM `documents` INNER JOIN `tenants` ON {expected_literal}"
		))
	);
}

#[rstest]
#[case::beside_filter(Some(Expr::col("id").eq(1_i64)), " WHERE `id` = 1")]
#[case::alone(None, "")]
fn update_drops_empty_all_chain(
	#[case] filter: Option<SimpleExpr>,
	#[case] expected_where: &str,
	#[values(Backend::Postgres, Backend::MySql, Backend::Sqlite)] backend: Backend,
) {
	// Arrange
	let mut query = Query::update();
	query.table("documents").value("tenant_id", 3_i64);
	if let Some(filter) = filter {
		query.and_where(filter);
	}
	query.cond_where(Condition::all());

	// Act
	let sql = backend.to_string(&query);

	// Assert
	assert_eq!(
		sql,
		backend.quote(&format!(
			"UPDATE `documents` SET `tenant_id` = 3{expected_where}"
		))
	);
}

#[rstest]
fn delete_with_empty_any_chain_matches_nothing(
	#[values(Backend::Postgres, Backend::MySql, Backend::Sqlite)] backend: Backend,
) {
	// Arrange
	let query = Query::delete()
		.from_table("documents")
		.cond_where(Condition::any())
		.to_owned();

	// Act
	let sql = backend.to_string(&query);

	// Assert
	assert_eq!(sql, backend.quote("DELETE FROM `documents` WHERE FALSE"));
}

#[rstest]
fn deeply_nested_condition_chain_renders_linearly(
	#[values(Backend::Postgres, Backend::MySql, Backend::Sqlite)] backend: Backend,
) {
	// Arrange: left-folded nested chain of depth 256 (previously O(n^2) passes).
	let mut cond = Condition::all().add(Expr::col("id").eq(0_i64));
	for i in 1..256_i64 {
		cond = Condition::all()
			.add(cond)
			.add(Condition::all())
			.add(Expr::col("id").eq(i));
	}
	let query = Query::select()
		.column("id")
		.from("documents")
		.cond_where(cond)
		.to_owned();

	// Act
	let sql = backend.to_string(&query);

	// Assert
	assert!(sql.starts_with(&backend.quote("SELECT `id` FROM `documents` WHERE (")));
	assert!(sql.contains(&backend.quote("`id` = 0")));
	assert!(sql.contains(&backend.quote("`id` = 255")));
}

#[rstest]
#[tokio::test]
async fn sqlite_constant_predicates_are_not_shadowed_by_true_false_columns() {
	// Arrange: table with columns named "true" and "false".
	let mut connection = sqlx::SqliteConnection::connect("sqlite::memory:")
		.await
		.unwrap();
	for statement in [
		r#"CREATE TABLE "shadowed" ("id" INTEGER PRIMARY KEY, "true" INTEGER NOT NULL, "false" INTEGER NOT NULL)"#,
		r#"CREATE TABLE "tenants" ("id" INTEGER PRIMARY KEY)"#,
		r#"INSERT INTO "shadowed" ("id", "true", "false") VALUES (1, 0, 1), (2, 1, 0)"#,
		r#"INSERT INTO "tenants" ("id") VALUES (1)"#,
	] {
		sqlx::query(statement)
			.execute(&mut connection)
			.await
			.unwrap();
	}

	let delete_sql = Query::delete()
		.from_table("shadowed")
		.cond_where(Condition::any())
		.to_string(SqliteQueryBuilder);
	let join_sql = Query::select()
		.column(("shadowed", "id"))
		.from("shadowed")
		.join(JoinType::InnerJoin, "tenants", Condition::all())
		.order_by(("shadowed", "id"), Order::Asc)
		.to_string(SqliteQueryBuilder);

	// Act
	let deleted = sqlx::query(&delete_sql)
		.execute(&mut connection)
		.await
		.unwrap()
		.rows_affected();
	let joined_ids: Vec<i64> = sqlx::query(&join_sql)
		.fetch_all(&mut connection)
		.await
		.unwrap()
		.into_iter()
		.map(|row| row.get::<i64, _>(0))
		.collect();

	// Assert
	assert_eq!(delete_sql, r#"DELETE FROM "shadowed" WHERE 0"#);
	assert_eq!(
		join_sql,
		r#"SELECT "shadowed"."id" FROM "shadowed" INNER JOIN "tenants" ON 1 ORDER BY "shadowed"."id" ASC"#
	);
	assert_eq!(deleted, 0);
	assert_eq!(joined_ids, vec![1, 2]);
}

/// Tables `documents(id, tenant_id)` with rows (1, 1) and (2, 2), and
/// `tenants(id)` with rows 1 and 2.
fn setup_statements(backend: Backend) -> Vec<String> {
	vec![
		backend.to_string(
			&Query::create_table()
				.table("documents")
				.col(ColumnDef::new("id").big_integer().primary_key(true))
				.col(ColumnDef::new("tenant_id").big_integer().not_null(true))
				.to_owned(),
		),
		backend.to_string(
			&Query::create_table()
				.table("tenants")
				.col(ColumnDef::new("id").big_integer().primary_key(true))
				.to_owned(),
		),
		backend.to_string(
			&Query::insert()
				.into_table("documents")
				.columns(["id", "tenant_id"])
				.values_panic([Value::from(1_i64), 1_i64.into()])
				.values_panic([Value::from(2_i64), 2_i64.into()])
				.to_owned(),
		),
		backend.to_string(
			&Query::insert()
				.into_table("tenants")
				.columns(["id"])
				.values_panic([Value::from(1_i64)])
				.values_panic([Value::from(2_i64)])
				.to_owned(),
		),
	]
}

/// SELECT statements that each contain an empty chain, with the ids each must
/// return from the rows in [`setup_statements`].
fn select_cases(backend: Backend) -> Vec<(&'static str, String, Vec<i64>)> {
	let documents = || {
		let mut query = Query::select();
		query
			.column("id")
			.from("documents")
			.order_by("id", Order::Asc);
		query
	};
	let joined = |on: Condition| {
		Query::select()
			.column(("documents", "id"))
			.from("documents")
			.join(JoinType::InnerJoin, "tenants", on)
			.and_where(Expr::col(("documents", "tenant_id")).eq(1_i64))
			.order_by(("documents", "id"), Order::Asc)
			.to_owned()
	};
	let grouped = |having: Condition| {
		Query::select()
			.column("tenant_id")
			.from("documents")
			.group_by("tenant_id")
			.and_having(Expr::col("tenant_id").gt(0_i64))
			.cond_having(having)
			.order_by("tenant_id", Order::Asc)
			.to_owned()
	};
	vec![
		(
			"empty all-chain between filters",
			backend.to_string(
				documents()
					.and_where(Expr::col("tenant_id").eq(1_i64))
					.cond_where(Condition::all())
					.and_where(Expr::cust("id > 0")),
			),
			vec![1],
		),
		(
			"lone empty all-chain",
			backend.to_string(documents().cond_where(Condition::all())),
			vec![1, 2],
		),
		(
			"lone empty any-chain",
			backend.to_string(documents().cond_where(Condition::any())),
			vec![],
		),
		(
			"negated empty all-chain",
			backend.to_string(documents().cond_where(Condition::all().not())),
			vec![],
		),
		(
			"empty all-chain inside any-chain",
			backend.to_string(
				documents().cond_where(
					Condition::any()
						.add(Expr::col("tenant_id").eq(1_i64))
						.add(Condition::all()),
				),
			),
			vec![1, 2],
		),
		(
			"join on empty all-chain",
			backend.to_string(&joined(Condition::all())),
			vec![1, 1],
		),
		(
			"join on empty any-chain",
			backend.to_string(&joined(Condition::any())),
			vec![],
		),
		(
			"having with empty all-chain",
			backend.to_string(&grouped(Condition::all())),
			vec![1, 2],
		),
		(
			"having with empty any-chain",
			backend.to_string(&grouped(Condition::any())),
			vec![],
		),
	]
}

/// UPDATE and DELETE statements that each contain an empty chain, with the
/// number of rows each must affect. They run after [`select_cases`].
fn write_cases(backend: Backend) -> Vec<(&'static str, String, u64)> {
	vec![
		(
			"update with empty all-chain beside a filter",
			backend.to_string(
				Query::update()
					.table("documents")
					.value("tenant_id", 3_i64)
					.and_where(Expr::col("id").eq(1_i64))
					.cond_where(Condition::all()),
			),
			1,
		),
		(
			"delete with empty any-chain",
			backend.to_string(
				Query::delete()
					.from_table("documents")
					.cond_where(Condition::any()),
			),
			0,
		),
	]
}

#[rstest]
#[tokio::test]
async fn sqlite_executes_empty_chains() {
	// Arrange
	let mut connection = sqlx::SqliteConnection::connect("sqlite::memory:")
		.await
		.unwrap();
	for statement in setup_statements(Backend::Sqlite) {
		sqlx::query(&statement)
			.execute(&mut connection)
			.await
			.unwrap();
	}

	// Act
	let mut selected = Vec::new();
	for (label, sql, expected) in select_cases(Backend::Sqlite) {
		let ids = sqlx::query(&sql)
			.fetch_all(&mut connection)
			.await
			.unwrap_or_else(|error| panic!("{label}: {sql}: {error}"))
			.into_iter()
			.map(|row| row.get::<i64, _>(0))
			.collect::<Vec<_>>();
		selected.push((label, sql, expected, ids));
	}
	let mut written = Vec::new();
	for (label, sql, expected) in write_cases(Backend::Sqlite) {
		let affected = sqlx::query(&sql)
			.execute(&mut connection)
			.await
			.unwrap_or_else(|error| panic!("{label}: {sql}: {error}"))
			.rows_affected();
		written.push((label, sql, expected, affected));
	}

	// Assert
	for (label, sql, expected, ids) in selected {
		assert_eq!(ids, expected, "{label}: {sql}");
	}
	for (label, sql, expected, affected) in written {
		assert_eq!(affected, expected, "{label}: {sql}");
	}
}

#[rstest]
#[tokio::test]
async fn sqlite_insert_select_on_conflict_guards_empty_all_chain() {
	// Arrange: SQLite rejects `INSERT ... SELECT ... FROM t ON CONFLICT` without
	// a WHERE clause, so a source whose only filter is an empty all-chain must
	// still receive the disambiguation guard.
	let mut connection = sqlx::SqliteConnection::connect("sqlite::memory:")
		.await
		.unwrap();
	for statement in setup_statements(Backend::Sqlite) {
		sqlx::query(&statement)
			.execute(&mut connection)
			.await
			.unwrap();
	}
	for table in ["copied_all", "copied_any"] {
		let create_sql = Query::create_table()
			.table(table)
			.col(ColumnDef::new("id").big_integer().primary_key(true))
			.col(ColumnDef::new("tenant_id").big_integer().not_null(true))
			.to_string(SqliteQueryBuilder);
		sqlx::query(&create_sql)
			.execute(&mut connection)
			.await
			.unwrap();
	}
	let seed_conflict = Query::insert()
		.into_table("copied_all")
		.columns(["id", "tenant_id"])
		.values_panic([Value::from(1_i64), 1_i64.into()])
		.to_string(SqliteQueryBuilder);
	sqlx::query(&seed_conflict)
		.execute(&mut connection)
		.await
		.unwrap();

	let mut source_all = Query::select();
	source_all
		.columns(["id", "tenant_id"])
		.from("documents")
		.cond_where(Condition::all());
	let mut insert_all = Query::insert();
	insert_all
		.into_table("copied_all")
		.columns(["id", "tenant_id"])
		.from_subquery(source_all)
		.on_conflict(OnConflict::new().do_nothing());

	let mut source_any = Query::select();
	source_any
		.columns(["id", "tenant_id"])
		.from("documents")
		.cond_where(Condition::any());
	let mut insert_any = Query::insert();
	insert_any
		.into_table("copied_any")
		.columns(["id", "tenant_id"])
		.from_subquery(source_any)
		.on_conflict(OnConflict::new().do_nothing());

	// Act
	let (sql_all, values_all) = insert_all.build(SqliteQueryBuilder);
	let (sql_any, values_any) = insert_any.build(SqliteQueryBuilder);
	let affected_all = sqlx::query(&insert_all.to_string(SqliteQueryBuilder))
		.execute(&mut connection)
		.await
		.unwrap_or_else(|error| panic!("empty all-chain guard failed: {error}"))
		.rows_affected();
	let affected_any = sqlx::query(&insert_any.to_string(SqliteQueryBuilder))
		.execute(&mut connection)
		.await
		.unwrap_or_else(|error| panic!("empty any-chain failed: {error}"))
		.rows_affected();
	let copied_all_ids: Vec<i64> = sqlx::query(
		&Query::select()
			.column("id")
			.from("copied_all")
			.order_by("id", Order::Asc)
			.to_string(SqliteQueryBuilder),
	)
	.fetch_all(&mut connection)
	.await
	.unwrap()
	.into_iter()
	.map(|row| row.get::<i64, _>(0))
	.collect();

	// Assert
	assert_eq!(
		sql_all,
		r#"INSERT INTO "copied_all" ("id", "tenant_id") SELECT "id", "tenant_id" FROM "documents" WHERE ? ON CONFLICT DO NOTHING"#
	);
	assert_eq!(values_all, Values(vec![Value::Bool(Some(true))]));
	assert_eq!(affected_all, 1);
	assert_eq!(copied_all_ids, vec![1, 2]);

	assert_eq!(
		sql_any,
		r#"INSERT INTO "copied_any" ("id", "tenant_id") SELECT "id", "tenant_id" FROM "documents" WHERE 0 ON CONFLICT DO NOTHING"#
	);
	assert_eq!(values_any, Values(vec![]));
	assert_eq!(affected_any, 0);
}

#[rstest]
#[tokio::test]
async fn postgres_executes_empty_chains(
	#[future] postgres_container: (PgContainer, Arc<sqlx::PgPool>, u16, String),
) {
	// Arrange: the container guard owns cleanup, including assertion failures.
	let (_container, pool, _, _) = postgres_container.await;
	for statement in setup_statements(Backend::Postgres) {
		sqlx::query(&statement)
			.execute(pool.as_ref())
			.await
			.unwrap();
	}

	// Act
	let mut selected = Vec::new();
	for (label, sql, expected) in select_cases(Backend::Postgres) {
		let ids = sqlx::query(&sql)
			.fetch_all(pool.as_ref())
			.await
			.unwrap_or_else(|error| panic!("{label}: {sql}: {error}"))
			.into_iter()
			.map(|row| row.get::<i64, _>(0))
			.collect::<Vec<_>>();
		selected.push((label, sql, expected, ids));
	}
	let mut written = Vec::new();
	for (label, sql, expected) in write_cases(Backend::Postgres) {
		let affected = sqlx::query(&sql)
			.execute(pool.as_ref())
			.await
			.unwrap_or_else(|error| panic!("{label}: {sql}: {error}"))
			.rows_affected();
		written.push((label, sql, expected, affected));
	}

	// Assert
	for (label, sql, expected, ids) in selected {
		assert_eq!(ids, expected, "{label}: {sql}");
	}
	for (label, sql, expected, affected) in written {
		assert_eq!(affected, expected, "{label}: {sql}");
	}
}

#[rstest]
#[tokio::test]
async fn mysql_executes_empty_chains(
	#[future] mysql_container: (MySqlContainer, Arc<sqlx::MySqlPool>, u16, String),
) {
	// Arrange: the container guard owns cleanup, including assertion failures.
	let (_container, pool, _, _) = mysql_container.await;
	for statement in setup_statements(Backend::MySql) {
		sqlx::query(&statement)
			.execute(pool.as_ref())
			.await
			.unwrap();
	}

	// Act
	let mut selected = Vec::new();
	for (label, sql, expected) in select_cases(Backend::MySql) {
		let ids = sqlx::query(&sql)
			.fetch_all(pool.as_ref())
			.await
			.unwrap_or_else(|error| panic!("{label}: {sql}: {error}"))
			.into_iter()
			.map(|row| row.get::<i64, _>(0))
			.collect::<Vec<_>>();
		selected.push((label, sql, expected, ids));
	}
	let mut written = Vec::new();
	for (label, sql, expected) in write_cases(Backend::MySql) {
		let affected = sqlx::query(&sql)
			.execute(pool.as_ref())
			.await
			.unwrap_or_else(|error| panic!("{label}: {sql}: {error}"))
			.rows_affected();
		written.push((label, sql, expected, affected));
	}

	// Assert
	for (label, sql, expected, ids) in selected {
		assert_eq!(ids, expected, "{label}: {sql}");
	}
	for (label, sql, expected, affected) in written {
		assert_eq!(affected, expected, "{label}: {sql}");
	}
}
