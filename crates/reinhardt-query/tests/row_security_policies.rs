//! Row security policy and table row security tests
//!
//! Rendering and checked-build tests run without a database. The PostgreSQL
//! tests apply the generated statements, read them back from `pg_policies` and
//! `pg_class`, and check that the policies filter rows for a non-owner role.

use std::sync::Arc;

use rstest::rstest;

use reinhardt_query::QueryBuildError;
use reinhardt_query::prelude::*;

mod common;
use common::{PgContainer, postgres_ddl, sqlite_ddl, unique_table_name};

fn invalid(reason: &str) -> QueryBuildError {
	QueryBuildError::InvalidPolicyStatement {
		reason: reason.to_string(),
	}
}

fn unsupported(feature: &'static str, backend: &'static str) -> QueryBuildError {
	QueryBuildError::UnsupportedBackendFeature { feature, backend }
}

fn tenant_policy() -> CreatePolicyStatement {
	let mut stmt = Query::create_policy();
	stmt.name("tenant_isolation")
		.on_table("documents")
		.kind(PolicyKind::Restrictive)
		.command(PolicyCommand::Update)
		.roles([
			PolicyRole::role("app_server"),
			PolicyRole::role("app_worker"),
		])
		.using(Expr::cust(
			"tenant_id = current_setting('app.tenant_id')::int",
		))
		.with_check(Expr::col("tenant_id").gt(0));
	stmt
}

// =============================================================================
// Rendering
// =============================================================================

#[rstest]
fn postgres_renders_every_create_policy_clause_inline() {
	// Arrange
	let stmt = tenant_policy();

	// Act
	let (sql, values) = PostgresQueryBuilder::new()
		.build_create_policy_checked(&stmt)
		.unwrap();

	// Assert
	assert_eq!(
		sql,
		r#"CREATE POLICY "tenant_isolation" ON "documents" AS RESTRICTIVE FOR UPDATE TO "app_server", "app_worker" USING (tenant_id = current_setting('app.tenant_id')::int) WITH CHECK ("tenant_id" > 0)"#
	);
	assert!(values.is_empty());
}

#[rstest]
fn postgres_renders_minimal_create_policy_with_server_defaults() {
	// Arrange
	let mut stmt = Query::create_policy();
	stmt.name("visible")
		.on_table("notes")
		.using(Expr::cust("true"));

	// Act
	let (sql, values) = PostgresQueryBuilder::new().build_create_policy(&stmt);

	// Assert
	assert_eq!(sql, r#"CREATE POLICY "visible" ON "notes" USING (true)"#);
	assert!(values.is_empty());
}

#[rstest]
#[case::jsonb_question_mark(
	"data ? 'tenant' AND (data->>'tenant')::int = 1",
	r#"CREATE POLICY "p" ON "t" USING (data ? 'tenant' AND (data->>'tenant')::int = 1)"#
)]
#[case::trailing_line_comment(
	"owner = current_user -- only the owner",
	"CREATE POLICY \"p\" ON \"t\" USING (owner = current_user -- only the owner\n)"
)]
fn postgres_renders_custom_policy_sql_verbatim(#[case] expression: &str, #[case] expected: &str) {
	// Arrange
	let mut stmt = Query::create_policy();
	stmt.name("p").on_table("t").using(Expr::cust(expression));

	// Act
	let (sql, values) = PostgresQueryBuilder::new().build_create_policy(&stmt);

	// Assert
	assert_eq!(sql, expected);
	assert!(values.is_empty());
}

#[rstest]
fn postgres_inlines_values_in_policy_expressions() {
	// Arrange
	let mut stmt = Query::create_policy();
	stmt.name("p")
		.on_table("t")
		.command(PolicyCommand::Insert)
		.role(PolicyRole::Public)
		.with_check(Expr::col("label").eq("it's"));

	// Act
	let (sql, values) = PostgresQueryBuilder::new().build_create_policy(&stmt);

	// Assert
	assert_eq!(
		sql,
		r#"CREATE POLICY "p" ON "t" FOR INSERT TO PUBLIC WITH CHECK ("label" = 'it''s')"#
	);
	assert!(values.is_empty());
}

#[rstest]
fn statement_to_string_matches_the_postgres_build() {
	// Arrange
	let stmt = tenant_policy();

	// Act
	let rendered = stmt.to_string(PostgresQueryBuilder::new());

	// Assert
	assert_eq!(
		rendered,
		PostgresQueryBuilder::new().build_create_policy(&stmt).0
	);
}

#[rstest]
fn postgres_renders_alter_policy_replacements() {
	// Arrange
	let mut stmt = Query::alter_policy();
	stmt.name("tenant_isolation")
		.on_table("documents")
		.role(PolicyRole::role("app_server"))
		.using(Expr::cust("tenant_id IS NOT NULL"))
		.with_check(Expr::cust("tenant_id > 0"));

	// Act
	let (sql, values) = PostgresQueryBuilder::new()
		.build_alter_policy_checked(&stmt)
		.unwrap();

	// Assert
	assert_eq!(
		sql,
		r#"ALTER POLICY "tenant_isolation" ON "documents" TO "app_server" USING (tenant_id IS NOT NULL) WITH CHECK (tenant_id > 0)"#
	);
	assert!(values.is_empty());
}

#[rstest]
#[case::plain(false, false, false, r#"DROP POLICY "p" ON "t""#)]
#[case::if_exists_cascade(true, true, false, r#"DROP POLICY IF EXISTS "p" ON "t" CASCADE"#)]
#[case::restrict(false, false, true, r#"DROP POLICY "p" ON "t" RESTRICT"#)]
fn postgres_renders_drop_policy_options(
	#[case] if_exists: bool,
	#[case] cascade: bool,
	#[case] restrict: bool,
	#[case] expected: &str,
) {
	// Arrange
	let mut stmt = Query::drop_policy();
	stmt.name("p").on_table("t");
	if if_exists {
		stmt.if_exists();
	}
	if cascade {
		stmt.cascade();
	}
	if restrict {
		stmt.restrict();
	}

	// Act
	let (sql, values) = PostgresQueryBuilder::new()
		.build_drop_policy_checked(&stmt)
		.unwrap();

	// Assert
	assert_eq!(sql, expected);
	assert!(values.is_empty());
}

#[rstest]
#[case::enable(
	AlterTableStatement::enable_row_level_security,
	"ENABLE ROW LEVEL SECURITY"
)]
#[case::disable(
	AlterTableStatement::disable_row_level_security,
	"DISABLE ROW LEVEL SECURITY"
)]
#[case::force(
	AlterTableStatement::force_row_level_security,
	"FORCE ROW LEVEL SECURITY"
)]
#[case::no_force(
	AlterTableStatement::no_force_row_level_security,
	"NO FORCE ROW LEVEL SECURITY"
)]
fn postgres_renders_table_row_security_changes(
	#[case] change: fn(&mut AlterTableStatement) -> &mut AlterTableStatement,
	#[case] clause: &str,
) {
	// Arrange
	let mut stmt = Query::alter_table();
	stmt.table("documents");
	change(&mut stmt);

	// Act
	let (sql, values) = PostgresQueryBuilder::new()
		.build_alter_table_checked(&stmt)
		.unwrap();

	// Assert
	assert_eq!(sql, format!(r#"ALTER TABLE "documents" {clause}"#));
	assert!(values.is_empty());
}

#[rstest]
fn cockroachdb_unchecked_build_delegates_to_the_postgres_renderer() {
	// Arrange
	let stmt = tenant_policy();

	// Act
	let cockroach = CockroachDBQueryBuilder::new().build_create_policy(&stmt);

	// Assert
	assert_eq!(
		cockroach,
		PostgresQueryBuilder::new().build_create_policy(&stmt)
	);
}

// =============================================================================
// Checked builds
// =============================================================================

#[rstest]
#[case::using_for_insert(
	PolicyCommand::Insert,
	true,
	false,
	"only a check expression is allowed for INSERT"
)]
#[case::check_for_select(
	PolicyCommand::Select,
	false,
	true,
	"a check expression cannot be applied to SELECT or DELETE"
)]
#[case::check_for_delete(
	PolicyCommand::Delete,
	false,
	true,
	"a check expression cannot be applied to SELECT or DELETE"
)]
fn postgres_checked_create_policy_rejects_clauses_the_command_forbids(
	#[case] command: PolicyCommand,
	#[case] using: bool,
	#[case] check: bool,
	#[case] reason: &str,
) {
	// Arrange
	let mut stmt = Query::create_policy();
	stmt.name("p").on_table("t").command(command);
	if using {
		stmt.using(Expr::cust("true"));
	}
	if check {
		stmt.with_check(Expr::cust("true"));
	}

	// Act
	let result = PostgresQueryBuilder::new().build_create_policy_checked(&stmt);

	// Assert
	assert_eq!(result, Err(invalid(reason)));
}

