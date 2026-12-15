//! Integration tests for the expression module.
//!
//! These tests verify that all components of the expression system
//! work together correctly.

use super::*;
use crate::types::BinOper;
use crate::value::{Value, Values};
use crate::{PostgresQueryBuilder, Query, QueryStatementBuilder, all, any};
use rstest::rstest;

// =============================================================================
// Integration tests: Expr + ExprTrait
// =============================================================================

#[rstest]
fn test_expr_trait_integration() {
	// Verify that Expr implements ExprTrait correctly
	let expr = Expr::col("age").gte(18);
	assert!(matches!(
		expr,
		SimpleExpr::Binary(_, BinOper::GreaterThanOrEqual, _)
	));
}

#[rstest]
fn test_simple_expr_trait_integration() {
	// Verify that SimpleExpr implements ExprTrait correctly
	let simple = SimpleExpr::Column(crate::types::ColumnRef::column("age"));
	let expr = simple.gte(18);
	assert!(matches!(
		expr,
		SimpleExpr::Binary(_, BinOper::GreaterThanOrEqual, _)
	));
}

// =============================================================================
// Integration tests: Expr + Condition
// =============================================================================

#[rstest]
fn test_condition_with_expr() {
	let cond = Cond::all()
		.add(Expr::col("active").eq(true))
		.add(Expr::col("verified").eq(true));

	assert_eq!(cond.condition_type, ConditionType::All);
	assert_eq!(cond.len(), 2);
}

#[rstest]
fn test_nested_condition_with_expr() {
	let cond = Cond::all().add(Expr::col("active").eq(true)).add(
		Cond::any()
			.add(Expr::col("role").eq("admin"))
			.add(Expr::col("role").eq("moderator")),
	);

	assert_eq!(cond.len(), 2);
	// Verify nested condition
	if let ConditionExpression::Condition(inner) = &cond.conditions[1] {
		assert_eq!(inner.condition_type, ConditionType::Any);
		assert_eq!(inner.len(), 2);
	} else {
		panic!("Expected nested Condition");
	}
}

#[rstest]
fn test_condition_with_negation() {
	let cond = Cond::all().add(Expr::col("deleted").eq(true)).not();

	assert!(cond.negate);
	assert_eq!(cond.len(), 1);
}

// =============================================================================
// Integration tests: Expr + SimpleExpr conversions
// =============================================================================

#[rstest]
fn test_expr_to_simple_expr() {
	let expr = Expr::col("name");
	let simple: SimpleExpr = expr.into();
	assert!(matches!(simple, SimpleExpr::Column(_)));
}

#[rstest]
fn test_simple_expr_to_expr() {
	let simple = SimpleExpr::Value(Value::Int(Some(42)));
	let expr: Expr = simple.into();
	assert!(matches!(expr.into_simple_expr(), SimpleExpr::Value(_)));
}

// =============================================================================
// Integration tests: Complex expressions
// =============================================================================

#[rstest]
fn test_complex_where_clause() {
	// Build: active = true AND (role = 'admin' OR role = 'moderator') AND age >= 18
	let cond = Cond::all()
		.add(Expr::col("active").eq(true))
		.add(
			Cond::any()
				.add(Expr::col("role").eq("admin"))
				.add(Expr::col("role").eq("moderator")),
		)
		.add(Expr::col("age").gte(18));

	assert_eq!(cond.len(), 3);
	assert_eq!(cond.condition_type, ConditionType::All);
}

#[rstest]
fn test_case_expression_in_condition() {
	let case_expr = Expr::case()
		.when(Expr::col("status").eq("active"), 1i32)
		.when(Expr::col("status").eq("pending"), 2i32)
		.else_result(0i32);

	// Can use case expression in condition
	let cond = Cond::all().add(case_expr.into_simple_expr().eq(1));
	assert_eq!(cond.len(), 1);
}

#[rstest]
fn test_arithmetic_expression_chain() {
	// Build: (price * quantity) + tax
	let expr = Expr::col("price")
		.mul(Expr::col("quantity"))
		.add(Expr::col("tax"));

	assert!(matches!(expr, SimpleExpr::Binary(_, BinOper::Add, _)));
}