#[rstest]
fn postgres_checked_create_policy_rejects_public_with_named_roles() {
	// Arrange
	let mut stmt = Query::create_policy();
	stmt.name("p")
		.on_table("t")
		.roles([PolicyRole::Public, PolicyRole::role("app")])
		.using(Expr::cust("true"));

	// Act
	let result = PostgresQueryBuilder::new().build_create_policy_checked(&stmt);

	// Assert
	assert_eq!(
		result,
		Err(invalid("PUBLIC cannot be combined with named roles"))
	);
}

#[rstest]
fn postgres_checked_alter_policy_requires_a_change() {
	// Arrange
	let mut stmt = Query::alter_policy();
	stmt.name("p").on_table("t");

	// Act
	let result = PostgresQueryBuilder::new().build_alter_policy_checked(&stmt);

	// Assert
	assert_eq!(
		result,
		Err(invalid(
			"ALTER POLICY needs roles, a using expression, or a check expression"
		))
	);
}

#[rstest]
fn postgres_checked_drop_policy_requires_a_table() {
	// Arrange
	let mut stmt = Query::drop_policy();
	stmt.name("p");

	// Act
	let result = PostgresQueryBuilder::new().build_drop_policy_checked(&stmt);

	// Assert
	assert_eq!(result, Err(invalid("policy table is required")));
}

/// Checked results for every row security builder of one non-PostgreSQL backend.
fn checked_row_security_results(backend: &str) -> Vec<Result<(), QueryBuildError>> {
	let create = tenant_policy();
	let mut alter = Query::alter_policy();
	alter
		.name("tenant_isolation")
		.on_table("documents")
		.role(PolicyRole::Public);
	let mut drop = Query::drop_policy();
	drop.name("tenant_isolation").on_table("documents");
	let mut table = Query::alter_table();
	table.table("documents").enable_row_level_security();
	let results = match backend {
		"CockroachDB" => {
			let builder = CockroachDBQueryBuilder::new();
			[
				builder.build_create_policy_checked(&create),
				builder.build_alter_policy_checked(&alter),
				builder.build_drop_policy_checked(&drop),
				builder.build_alter_table_checked(&table),
			]
		}
		"MySQL" => {
			let builder = MySqlQueryBuilder::new();
			[
				builder.build_create_policy_checked(&create),
				builder.build_alter_policy_checked(&alter),
				builder.build_drop_policy_checked(&drop),
				builder.build_alter_table_checked(&table),
			]
		}
		"SQLite" => {
			let builder = SqliteQueryBuilder::new();
			[
				builder.build_create_policy_checked(&create),
				builder.build_alter_policy_checked(&alter),
				builder.build_drop_policy_checked(&drop),
				builder.build_alter_table_checked(&table),
			]
		}
		other => panic!("unexpected backend {other}"),
	};
	results
		.into_iter()
		.map(|result| result.map(|_| ()))
		.collect()
}

#[rstest]
#[case::cockroachdb("CockroachDB")]
#[case::mysql("MySQL")]
#[case::sqlite("SQLite")]
fn non_postgres_checked_builds_reject_row_security(#[case] backend: &'static str) {
	// Act
	let results = checked_row_security_results(backend);

	// Assert
	assert_eq!(
		results,
		vec![
			Err(unsupported("row security policies", backend)),
			Err(unsupported("row security policies", backend)),
			Err(unsupported("row security policies", backend)),
			Err(unsupported("PostgreSQL row security", backend)),
		]
	);
}

#[rstest]
#[should_panic(expected = "MySQL does not support row security policies")]
fn mysql_unchecked_create_policy_panics() {
	// Arrange
	let stmt = tenant_policy();

	// Act
	let _ = MySqlQueryBuilder::new().build_create_policy(&stmt);
}

#[rstest]
#[should_panic(expected = "SQLite does not support row security")]
fn sqlite_unchecked_row_security_change_panics() {
	// Arrange
	let mut stmt = Query::alter_table();
	stmt.table("documents").force_row_level_security();

	// Act
	let _ = SqliteQueryBuilder::new().build_alter_table(&stmt);
}

// =============================================================================
// PostgreSQL execution
// =============================================================================

async fn execute(connection: &mut sqlx::PgConnection, sql: &str) {
	sqlx::query(sql)
		.execute(&mut *connection)
		.await
		.unwrap_or_else(|error| panic!("failed to execute `{sql}`: {error}"));
}

/// `pg_policies` columns: permissive, roles, cmd, qual, with_check.
type PolicyColumns = (String, Vec<String>, String, Option<String>, Option<String>);

#[derive(Debug, PartialEq)]
struct PolicyRow {
	permissive: String,
	roles: Vec<String>,
	cmd: String,
	qual: Option<String>,
	with_check: Option<String>,
}

async fn policy_row(pool: &sqlx::PgPool, table: &str, name: &str) -> Option<PolicyRow> {
	let row: Option<PolicyColumns> = sqlx::query_as(
		"SELECT permissive, roles::text[], cmd, qual, with_check \
			 FROM pg_policies WHERE tablename = $1 AND policyname = $2",
	)
	.bind(table)
	.bind(name)
	.fetch_optional(pool)
	.await
	.unwrap();
	row.map(|(permissive, roles, cmd, qual, with_check)| PolicyRow {
		permissive,
		roles,
		cmd,
		qual,
		with_check,
	})
}