#[rstest]
fn test_pattern_matching_helpers() {
	// Arrange
	let query = Query::select()
		.expr(Expr::col("name").starts_with("John"))
		.expr(Expr::col("email").ends_with("@example.com"))
		.expr(Expr::col("description").contains("important"))
		.to_owned();

	// Act
	let (sql, values) = query.build(PostgresQueryBuilder);

	// Assert
	assert_eq!(
		sql,
		r#"SELECT "name" LIKE $1 ESCAPE '\', "email" LIKE $2 ESCAPE '\', "description" LIKE $3 ESCAPE '\'"#
	);
	assert_eq!(
		values,
		Values(vec![
			"John%".into(),
			"%@example.com".into(),
			"%important%".into()
		])
	);
}

// =============================================================================
// Integration tests: ConditionHolder
// =============================================================================

#[rstest]
fn test_condition_holder_build() {
	let mut holder = ConditionHolder::new();
	holder.add_and(Expr::col("active").eq(true));
	holder.add_and(Expr::col("verified").eq(true));

	let cond = holder.into_condition();
	assert!(cond.is_some());

	let cond = cond.unwrap();
	assert_eq!(cond.condition_type, ConditionType::All);
}

#[rstest]
fn test_condition_holder_or() {
	let mut holder = ConditionHolder::new();
	holder.add_and(Expr::col("active").eq(true));
	holder.add_or(Expr::col("superuser").eq(true));

	let cond = holder.into_condition();
	assert!(cond.is_some());
}

#[rstest]
fn test_condition_holder_set_condition() {
	let mut holder = ConditionHolder::new();
	holder.add_and(Expr::col("temp").eq(true)); // This will be replaced

	let new_cond = Cond::all()
		.add(Expr::col("active").eq(true))
		.add(Expr::col("verified").eq(true));

	holder.set_condition(new_cond);

	let cond = holder.into_condition();
	assert!(cond.is_some());
	let cond = cond.unwrap();
	assert_eq!(cond.len(), 2);
}

// =============================================================================
// Integration tests: Macros
// =============================================================================

#[rstest]
fn test_all_macro_integration() {
	let cond = all![
		Expr::col("active").eq(true),
		Expr::col("verified").eq(true),
		Expr::col("age").gte(18),
	];

	assert_eq!(cond.condition_type, ConditionType::All);
	assert_eq!(cond.len(), 3);
}

#[rstest]
fn test_any_macro_integration() {
	let cond = any![
		Expr::col("role").eq("admin"),
		Expr::col("role").eq("moderator"),
		Expr::col("role").eq("support"),
	];

	assert_eq!(cond.condition_type, ConditionType::Any);
	assert_eq!(cond.len(), 3);
}

#[rstest]
fn test_nested_macros() {
	let cond = all![
		Expr::col("active").eq(true),
		any![
			Expr::col("role").eq("admin"),
			Expr::col("role").eq("moderator"),
		],
	];

	assert_eq!(cond.len(), 2);
	if let ConditionExpression::Condition(inner) = &cond.conditions[1] {
		assert_eq!(inner.condition_type, ConditionType::Any);
	} else {
		panic!("Expected nested Condition");
	}
}

// =============================================================================
// Issue #2568: is_in/is_not_in with empty iterator
// =============================================================================

#[rstest]
fn test_is_in_empty_returns_false() {
	// Arrange
	let empty: Vec<i32> = vec![];

	// Act
	let expr = Expr::col("status").is_in(empty);

	// Assert
	assert!(
		matches!(expr, SimpleExpr::Constant(simple_expr::Keyword::False)),
		"Empty IN () should produce FALSE, got: {:?}",
		expr
	);
}

#[rstest]
fn test_is_not_in_empty_returns_true() {
	// Arrange
	let empty: Vec<i32> = vec![];

	// Act
	let expr = Expr::col("status").is_not_in(empty);

	// Assert
	assert!(
		matches!(expr, SimpleExpr::Constant(simple_expr::Keyword::True)),
		"Empty NOT IN () should produce TRUE, got: {:?}",
		expr
	);
}

#[rstest]
fn test_is_in_nonempty_works_normally() {
	// Arrange / Act
	let expr = Expr::col("status").is_in(["active", "pending"]);

	// Assert
	assert!(matches!(expr, SimpleExpr::Binary(_, BinOper::In, _)));
}