#[rstest]
#[tokio::test]
async fn postgres_policy_lifecycle_is_recorded_in_pg_policies(
	#[future] postgres_ddl: (PgContainer, Arc<sqlx::PgPool>, u16, String),
) {
	// Arrange
	let (_container, pool, _port, _url) = postgres_ddl.await;
	let mut connection = pool.acquire().await.unwrap();
	let table = unique_table_name("documents");
	let role = unique_table_name("app_server");
	execute(
		&mut connection,
		&format!(r#"CREATE TABLE "{table}" (id integer, tenant_id integer)"#),
	)
	.await;
	execute(&mut connection, &format!(r#"CREATE ROLE "{role}""#)).await;
	let builder = PostgresQueryBuilder::new();
	let mut create = Query::create_policy();
	create
		.name("tenant_isolation")
		.on_table(table.clone())
		.kind(PolicyKind::Restrictive)
		.command(PolicyCommand::Update)
		.role(PolicyRole::role(role.clone()))
		.using(Expr::cust("tenant_id = 1"))
		.with_check(Expr::col("tenant_id").gt(0));
	let mut alter = Query::alter_policy();
	alter
		.name("tenant_isolation")
		.on_table(table.clone())
		.role(PolicyRole::Public)
		.using(Expr::cust("tenant_id = 2"));
	let mut drop = Query::drop_policy();
	drop.name("tenant_isolation").on_table(table.clone());

	// Act
	execute(
		&mut connection,
		&builder.build_create_policy_checked(&create).unwrap().0,
	)
	.await;
	let created = policy_row(&pool, &table, "tenant_isolation").await;
	execute(
		&mut connection,
		&builder.build_alter_policy_checked(&alter).unwrap().0,
	)
	.await;
	let altered = policy_row(&pool, &table, "tenant_isolation").await;
	execute(
		&mut connection,
		&builder.build_drop_policy_checked(&drop).unwrap().0,
	)
	.await;
	let dropped = policy_row(&pool, &table, "tenant_isolation").await;

	// Assert
	assert_eq!(
		created,
		Some(PolicyRow {
			permissive: "RESTRICTIVE".to_string(),
			roles: vec![role.clone()],
			cmd: "UPDATE".to_string(),
			qual: Some("(tenant_id = 1)".to_string()),
			with_check: Some("(tenant_id > 0)".to_string()),
		})
	);
	assert_eq!(
		altered,
		Some(PolicyRow {
			permissive: "RESTRICTIVE".to_string(),
			roles: vec!["public".to_string()],
			cmd: "UPDATE".to_string(),
			qual: Some("(tenant_id = 2)".to_string()),
			with_check: Some("(tenant_id > 0)".to_string()),
		})
	);
	assert_eq!(dropped, None);
}

#[rstest]
#[tokio::test]
async fn postgres_row_security_filters_rows_for_roles_and_forced_owners(
	#[future] postgres_ddl: (PgContainer, Arc<sqlx::PgPool>, u16, String),
) {
	// Arrange
	let (_container, pool, _port, _url) = postgres_ddl.await;
	let mut owner = pool.acquire().await.unwrap();
	let table = unique_table_name("documents");
	let role = unique_table_name("app_server");
	let owner_role = unique_table_name("table_owner");
	execute(&mut owner, &format!(r#"CREATE ROLE "{role}""#)).await;
	execute(&mut owner, &format!(r#"CREATE ROLE "{owner_role}""#)).await;
	execute(
		&mut owner,
		&format!(r#"CREATE TABLE "{table}" (id integer, tenant_id integer)"#),
	)
	.await;
	execute(
		&mut owner,
		&format!(r#"INSERT INTO "{table}" VALUES (1, 1), (2, 1), (3, 2)"#),
	)
	.await;
	execute(
		&mut owner,
		&format!(r#"ALTER TABLE "{table}" OWNER TO "{owner_role}""#),
	)
	.await;
	execute(
		&mut owner,
		&format!(r#"GRANT SELECT ON "{table}" TO "{role}""#),
	)
	.await;
	let builder = PostgresQueryBuilder::new();
	let mut policy = Query::create_policy();
	policy
		.name("tenant_one")
		.on_table(table.clone())
		.command(PolicyCommand::Select)
		.roles([
			PolicyRole::role(role.clone()),
			PolicyRole::role(owner_role.clone()),
		])
		.using(Expr::col("tenant_id").eq(1));
	let mut enable = Query::alter_table();
	enable.table(table.clone()).enable_row_level_security();
	let mut force = Query::alter_table();
	force.table(table.clone()).force_row_level_security();
	let count_sql = format!(r#"SELECT count(*) FROM "{table}""#);

	// Act
	execute(
		&mut owner,
		&builder.build_create_policy_checked(&policy).unwrap().0,
	)
	.await;
	execute(
		&mut owner,
		&builder.build_alter_table_checked(&enable).unwrap().0,
	)
	.await;
	execute(&mut owner, &format!(r#"SET ROLE "{role}""#)).await;
	let role_rows: i64 = sqlx::query_scalar(&count_sql)
		.fetch_one(&mut *owner)
		.await
		.unwrap();
	execute(&mut owner, &format!(r#"SET ROLE "{owner_role}""#)).await;
	let owner_rows_before_force: i64 = sqlx::query_scalar(&count_sql)
		.fetch_one(&mut *owner)
		.await
		.unwrap();
	execute(&mut owner, "RESET ROLE").await;
	execute(
		&mut owner,
		&builder.build_alter_table_checked(&force).unwrap().0,
	)
	.await;
	execute(&mut owner, &format!(r#"SET ROLE "{owner_role}""#)).await;
	let owner_rows_after_force: i64 = sqlx::query_scalar(&count_sql)
		.fetch_one(&mut *owner)
		.await
		.unwrap();
	execute(&mut owner, "RESET ROLE").await;
	let flags: (bool, bool) = sqlx::query_as(
		"SELECT relrowsecurity, relforcerowsecurity FROM pg_class WHERE relname = $1",
	)
	.bind(&table)
	.fetch_one(&mut *owner)
	.await
	.unwrap();

	// Assert
	assert_eq!(role_rows, 2);
	assert_eq!(owner_rows_before_force, 3);
	assert_eq!(owner_rows_after_force, 2);
	assert_eq!(flags, (true, true));
}

#[rstest]
fn policy_renders_subquery_and_nested_line_comment_inline() {
	// Arrange
	let builder = PostgresQueryBuilder::new();
	let membership = Query::select()
		.expr(Expr::val(1_i32))
		.from("memberships")
		.and_where(Expr::col("tenant_id").eq(42_i32))
		.to_owned();
	let mut stmt = Query::create_policy();
	stmt.name("member_access")
		.on_table("documents")
		.using(Expr::exists(membership))
		.with_check(Expr::col("tenant_id").eq(Expr::cust("1 -- keep closing paren")));

	// Act
	let (sql, values) = builder.build_create_policy_checked(&stmt).unwrap();

	// Assert
	assert!(values.is_empty());
	assert!(
		sql.contains(r#"USING (EXISTS (SELECT 1 FROM "memberships" WHERE "tenant_id" = 42))"#),
		"{sql}"
	);
	assert!(
		sql.ends_with("WITH CHECK (\"tenant_id\" = 1 -- keep closing paren\n)"),
		"{sql}"
	);
}

#[cfg(feature = "pgvector")]
#[rstest]
fn policy_preserves_pgvector_literals_inline() {
	// Arrange
	let builder = PostgresQueryBuilder::new();
	let mut stmt = Query::create_policy();
	stmt.name("embedding_filter")
		.on_table("documents")
		.using(
			Expr::col("embedding").eq(SimpleExpr::Value(reinhardt_query::Value::Vector(Some(
				Box::new(vec![1.0_f32, 2.0_f32]),
			)))),
		);

	// Act
	let (sql, values) = builder.build_create_policy_checked(&stmt).unwrap();

	// Assert
	assert!(values.is_empty());
	assert!(sql.contains(r#"USING ("embedding" = '[1,2]')"#), "{sql}");
}

#[rstest]
fn checked_policy_rejects_unsupported_expr_window_and_invalid_table_targets() {
	// Arrange
	let builder = PostgresQueryBuilder::new();
	let mut mysql_fn = Query::create_policy();
	mysql_fn
		.name("bad_fn")
		.on_table("documents")
		.using(Func::mysql_last_insert_id(None));
	let mut window_policy = Query::alter_policy();
	window_policy
		.name("bad_win")
		.on_table("documents")
		.using(SimpleExpr::WindowNamed {
			func: Box::new(Expr::cust("row_number()").into_simple_expr()),
			name: Alias::new("w").into_iden(),
		});
	let mut blank_table = Query::create_policy();
	blank_table
		.name("blank_tbl")
		.on_table(" ")
		.using(Expr::cust("true"));
	let mut aliased_table = Query::create_policy();
	aliased_table
		.name("alias_tbl")
		.on_table(TableRef::table_alias("documents", "d"))
		.using(Expr::cust("true"));
	let mut subquery_table = Query::drop_policy();
	subquery_table.name("sub_tbl").on_table(TableRef::SubQuery(
		Box::new(Query::select().expr(Expr::val(1_i32)).to_owned()),
		Alias::new("s").into_iden(),
	));

	// Act & Assert
	assert!(matches!(
		builder.build_create_policy_checked(&mysql_fn),
		Err(reinhardt_query::QueryBuildError::UnsupportedBackendFeature { .. })
	));
	assert!(matches!(
		builder.build_alter_policy_checked(&window_policy),
		Err(reinhardt_query::QueryBuildError::InvalidPolicyStatement { .. })
	));
	assert!(matches!(
		builder.build_create_policy_checked(&blank_table),
		Err(reinhardt_query::QueryBuildError::InvalidPolicyStatement { .. })
	));
	assert!(matches!(
		builder.build_create_policy_checked(&aliased_table),
		Err(reinhardt_query::QueryBuildError::InvalidPolicyStatement { .. })
	));
	assert!(matches!(
		builder.build_drop_policy_checked(&subquery_table),
		Err(reinhardt_query::QueryBuildError::InvalidPolicyStatement { .. })
	));
}

#[rstest]
fn checked_policy_rejects_window_expr_nested_in_case_else_and_accepts_valid_case() {
	// Arrange
	let builder = PostgresQueryBuilder::new();
	let window_in_else = SimpleExpr::Case(Box::new(
		reinhardt_query::expr::CaseStatement::new()
			.when(
				Expr::col("active").eq(true).into_simple_expr(),
				SimpleExpr::Value(reinhardt_query::Value::Bool(Some(true))),
			)
			.else_result(SimpleExpr::WindowNamed {
				func: Box::new(Expr::cust("row_number()").into_simple_expr()),
				name: Alias::new("w").into_iden(),
			}),
	));
	let valid_case = SimpleExpr::Case(Box::new(
		reinhardt_query::expr::CaseStatement::new()
			.when(
				Expr::col("active").eq(true).into_simple_expr(),
				SimpleExpr::Value(reinhardt_query::Value::Bool(Some(true))),
			)
			.else_result(SimpleExpr::Value(reinhardt_query::Value::Bool(Some(false)))),
	));

	let mut create_using_window = Query::create_policy();
	create_using_window
		.name("create_using_case_win")
		.on_table("documents")
		.using(window_in_else.clone());

	let mut create_check_window = Query::create_policy();
	create_check_window
		.name("create_check_case_win")
		.on_table("documents")
		.with_check(window_in_else.clone());

	let mut alter_using_window = Query::alter_policy();
	alter_using_window
		.name("alter_using_case_win")
		.on_table("documents")
		.using(window_in_else.clone());

	let mut alter_check_window = Query::alter_policy();
	alter_check_window
		.name("alter_check_case_win")
		.on_table("documents")
		.with_check(window_in_else);

	let mut valid_create = Query::create_policy();
	valid_create
		.name("valid_case_policy")
		.on_table("documents")
		.using(valid_case.clone())
		.with_check(valid_case);

	// Act & Assert
	assert!(matches!(
		builder.build_create_policy_checked(&create_using_window),
		Err(reinhardt_query::QueryBuildError::InvalidPolicyStatement { .. })
	));
	assert!(matches!(
		builder.build_create_policy_checked(&create_check_window),
		Err(reinhardt_query::QueryBuildError::InvalidPolicyStatement { .. })
	));
	assert!(matches!(
		builder.build_alter_policy_checked(&alter_using_window),
		Err(reinhardt_query::QueryBuildError::InvalidPolicyStatement { .. })
	));
	assert!(matches!(
		builder.build_alter_policy_checked(&alter_check_window),
		Err(reinhardt_query::QueryBuildError::InvalidPolicyStatement { .. })
	));

	let (valid_sql, valid_values) = builder
		.build_create_policy_checked(&valid_create)
		.expect("scalar CASE ELSE policy expression must be accepted");
	assert_eq!(
		valid_sql,
		"CREATE POLICY \"valid_case_policy\" ON \"documents\" USING ( CASE WHEN \"active\" = TRUE THEN TRUE ELSE FALSE END) WITH CHECK ( CASE WHEN \"active\" = TRUE THEN TRUE ELSE FALSE END)"
	);
	assert_eq!(valid_values.0, Vec::<reinhardt_query::Value>::new());
}

#[rstest]
#[tokio::test]
async fn postgres_composed_custom_comment_in_case_policy_and_select_preserves_semantics(
	#[future] postgres_ddl: (PgContainer, Arc<sqlx::PgPool>, u16, String),
) {
	use reinhardt_query::dcl::{Privilege, RoleTarget};

	// Arrange — use the shared `postgres_ddl` fixture (common.rs) to verify both
	// RLS non-owner row visibility (negative vs positive control) and quoted
	// `Query::select()` execution when a custom fragment with a trailing `--`
	// comment is composed inside comparison, arithmetic, and function calls.
	let (_container, pool, _port, _url) = postgres_ddl.await;
	let mut conn = pool.acquire().await.unwrap();
	let table = unique_table_name("rls_comment_docs");
	let reader_role = unique_table_name("rls_reader");

	let builder = PostgresQueryBuilder::new();
	let create_reader_role = Query::create_role().role(&reader_role);
	execute(&mut conn, &builder.build_create_role(&create_reader_role).0).await;

	let create_table = Query::create_table()
		.table(Alias::new(&table))
		.col(
			ColumnDef::new(Alias::new("id"))
				.integer()
				.not_null(true)
				.primary_key(true),
		)
		.col(
			ColumnDef::new(Alias::new("foo$tag$"))
				.integer()
				.not_null(true),
		)
		.to_owned();
	execute(
		&mut conn,
		&builder.build_create_table_checked(&create_table).unwrap().0,
	)
	.await;

	let insert_row = Query::insert()
		.into_table(Alias::new(&table))
		.columns([Alias::new("id"), Alias::new("foo$tag$")])
		.values(vec![1_i32.into(), 1_i32.into()])
		.unwrap()
		.to_owned();
	execute(
		&mut conn,
		&insert_row.to_string(PostgresQueryBuilder::new()),
	)
	.await;

	let grant_select = Query::grant()
		.privilege(Privilege::Select)
		.on_table(Alias::new(&table))
		.to(&reader_role);
	execute(&mut conn, &builder.build_grant(&grant_select).0).await;

	let mut enable_rls = Query::alter_table();
	enable_rls.table(table.clone()).enable_row_level_security();
	execute(
		&mut conn,
		&builder.build_alter_table_checked(&enable_rls).unwrap().0,
	)
	.await;

	// Negative control: `CASE WHEN FALSE THEN FALSE ELSE Expr::cust("TRUE -- trailing comment").eq(false) END`
	// must evaluate `TRUE = FALSE` -> `FALSE` (NOT `ELSE true` from swallowing `= FALSE`).
	let deny_case = SimpleExpr::Case(Box::new(
		reinhardt_query::expr::CaseStatement::new()
			.when(
				SimpleExpr::Value(reinhardt_query::Value::Bool(Some(false))),
				SimpleExpr::Value(reinhardt_query::Value::Bool(Some(false))),
			)
			.else_result(Expr::cust("TRUE -- trailing comment").eq(false)),
	));
	let mut create_deny = Query::create_policy();
	create_deny
		.name("composed_comment_guard")
		.on_table(table.clone())
		.command(PolicyCommand::Select)
		.role(PolicyRole::role(reader_role.clone()))
		.using(deny_case);
	let (create_deny_sql, create_deny_vals) =
		builder.build_create_policy_checked(&create_deny).unwrap();
	assert!(create_deny_vals.is_empty());
	execute(&mut conn, &create_deny_sql).await;

	let recorded_deny = policy_row(&pool, &table, "composed_comment_guard")
		.await
		.expect("policy row must exist");
	assert_ne!(
		recorded_deny.qual.as_deref(),
		Some("(CASE WHEN false THEN false ELSE true END)"),
		"comparison after `--` must not be dropped from pg_policies.qual: {:?}",
		recorded_deny.qual
	);

	// Act (negative control as non-owner role using Query::select() count builder)
	let count_stmt = Query::select()
		.expr(Func::count(Expr::asterisk().into_simple_expr()))
		.from(Alias::new(&table))
		.to_owned();
	let (count_sql, count_vals) = builder.build_select(&count_stmt);
	assert!(count_vals.is_empty());
	let set_reader_role = Query::set_role().role(RoleTarget::Named(reader_role.clone()));
	let set_reader_sql = builder.build_set_role(&set_reader_role).0;
	let reset_role_sql = builder.build_reset_role(&Query::reset_role()).0;

	execute(&mut conn, &set_reader_sql).await;
	let denied_rows: i64 = sqlx::query_scalar(&count_sql)
		.fetch_one(&mut *conn)
		.await
		.unwrap();
	execute(&mut conn, &reset_role_sql).await;

	// Assert negative control: non-owner sees ZERO rows.
	assert_eq!(denied_rows, 0);

	// Positive control via ALTER POLICY: `.eq(true)` allows the non-owner to see 1 row.
	let allow_case = SimpleExpr::Case(Box::new(
		reinhardt_query::expr::CaseStatement::new()
			.when(
				SimpleExpr::Value(reinhardt_query::Value::Bool(Some(false))),
				SimpleExpr::Value(reinhardt_query::Value::Bool(Some(false))),
			)
			.else_result(Expr::cust("TRUE -- trailing comment").eq(true)),
	));
	let mut alter_allow = Query::alter_policy();
	alter_allow
		.name("composed_comment_guard")
		.on_table(table.clone())
		.using(allow_case);
	let (alter_allow_sql, alter_allow_vals) =
		builder.build_alter_policy_checked(&alter_allow).unwrap();
	assert!(alter_allow_vals.is_empty());
	execute(&mut conn, &alter_allow_sql).await;

	execute(&mut conn, &set_reader_sql).await;
	let allowed_rows: i64 = sqlx::query_scalar(&count_sql)
		.fetch_one(&mut *conn)
		.await
		.unwrap();
	execute(&mut conn, &reset_role_sql).await;
	assert_eq!(allowed_rows, 1);

	// Live PostgreSQL identifier `$tag$` (`foo$tag$`) and dollar-quoted string controls:
	// `foo$tag$` is a valid unquoted PostgreSQL identifier containing `$tag$`, so a
	// trailing `--` comment must still be fenced rather than swallowed into DollarQuote.
	let pg_ident_neg = Query::select()
		.column(Alias::new("foo$tag$"))
		.from(Alias::new(&table))
		.and_where(Expr::cust("foo$tag$ -- trailing").eq(Expr::cust("0")))
		.to_owned();
	let pg_ident_neg_rows: Vec<(i32,)> = sqlx::query_as(&pg_ident_neg.to_string(builder.clone()))
		.fetch_all(&mut *conn)
		.await
		.expect("PostgreSQL unquoted foo$tag$ negative control must execute");
	assert!(pg_ident_neg_rows.is_empty());

	let pg_ident_pos = Query::select()
		.column(Alias::new("foo$tag$"))
		.from(Alias::new(&table))
		.and_where(Expr::cust("foo$tag$ -- trailing").eq(Expr::cust("1")))
		.to_owned();
	let pg_ident_pos_rows: Vec<(i32,)> = sqlx::query_as(&pg_ident_pos.to_string(builder.clone()))
		.fetch_all(&mut *conn)
		.await
		.expect("PostgreSQL unquoted foo$tag$ positive control must execute");
	assert_eq!(pg_ident_pos_rows, vec![(1,)]);

	let pg_ident_not = Query::select()
		.column(Alias::new("foo$tag$"))
		.from(Alias::new(&table))
		.and_where(Expr::cust("(foo$tag$ = 1) -- note").not())
		.to_owned();
	let pg_ident_not_rows: Vec<(i32,)> = sqlx::query_as(&pg_ident_not.to_string(builder.clone()))
		.fetch_all(&mut *conn)
		.await
		.expect("PostgreSQL NOT(foo$tag$ ... -- note) must execute with closing paren intact");
	assert!(pg_ident_not_rows.is_empty());

	let pg_dollar_str = Query::select()
		.column(Alias::new("id"))
		.from(Alias::new(&table))
		.and_where(Expr::cust("$$not -- a comment$$").eq("not -- a comment"))
		.to_owned();
	let pg_dollar_rows: Vec<(i32,)> = sqlx::query_as(&pg_dollar_str.to_string(builder.clone()))
		.fetch_all(&mut *conn)
		.await
		.expect("PostgreSQL dollar-quoted literal with `--` must remain intact");
	assert_eq!(pg_dollar_rows, vec![(1,)]);

	// PostgreSQL E'...' doubled-quote chunk-boundary predicate controls:
	let pg_escape_neg = Query::select()
		.column(Alias::new("id"))
		.from(Alias::new(&table))
		.and_where(Expr::cust_with_values("E'a'?' -- trailing", [Expr::cust("'b\\'x")]).eq("wrong"))
		.to_owned();
	let pg_escape_neg_sql = pg_escape_neg.to_string(builder.clone());
	let pg_escape_neg_rows: Vec<(i32,)> = sqlx::query_as(&pg_escape_neg_sql)
		.fetch_all(&mut *conn)
		.await
		.expect("PostgreSQL E'...' doubled-quote chunk-boundary negative control must execute");
	assert!(
		pg_escape_neg_rows.is_empty(),
		"expected 0 rows for E'a''b\\'x' = 'wrong', SQL was: {pg_escape_neg_sql}"
	);

	let pg_escape_pos = Query::select()
		.column(Alias::new("id"))
		.from(Alias::new(&table))
		.and_where(Expr::cust_with_values("E'a'?' -- trailing", [Expr::cust("'b\\'x")]).eq("a'b'x"))
		.to_owned();
	let pg_escape_pos_rows: Vec<(i32,)> = sqlx::query_as(&pg_escape_pos.to_string(builder.clone()))
		.fetch_all(&mut *conn)
		.await
		.expect("PostgreSQL E'...' doubled-quote chunk-boundary positive control must execute");
	assert_eq!(pg_escape_pos_rows, vec![(1,)]);

	// Quoted SELECT execution: comparison, arithmetic, function args, and CASE branches.
	let mut select = Query::select();
	select
		.expr(SimpleExpr::Case(Box::new(
			reinhardt_query::expr::CaseStatement::new()
				.when(
					SimpleExpr::Value(reinhardt_query::Value::Bool(Some(false))),
					SimpleExpr::Value(reinhardt_query::Value::Bool(Some(true))),
				)
				.else_result(Expr::cust("TRUE -- trailing comment").eq(false)),
		)))
		.expr(Expr::cust("10 -- arithmetic comment").add(5_i32))
		.expr(Func::coalesce(vec![
			Expr::cust("NULL::int4 -- arg comment").into_simple_expr(),
			Expr::val(42_i32).into_simple_expr(),
		]));
	let (select_sql, _) = builder.build_select(&select);
	let (cmp_result, sum_result, coalesce_result): (bool, i32, i32) = sqlx::query_as(&select_sql)
		.bind(false)
		.bind(true)
		.bind(false)
		.bind(5_i32)
		.bind(42_i32)
		.fetch_one(&mut *conn)
		.await
		.expect("composed custom-comment SELECT must execute on PostgreSQL");
	assert!(!cmp_result);
	assert_eq!(sum_result, 15);
	assert_eq!(coalesce_result, 42);

	// Subquery inside quoted template vs executable subquery with trailing comment + bind offsets on PostgreSQL:
	let pg_quoted_subquery_stmt = Query::select()
		.expr(Expr::cust_with_values(
			"'?'",
			[Expr::subquery(
				Query::select().expr(Expr::cust("a -- b")).to_owned(),
			)],
		))
		.to_owned();
	let (pg_quoted_sub_sql, pg_quoted_sub_vals) = builder.build_select(&pg_quoted_subquery_stmt);
	assert_eq!(pg_quoted_sub_sql, "SELECT '(SELECT a -- b)'");
	assert!(pg_quoted_sub_vals.is_empty());
	let (pg_quoted_sub_val,): (String,) = sqlx::query_as(&pg_quoted_sub_sql)
		.fetch_one(&mut *conn)
		.await
		.expect("PostgreSQL quoted subquery literal must execute cleanly");
	assert_eq!(pg_quoted_sub_val, "(SELECT a -- b)");

	let pg_exec_subquery_stmt = Query::select()
		.expr(Expr::val(10_i32))
		.expr(Expr::subquery(
			Query::select()
				.expr(Expr::val(20_i32))
				.and_where(Expr::val(1_i32).eq(Expr::cust("1 -- sub trailing")))
				.to_owned(),
		))
		.to_owned();
	let (pg_exec_sub_sql, pg_exec_sub_vals) = builder.build_select(&pg_exec_subquery_stmt);
	assert_eq!(
		pg_exec_sub_sql,
		"SELECT $1, (SELECT $2 WHERE $3 = 1 -- sub trailing\n)"
	);
	assert_eq!(
		pg_exec_sub_vals.0,
		vec![
			reinhardt_query::Value::Int(Some(10)),
			reinhardt_query::Value::Int(Some(20)),
			reinhardt_query::Value::Int(Some(1)),
		]
	);
	let (outer_v, inner_v): (i32, i32) = sqlx::query_as(&pg_exec_sub_sql)
		.bind(10_i32)
		.bind(20_i32)
		.bind(1_i32)
		.fetch_one(&mut *conn)
		.await
		.expect(
			"PostgreSQL executable subquery with trailing comment and bind offsets must execute",
		);
	assert_eq!((outer_v, inner_v), (10, 20));

	// Live PostgreSQL execution for scalar subqueries with E'...' backslash-escaped quotes
	// and quotes inside `--` line comments, preserving literal `$1` and renumbering binds:
	let pg_escape_subquery_stmt = Query::select()
		.expr(Expr::val(10_i32))
		.expr(Expr::subquery(
			Query::select()
				.expr(Expr::val(20_i32))
				.and_where(Expr::cust("E'a\\'b'").eq("a'b"))
				.and_where(Expr::cust("E'keep\\'$1'").eq("keep'$1"))
				.to_owned(),
		))
		.to_owned();
	let (pg_escape_sub_sql, pg_escape_sub_vals) = builder.build_select(&pg_escape_subquery_stmt);
	assert_eq!(
		pg_escape_sub_sql,
		"SELECT $1, (SELECT $2 WHERE E'a\\'b' = $3 AND E'keep\\'$1' = $4)"
	);
	assert_eq!(
		pg_escape_sub_vals.0,
		vec![
			reinhardt_query::Value::Int(Some(10)),
			reinhardt_query::Value::Int(Some(20)),
			reinhardt_query::Value::String(Some(Box::new("a'b".to_owned()))),
			reinhardt_query::Value::String(Some(Box::new("keep'$1".to_owned()))),
		]
	);
	let (esc_outer, esc_inner): (i32, i32) = sqlx::query_as(&pg_escape_sub_sql)
		.bind(10_i32)
		.bind(20_i32)
		.bind("a'b")
		.bind("keep'$1")
		.fetch_one(&mut *conn)
		.await
		.expect("PostgreSQL scalar subquery with E'...' escapes and literal $1 must execute");
	assert_eq!((esc_outer, esc_inner), (10, 20));

	// PostgreSQL §4.1.2.2 newline-continued escape string + non-continuation ordinary string
	// live execution controls:
	let pg_continued_escape_stmt = Query::select()
		.expr(Expr::val(10_i32))
		.expr(Expr::subquery(
			Query::select()
				.expr(Expr::val(20_i32))
				.and_where(Expr::cust("E'prefix'\n'quote\\' $1 end'").eq("prefixquote' $1 end"))
				.to_owned(),
		))
		.to_owned();
	let (pg_cont_esc_sql, pg_cont_esc_vals) = builder.build_select(&pg_continued_escape_stmt);
	assert_eq!(
		pg_cont_esc_sql,
		"SELECT $1, (SELECT $2 WHERE E'prefix'\n'quote\\' $1 end' = $3)"
	);
	assert_eq!(
		pg_cont_esc_vals.0,
		vec![
			reinhardt_query::Value::Int(Some(10)),
			reinhardt_query::Value::Int(Some(20)),
			reinhardt_query::Value::String(Some(Box::new("prefixquote' $1 end".to_owned()))),
		]
	);
	let (cont_outer, cont_inner): (i32, i32) = sqlx::query_as(&pg_cont_esc_sql)
		.bind(10_i32)
		.bind(20_i32)
		.bind("prefixquote' $1 end")
		.fetch_one(&mut *conn)
		.await
		.expect(
			"PostgreSQL scalar subquery with newline-continued E'...' escape string must execute",
		);
	assert_eq!((cont_outer, cont_inner), (10, 20));

	let pg_non_continued_ordinary_stmt = Query::select()
		.expr(Expr::val(10_i32))
		.expr(Expr::subquery(
			Query::select()
				.expr(Expr::val(20_i32))
				.and_where(Expr::cust("E'prefix' ||\n'ordinary\\'").eq("prefixordinary\\"))
				.to_owned(),
		))
		.to_owned();
	let (pg_non_cont_sql, pg_non_cont_vals) = builder.build_select(&pg_non_continued_ordinary_stmt);
	assert_eq!(
		pg_non_cont_sql,
		"SELECT $1, (SELECT $2 WHERE E'prefix' ||\n'ordinary\\' = $3)"
	);
	assert_eq!(
		pg_non_cont_vals.0,
		vec![
			reinhardt_query::Value::Int(Some(10)),
			reinhardt_query::Value::Int(Some(20)),
			reinhardt_query::Value::String(Some(Box::new("prefixordinary\\".to_owned()))),
		]
	);
	let (ord_outer, ord_inner): (i32, i32) = sqlx::query_as(&pg_non_cont_sql)
		.bind(10_i32)
		.bind(20_i32)
		.bind("prefixordinary\\")
		.fetch_one(&mut *conn)
		.await
		.expect("PostgreSQL scalar subquery with non-continued ordinary string must execute");
	assert_eq!((ord_outer, ord_inner), (10, 20));

	let pg_comment_quote_subquery_stmt = Query::select()
		.expr(Expr::val(10_i32))
		.expr(Expr::subquery(
			Query::select()
				.expr(Expr::val(20_i32))
				.and_where(Expr::cust("1 -- a ' $1 comment").eq(1_i32))
				.to_owned(),
		))
		.to_owned();
	let (pg_cq_sub_sql, pg_cq_sub_vals) = builder.build_select(&pg_comment_quote_subquery_stmt);
	assert_eq!(
		pg_cq_sub_sql,
		"SELECT $1, (SELECT $2 WHERE 1 -- a ' $1 comment\n = $3)"
	);
	assert_eq!(
		pg_cq_sub_vals.0,
		vec![
			reinhardt_query::Value::Int(Some(10)),
			reinhardt_query::Value::Int(Some(20)),
			reinhardt_query::Value::Int(Some(1)),
		]
	);
	let (cq_outer, cq_inner): (i32, i32) = sqlx::query_as(&pg_cq_sub_sql)
		.bind(10_i32)
		.bind(20_i32)
		.bind(1_i32)
		.fetch_one(&mut *conn)
		.await
		.expect("PostgreSQL scalar subquery with quote and $1 inside line comment must execute");
	assert_eq!((cq_outer, cq_inner), (10, 20));

	let pg_in_comment_not_stmt = Query::select()
		.expr(Expr::cust_with_values(
			"1 -- ?\n + 2",
			[Expr::cust("TRUE").not()],
		))
		.to_owned();
	let (pg_in_comment_not_sql, _) = builder.build_select(&pg_in_comment_not_stmt);
	assert_eq!(pg_in_comment_not_sql, "SELECT 1 -- NOT (TRUE)\n + 2");
	let (pg_annot_sum,): (i32,) = sqlx::query_as(&pg_in_comment_not_sql)
		.fetch_one(&mut *conn)
		.await
		.expect("PostgreSQL grouped NOT inside annotation comment must return 3");
	assert_eq!(pg_annot_sum, 3);

	let mut pg_union_sub = Query::select();
	pg_union_sub
		.expr(Expr::cust("1"))
		.union(Query::select().expr(Expr::cust("a -- b")).to_owned());
	let pg_quoted_union_stmt = Query::select()
		.expr(Expr::cust_with_values(
			"'?'",
			[Expr::subquery(pg_union_sub)],
		))
		.to_owned();
	let (pg_quoted_union_sql, _) = builder.build_select(&pg_quoted_union_stmt);
	assert_eq!(
		pg_quoted_union_sql,
		"SELECT '(SELECT 1 UNION SELECT a -- b)'"
	);
	let (pg_quoted_union_val,): (String,) = sqlx::query_as(&pg_quoted_union_sql)
		.fetch_one(&mut *conn)
		.await
		.expect("PostgreSQL quoted UNION subquery literal must execute cleanly");
	assert_eq!(pg_quoted_union_val, "(SELECT 1 UNION SELECT a -- b)");
}

#[rstest]
#[tokio::test]
async fn sqlite_and_mysql_custom_comment_and_double_minus_composition_controls(
	#[future] sqlite_ddl: Arc<sqlx::SqlitePool>,
) {
	// Arrange — shared `sqlite_ddl` fixture (`common.rs`) with column named `x'y` = 1.
	let sqlite_pool = sqlite_ddl.await;
	let create_t = Query::create_table()
		.table(Alias::new("t"))
		.col(ColumnDef::new(Alias::new("x'y")).integer().not_null(true))
		.to_owned();
	sqlx::query(&create_t.to_string(SqliteQueryBuilder))
		.execute(sqlite_pool.as_ref())
		.await
		.unwrap();

	let insert_t = Query::insert()
		.into_table(Alias::new("t"))
		.columns([Alias::new("x'y")])
		.values(vec![1_i32.into()])
		.unwrap()
		.to_owned();
	sqlx::query(&insert_t.to_string(SqliteQueryBuilder))
		.execute(sqlite_pool.as_ref())
		.await
		.unwrap();

	// Act & Assert 1 (SQLite bracket-quoted `[x'y] -- trailing` negative & positive controls):
	let sqlite_bracket_neg = Query::select()
		.column(Alias::new("x'y"))
		.from(Alias::new("t"))
		.and_where(Expr::cust("[x'y] -- trailing").eq(Expr::cust("0")))
		.to_owned();
	let sqlite_bracket_neg_sql = sqlite_bracket_neg.to_string(SqliteQueryBuilder);
	let neg_rows: Vec<(i64,)> = sqlx::query_as(&sqlite_bracket_neg_sql)
		.fetch_all(sqlite_pool.as_ref())
		.await
		.unwrap();
	assert!(
		neg_rows.is_empty(),
		"SQLite `[x'y] -- trailing = 0` must evaluate `1 = 0` -> 0 rows, SQL was: {sqlite_bracket_neg_sql}"
	);

	let sqlite_bracket_pos = Query::select()
		.column(Alias::new("x'y"))
		.from(Alias::new("t"))
		.and_where(Expr::cust("[x'y] -- trailing").eq(Expr::cust("1")))
		.to_owned();
	let pos_rows: Vec<(i64,)> = sqlx::query_as(&sqlite_bracket_pos.to_string(SqliteQueryBuilder))
		.fetch_all(sqlite_pool.as_ref())
		.await
		.unwrap();
	assert_eq!(pos_rows, vec![(1,)]);

	// Act & Assert 2 (SQLite backtick-quoted `` `x'y` -- trailing `` negative & positive controls):
	let sqlite_bt_neg = Query::select()
		.column(Alias::new("x'y"))
		.from(Alias::new("t"))
		.and_where(Expr::cust("`x'y` -- trailing").eq(Expr::cust("0")))
		.to_owned();
	let bt_neg_rows: Vec<(i64,)> = sqlx::query_as(&sqlite_bt_neg.to_string(SqliteQueryBuilder))
		.fetch_all(sqlite_pool.as_ref())
		.await
		.unwrap();
	assert!(bt_neg_rows.is_empty());

	let sqlite_bt_pos = Query::select()
		.column(Alias::new("x'y"))
		.from(Alias::new("t"))
		.and_where(Expr::cust("`x'y` -- trailing").eq(Expr::cust("1")))
		.to_owned();
	let bt_pos_rows: Vec<(i64,)> = sqlx::query_as(&sqlite_bt_pos.to_string(SqliteQueryBuilder))
		.fetch_all(sqlite_pool.as_ref())
		.await
		.unwrap();
	assert_eq!(bt_pos_rows, vec![(1,)]);

	// Act & Assert 3 (SQLite bare CR `\r` does NOT terminate `--`; negative & positive controls,
	// plus CRLF `\r\n` and LF `\n` already-terminated controls):
	for (frag, expected_neg, expected_pos) in [
		("1 -- trailing\r", 0usize, 1usize),
		("1 -- trailing\r\n", 0usize, 1usize),
		("1 -- trailing\n", 0usize, 1usize),
	] {
		let cr_neg = Query::select()
			.column(Alias::new("x'y"))
			.from(Alias::new("t"))
			.and_where(Expr::cust(frag).eq(Expr::cust("0")))
			.to_owned();
		let cr_neg_sql = cr_neg.to_string(SqliteQueryBuilder);
		let cr_neg_rows: Vec<(i64,)> = sqlx::query_as(&cr_neg_sql)
			.fetch_all(sqlite_pool.as_ref())
			.await
			.unwrap();
		assert_eq!(
			cr_neg_rows.len(),
			expected_neg,
			"SQLite negative control failed for {frag:?}: SQL={cr_neg_sql:?}"
		);

		let cr_pos = Query::select()
			.column(Alias::new("x'y"))
			.from(Alias::new("t"))
			.and_where(Expr::cust(frag).eq(Expr::cust("1")))
			.to_owned();
		let cr_pos_rows: Vec<(i64,)> = sqlx::query_as(&cr_pos.to_string(SqliteQueryBuilder))
			.fetch_all(sqlite_pool.as_ref())
			.await
			.unwrap();
		assert_eq!(cr_pos_rows.len(), expected_pos);
	}

	// Act & Assert 4 (MySQL `Expr::cust_with_values("1--?", [7])` preserves `1--7`
	// double-minus arithmetic while fencing trailing `--`, `#`, and bare-CR `-- ...\r` comments):
	let mysql_double_minus = Query::select()
		.expr(Expr::cust_with_values("1--?", [7_i32]))
		.to_owned();
	assert_eq!(
		mysql_double_minus.to_string(MySqlQueryBuilder),
		"SELECT 1--7"
	);

	let mysql_eof_dash = Query::select()
		.expr(Expr::cust("TRUE --").eq(false))
		.to_owned();
	assert_eq!(
		mysql_eof_dash.to_string(MySqlQueryBuilder),
		"SELECT TRUE --\n = FALSE"
	);

	let mysql_hash_comment = Query::select()
		.expr(Expr::cust("TRUE # trailing").eq(false))
		.to_owned();
	assert_eq!(
		mysql_hash_comment.to_string(MySqlQueryBuilder),
		"SELECT TRUE # trailing\n = FALSE"
	);

	let mysql_bare_cr = Query::select()
		.expr(Expr::cust("TRUE -- trailing\r").eq(false))
		.to_owned();
	assert_eq!(
		mysql_bare_cr.to_string(MySqlQueryBuilder),
		"SELECT TRUE -- trailing\r\n = FALSE"
	);

	// Act & Assert 5 (SQLite live execution when a nested template closes an outer quote
	// and enters executable SQL containing a trailing line comment):
	let sqlite_quote_crossing = Query::select()
		.expr(Expr::cust_with_values(
			"'?'",
			[Expr::cust_with_values(
				"x' || ? || 'y",
				[Expr::cust("1 -- trailing")],
			)],
		))
		.to_owned();
	let sqlite_quote_crossing_sql = sqlite_quote_crossing.to_string(SqliteQueryBuilder);
	assert_eq!(
		sqlite_quote_crossing_sql,
		"SELECT 'x' || 1 -- trailing\n || 'y'"
	);
	let (concat_val,): (String,) = sqlx::query_as(&sqlite_quote_crossing_sql)
		.fetch_one(sqlite_pool.as_ref())
		.await
		.expect("SQLite quote-crossing nested custom expression must execute cleanly");
	assert_eq!(concat_val, "x1y");

	// Act & Assert 6 (SQLite live execution for subquery inside quoted template,
	// quote-crossing subquery, and executable subquery trailing comment + bind offsets):
	let sqlite_quoted_sub = Query::select()
		.expr(Expr::cust_with_values(
			"'?'",
			[Expr::subquery(
				Query::select().expr(Expr::cust("a -- b")).to_owned(),
			)],
		))
		.to_owned();
	let (sqlite_quoted_sub_sql, sqlite_quoted_sub_vals) =
		SqliteQueryBuilder.build_select(&sqlite_quoted_sub);
	assert_eq!(sqlite_quoted_sub_sql, "SELECT '(SELECT a -- b)'");
	assert!(sqlite_quoted_sub_vals.is_empty());
	let (sqlite_quoted_sub_text,): (String,) = sqlx::query_as(&sqlite_quoted_sub_sql)
		.fetch_one(sqlite_pool.as_ref())
		.await
		.expect("SQLite quoted subquery literal must execute cleanly");
	assert_eq!(sqlite_quoted_sub_text, "(SELECT a -- b)");

	let sqlite_quote_crossing_sub = Query::select()
		.expr(Expr::cust_with_values(
			"('? || 'y'",
			[Expr::subquery(
				Query::select()
					.expr(Expr::cust("x') || (SELECT 1 -- trailing"))
					.to_owned(),
			)],
		))
		.to_owned();
	let (sqlite_qc_sub_sql, _) = SqliteQueryBuilder.build_select(&sqlite_quote_crossing_sub);
	assert_eq!(
		sqlite_qc_sub_sql,
		"SELECT ('(SELECT x') || (SELECT 1 -- trailing\n) || 'y'"
	);
	let (sqlite_qc_sub_text,): (String,) = sqlx::query_as(&sqlite_qc_sub_sql)
		.fetch_one(sqlite_pool.as_ref())
		.await
		.expect("SQLite quote-crossing subquery must execute cleanly");
	assert_eq!(sqlite_qc_sub_text, "(SELECT x1y");

	let sqlite_exec_sub = Query::select()
		.expr(Expr::val(10_i32))
		.expr(Expr::subquery(
			Query::select()
				.expr(Expr::val(20_i32))
				.and_where(Expr::val(1_i32).eq(Expr::cust("1 -- sub trailing")))
				.to_owned(),
		))
		.to_owned();
	let (sqlite_exec_sub_sql, sqlite_exec_sub_vals) =
		SqliteQueryBuilder.build_select(&sqlite_exec_sub);
	assert_eq!(
		sqlite_exec_sub_sql,
		"SELECT ?, (SELECT ? WHERE ? = 1 -- sub trailing\n)"
	);
	assert_eq!(
		sqlite_exec_sub_vals.0,
		vec![
			reinhardt_query::Value::Int(Some(10)),
			reinhardt_query::Value::Int(Some(20)),
			reinhardt_query::Value::Int(Some(1)),
		]
	);
	let (sq_outer, sq_inner): (i64, i64) = sqlx::query_as(&sqlite_exec_sub_sql)
		.bind(10_i32)
		.bind(20_i32)
		.bind(1_i32)
		.fetch_one(sqlite_pool.as_ref())
		.await
		.expect("SQLite executable subquery with trailing comment and bind offsets must execute");
	assert_eq!((sq_outer, sq_inner), (10, 20));

	// Act & Assert 7 (SQLite live execution + MySQL rendered SQL for grouped `.not()` inside
	// a template's own line comment `1 -- ?\n + 2`, grouped `TRUE --` in executable code,
	// and recursive UNION subqueries inside quoted custom templates):
	let in_comment_grouped_not = Query::select()
		.expr(Expr::cust_with_values(
			"1 -- ?\n + 2",
			[Expr::cust("TRUE").not()],
		))
		.to_owned();
	let sqlite_in_comment_not_sql = in_comment_grouped_not.to_string(SqliteQueryBuilder);
	assert_eq!(sqlite_in_comment_not_sql, "SELECT 1 -- NOT (TRUE)\n + 2");
	assert_eq!(
		in_comment_grouped_not.to_string(MySqlQueryBuilder),
		"SELECT 1 -- NOT (TRUE)\n + 2"
	);
	let (sqlite_annot_sum,): (i64,) = sqlx::query_as(&sqlite_in_comment_not_sql)
		.fetch_one(sqlite_pool.as_ref())
		.await
		.expect("SQLite grouped NOT inside annotation comment must return 3");
	assert_eq!(sqlite_annot_sum, 3);

	let grouped_exec_comment = Query::select()
		.expr(Expr::cust_with_values("?", [Expr::cust("TRUE --").not()]))
		.to_owned();
	let sqlite_grouped_exec_sql = grouped_exec_comment.to_string(SqliteQueryBuilder);
	assert_eq!(sqlite_grouped_exec_sql, "SELECT NOT (TRUE --\n)");
	assert_eq!(
		grouped_exec_comment.to_string(MySqlQueryBuilder),
		"SELECT NOT (TRUE --\n)"
	);
	let (sqlite_not_true,): (i64,) = sqlx::query_as(&sqlite_grouped_exec_sql)
		.fetch_one(sqlite_pool.as_ref())
		.await
		.expect("SQLite grouped NOT (TRUE --\\n) must execute cleanly");
	assert_eq!(sqlite_not_true, 0);

	let mut union_sub = Query::select();
	union_sub
		.expr(Expr::cust("1"))
		.union(Query::select().expr(Expr::cust("a -- b")).to_owned());
	let quoted_union_sub = Query::select()
		.expr(Expr::cust_with_values("'?'", [Expr::subquery(union_sub)]))
		.to_owned();
	let sqlite_quoted_union_sql = quoted_union_sub.to_string(SqliteQueryBuilder);
	assert_eq!(
		sqlite_quoted_union_sql,
		"SELECT '(SELECT 1 UNION SELECT a -- b)'"
	);
	assert_eq!(
		quoted_union_sub.to_string(MySqlQueryBuilder),
		"SELECT '(SELECT 1 UNION SELECT a -- b)'"
	);
	let (sqlite_quoted_union_text,): (String,) = sqlx::query_as(&sqlite_quoted_union_sql)
		.fetch_one(sqlite_pool.as_ref())
		.await
		.expect("SQLite quoted UNION subquery literal must execute cleanly");
	assert_eq!(sqlite_quoted_union_text, "(SELECT 1 UNION SELECT a -- b)");
}