#[rstest]
fn test_is_not_in_nonempty_works_normally() {
	// Arrange / Act
	let expr = Expr::col("status").is_not_in(["deleted"]);

	// Assert
	assert!(matches!(expr, SimpleExpr::Binary(_, BinOper::NotIn, _)));
}

// =============================================================================
// Issue #2565: LIKE helpers escape SQL wildcards
// =============================================================================

#[rstest]
fn test_starts_with_escapes_wildcards() {
	// Arrange
	let query = Query::select()
		.expr(Expr::col("name").starts_with("100%_done"))
		.to_owned();

	// Act
	let (sql, values) = query.build(PostgresQueryBuilder);

	// Assert
	assert_eq!(sql, r#"SELECT "name" LIKE $1 ESCAPE '\'"#);
	assert_eq!(values, Values(vec![r"100\%\_done%".into()]));
}

#[rstest]
fn test_ends_with_escapes_wildcards() {
	// Arrange
	let query = Query::select()
		.expr(Expr::col("name").ends_with("test%"))
		.to_owned();

	// Act
	let (sql, values) = query.build(PostgresQueryBuilder);

	// Assert
	assert_eq!(sql, r#"SELECT "name" LIKE $1 ESCAPE '\'"#);
	assert_eq!(values, Values(vec![r"%test\%".into()]));
}

#[rstest]
fn test_contains_escapes_wildcards() {
	// Arrange
	let query = Query::select()
		.expr(Expr::col("name").contains("50%_off"))
		.to_owned();

	// Act
	let (sql, values) = query.build(PostgresQueryBuilder);

	// Assert
	assert_eq!(sql, r#"SELECT "name" LIKE $1 ESCAPE '\'"#);
	assert_eq!(values, Values(vec![r"%50\%\_off%".into()]));
}

#[rstest]
fn test_contains_escapes_backslash() {
	// Arrange
	let query = Query::select()
		.expr(Expr::col("path").contains(r"C:\Users"))
		.to_owned();

	// Act
	let (sql, values) = query.build(PostgresQueryBuilder);

	// Assert
	assert_eq!(sql, r#"SELECT "path" LIKE $1 ESCAPE '\'"#);
	assert_eq!(values, Values(vec![r"%C:\\Users%".into()]));
}

// =============================================================================
// Issue #2570: Expr::expr_as uses ExprAlias (not AsEnum)
// =============================================================================

#[rstest]
fn test_expr_as_produces_alias() {
	// Arrange / Act
	let expr = Expr::col("name").expr_as("alias_name");

	// Assert
	assert!(
		matches!(expr, SimpleExpr::ExprAlias(_, _)),
		"expr_as should produce ExprAlias, got: {:?}",
		expr
	);
}

#[rstest]
fn test_expr_as_not_as_enum() {
	// Arrange / Act
	let expr = Expr::col("name").expr_as("alias_name");

	// Assert - ensure it is NOT AsEnum (which was the bug)
	assert!(
		!matches!(expr, SimpleExpr::AsEnum(_, _)),
		"expr_as should NOT produce AsEnum (type cast)"
	);
}

#[rstest]
#[case(&[JsonPathSegment::Key("simple".into())], "$.\"simple\"")]
#[case(&[JsonPathSegment::Key("a'b".into())], "$.\"a'b\"")]
#[case(&[JsonPathSegment::Key(r#"a"b"#.into())], r#"$."a\"b""#)]
#[case(&[JsonPathSegment::Key(r"a\b".into())], r#"$."a\\b""#)]
#[case(&[JsonPathSegment::Key("$.x".into())], "$.\"$.x\"")]
#[case(&[JsonPathSegment::Key("a.b".into())], "$.\"a.b\"")]
#[case(&[JsonPathSegment::Key("".into())], "$.\"\"")]
#[case(&[JsonPathSegment::Key("a\nb\u{1}".into())], r#"$."a\u000ab\u0001""#)]
#[case(
	&[
		JsonPathSegment::Key("items".into()),
		JsonPathSegment::Index(0),
		JsonPathSegment::Key("price".into()),
	],
	"$.\"items\"[0].\"price\""
)]
fn test_format_json_path_escapes_keys_and_indexes(
	#[case] segments: &[JsonPathSegment],
	#[case] expected: &str,
) {
	// Act
	let formatted = format_json_path(segments);

	// Assert
	assert_eq!(formatted, expected);
}

#[rstest]
fn test_json_extract_renders_type_guarded_sql_with_bound_paths() {
	// Arrange
	let expr = SimpleExpr::JsonExtract {
		expr: Box::new(Expr::col(("docs", "data")).into_simple_expr()),
		path: vec![JsonPathSegment::Key("amount".into())],
		read_as: JsonReadType::Float64,
	};
	let stmt = Query::select().expr(expr).from("docs").to_owned();

	// Act
	let (pg_sql, pg_values) = stmt.build(PostgresQueryBuilder);
	let (mysql_sql, mysql_values) = stmt.build(crate::MySqlQueryBuilder);
	let (sqlite_sql, sqlite_values) = stmt.build(crate::SqliteQueryBuilder);

	// Assert
	assert_eq!(
		pg_sql,
		r#"SELECT CASE WHEN jsonb_typeof("docs"."data"::jsonb) = 'object' AND jsonb_typeof("docs"."data"::jsonb #> $1::text[]) = 'number' AND abs(("docs"."data"::jsonb #>> $2::text[])::numeric) <= 1.7976931348623157e308 AND (abs(("docs"."data"::jsonb #>> $3::text[])::numeric) = 0 OR abs(("docs"."data"::jsonb #>> $4::text[])::numeric) >= 2.2250738585072014e-308) THEN ("docs"."data"::jsonb #>> $5::text[])::double precision END FROM "docs""#
	);
	assert_eq!(pg_values.0.len(), 5);
	assert_eq!(
		pg_values.0[0],
		Value::String(Some(Box::new(r#"{"amount"}"#.into())))
	);
	assert_eq!(
		mysql_sql,
		"SELECT CASE WHEN JSON_TYPE(`docs`.`data`) = 'OBJECT' AND JSON_TYPE(JSON_EXTRACT(`docs`.`data`, ?)) IN ('INTEGER', 'UNSIGNED INTEGER', 'DOUBLE', 'DECIMAL') THEN CAST(JSON_UNQUOTE(JSON_EXTRACT(`docs`.`data`, ?)) AS DOUBLE) END FROM `docs`"
	);
	assert_eq!(
		mysql_values.0,
		vec!["$.\"amount\"".into(), "$.\"amount\"".into()]
	);
	assert_eq!(
		sqlite_sql,
		r#"SELECT CASE WHEN json_type("docs"."data", ?) IN ('integer', 'real') THEN json_extract("docs"."data", ?) END FROM "docs""#
	);
	assert_eq!(
		sqlite_values.0,
		vec!["$.\"amount\"".into(), "$.\"amount\"".into()]
	);
}

#[rstest]
fn test_json_exists_and_is_null_render_across_backends() {
	// Arrange
	let col = Box::new(Expr::col(("docs", "data")).into_simple_expr());
	let path = vec![JsonPathSegment::Key("kind".into())];
	let exists_stmt = Query::select()
		.from("docs")
		.and_where(SimpleExpr::JsonExists {
			expr: col.clone(),
			path: path.clone(),
		})
		.to_owned();
	let is_null_stmt = Query::select()
		.from("docs")
		.and_where(SimpleExpr::JsonIsNull { expr: col, path })
		.to_owned();

	// Act
	let (pg_exists, _) = exists_stmt.build(PostgresQueryBuilder);
	let (mysql_exists, _) = exists_stmt.build(crate::MySqlQueryBuilder);
	let (sqlite_exists, _) = exists_stmt.build(crate::SqliteQueryBuilder);
	let (pg_null, _) = is_null_stmt.build(PostgresQueryBuilder);
	let (mysql_null, _) = is_null_stmt.build(crate::MySqlQueryBuilder);
	let (sqlite_null, _) = is_null_stmt.build(crate::SqliteQueryBuilder);

	// Assert
	assert_eq!(
		pg_exists,
		r#"SELECT * FROM "docs" WHERE CASE WHEN jsonb_typeof("docs"."data"::jsonb) = 'object' THEN ("docs"."data"::jsonb #> $1::text[]) IS NOT NULL ELSE FALSE END"#
	);
	assert_eq!(
		mysql_exists,
		"SELECT * FROM `docs` WHERE CASE WHEN JSON_TYPE(`docs`.`data`) = 'OBJECT' THEN JSON_EXTRACT(`docs`.`data`, ?) IS NOT NULL ELSE FALSE END"
	);
	assert_eq!(
		sqlite_exists,
		r#"SELECT * FROM "docs" WHERE json_type("docs"."data", ?) IS NOT NULL"#
	);
	assert_eq!(
		pg_null,
		r#"SELECT * FROM "docs" WHERE (jsonb_typeof("docs"."data"::jsonb) = 'object' AND jsonb_typeof("docs"."data"::jsonb #> $1::text[]) = 'null')"#
	);
	assert_eq!(
		mysql_null,
		"SELECT * FROM `docs` WHERE (JSON_TYPE(`docs`.`data`) = 'OBJECT' AND JSON_TYPE(JSON_EXTRACT(`docs`.`data`, ?)) = 'NULL')"
	);
	assert_eq!(
		sqlite_null,
		r#"SELECT * FROM "docs" WHERE json_type("docs"."data", ?) = 'null'"#
	);
}

#[rstest]
fn test_regex_renders_on_postgres_mysql_and_is_rejected_on_sqlite() {
	// Arrange
	let regex_expr = SimpleExpr::Regex {
		expr: Box::new(Expr::col("name").into_simple_expr()),
		pattern: Box::new(Expr::val("^a").into_simple_expr()),
		case_insensitive: true,
	};
	let stmt = Query::select()
		.from("docs")
		.and_where(regex_expr)
		.to_owned();

	// Act
	let (pg_sql, pg_values) = PostgresQueryBuilder
		.build_select_checked(&stmt)
		.expect("Postgres supports regex");
	let (mysql_sql, mysql_values) = crate::MySqlQueryBuilder
		.build_select_checked(&stmt)
		.expect("MySQL supports regex");
	let sqlite_err = crate::SqliteQueryBuilder
		.build_select_checked(&stmt)
		.expect_err("SQLite must reject regex");

	// Assert
	assert_eq!(pg_sql, r#"SELECT * FROM "docs" WHERE "name" ~* $1"#);
	assert_eq!(pg_values, Values(vec!["^a".into()]));
	assert_eq!(
		mysql_sql,
		"SELECT * FROM `docs` WHERE REGEXP_LIKE(`name`, ?, 'i')"
	);
	assert_eq!(mysql_values, Values(vec!["^a".into()]));
	assert_eq!(
		sqlite_err,
		crate::QueryBuildError::UnsupportedBackendFeature {
			feature: "regular expression matching",
			backend: "SQLite",
		}
	);
}

#[rstest]
fn test_mysql_null_ordering_emulates_nulls_first_and_last() {
	// Arrange
	let mut stmt = Query::select();
	stmt.from("docs")
		.order_by_expr_with_nulls(
			Expr::col("score"),
			crate::types::Order::Desc,
			Some(crate::types::NullOrdering::Last),
		)
		.order_by_expr_with_nulls(
			Expr::col("id"),
			crate::types::Order::Asc,
			Some(crate::types::NullOrdering::First),
		);

	// Act
	let (mysql_sql, _) = stmt.build(crate::MySqlQueryBuilder);
	let (pg_sql, _) = stmt.build(PostgresQueryBuilder);
	let (sqlite_sql, _) = stmt.build(crate::SqliteQueryBuilder);

	// Assert
	assert_eq!(
		mysql_sql,
		"SELECT * FROM `docs` ORDER BY (`score` IS NULL) ASC, `score` DESC, (`id` IS NULL) DESC, `id` ASC"
	);
	assert_eq!(
		pg_sql,
		r#"SELECT * FROM "docs" ORDER BY "score" DESC NULLS LAST, "id" ASC NULLS FIRST"#
	);
	assert_eq!(
		sqlite_sql,
		r#"SELECT * FROM "docs" ORDER BY "score" DESC NULLS LAST, "id" ASC NULLS FIRST"#
	);
}

#[rstest]
fn test_sqlite_wraps_json_timestamp_comparisons_in_julianday() {
	// Arrange
	let ts = SimpleExpr::JsonExtract {
		expr: Box::new(Expr::col(("docs", "data")).into_simple_expr()),
		path: vec![JsonPathSegment::Key("ts".into())],
		read_as: JsonReadType::Timestamp,
	};
	let stmt = Query::select()
		.from("docs")
		.and_where(ts.eq(Expr::val("2024-06-01T12:00:00Z")))
		.to_owned();

	// Act
	let (sqlite_sql, sqlite_values) = stmt.build(crate::SqliteQueryBuilder);

	// Assert
	assert!(sqlite_sql.contains("WHERE julianday(CASE WHEN"));
	assert!(sqlite_sql.ends_with("= julianday(?)"));
	assert_eq!(
		sqlite_values.0.last(),
		Some(&Value::String(Some(Box::new(
			"2024-06-01T12:00:00Z".into()
		))))
	);
}

#[rstest]
#[case(r#""quoted""#)]
#[case(r#"a."b"#)]
#[case(r#"a["b"#)]
fn test_sqlite_rejects_ambiguous_quoted_json_keys_while_postgres_and_mysql_accept(
	#[case] key_name: &str,
) {
	let col = Box::new(Expr::col(("docs", "data")).into_simple_expr());
	let path = vec![JsonPathSegment::Key(key_name.to_owned())];
	let variants = vec![
		SimpleExpr::JsonExtract {
			expr: col.clone(),
			path: path.clone(),
			read_as: JsonReadType::Text,
		},
		SimpleExpr::JsonExists {
			expr: col.clone(),
			path: path.clone(),
		},
		SimpleExpr::JsonIsNull {
			expr: col.clone(),
			path: path.clone(),
		},
		SimpleExpr::JsonContains {
			expr: col,
			entries: vec![(path, crate::JsonContainsValue::String("v".into()))],
		},
	];

	for expr in variants {
		let stmt = Query::select().from("docs").and_where(expr).to_owned();
		PostgresQueryBuilder
			.build_select_checked(&stmt)
			.expect("PostgreSQL supports arbitrary quoted JSON key names");
		crate::MySqlQueryBuilder
			.build_select_checked(&stmt)
			.expect("MySQL supports arbitrary quoted JSON key names");
		let sqlite_err = crate::SqliteQueryBuilder
			.build_select_checked(&stmt)
			.expect_err("SQLite must reject ambiguous quoted JSON keys");
		assert_eq!(
			sqlite_err,
			crate::QueryBuildError::UnsupportedBackendFeature {
				feature: "JSON key paths combining '\"' with a leading '\"', '.', or '['",
				backend: "SQLite",
			}
		);
	}
}

#[rstest]
#[case(r#""quoted""#)]
#[case(r#"a."b"#)]
#[case(r#"a["b"#)]
fn test_sqlite_unchecked_builders_do_not_panic_and_emit_malformed_path(#[case] key_name: &str) {
	// Arrange
	let pred = SimpleExpr::JsonExtract {
		expr: Box::new(Expr::col(("docs", "data")).into_simple_expr()),
		path: vec![JsonPathSegment::Key(key_name.to_owned())],
		read_as: JsonReadType::Text,
	}
	.eq("v");
	use crate::backend::QueryBuilder;
	let select_stmt = Query::select()
		.from("docs")
		.column(crate::Alias::new("id"))
		.and_where(pred.clone())
		.to_owned();
	let update_stmt = Query::update()
		.table("docs")
		.value_expr(
			crate::Alias::new("category"),
			Expr::val("mutated").into_simple_expr(),
		)
		.and_where(pred.clone())
		.to_owned();
	let delete_stmt = Query::delete()
		.from_table("docs")
		.and_where(pred)
		.to_owned();

	// Act
	let (select_sql, select_values) = crate::SqliteQueryBuilder.build_select(&select_stmt);
	let (update_sql, update_values) = crate::SqliteQueryBuilder.build_update(&update_stmt);
	let (delete_sql, delete_values) = crate::SqliteQueryBuilder.build_delete(&delete_stmt);

	// Assert
	let malformed = Value::String(Some(Box::new("!".into())));
	assert!(select_sql.contains(r#"json_type("docs"."data", ?)"#));
	assert!(update_sql.contains(r#"json_type("docs"."data", ?)"#));
	assert!(delete_sql.contains(r#"json_type("docs"."data", ?)"#));
	assert!(select_values.0.contains(&malformed));
	assert!(update_values.0.contains(&malformed));
	assert!(delete_values.0.contains(&malformed));
}

#[rstest]
fn test_nested_key_and_index_container_guards() {
	// Arrange
	let expr = SimpleExpr::JsonExtract {
		expr: Box::new(Expr::col(("docs", "data")).into_simple_expr()),
		path: vec![
			JsonPathSegment::Key("items".into()),
			JsonPathSegment::Index(0),
			JsonPathSegment::Key("price".into()),
		],
		read_as: JsonReadType::Int64,
	};
	let stmt = Query::select().expr(expr).from("docs").to_owned();

	// Act
	let (pg_sql, _) = stmt.build(PostgresQueryBuilder);
	let (mysql_sql, _) = stmt.build(crate::MySqlQueryBuilder);

	// Assert
	assert!(
		pg_sql.contains(
			r#"jsonb_typeof("docs"."data"::jsonb) = 'object' AND jsonb_typeof("docs"."data"::jsonb #> $1::text[]) = 'array' AND jsonb_typeof("docs"."data"::jsonb #> $2::text[]) = 'object' AND jsonb_typeof("docs"."data"::jsonb #> $3::text[]) = 'number'"#
		),
		"pg_sql: {pg_sql}"
	);
	assert!(
		mysql_sql.contains(
			"JSON_TYPE(`docs`.`data`) = 'OBJECT' AND JSON_TYPE(JSON_EXTRACT(`docs`.`data`, ?)) = 'ARRAY' AND JSON_TYPE(JSON_EXTRACT(`docs`.`data`, ?)) = 'OBJECT' AND JSON_TYPE(JSON_EXTRACT(`docs`.`data`, ?)) = 'INTEGER'"
		),
		"mysql_sql: {mysql_sql}"
	);
	assert!(
		mysql_sql.contains(
			"WHEN JSON_TYPE(`docs`.`data`) = 'OBJECT' AND JSON_TYPE(JSON_EXTRACT(`docs`.`data`, ?)) = 'ARRAY' AND JSON_TYPE(JSON_EXTRACT(`docs`.`data`, ?)) = 'OBJECT' AND JSON_TYPE(JSON_EXTRACT(`docs`.`data`, ?)) IN ('INTEGER', 'DOUBLE', 'DECIMAL')"
		) || mysql_sql.contains(
			"WHEN JSON_TYPE(`docs`.`data`) = 'OBJECT' AND JSON_TYPE(JSON_EXTRACT(`docs`.`data`, ?)) = 'ARRAY' AND JSON_TYPE(JSON_EXTRACT(`docs`.`data`, ?)) = 'OBJECT' AND JSON_TYPE(JSON_EXTRACT(`docs`.`data`, ?)) IN ('DOUBLE', 'DECIMAL')"
		),
		"mysql_sql second Int64 WHEN branch must also guard container types: {mysql_sql}"
	);
}

#[rstest]
#[case::max("MAX")]
#[case::min("MIN")]
fn test_sqlite_wraps_min_max_of_json_timestamps_in_julianday(#[case] function: &str) {
	// Arrange
	let ts = SimpleExpr::JsonExtract {
		expr: Box::new(Expr::col(("docs", "data")).into_simple_expr()),
		path: vec![JsonPathSegment::Key("ts".into())],
		read_as: JsonReadType::Timestamp,
	};
	let aggregate = match function {
		"MAX" => crate::Func::max(ts),
		_ => crate::Func::min(ts),
	};
	let stmt = Query::select()
		.from("docs")
		.and_having(aggregate.eq(Expr::val("2024-06-01T12:00:00+00:00")))
		.to_owned();

	// Act
	let (sqlite_sql, _) = stmt.build(crate::SqliteQueryBuilder);

	// Assert
	assert!(
		sqlite_sql.contains(&format!("HAVING julianday({function}(CASE WHEN")),
		"{sqlite_sql}"
	);
	assert!(sqlite_sql.ends_with("= julianday(?)"), "{sqlite_sql}");
}

#[rstest]
fn test_sqlite_int64_extraction_requires_an_integer_value() {
	// Arrange
	let stmt = Query::select()
		.expr(SimpleExpr::JsonExtract {
			expr: Box::new(Expr::col(("docs", "data")).into_simple_expr()),
			path: vec![JsonPathSegment::Key("n".into())],
			read_as: JsonReadType::Int64,
		})
		.from("docs")
		.to_owned();

	// Act
	let (sqlite_sql, _) = stmt.build(crate::SqliteQueryBuilder);

	// Assert: json_type says 'integer' even when json_extract returns REAL.
	assert!(
		sqlite_sql.starts_with(
			r#"SELECT CASE WHEN json_type("docs"."data", ?) = 'integer' AND typeof(json_extract("docs"."data", ?)) = 'integer' THEN"#
		),
		"{sqlite_sql}"
	);
}

#[rstest]
fn test_mysql_json_contains_requires_objects_and_non_array_leaves() {
	// Arrange
	let stmt = Query::select()
		.from("docs")
		.and_where(SimpleExpr::JsonContains {
			expr: Box::new(Expr::col(("docs", "data")).into_simple_expr()),
			entries: vec![(
				vec![
					JsonPathSegment::Key("meta".into()),
					JsonPathSegment::Key("tier".into()),
				],
				crate::JsonContainsValue::String("gold".into()),
			)],
		})
		.to_owned();

	// Act
	let (mysql_sql, mysql_values) = stmt.build(crate::MySqlQueryBuilder);

	// Assert
	// The document binds as JSON or as text cast to JSON, depending on features.
	assert!(
		mysql_sql.starts_with(
			"SELECT * FROM `docs` WHERE (JSON_TYPE(`docs`.`data`) = 'OBJECT' AND JSON_TYPE(`docs`.`data`) = 'OBJECT' AND JSON_TYPE(JSON_EXTRACT(`docs`.`data`, ?)) = 'OBJECT' AND JSON_TYPE(JSON_EXTRACT(`docs`.`data`, ?)) <> 'ARRAY' AND JSON_CONTAINS(`docs`.`data`, "
		),
		"{mysql_sql}"
	);
	assert_eq!(mysql_values.0[0], "$.\"meta\"".into());
	assert_eq!(mysql_values.0[1], "$.\"meta\".\"tier\"".into());
}

#[rstest]
fn test_mysql_int64_extraction_accepts_unsigned_integers_within_i64() {
	// Arrange
	let stmt = Query::select()
		.expr(SimpleExpr::JsonExtract {
			expr: Box::new(Expr::col(("docs", "data")).into_simple_expr()),
			path: vec![JsonPathSegment::Key("n".into())],
			read_as: JsonReadType::Int64,
		})
		.from("docs")
		.to_owned();

	// Act
	let (mysql_sql, _) = stmt.build(crate::MySqlQueryBuilder);

	// Assert
	assert!(
		mysql_sql.contains(
			"= 'UNSIGNED INTEGER' AND CAST(JSON_UNQUOTE(JSON_EXTRACT(`docs`.`data`, ?)) AS UNSIGNED) <= 9223372036854775807 THEN CAST(JSON_UNQUOTE(JSON_EXTRACT(`docs`.`data`, ?)) AS SIGNED)"
		),
		"{mysql_sql}"
	);
}

#[rstest]
fn test_postgres_json_path_binds_text_array_literal() {
	// Arrange
	let stmt = Query::select()
		.expr(SimpleExpr::JsonExtract {
			expr: Box::new(Expr::col(("docs", "data")).into_simple_expr()),
			path: vec![
				JsonPathSegment::Key(r#"a"b\c"#.into()),
				JsonPathSegment::Index(2),
			],
			read_as: JsonReadType::Text,
		})
		.from("docs")
		.to_owned();

	// Act
	let (_, pg_values) = stmt.build(PostgresQueryBuilder);

	// Assert: quotes and backslashes are escaped inside the array element.
	assert_eq!(
		pg_values.0.last(),
		Some(&Value::String(Some(Box::new(r#"{"a\"b\\c","2"}"#.into()))))
	);
}
