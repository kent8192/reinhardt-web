//! PostgreSQL query builder backend
//!
//! This module implements the SQL generation backend for PostgreSQL.
//!
//! # SQL Identifier Quoting
//!
//! PostgreSQL uses **double quotes** (`"`) for SQL identifiers (table names, column names,
//! index names, etc.). This is different from string literals, which use single quotes (`'`).
//!
//! ## Quoting Behavior
//!
//! - All identifiers are automatically wrapped in double quotes
//! - Double quotes within identifiers are escaped by doubling (`"` becomes `""`)
//! - Case sensitivity is preserved when identifiers are quoted
//!
//! ## Examples
//!
//! | Input Identifier | Quoted Output |
//! |-----------------|---------------|
//! | `users` | `"users"` |
//! | `user_name` | `"user_name"` |
//! | `column"with"quotes` | `"column""with""quotes"` |
//!
//! ## Testing Generated SQL
//!
//! When writing tests for generated SQL, ensure you account for identifier quoting:
//!
//! ```rust,ignore
//! use reinhardt_query::backend::{PostgresQueryBuilder, QueryBuilder};
//! use reinhardt_query::prelude::*;
//!
//! let builder = PostgresQueryBuilder::new();
//! let stmt = Query::select().column("name").from("users");
//! let (sql, _) = builder.build_select(&stmt);
//!
//! // Note the double quotes around identifiers
//! assert_eq!(sql, r#"SELECT "name" FROM "users""#);
//! ```
//!
//! For more details on SQL syntax, see the
//! [PostgreSQL Documentation](https://www.postgresql.org/docs/current/sql-syntax-lexical.html#SQL-SYNTAX-IDENTIFIERS).

use std::fmt::Write as FmtWrite;

use super::{QueryBuilder, SqlWriter};
use crate::{
	expr::{
		Condition, ConditionHolder, JsonPathSegment, JsonReadType, Keyword, SimpleExpr,
		TemporalTimeZone, TemporalTruncKind, TemporalTruncOutput,
	},
	query::{
		AlterIndexStatement, AlterTableOperation, AlterTableStatement, CheckTableStatement,
		CreateIndexStatement, CreateTableStatement, CreateTriggerStatement, CreateViewStatement,
		DeleteStatement, DropIndexStatement, DropTableStatement, DropTriggerStatement,
		DropViewStatement, InsertStatement, OptimizeTableStatement, ReindexStatement,
		RepairTableStatement, SelectStatement, TruncateTableStatement, UpdateStatement,
	},
	types::{
		BinOper, ColumnDef, ColumnRef, DynIden, GeneratedColumn, GeneratedStorage, SchemaBinOper,
		SchemaExpr, SchemaFunc, TableRef, TriggerBody,
	},
	value::{ArrayType, Value, Values},
};

/// PostgreSQL query builder
///
/// This struct implements SQL generation for PostgreSQL, using the following conventions:
/// - Identifiers: Double quotes (`"table_name"`)
/// - Placeholders: Numbered (`$1`, `$2`, ...)
/// - Inline bytes: Hex-encoded literals with an explicit PostgreSQL `bytea` type
/// - Inline byte arrays: Recursively rendered elements with a `bytea[]` type,
///   including empty arrays and arrays containing only NULL elements
/// - Grouping: Typed expressions retain their precedence and associativity
///   through parentheses, including WHERE/HAVING predicates and DDL constraints
/// - Custom predicates: Opaque SQL expressions are parenthesized when composed
///   with AND, OR, or NOT, including condition groups and neighboring filters.
///   Their SQL is not parsed; standalone expressions and scalar operands retain
///   their original rendering.
///   A single WHERE/HAVING predicate adds no grouping, including PostgreSQL's
///   `WHERE CURRENT OF cursor_name` alternative. One-child condition groups
///   inherit grouping only from an enclosing logical composition.
///   Grouped custom predicates containing `--` gain a newline before the closing
///   parenthesis so trailing line comments cannot consume it.
///
/// # Examples
///
/// ```rust,ignore
/// use reinhardt_query::backend::{PostgresQueryBuilder, QueryBuilder};
/// use reinhardt_query::prelude::*;
///
/// let builder = PostgresQueryBuilder::new();
/// let stmt = Query::select()
///     .column("id")
///     .from("users");
///
/// let (sql, values) = builder.build_select(&stmt);
/// // sql: SELECT "id" FROM "users"
/// ```
///
/// Custom predicates retain their grouping alongside typed filters:
///
/// ```rust
/// use reinhardt_query::{Expr, ExprTrait, PostgresQueryBuilder, Query, QueryStatementBuilder};
///
/// let query = Query::select()
///     .column("id")
///     .from("runs")
///     .and_where(Expr::cust("lease_until IS NULL OR lease_until <= CURRENT_TIMESTAMP"))
///     .and_where(Expr::col("id").eq(2_i64))
///     .to_owned();
///
/// assert_eq!(
///     query.to_string(PostgresQueryBuilder),
///     r#"SELECT "id" FROM "runs" WHERE (lease_until IS NULL OR lease_until <= CURRENT_TIMESTAMP) AND "id" = 2"#,
/// );
/// ```
///
/// Byte literals also retain their type when selected without a column context:
///
/// ```rust
/// use reinhardt_query::{Expr, PostgresQueryBuilder, Query, QueryStatementBuilder};
///
/// let query = Query::select()
///     .expr(Expr::value(vec![0x00_u8, 0x01, 0xff]))
///     .to_owned();
/// assert_eq!(query.to_string(PostgresQueryBuilder), r"SELECT E'\\x0001ff'::bytea");
/// ```
#[derive(Debug, Clone, Default)]
pub struct PostgresQueryBuilder;

impl PostgresQueryBuilder {
	/// Create a new PostgreSQL query builder
	pub fn new() -> Self {
		Self
	}

	fn write_temporal_zone(&self, writer: &mut SqlWriter, zone: String, unquoted: bool) {
		if unquoted {
			writer.push("'");
			writer.push(&zone.replace('\'', "''"));
			writer.push("'");
		} else {
			writer.push_value(crate::value::Value::String(Some(Box::new(zone))), |index| {
				self.placeholder(index)
			});
		}
	}

	fn write_temporal_trunc(
		&self,
		writer: &mut SqlWriter,
		expr: &SimpleExpr,
		kind: TemporalTruncKind,
		time_zone: Option<&TemporalTimeZone>,
		output: TemporalTruncOutput,
		unquoted: bool,
	) {
		writer.push("DATE_TRUNC('");
		writer.push(kind.as_str());
		writer.push("', ");
		if unquoted {
			self.write_simple_expr_unquoted(writer, expr);
		} else {
			self.write_simple_expr(writer, expr);
		}
		if output == TemporalTruncOutput::DateTime {
			writer.push(" AT TIME ZONE ");
			let zone = match time_zone {
				Some(TemporalTimeZone::Named(zone)) => zone.clone(),
				Some(TemporalTimeZone::Utc) | None => "UTC".to_string(),
			};
			self.write_temporal_zone(writer, zone, unquoted);
		}
		writer.push(")");
		match output {
			TemporalTruncOutput::Date => writer.push("::date"),
			TemporalTruncOutput::DateTime => {
				writer.push(" AT TIME ZONE ");
				let zone = match time_zone {
					Some(TemporalTimeZone::Named(zone)) => zone.clone(),
					Some(TemporalTimeZone::Utc) | None => "UTC".to_string(),
				};
				self.write_temporal_zone(writer, zone, unquoted);
			}
		}
	}

	/// Build a typed ANALYZE statement after checking backend capabilities.
	///
	/// Native and WASM construction/rendering behavior is identical.
	pub fn build_analyze_checked(
		&self,
		statement: &crate::query::AnalyzeStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_analyze_for_backend(statement, "PostgreSQL")?;
		Ok(self.build_analyze(statement))
	}

	/// Build a GRANT statement after validating it for PostgreSQL.
	pub fn build_grant_checked(
		&self,
		statement: &crate::dcl::GrantStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_grant_for_backend(statement, "PostgreSQL")?;
		Ok(self.render_grant(statement))
	}

	/// Build a REVOKE statement after validating it for PostgreSQL.
	pub fn build_revoke_checked(
		&self,
		statement: &crate::dcl::RevokeStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_revoke_for_backend(statement, "PostgreSQL")?;
		Ok(self.render_revoke(statement))
	}

	/// Build an ALTER DEFAULT PRIVILEGES statement after validating it.
	pub fn build_alter_default_privileges_checked(
		&self,
		statement: &crate::dcl::AlterDefaultPrivilegesStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_alter_default_privileges_for_backend(statement, "PostgreSQL")?;
		Ok(self.render_alter_default_privileges(statement))
	}

	/// Build a GRANT role membership statement after validating it for PostgreSQL.
	pub fn build_grant_role_checked(
		&self,
		statement: &crate::dcl::GrantRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_grant_role_for_backend(statement, "PostgreSQL")?;
		Ok(self.render_grant_role(statement))
	}

	/// Build a REVOKE role membership statement after validating it for PostgreSQL.
	pub fn build_revoke_role_checked(
		&self,
		statement: &crate::dcl::RevokeRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_revoke_role_for_backend(statement, "PostgreSQL")?;
		Ok(self.render_revoke_role(statement))
	}

	/// Build a CREATE ROLE statement after validating it for PostgreSQL.
	pub fn build_create_role_checked(
		&self,
		statement: &crate::dcl::CreateRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_create_role_for_backend(statement, "PostgreSQL")?;
		Ok(self.render_create_role(statement))
	}

	/// Build a DROP ROLE statement after validating it for PostgreSQL.
	pub fn build_drop_role_checked(
		&self,
		statement: &crate::dcl::DropRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_drop_role_for_backend(statement, "PostgreSQL")?;
		Ok(self.render_drop_role(statement))
	}

	/// Build an ALTER ROLE statement after validating it for PostgreSQL.
	pub fn build_alter_role_checked(
		&self,
		statement: &crate::dcl::AlterRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_alter_role_for_backend(statement, "PostgreSQL")?;
		Ok(self.render_alter_role(statement))
	}

	/// Build a CREATE USER statement after validating it for PostgreSQL.
	pub fn build_create_user_checked(
		&self,
		statement: &crate::dcl::CreateUserStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_create_user_for_backend(statement, "PostgreSQL")?;
		Ok(self.render_create_user(statement))
	}

	/// Build a DROP USER statement after validating it for PostgreSQL.
	pub fn build_drop_user_checked(
		&self,
		statement: &crate::dcl::DropUserStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_drop_user_for_backend(statement, "PostgreSQL")?;
		Ok(self.render_drop_user(statement))
	}

	/// Build an ALTER USER statement after validating it for PostgreSQL.
	pub fn build_alter_user_checked(
		&self,
		statement: &crate::dcl::AlterUserStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_alter_user_for_backend(statement, "PostgreSQL")?;
		Ok(self.render_alter_user(statement))
	}

	/// Build a RENAME USER statement after validating it for PostgreSQL.
	pub fn build_rename_user_checked(
		&self,
		statement: &crate::dcl::RenameUserStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_rename_user_for_backend(statement, "PostgreSQL")?;
		unreachable!("validate_rename_user_for_backend always rejects PostgreSQL")
	}

	/// Build a SET ROLE statement after validating it for PostgreSQL.
	pub fn build_set_role_checked(
		&self,
		statement: &crate::dcl::SetRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_set_role_for_backend(statement, "PostgreSQL")?;
		Ok(self.render_set_role(statement))
	}

	/// Build a RESET ROLE statement after validating it for PostgreSQL.
	pub fn build_reset_role_checked(
		&self,
		statement: &crate::dcl::ResetRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_reset_role_for_backend(statement, "PostgreSQL")?;
		Ok(self.render_reset_role(statement))
	}

	/// Build a SET DEFAULT ROLE statement after validating it for PostgreSQL.
	pub fn build_set_default_role_checked(
		&self,
		statement: &crate::dcl::SetDefaultRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_set_default_role_for_backend(statement, "PostgreSQL")?;
		unreachable!("validate_set_default_role_for_backend always rejects PostgreSQL")
	}

	/// Build a SELECT statement through the checked query-building API.
	pub fn build_select_checked(
		&self,
		stmt: &SelectStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_select_lock_for_backend(stmt, "PostgreSQL")?;
		crate::error::validate_select_for_backend(stmt, "PostgreSQL")?;
		Ok(self.build_select(stmt))
	}

	/// Build a CREATE TABLE statement through the checked query-building API.
	pub fn build_create_table_checked(
		&self,
		stmt: &CreateTableStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_create_table_for_backend(stmt, "PostgreSQL")?;
		#[cfg(feature = "pgvector")]
		crate::error::validate_postgres_create_table_dimensions(stmt)?;
		Ok(self.build_create_table(stmt))
	}

	/// Build an INSERT statement through the checked query-building API.
	pub fn build_insert_checked(
		&self,
		stmt: &InsertStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_insert_lock_for_backend(stmt, "PostgreSQL")?;
		crate::error::validate_insert_for_backend(stmt, "PostgreSQL")?;
		Ok(self.build_insert(stmt))
	}

	/// Build an UPDATE statement through the checked query-building API.
	pub fn build_update_checked(
		&self,
		stmt: &UpdateStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_update_lock_for_backend(stmt, "PostgreSQL")?;
		crate::error::validate_update_for_backend(stmt, "PostgreSQL")?;
		Ok(self.build_update(stmt))
	}

	/// Build a DELETE statement through the checked query-building API.
	pub fn build_delete_checked(
		&self,
		stmt: &DeleteStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_delete_lock_for_backend(stmt, "PostgreSQL")?;
		crate::error::validate_delete_for_backend(stmt, "PostgreSQL")?;
		Ok(self.build_delete(stmt))
	}

	/// Build an ALTER TABLE statement through the checked query-building API.
	pub fn build_alter_table_checked(
		&self,
		stmt: &AlterTableStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_alter_table_for_backend(stmt, "PostgreSQL")?;
		#[cfg(feature = "pgvector")]
		crate::error::validate_postgres_alter_table_dimensions(stmt)?;
		Ok(self.build_alter_table(stmt))
	}

	/// Build a CREATE INDEX statement through the checked query-building API.
	pub fn build_create_index_checked(
		&self,
		stmt: &CreateIndexStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_create_index_for_backend(stmt, "PostgreSQL")?;
		stmt.validate_for_backend("PostgreSQL", true)?;
		Ok(self.build_create_index(stmt))
	}

	pub(crate) fn column_def_to_sql(&self, column: &ColumnDef) -> String {
		let mut writer = SqlWriter::new();
		self.write_column_definition(&mut writer, column);
		writer.finish().0
	}

	fn write_column_definition(&self, writer: &mut SqlWriter, column: &ColumnDef) {
		writer.push_identifier(&column.name.to_string(), |identifier| {
			self.escape_iden(identifier)
		});
		writer.push_space();

		if let Some(column_type) = &column.column_type {
			if column.auto_increment && column.identity.is_none() {
				use crate::types::ColumnType;
				let serial_type = match column_type {
					ColumnType::SmallInteger => "SMALLSERIAL",
					ColumnType::Integer => "SERIAL",
					ColumnType::BigInteger => "BIGSERIAL",
					_ => &self.column_type_to_sql(column_type),
				};
				writer.push(serial_type);
			} else {
				writer.push(&self.column_type_to_sql(column_type));
			}
		}

		if let Some(identity) = &column.identity {
			self.write_identity(writer, identity);
		}

		if let Some(generated) = &column.generated {
			self.write_generated_column(writer, generated);
		}
		if column.not_null == Some(true) {
			writer.push_space();
			writer.push_keyword("NOT NULL");
		}
		if column.unique {
			writer.push_space();
			writer.push_keyword("UNIQUE");
		}
		if column.primary_key {
			writer.push_space();
			writer.push_keyword("PRIMARY KEY");
		}
		if let Some(default_expr) = &column.default {
			writer.push_space();
			writer.push_keyword("DEFAULT");
			writer.push_space();
			self.write_simple_expr(writer, default_expr);
		}
		if let Some(check_expr) = &column.check {
			writer.push_space();
			writer.push_keyword("CHECK");
			writer.push_space();
			writer.push("(");
			self.write_simple_expr_unquoted(writer, check_expr);
			writer.push(")");
		}
	}

	fn write_identity(&self, writer: &mut SqlWriter, identity: &crate::types::IdentityDef) {
		use crate::types::IdentityGeneration;
		writer.push(" GENERATED ");
		writer.push(match identity.generation {
			IdentityGeneration::Always => "ALWAYS",
			IdentityGeneration::ByDefault => "BY DEFAULT",
		});
		writer.push(" AS IDENTITY");
		let options = &identity.options;
		let mut parts = Vec::new();
		if let Some(value) = options.increment {
			parts.push(format!("INCREMENT BY {value}"));
		}
		for (name, value) in [
			("MINVALUE", options.min_value),
			("MAXVALUE", options.max_value),
		] {
			match value {
				Some(Some(value)) => parts.push(format!("{name} {value}")),
				Some(None) => parts.push(format!("NO {name}")),
				None => {}
			}
		}
		if let Some(value) = options.start {
			parts.push(format!("START WITH {value}"));
		}
		if let Some(value) = options.cache {
			parts.push(format!("CACHE {value}"));
		}
		if let Some(value) = options.cycle {
			parts.push(if value { "CYCLE" } else { "NO CYCLE" }.into());
		}
		if let Some(name) = &identity.name {
			let qualified = identity.schema.as_ref().map_or_else(
				|| self.escape_iden(&name.to_string()),
				|schema| {
					format!(
						"{}.{}",
						self.escape_iden(&schema.to_string()),
						self.escape_iden(&name.to_string())
					)
				},
			);
			parts.push(format!("SEQUENCE NAME {qualified}"));
		}
		if !parts.is_empty() {
			writer.push(" (");
			writer.push(&parts.join(" "));
			writer.push(")");
		}
	}

	pub(crate) fn value_to_sql_literal(value: &Value) -> String {
		match value {
			Value::Bytes(Some(bytes)) => {
				let mut literal = String::with_capacity(bytes.len() * 2 + 13);
				// Escape-string syntax preserves the bytea hex prefix regardless of
				// standard_conforming_strings; the cast also types standalone values.
				literal.push_str("E'\\\\x");
				for byte in bytes.iter() {
					write!(literal, "{byte:02x}").unwrap();
				}
				literal.push_str("'::bytea");
				literal
			}
			Value::Array(array_type, Some(values)) => {
				let items: Vec<String> = values.iter().map(Self::value_to_sql_literal).collect();
				let mut literal = format!("ARRAY[{}]", items.join(","));
				if matches!(array_type, ArrayType::Bytes) {
					// The cast also types empty arrays and arrays of NULL elements.
					literal.push_str("::bytea[]");
				}
				literal
			}
			_ => value.to_sql_literal(),
		}
	}

	/// Escape an identifier for PostgreSQL
	///
	/// PostgreSQL uses double quotes for identifiers.
	///
	/// # Arguments
	///
	/// * `ident` - The identifier to escape
	///
	/// # Returns
	///
	/// The escaped identifier (e.g., `"user"`)
	fn escape_iden(&self, ident: &str) -> String {
		// Escape double quotes within the identifier
		let escaped = ident.replace('"', "\"\"");
		format!("\"{}\"", escaped)
	}

	/// Format a placeholder for PostgreSQL
	///
	/// PostgreSQL uses numbered placeholders ($1, $2, ...).
	///
	/// # Arguments
	///
	/// * `index` - The parameter index (1-based)
	///
	/// # Returns
	///
	/// The placeholder string (e.g., `$1`)
	fn placeholder(&self, index: usize) -> String {
		format!("${}", index)
	}

	/// Adjust placeholder indices in SQL by adding an offset.
	///
	/// Uses the PostgreSQL dialect lexical scanner (`SqlCommentScanner`) in a single
	/// pass so placeholders inside `'...'`, `E'...'` backslash escapes, `"..."`,
	/// `$tag$...$tag$`, `--` line comments, nested `/* ... */` block comments,
	/// unquoted identifiers (`col$1`), or inherited outer custom-template lexical
	/// contexts are never corrupted, and intermediate replacements never collide.
	#[cfg(test)]
	fn adjust_placeholder_offsets(sql: &str, num_params: usize, offset: usize) -> String {
		Self::adjust_placeholder_offsets_with_scanner(sql, num_params, offset, None)
	}

	fn adjust_placeholder_offsets_with_scanner(
		sql: &str,
		num_params: usize,
		offset: usize,
		initial_scanner: Option<super::SqlCommentScanner>,
	) -> String {
		let mut scanner = initial_scanner
			.unwrap_or_else(|| super::SqlCommentScanner::new(super::SqlCommentDialect::Postgres));
		scanner.rewrite_postgres_placeholders(sql, num_params, offset)
	}

	/// Write a table reference
	fn write_table_ref(&self, writer: &mut SqlWriter, table_ref: &TableRef) {
		match table_ref {
			TableRef::Table(iden) => {
				writer.push_identifier(&iden.to_string(), |s| self.escape_iden(s));
			}
			TableRef::SchemaTable(schema, table) => {
				writer.push_identifier(&schema.to_string(), |s| self.escape_iden(s));
				writer.push(".");
				writer.push_identifier(&table.to_string(), |s| self.escape_iden(s));
			}
			TableRef::DatabaseSchemaTable(db, schema, table) => {
				writer.push_identifier(&db.to_string(), |s| self.escape_iden(s));
				writer.push(".");
				writer.push_identifier(&schema.to_string(), |s| self.escape_iden(s));
				writer.push(".");
				writer.push_identifier(&table.to_string(), |s| self.escape_iden(s));
			}
			TableRef::TableAlias(table, alias) => {
				writer.push_identifier(&table.to_string(), |s| self.escape_iden(s));
				writer.push_keyword("AS");
				writer.push_space();
				writer.push_identifier(&alias.to_string(), |s| self.escape_iden(s));
			}
			TableRef::SchemaTableAlias(schema, table, alias) => {
				writer.push_identifier(&schema.to_string(), |s| self.escape_iden(s));
				writer.push(".");
				writer.push_identifier(&table.to_string(), |s| self.escape_iden(s));
				writer.push_keyword("AS");
				writer.push_space();
				writer.push_identifier(&alias.to_string(), |s| self.escape_iden(s));
			}
			TableRef::SubQuery(query, alias) => {
				writer.push("(");
				let sub_writer = writer.for_subquery();
				let initial_scanner = sub_writer.custom_scanner_snapshot();
				let (subquery_sql, subquery_values) =
					self.build_select_with_writer(query, sub_writer);

				// Adjust placeholders using the full PostgreSQL lexical scanner
				let offset = writer.param_index() - 1;
				let adjusted_sql = Self::adjust_placeholder_offsets_with_scanner(
					&subquery_sql,
					subquery_values.len(),
					offset,
					initial_scanner,
				);

				writer.push(&adjusted_sql);
				writer.push(")");
				writer.push_keyword("AS");
				writer.push_space();
				writer.push_identifier(&alias.to_string(), |s| self.escape_iden(s));

				// Merge the values from the subquery
				writer.append_values(&subquery_values);
			}
		}
	}

	/// Write a table target in a row-lock `OF` clause.
	fn write_lock_table_target(&self, writer: &mut SqlWriter, table_ref: &TableRef) {
		match table_ref {
			TableRef::TableAlias(_, alias)
			| TableRef::SchemaTableAlias(_, _, alias)
			| TableRef::SubQuery(_, alias) => {
				writer.push_identifier(&alias.to_string(), |s| self.escape_iden(s));
			}
			TableRef::Table(iden) => {
				writer.push_identifier(&iden.to_string(), |s| self.escape_iden(s));
			}
			TableRef::SchemaTable(schema, table) => {
				writer.push_identifier(&schema.to_string(), |s| self.escape_iden(s));
				writer.push(".");
				writer.push_identifier(&table.to_string(), |s| self.escape_iden(s));
			}
			TableRef::DatabaseSchemaTable(db, schema, table) => {
				writer.push_identifier(&db.to_string(), |s| self.escape_iden(s));
				writer.push(".");
				writer.push_identifier(&schema.to_string(), |s| self.escape_iden(s));
				writer.push(".");
				writer.push_identifier(&table.to_string(), |s| self.escape_iden(s));
			}
		}
	}

	/// Write a column reference
	fn write_column_ref(&self, writer: &mut SqlWriter, col_ref: &ColumnRef) {
		match col_ref {
			ColumnRef::Column(iden) => {
				writer.push_identifier(&iden.to_string(), |s| self.escape_iden(s));
			}
			ColumnRef::TableColumn(table, col) => {
				writer.push_identifier(&table.to_string(), |s| self.escape_iden(s));
				writer.push(".");
				writer.push_identifier(&col.to_string(), |s| self.escape_iden(s));
			}
			ColumnRef::SchemaTableColumn(schema, table, col) => {
				writer.push_identifier(&schema.to_string(), |s| self.escape_iden(s));
				writer.push(".");
				writer.push_identifier(&table.to_string(), |s| self.escape_iden(s));
				writer.push(".");
				writer.push_identifier(&col.to_string(), |s| self.escape_iden(s));
			}
			ColumnRef::Asterisk => {
				writer.push("*");
			}
			ColumnRef::TableAsterisk(table) => {
				writer.push_identifier(&table.to_string(), |s| self.escape_iden(s));
				writer.push(".*");
			}
		}
	}

	/// Write a DDL-safe schema expression with inline literals.
	fn write_schema_expr(&self, writer: &mut SqlWriter, expr: &SchemaExpr) {
		match expr {
			SchemaExpr::Column(iden) => {
				writer.push_identifier(&iden.to_string(), |s| self.escape_iden(s));
			}
			SchemaExpr::Value(value) => {
				writer.push(&value.to_sql_literal());
			}
			SchemaExpr::Binary { left, op, right } => {
				writer.push("(");
				self.write_schema_expr(writer, left);
				writer.push_space();
				writer.push(match op {
					SchemaBinOper::Add => "+",
					SchemaBinOper::Sub => "-",
					SchemaBinOper::Mul => "*",
					SchemaBinOper::Div => "/",
				});
				writer.push_space();
				self.write_schema_expr(writer, right);
				writer.push(")");
			}
			SchemaExpr::Function { func, args } => match func {
				SchemaFunc::Concat => {
					if args.is_empty() {
						writer.push("''");
					} else {
						writer.push_list(args, " || ", |w, arg| {
							self.write_schema_expr(w, arg);
						});
					}
				}
				SchemaFunc::Coalesce => {
					writer.push("COALESCE(");
					writer.push_list(args, ", ", |w, arg| {
						self.write_schema_expr(w, arg);
					});
					writer.push(")");
				}
			},
			SchemaExpr::Cast { expr, ty } => {
				writer.push("CAST(");
				self.write_schema_expr(writer, expr);
				writer.push(" AS ");
				writer.push(&self.column_type_to_sql(ty));
				writer.push(")");
			}
		}
	}

	/// Write generated-column DDL.
	fn write_generated_column(&self, writer: &mut SqlWriter, generated: &GeneratedColumn) {
		generated
			.validate()
			.expect("invalid generated-column metadata");
		if generated.storage == GeneratedStorage::Virtual {
			panic!("PostgreSQL generated columns require STORED storage");
		}

		writer.push(" GENERATED ALWAYS AS (");
		if let Some(expr) = &generated.expr {
			self.write_schema_expr(writer, expr);
		} else if let Some(raw_sql) = &generated.raw_sql {
			writer.push(raw_sql);
		}
		writer.push(") ");
		writer.push(generated.storage.as_str());
	}

	fn validate_generated_column_dependencies(&self, columns: &[ColumnDef]) {
		let generated_columns = columns
			.iter()
			.filter(|column| column.generated.is_some())
			.map(|column| column.name.to_string())
			.collect::<Vec<_>>();

		for column in columns {
			let Some(generated) = column.generated.as_ref() else {
				continue;
			};
			let column_name = column.name.to_string();
			for generated_column in &generated_columns {
				if generated_column == &column_name {
					continue;
				}
				if Self::generated_column_references_column(generated, generated_column) {
					panic!(
						"PostgreSQL generated column `{}` cannot reference generated column `{}`",
						column_name, generated_column
					);
				}
			}
		}
	}

	fn generated_column_references_column(generated: &GeneratedColumn, column: &str) -> bool {
		if let Some(expr) = &generated.expr {
			return Self::schema_expr_references_column(expr, column);
		}
		generated
			.raw_sql
			.as_deref()
			.is_some_and(|raw_sql| Self::expression_text_references_column(raw_sql, column))
	}

	fn schema_expr_references_column(expr: &SchemaExpr, column: &str) -> bool {
		match expr {
			SchemaExpr::Column(identifier) => identifier.to_string() == column,
			SchemaExpr::Value(_) => false,
			SchemaExpr::Binary { left, right, .. } => {
				Self::schema_expr_references_column(left, column)
					|| Self::schema_expr_references_column(right, column)
			}
			SchemaExpr::Function { args, .. } => args
				.iter()
				.any(|arg| Self::schema_expr_references_column(arg, column)),
			SchemaExpr::Cast { expr, .. } => Self::schema_expr_references_column(expr, column),
		}
	}

	fn expression_text_references_column(text: &str, column: &str) -> bool {
		text.split(|character: char| !(character.is_ascii_alphanumeric() || character == '_'))
			.any(|token| token.eq_ignore_ascii_case(column))
	}

	// PostgreSQL groups generic operators together, unlike the backend-neutral
	// precedence table (notably for bitwise and PostgreSQL-specific operators).
	fn binary_precedence(op: BinOper) -> u8 {
		match op {
			BinOper::Or => 1,
			BinOper::And => 2,
			// Logical NOT has precedence 3.
			BinOper::Is | BinOper::IsNot => 4,
			BinOper::Equal
			| BinOper::NotEqual
			| BinOper::SmallerThan
			| BinOper::SmallerThanOrEqual
			| BinOper::GreaterThan
			| BinOper::GreaterThanOrEqual => 5,
			BinOper::Between
			| BinOper::NotBetween
			| BinOper::In
			| BinOper::NotIn
			| BinOper::Like
			| BinOper::NotLike
			| BinOper::ILike
			| BinOper::NotILike
			| BinOper::SimilarTo
			| BinOper::NotSimilarTo => 6,
			BinOper::Matches
			| BinOper::NotMatches
			| BinOper::BitAnd
			| BinOper::BitOr
			| BinOper::LShift
			| BinOper::RShift
			| BinOper::PgOperator(_) => 7,
			BinOper::Add | BinOper::Sub => 8,
			BinOper::Mul | BinOper::Div | BinOper::Mod => 9,
		}
	}

	fn write_grouped_expr(
		&self,
		writer: &mut SqlWriter,
		expr: &SimpleExpr,
		parenthesized: bool,
		unquoted: bool,
	) {
		let inherited_epoch = if parenthesized && writer.has_active_custom_scan() {
			writer.advance_custom(false)
		} else {
			None
		};
		if parenthesized {
			writer.push("(");
		}
		if unquoted {
			self.write_simple_expr_unquoted(writer, expr);
		} else {
			self.write_simple_expr(writer, expr);
		}
		if parenthesized {
			if writer.has_active_custom_scan() {
				writer.advance_and_fence_custom(true, inherited_epoch);
			}
			writer.push(")");
		}
	}

	fn write_case_branch_expr(&self, writer: &mut SqlWriter, expr: &SimpleExpr, unquoted: bool) {
		let inherited_epoch = if writer.has_active_custom_scan() {
			writer.advance_custom(false)
		} else {
			None
		};
		if unquoted {
			self.write_simple_expr_unquoted(writer, expr);
		} else {
			self.write_simple_expr(writer, expr);
		}
		if writer.has_active_custom_scan() {
			writer.advance_and_fence_custom(true, inherited_epoch);
		}
	}

	#[cfg(test)]
	fn expr_contains_custom(expr: &SimpleExpr) -> bool {
		match expr {
			SimpleExpr::Custom(_) | SimpleExpr::CustomWithExpr(..) => true,
			SimpleExpr::Column(_)
			| SimpleExpr::TableColumn(_, _)
			| SimpleExpr::Value(_)
			| SimpleExpr::Constant(_)
			| SimpleExpr::Asterisk
			| SimpleExpr::EmptyJsonObject
			| SimpleExpr::CurrentUnixTimestamp
			| SimpleExpr::SubQuery(_, _) => false,
			SimpleExpr::MySqlLastInsertId(value) => {
				value.as_deref().is_some_and(Self::expr_contains_custom)
			}
			SimpleExpr::Unary(_, inner)
			| SimpleExpr::AsEnum(_, inner)
			| SimpleExpr::ExprAlias(inner, _)
			| SimpleExpr::Cast(inner, _)
			| SimpleExpr::PgExtractEpoch(inner)
			| SimpleExpr::Grouped(inner)
			| SimpleExpr::TextCast(inner)
			| SimpleExpr::SignedIntegerCast(inner)
			| SimpleExpr::TemporalTrunc { expr: inner, .. }
			| SimpleExpr::JsonExtract { expr: inner, .. }
			| SimpleExpr::JsonExists { expr: inner, .. }
			| SimpleExpr::JsonIsNull { expr: inner, .. }
			| SimpleExpr::JsonContains { expr: inner, .. }
			| SimpleExpr::Window { func: inner, .. }
			| SimpleExpr::WindowNamed { func: inner, .. } => Self::expr_contains_custom(inner),
			SimpleExpr::Binary(left, _, right)
			| SimpleExpr::LikeWithEscape(left, right)
			| SimpleExpr::InsensitiveLikeWithEscape(left, right)
			| SimpleExpr::Regex {
				expr: left,
				pattern: right,
				..
			} => Self::expr_contains_custom(left) || Self::expr_contains_custom(right),
			SimpleExpr::FunctionCall(_, args) | SimpleExpr::Tuple(args) => {
				args.iter().any(Self::expr_contains_custom)
			}
			SimpleExpr::PgAdvisoryXactLock(lock) => {
				lock.arguments().iter().any(Self::expr_contains_custom)
			}
			SimpleExpr::Case(case) => {
				case.when_clauses.iter().any(|(cond, res)| {
					Self::expr_contains_custom(cond) || Self::expr_contains_custom(res)
				}) || case
					.else_clause
					.as_ref()
					.is_some_and(Self::expr_contains_custom)
			}
		}
	}

	fn write_binary_operand(
		&self,
		writer: &mut SqlWriter,
		expr: &SimpleExpr,
		parent: BinOper,
		right_operand: bool,
		unquoted: bool,
	) {
		let parent_precedence = Self::binary_precedence(parent);
		let parenthesized = match expr {
			SimpleExpr::Binary(_, child, _) => {
				let child_precedence = Self::binary_precedence(*child);
				let associative_logical = matches!(
					(parent, child),
					(BinOper::And, BinOper::And) | (BinOper::Or, BinOper::Or)
				);
				// Comparisons and predicates are non-associative. Arithmetic
				// is left-associative, so equal-precedence right children must
				// retain their grouping, even for addition and multiplication.
				let non_associative = (4..=6).contains(&parent_precedence);
				child_precedence < parent_precedence
					|| (child_precedence == parent_precedence
						&& (non_associative || (right_operand && !associative_logical)))
			}
			SimpleExpr::LikeWithEscape(..)
			| SimpleExpr::JsonExists { .. }
			| SimpleExpr::JsonIsNull { .. }
			| SimpleExpr::JsonContains { .. }
			| SimpleExpr::Regex { .. } => parent_precedence >= Self::binary_precedence(BinOper::Like),
			SimpleExpr::Unary(_, _) => parent_precedence > 3,
			// Opaque predicates have unknown precedence. Group them at boolean
			// composition boundaries without interpreting their SQL text.
			SimpleExpr::Custom(_) | SimpleExpr::CustomWithExpr(..) => {
				matches!(parent, BinOper::And | BinOper::Or)
			}
			_ => false,
		};
		self.write_grouped_expr(writer, expr, parenthesized, unquoted);
	}

	/// Write a simple expression
	fn write_simple_expr(&self, writer: &mut SqlWriter, expr: &SimpleExpr) {
		match expr {
			SimpleExpr::Grouped(expr) => {
				writer.push("(");
				self.write_simple_expr(writer, expr);
				writer.push(")");
			}
			SimpleExpr::Column(col_ref) => {
				self.write_column_ref(writer, col_ref);
			}
			SimpleExpr::Value(value) => {
				writer.push_value(value.clone(), |i| self.placeholder(i));
			}
			SimpleExpr::Binary(left, op, right) => match (op, right.as_ref()) {
				(BinOper::Between | BinOper::NotBetween, SimpleExpr::Tuple(items))
					if items.len() == 2 =>
				{
					self.write_binary_operand(writer, left, *op, false, false);
					writer.push_space();
					writer.push(op.as_str());
					writer.push_space();
					self.write_binary_operand(writer, &items[0], *op, true, false);
					writer.push(" AND ");
					self.write_binary_operand(writer, &items[1], *op, true, false);
				}
				(BinOper::In | BinOper::NotIn, SimpleExpr::Tuple(items)) => {
					self.write_binary_operand(writer, left, *op, false, false);
					writer.push_space();
					writer.push(op.as_str());
					writer.push(" (");
					writer.push_list(items, ", ", |w, item| {
						self.write_simple_expr(w, item);
					});
					writer.push(")");
				}
				_ => {
					self.write_binary_operand(writer, left, *op, false, false);
					writer.push_space();
					writer.push(op.as_str());
					writer.push_space();
					self.write_binary_operand(writer, right, *op, true, false);
				}
			},
			SimpleExpr::Unary(op, expr) => {
				writer.push(op.as_str());
				writer.push_space();
				let parenthesized = matches!(
					expr.as_ref(),
					SimpleExpr::Binary(_, BinOper::And | BinOper::Or, _)
						| SimpleExpr::JsonExists { .. }
						| SimpleExpr::JsonIsNull { .. }
						| SimpleExpr::JsonContains { .. }
						| SimpleExpr::Regex { .. }
						| SimpleExpr::Custom(_)
						| SimpleExpr::CustomWithExpr(..)
				);
				self.write_grouped_expr(writer, expr, parenthesized, false);
			}
			SimpleExpr::FunctionCall(func_name, args) => {
				writer.push(&super::safe_function_name(func_name, '"'));
				writer.push("(");
				writer.push_list(args, ", ", |w, arg| {
					self.write_simple_expr(w, arg);
				});
				writer.push(")");
			}
			SimpleExpr::Constant(val) => {
				writer.push(val.as_str());
			}
			SimpleExpr::SubQuery(op, select_stmt) => {
				use crate::expr::SubQueryOper;

				// Write the operator keyword if present
				if let Some(operator) = op {
					match operator {
						SubQueryOper::Exists => {
							writer.push("EXISTS");
							writer.push_space();
						}
						SubQueryOper::NotExists => {
							writer.push("NOT EXISTS");
							writer.push_space();
						}
						SubQueryOper::In | SubQueryOper::NotIn => {
							// These are handled in Binary expressions
						}
						SubQueryOper::All => {
							writer.push("ALL");
							writer.push_space();
						}
						SubQueryOper::Any => {
							writer.push("ANY");
							writer.push_space();
						}
						SubQueryOper::Some => {
							writer.push("SOME");
							writer.push_space();
						}
					}
				}

				// Write the subquery wrapped in parentheses
				writer.push("(");

				// Recursively build the subquery while propagating any enclosing custom lexical state
				let sub_writer = writer.for_subquery();
				let initial_scanner = sub_writer.custom_scanner_snapshot();
				let (subquery_sql, subquery_values) =
					self.build_select_with_writer(select_stmt, sub_writer);

				// Adjust placeholders using the full PostgreSQL lexical scanner
				let offset = writer.param_index() - 1;
				let adjusted_sql = Self::adjust_placeholder_offsets_with_scanner(
					&subquery_sql,
					subquery_values.len(),
					offset,
					initial_scanner,
				);

				writer.push(&adjusted_sql);
				writer.push(")");

				// Merge the values from the subquery
				writer.append_values(&subquery_values);
			}
			SimpleExpr::Window { func, window } => {
				// Write the function
				self.write_simple_expr(writer, func);
				writer.push_space();
				writer.push_keyword("OVER");
				writer.push_space();
				writer.push("(");
				self.write_window_statement(writer, window);
				writer.push(")");
			}
			SimpleExpr::WindowNamed { func, name } => {
				// Write the function
				self.write_simple_expr(writer, func);
				writer.push_space();
				writer.push_keyword("OVER");
				writer.push_space();
				writer.push_identifier(&name.to_string(), |s| self.escape_iden(s));
			}
			SimpleExpr::Tuple(items) => {
				writer.push("(");
				writer.push_list(items, ", ", |w, item| {
					self.write_simple_expr(w, item);
				});
				writer.push(")");
			}
			SimpleExpr::Case(case) => {
				writer.push_keyword("CASE");
				for (condition, result) in &case.when_clauses {
					writer.push_space();
					writer.push_keyword("WHEN");
					writer.push_space();
					self.write_case_branch_expr(writer, condition, false);
					writer.push_space();
					writer.push_keyword("THEN");
					writer.push_space();
					self.write_case_branch_expr(writer, result, false);
				}
				if let Some(else_result) = &case.else_clause {
					writer.push_space();
					writer.push_keyword("ELSE");
					writer.push_space();
					self.write_case_branch_expr(writer, else_result, false);
				}
				writer.push_space();
				writer.push_keyword("END");
			}
			SimpleExpr::Custom(sql) => {
				super::push_custom_sql_fragment(writer, sql, super::SqlCommentDialect::Postgres);
			}
			SimpleExpr::LikeWithEscape(expr, pattern) => {
				self.write_binary_operand(writer, expr, BinOper::Like, false, false);
				writer.push(" LIKE ");
				self.write_binary_operand(writer, pattern, BinOper::Like, true, false);
				writer.push(" ESCAPE '\\'");
			}
			SimpleExpr::InsensitiveLikeWithEscape(expr, pattern) => {
				writer.push("(");
				self.write_binary_operand(writer, expr, BinOper::ILike, false, false);
				writer.push(" ILIKE ");
				self.write_binary_operand(writer, pattern, BinOper::ILike, true, false);
				writer.push(" ESCAPE '\\')");
			}
			SimpleExpr::CustomWithExpr(template, exprs) => {
				super::write_custom_with_expr(
					writer,
					template,
					exprs,
					super::SqlCommentDialect::Postgres,
					|w, expr| self.write_simple_expr(w, expr),
				);
			}
			SimpleExpr::Asterisk => {
				writer.push("*");
			}
			SimpleExpr::TableColumn(table, col) => {
				writer.push_identifier(&table.to_string(), |s| self.escape_iden(s));
				writer.push(".");
				writer.push_identifier(&col.to_string(), |s| self.escape_iden(s));
			}
			SimpleExpr::AsEnum(name, expr) => {
				let parenthesized = matches!(
					expr.as_ref(),
					SimpleExpr::Binary(..) | SimpleExpr::Unary(..) | SimpleExpr::LikeWithEscape(..)
				);
				self.write_grouped_expr(writer, expr, parenthesized, false);
				writer.push("::");
				writer.push_identifier(&name.to_string(), |s| self.escape_iden(s));
			}
			SimpleExpr::ExprAlias(expr, alias) => {
				self.write_simple_expr(writer, expr);
				writer.push_keyword("AS");
				writer.push_space();
				writer.push_identifier(&alias.to_string(), |s| self.escape_iden(s));
			}
			SimpleExpr::TextCast(expr) => {
				writer.push("CAST(");
				self.write_simple_expr(writer, expr);
				writer.push(" AS TEXT)");
			}
			SimpleExpr::SignedIntegerCast(expr) => {
				writer.push("CAST(");
				self.write_simple_expr(writer, expr);
				writer.push(" AS BIGINT)");
			}
			SimpleExpr::Cast(expr, type_name) => {
				writer.push("CAST(");
				self.write_simple_expr(writer, expr);
				writer.push(" AS ");
				writer.push_identifier(&type_name.to_string(), |s| self.escape_iden(s));
				writer.push(")");
			}
			SimpleExpr::MySqlLastInsertId(_) => {
				panic!("MySQL last insert ID is not supported by PostgreSQL")
			}
			SimpleExpr::EmptyJsonObject => {
				writer.push("'{}'::jsonb");
			}
			SimpleExpr::CurrentUnixTimestamp => {
				writer.push("CAST(EXTRACT(EPOCH FROM CURRENT_TIMESTAMP) AS BIGINT)");
			}
			SimpleExpr::PgExtractEpoch(expression) => {
				writer.push("EXTRACT(EPOCH FROM ");
				self.write_simple_expr(writer, expression);
				writer.push(")");
			}
			SimpleExpr::PgAdvisoryXactLock(lock) => {
				writer.push(lock.function_name());
				writer.push("(");
				writer.push_list(lock.arguments(), ", ", |w, arg| {
					self.write_simple_expr(w, arg);
				});
				writer.push(")");
			}
			SimpleExpr::TemporalTrunc {
				expr,
				kind,
				time_zone,
				output,
			} => self.write_temporal_trunc(writer, expr, *kind, time_zone.as_ref(), *output, false),
			SimpleExpr::JsonExtract {
				expr,
				path,
				read_as,
			} => self.write_json_extract(writer, expr, path, *read_as, false),
			SimpleExpr::JsonExists { expr, path } => {
				self.write_json_exists(writer, expr, path, false);
			}
			SimpleExpr::JsonIsNull { expr, path } => {
				self.write_json_is_null(writer, expr, path, false);
			}
			SimpleExpr::JsonContains { expr, entries } => {
				self.write_json_contains(writer, expr, entries, false);
			}
			SimpleExpr::Regex {
				expr,
				pattern,
				case_insensitive,
			} => {
				self.write_binary_operand(writer, expr, BinOper::Matches, false, false);
				writer.push(if *case_insensitive { " ~* " } else { " ~ " });
				self.write_binary_operand(writer, pattern, BinOper::Matches, true, false);
			}
		}
	}

	/// Binds a JSON path as a `text[]` literal string, cast by the caller.
	///
	/// A text parameter works on every driver, including the `sqlx::Any`
	/// connection behind `Session`, which cannot bind native arrays.
	fn pg_json_path_value(path: &[JsonPathSegment]) -> Value {
		let mut literal = String::from("{");
		for (idx, segment) in path.iter().enumerate() {
			if idx > 0 {
				literal.push(',');
			}
			literal.push('"');
			let element = match segment {
				JsonPathSegment::Key(key) => std::borrow::Cow::Borrowed(key.as_str()),
				JsonPathSegment::Index(index) => std::borrow::Cow::Owned(index.to_string()),
			};
			for ch in element.chars() {
				if matches!(ch, '"' | '\\') {
					literal.push('\\');
				}
				literal.push(ch);
			}
			literal.push('"');
		}
		literal.push('}');
		Value::String(Some(Box::new(literal)))
	}

	/// Writes the JSON operand as `jsonb`, so `json` columns work with the
	/// `jsonb_*` functions and `@>`. On a `jsonb` operand PostgreSQL drops the
	/// cast, so expression and GIN indexes still match.
	fn write_json_target(&self, writer: &mut SqlWriter, expr: &SimpleExpr, unquoted: bool) {
		let needs_parens = !matches!(
			expr,
			SimpleExpr::Column(_) | SimpleExpr::TableColumn(..) | SimpleExpr::Grouped(_)
		);
		self.write_grouped_expr(writer, expr, needs_parens, unquoted);
		writer.push("::jsonb");
	}

	fn write_json_path_traversal(
		&self,
		writer: &mut SqlWriter,
		expr: &SimpleExpr,
		path: &[JsonPathSegment],
		as_text: bool,
		unquoted: bool,
	) {
		self.write_json_target(writer, expr, unquoted);
		writer.push(if as_text { " #>> " } else { " #> " });
		let path_value = Self::pg_json_path_value(path);
		if unquoted {
			self.write_simple_expr_unquoted(writer, &SimpleExpr::Value(path_value));
		} else {
			writer.push_value(path_value, |i| self.placeholder(i));
		}
		writer.push("::text[]");
	}

	fn write_json_container_guards(
		&self,
		writer: &mut SqlWriter,
		expr: &SimpleExpr,
		path: &[JsonPathSegment],
		unquoted: bool,
	) {
		for (idx, segment) in path.iter().enumerate() {
			if idx > 0 {
				writer.push(" AND ");
			}
			writer.push("jsonb_typeof(");
			if idx == 0 {
				self.write_json_target(writer, expr, unquoted);
			} else {
				self.write_json_path_traversal(writer, expr, &path[..idx], false, unquoted);
			}
			writer.push(") = '");
			writer.push(match segment {
				JsonPathSegment::Key(_) => "object",
				JsonPathSegment::Index(_) => "array",
			});
			writer.push("'");
		}
	}

	fn write_json_extract(
		&self,
		writer: &mut SqlWriter,
		expr: &SimpleExpr,
		path: &[JsonPathSegment],
		read_as: JsonReadType,
		unquoted: bool,
	) {
		writer.push("CASE WHEN ");
		if !path.is_empty() {
			self.write_json_container_guards(writer, expr, path, unquoted);
			writer.push(" AND ");
		}
		writer.push("jsonb_typeof(");
		self.write_json_path_traversal(writer, expr, path, false, unquoted);
		match read_as {
			JsonReadType::Text => {
				writer.push(") = 'string' THEN ");
				self.write_json_path_traversal(writer, expr, path, true, unquoted);
			}
			JsonReadType::Float64 => {
				// `jsonb` numbers are arbitrary-precision `numeric`; casting one
				// outside the normal `double precision` range raises an error, so
				// it reads as NULL instead.
				writer.push(") = 'number' AND abs((");
				self.write_json_path_traversal(writer, expr, path, true, unquoted);
				writer.push(")::numeric) <= 1.7976931348623157e308 AND (abs((");
				self.write_json_path_traversal(writer, expr, path, true, unquoted);
				writer.push(")::numeric) = 0 OR abs((");
				self.write_json_path_traversal(writer, expr, path, true, unquoted);
				writer.push(")::numeric) >= 2.2250738585072014e-308) THEN (");
				self.write_json_path_traversal(writer, expr, path, true, unquoted);
				writer.push(")::double precision");
			}
			JsonReadType::Int64 => {
				writer.push(") = 'number' AND (");
				self.write_json_path_traversal(writer, expr, path, true, unquoted);
				writer.push(")::numeric = trunc((");
				self.write_json_path_traversal(writer, expr, path, true, unquoted);
				writer.push(")::numeric) AND (");
				self.write_json_path_traversal(writer, expr, path, true, unquoted);
				writer
					.push(")::numeric BETWEEN -9223372036854775808 AND 9223372036854775807 THEN (");
				self.write_json_path_traversal(writer, expr, path, true, unquoted);
				writer.push(")::numeric::bigint");
			}
			JsonReadType::Bool => {
				writer.push(") = 'boolean' THEN (");
				self.write_json_path_traversal(writer, expr, path, true, unquoted);
				writer.push(")::boolean");
			}
			JsonReadType::Timestamp => {
				writer.push(") = 'string' AND (");
				self.write_json_path_traversal(writer, expr, path, true, unquoted);
				writer.push(") ~ '");
				writer.push(super::RFC3339_TIMESTAMP_REGEX);
				writer.push("' THEN (");
				self.write_json_path_traversal(writer, expr, path, true, unquoted);
				writer.push(")::timestamptz");
			}
		}
		writer.push(" END");
	}

	fn write_json_exists(
		&self,
		writer: &mut SqlWriter,
		expr: &SimpleExpr,
		path: &[JsonPathSegment],
		unquoted: bool,
	) {
		if path.is_empty() {
			writer.push("(");
			self.write_json_target(writer, expr, unquoted);
			writer.push(") IS NOT NULL");
		} else {
			writer.push("CASE WHEN ");
			self.write_json_container_guards(writer, expr, path, unquoted);
			writer.push(" THEN (");
			self.write_json_path_traversal(writer, expr, path, false, unquoted);
			writer.push(") IS NOT NULL ELSE FALSE END");
		}
	}

	fn write_json_is_null(
		&self,
		writer: &mut SqlWriter,
		expr: &SimpleExpr,
		path: &[JsonPathSegment],
		unquoted: bool,
	) {
		if path.is_empty() {
			writer.push("jsonb_typeof(");
			self.write_json_target(writer, expr, unquoted);
			writer.push(") = 'null'");
		} else {
			writer.push("(");
			self.write_json_container_guards(writer, expr, path, unquoted);
			writer.push(" AND jsonb_typeof(");
			self.write_json_path_traversal(writer, expr, path, false, unquoted);
			writer.push(") = 'null')");
		}
	}

	fn write_json_contains(
		&self,
		writer: &mut SqlWriter,
		expr: &SimpleExpr,
		entries: &[(Vec<JsonPathSegment>, crate::expr::JsonContainsValue)],
		unquoted: bool,
	) {
		self.write_json_target(writer, expr, unquoted);
		writer.push(" @> ");
		let doc_value = super::json_contains_document_value(entries);
		if unquoted {
			self.write_simple_expr_unquoted(writer, &SimpleExpr::Value(doc_value));
		} else {
			writer.push_value(doc_value, |i| self.placeholder(i));
		}
		writer.push("::jsonb");
	}

	/// Write a simple expression with values inlined (no placeholders)
	///
	/// This is used for CHECK constraints in DDL statements, which cannot use
	/// parameterized queries. Values are written directly as SQL literals.
	fn write_simple_expr_unquoted(&self, writer: &mut SqlWriter, expr: &SimpleExpr) {
		use crate::types::BinOper;
		use crate::value::Value;

		match expr {
			SimpleExpr::Column(col_ref) => {
				self.write_column_ref(writer, col_ref);
			}
			SimpleExpr::Value(value) => {
				// Write values inline as SQL literals instead of using placeholders
				match value {
					Value::Int(Some(n)) => {
						writer.push(&n.to_string());
					}
					Value::BigInt(Some(n)) => {
						writer.push(&n.to_string());
					}
					Value::TinyInt(Some(n)) => {
						writer.push(&n.to_string());
					}
					Value::SmallInt(Some(n)) => {
						writer.push(&n.to_string());
					}
					Value::Unsigned(Some(n)) => {
						writer.push(&n.to_string());
					}
					Value::SmallUnsigned(Some(n)) => {
						writer.push(&n.to_string());
					}
					Value::TinyUnsigned(Some(n)) => {
						writer.push(&n.to_string());
					}
					Value::BigUnsigned(Some(n)) => {
						writer.push(&n.to_string());
					}
					Value::String(Some(s)) => {
						let escaped = s.as_str().replace('\'', "''");
						writer.push(&format!("'{}'", escaped));
					}
					Value::Bool(Some(b)) => {
						writer.push(if *b { "TRUE" } else { "FALSE" });
					}
					Value::Float(Some(f)) => {
						writer.push(&f.to_string());
					}
					Value::Double(Some(d)) => {
						writer.push(&d.to_string());
					}
					Value::Char(Some(c)) => {
						let escaped = c.to_string().replace('\'', "''");
						writer.push(&format!("'{}'", escaped));
					}
					Value::Bytes(Some(_)) | Value::Array(_, Some(_)) => {
						writer.push(&Self::value_to_sql_literal(value));
					}
					#[cfg(feature = "with-chrono")]
					Value::ChronoDate(Some(d)) => {
						writer.push(&format!("'{}'", d));
					}
					#[cfg(feature = "with-chrono")]
					Value::ChronoTime(Some(t)) => {
						writer.push(&format!("'{}'", t));
					}
					#[cfg(feature = "with-chrono")]
					Value::ChronoDateTime(Some(dt)) => {
						writer.push(&format!("'{}'", dt));
					}
					#[cfg(feature = "with-chrono")]
					Value::ChronoDateTimeUtc(Some(dt)) => {
						writer.push(&format!("'{}'", dt));
					}
					#[cfg(feature = "with-chrono")]
					Value::ChronoDateTimeLocal(Some(dt)) => {
						writer.push(&format!("'{}'", dt));
					}
					#[cfg(feature = "with-chrono")]
					Value::ChronoDateTimeWithTimeZone(Some(dt)) => {
						writer.push(&format!("'{}'", dt));
					}
					#[cfg(feature = "with-uuid")]
					Value::Uuid(Some(u)) => {
						writer.push(&format!("'{}'", u));
					}
					#[cfg(feature = "with-json")]
					Value::Json(Some(j)) => {
						let escaped = j.to_string().replace('\'', "''");
						writer.push(&format!("'{}'", escaped));
					}
					#[cfg(feature = "with-rust_decimal")]
					Value::Decimal(Some(d)) => {
						writer.push(&d.to_string());
					}
					#[cfg(feature = "with-bigdecimal")]
					Value::BigDecimal(Some(d)) => {
						writer.push(&d.to_string());
					}
					// None values and arrays render as NULL
					_ => {
						writer.push("NULL");
					}
				}
			}
			SimpleExpr::Grouped(expr) => {
				writer.push("(");
				self.write_simple_expr_unquoted(writer, expr);
				writer.push(")");
			}
			SimpleExpr::LikeWithEscape(expr, pattern) => {
				self.write_binary_operand(writer, expr, BinOper::Like, false, true);
				writer.push(" LIKE ");
				self.write_binary_operand(writer, pattern, BinOper::Like, true, true);
				writer.push(" ESCAPE '\\'");
			}
			SimpleExpr::InsensitiveLikeWithEscape(expr, pattern) => {
				writer.push("(");
				self.write_binary_operand(writer, expr, BinOper::ILike, false, true);
				writer.push(" ILIKE ");
				self.write_binary_operand(writer, pattern, BinOper::ILike, true, true);
				writer.push(" ESCAPE '\\')");
			}
			SimpleExpr::Binary(left, op, right) => match (op, right.as_ref()) {
				(BinOper::Between | BinOper::NotBetween, SimpleExpr::Tuple(items))
					if items.len() == 2 =>
				{
					self.write_binary_operand(writer, left, *op, false, true);
					writer.push_space();
					writer.push(op.as_str());
					writer.push_space();
					self.write_binary_operand(writer, &items[0], *op, true, true);
					writer.push(" AND ");
					self.write_binary_operand(writer, &items[1], *op, true, true);
				}
				(BinOper::In | BinOper::NotIn, SimpleExpr::Tuple(items)) => {
					self.write_binary_operand(writer, left, *op, false, true);
					writer.push_space();
					writer.push(op.as_str());
					writer.push(" (");
					writer.push_list(items, ", ", |w, item| {
						self.write_simple_expr_unquoted(w, item);
					});
					writer.push(")");
				}
				_ => {
					self.write_binary_operand(writer, left, *op, false, true);
					writer.push_space();
					writer.push(op.as_str());
					writer.push_space();
					self.write_binary_operand(writer, right, *op, true, true);
				}
			},
			SimpleExpr::Unary(op, expr) => {
				writer.push(op.as_str());
				writer.push_space();
				let parenthesized = matches!(
					expr.as_ref(),
					SimpleExpr::Binary(_, BinOper::And | BinOper::Or, _)
						| SimpleExpr::JsonExists { .. }
						| SimpleExpr::JsonIsNull { .. }
						| SimpleExpr::JsonContains { .. }
						| SimpleExpr::Regex { .. }
						| SimpleExpr::Custom(_)
						| SimpleExpr::CustomWithExpr(..)
				);
				self.write_grouped_expr(writer, expr, parenthesized, true);
			}
			SimpleExpr::FunctionCall(func_name, args) => {
				writer.push(&super::safe_function_name(func_name, '"'));
				writer.push("(");
				writer.push_list(args, ", ", |w, arg| {
					self.write_simple_expr_unquoted(w, arg);
				});
				writer.push(")");
			}
			SimpleExpr::Constant(val) => {
				writer.push(val.as_str());
			}
			SimpleExpr::Tuple(items) => {
				writer.push("(");
				writer.push_list(items, ", ", |w, item| {
					self.write_simple_expr_unquoted(w, item);
				});
				writer.push(")");
			}
			SimpleExpr::Case(case) => {
				writer.push_keyword("CASE");
				for (condition, result) in &case.when_clauses {
					writer.push_space();
					writer.push_keyword("WHEN");
					writer.push_space();
					self.write_case_branch_expr(writer, condition, true);
					writer.push_space();
					writer.push_keyword("THEN");
					writer.push_space();
					self.write_case_branch_expr(writer, result, true);
				}
				if let Some(else_result) = &case.else_clause {
					writer.push_space();
					writer.push_keyword("ELSE");
					writer.push_space();
					self.write_case_branch_expr(writer, else_result, true);
				}
				writer.push_space();
				writer.push_keyword("END");
			}
			// Subqueries are not supported in CHECK constraints
			SimpleExpr::SubQuery(_, _) => {
				writer.push("(TRUE)");
			}
			// Window expressions are not supported in CHECK constraints
			SimpleExpr::Window { .. } | SimpleExpr::WindowNamed { .. } => {
				writer.push("(TRUE)");
			}
			SimpleExpr::Custom(sql) => {
				super::push_custom_sql_fragment(writer, sql, super::SqlCommentDialect::Postgres);
			}
			SimpleExpr::CustomWithExpr(template, exprs) => {
				super::write_custom_with_expr(
					writer,
					template,
					exprs,
					super::SqlCommentDialect::Postgres,
					|w, expr| self.write_simple_expr_unquoted(w, expr),
				);
			}
			SimpleExpr::Asterisk => {
				writer.push("*");
			}
			SimpleExpr::TableColumn(table, col) => {
				writer.push_identifier(&table.to_string(), |s| self.escape_iden(s));
				writer.push(".");
				writer.push_identifier(&col.to_string(), |s| self.escape_iden(s));
			}
			SimpleExpr::AsEnum(name, expr) => {
				let parenthesized = matches!(
					expr.as_ref(),
					SimpleExpr::Binary(..) | SimpleExpr::Unary(..) | SimpleExpr::LikeWithEscape(..)
				);
				self.write_grouped_expr(writer, expr, parenthesized, true);
				writer.push("::");
				writer.push_identifier(&name.to_string(), |s| self.escape_iden(s));
			}
			SimpleExpr::ExprAlias(expr, alias) => {
				self.write_simple_expr_unquoted(writer, expr);
				writer.push_keyword("AS");
				writer.push_space();
				writer.push_identifier(&alias.to_string(), |s| self.escape_iden(s));
			}
			SimpleExpr::TextCast(expr) => {
				writer.push("CAST(");
				self.write_simple_expr_unquoted(writer, expr);
				writer.push(" AS TEXT)");
			}
			SimpleExpr::SignedIntegerCast(expr) => {
				writer.push("CAST(");
				self.write_simple_expr_unquoted(writer, expr);
				writer.push(" AS BIGINT)");
			}
			SimpleExpr::Cast(expr, type_name) => {
				writer.push("CAST(");
				self.write_simple_expr_unquoted(writer, expr);
				writer.push(" AS ");
				writer.push_identifier(&type_name.to_string(), |s| self.escape_iden(s));
				writer.push(")");
			}
			SimpleExpr::MySqlLastInsertId(_) => {
				panic!("MySQL last insert ID is not supported by PostgreSQL")
			}
			SimpleExpr::EmptyJsonObject => {
				writer.push("'{}'::jsonb");
			}
			SimpleExpr::CurrentUnixTimestamp => {
				writer.push("CAST(EXTRACT(EPOCH FROM CURRENT_TIMESTAMP) AS BIGINT)");
			}
			SimpleExpr::PgExtractEpoch(expression) => {
				writer.push("EXTRACT(EPOCH FROM ");
				self.write_simple_expr_unquoted(writer, expression);
				writer.push(")");
			}
			SimpleExpr::PgAdvisoryXactLock(lock) => {
				writer.push(lock.function_name());
				writer.push("(");
				writer.push_list(lock.arguments(), ", ", |w, arg| {
					self.write_simple_expr_unquoted(w, arg);
				});
				writer.push(")");
			}
			SimpleExpr::TemporalTrunc {
				expr,
				kind,
				time_zone,
				output,
			} => self.write_temporal_trunc(writer, expr, *kind, time_zone.as_ref(), *output, true),
			SimpleExpr::JsonExtract {
				expr,
				path,
				read_as,
			} => self.write_json_extract(writer, expr, path, *read_as, true),
			SimpleExpr::JsonExists { expr, path } => {
				self.write_json_exists(writer, expr, path, true);
			}
			SimpleExpr::JsonIsNull { expr, path } => {
				self.write_json_is_null(writer, expr, path, true);
			}
			SimpleExpr::JsonContains { expr, entries } => {
				self.write_json_contains(writer, expr, entries, true);
			}
			SimpleExpr::Regex {
				expr,
				pattern,
				case_insensitive,
			} => {
				self.write_binary_operand(writer, expr, BinOper::Matches, false, true);
				writer.push(if *case_insensitive { " ~* " } else { " ~ " });
				self.write_binary_operand(writer, pattern, BinOper::Matches, true, true);
			}
		}
	}

	/// Write a condition
	fn write_condition(
		&self,
		writer: &mut SqlWriter,
		condition: &Condition,
		parent: Option<BinOper>,
	) {
		let resolved = condition.resolve();
		self.write_resolved_condition(writer, &resolved, parent);
	}

	/// Write a pre-resolved condition in a single pass.
	fn write_resolved_condition(
		&self,
		writer: &mut SqlWriter,
		condition: &crate::expr::ResolvedCondition<'_>,
		parent: Option<BinOper>,
	) {
		use crate::expr::{ConditionType, ResolvedCondition};

		match condition {
			// A chain without effective sub-conditions is a constant truth value.
			ResolvedCondition::Constant(value) => {
				let keyword = if *value {
					Keyword::True
				} else {
					Keyword::False
				};
				writer.push(keyword.as_str());
			}
			ResolvedCondition::Chain {
				condition_type,
				negate,
				conditions,
			} => {
				if *negate {
					writer.push("NOT ");
				}

				if let [only] = conditions.as_slice() {
					if *negate {
						writer.push("(");
						self.write_resolved_condition_expr(writer, only, Some(BinOper::Or));
						writer.push(")");
					} else {
						// A one-child condition contributes no logical operator of its own.
						self.write_resolved_condition_expr(writer, only, parent);
					}
					return;
				}

				writer.push("(");
				let (separator, parent) = match condition_type {
					ConditionType::All => (" AND ", BinOper::And),
					ConditionType::Any => (" OR ", BinOper::Or),
				};
				writer.push_list(conditions.iter(), separator, |w, cond_expr| {
					self.write_resolved_condition_expr(w, cond_expr, Some(parent));
				});
				writer.push(")");
			}
		}
	}

	/// Write a WHERE or HAVING clause, omitting it when no condition affects
	/// the result.
	fn write_condition_clause(
		&self,
		writer: &mut SqlWriter,
		keyword: &str,
		holder: &ConditionHolder,
	) {
		let conditions = holder.resolve();
		if conditions.is_empty() {
			return;
		}
		writer.push_keyword(keyword);
		writer.push_space();
		// The clause joins its conditions with AND.
		let parent = (conditions.len() > 1).then_some(BinOper::And);
		writer.push_list(conditions.iter(), " AND ", |w, cond_expr| {
			self.write_resolved_condition_expr(w, cond_expr, parent);
		});
	}

	/// Write a pre-resolved condition expression.
	fn write_resolved_condition_expr(
		&self,
		writer: &mut SqlWriter,
		cond_expr: &crate::expr::ResolvedConditionExpr<'_>,
		parent: Option<BinOper>,
	) {
		use crate::expr::ResolvedConditionExpr;

		match cond_expr {
			ResolvedConditionExpr::Condition(cond) => {
				self.write_resolved_condition(writer, cond, parent);
			}
			ResolvedConditionExpr::SimpleExpr(expr) => {
				if let Some(parent) = parent {
					self.write_binary_operand(writer, expr, parent, false, false);
				} else {
					self.write_simple_expr(writer, expr);
				}
			}
		}
	}

	/// Write a JOIN expression
	fn write_join_expr(&self, writer: &mut SqlWriter, join: &crate::types::JoinExpr) {
		use crate::types::JoinOn;

		// JOIN type
		writer.push_keyword(join.join.as_str());
		writer.push_space();

		// Table
		self.write_table_ref(writer, &join.table);

		// ON or USING clause
		if let Some(on) = &join.on {
			match on {
				JoinOn::Columns(pair) => {
					writer.push_keyword("ON");
					writer.push_space();
					self.write_column_spec(writer, &pair.left);
					writer.push(" = ");
					self.write_column_spec(writer, &pair.right);
				}
				JoinOn::Condition(cond) => {
					writer.push_keyword("ON");
					writer.push_space();
					self.write_condition(writer, cond, None);
				}
				JoinOn::Using(cols) => {
					writer.push_keyword("USING");
					writer.push_space();
					writer.push("(");
					writer.push_list(cols, ", ", |w, col| {
						w.push_identifier(&col.to_string(), |s| self.escape_iden(s));
					});
					writer.push(")");
				}
			}
		}
	}

	/// Write a column specification (for JOIN ON conditions)
	fn write_column_spec(&self, writer: &mut SqlWriter, spec: &crate::types::ColumnSpec) {
		match spec {
			crate::types::ColumnSpec::Column(iden) => {
				writer.push_identifier(&iden.to_string(), |s| self.escape_iden(s));
			}
			crate::types::ColumnSpec::TableColumn(table, col) => {
				writer.push_identifier(&table.to_string(), |s| self.escape_iden(s));
				writer.push(".");
				writer.push_identifier(&col.to_string(), |s| self.escape_iden(s));
			}
		}
	}

	/// Write a window statement (PARTITION BY, ORDER BY, frame clause)
	fn write_window_statement(
		&self,
		writer: &mut SqlWriter,
		window: &crate::types::WindowStatement,
	) {
		// PARTITION BY clause
		if !window.partition_by.is_empty() {
			writer.push_keyword("PARTITION BY");
			writer.push_space();
			writer.push_list(&window.partition_by, ", ", |w, expr| {
				self.write_simple_expr(w, expr);
			});
			writer.push_space();
		}

		// ORDER BY clause
		if !window.order_by.is_empty() {
			writer.push_keyword("ORDER BY");
			writer.push_space();
			writer.push_list(&window.order_by, ", ", |w, order_expr| {
				use crate::types::OrderExprKind;
				match &order_expr.expr {
					OrderExprKind::Column(iden) => {
						w.push_identifier(&iden.to_string(), |s| self.escape_iden(s));
					}
					OrderExprKind::TableColumn(table, col) => {
						w.push_identifier(&table.to_string(), |s| self.escape_iden(s));
						w.push(".");
						w.push_identifier(&col.to_string(), |s| self.escape_iden(s));
					}
					OrderExprKind::Expr(expr) => {
						self.write_simple_expr(w, expr);
					}
				}
				match order_expr.order {
					crate::types::Order::Asc => {
						w.push_keyword("ASC");
					}
					crate::types::Order::Desc => {
						w.push_keyword("DESC");
					}
				}
				if let Some(nulls) = order_expr.nulls {
					w.push_space();
					w.push(nulls.as_str());
				}
			});
			writer.push_space();
		}

		// Frame clause
		if let Some(frame) = &window.frame {
			self.write_frame_clause(writer, frame);
		}
	}

	/// Write a frame clause (ROWS/RANGE/GROUPS BETWEEN ... AND ...)
	fn write_frame_clause(&self, writer: &mut SqlWriter, frame: &crate::types::FrameClause) {
		use crate::types::FrameType;

		// Frame type (ROWS, RANGE, GROUPS)
		match frame.frame_type {
			FrameType::Rows => writer.push_keyword("ROWS"),
			FrameType::Range => writer.push_keyword("RANGE"),
			FrameType::Groups => writer.push_keyword("GROUPS"),
		}
		writer.push_space();

		// Frame specification
		if let Some(end) = &frame.end {
			writer.push_keyword("BETWEEN");
			writer.push_space();
			self.write_frame_boundary(writer, &frame.start);
			writer.push_keyword("AND");
			writer.push_space();
			self.write_frame_boundary(writer, end);
		} else {
			self.write_frame_boundary(writer, &frame.start);
		}
	}

	/// Write a frame boundary (UNBOUNDED PRECEDING, CURRENT ROW, etc.)
	fn write_frame_boundary(&self, writer: &mut SqlWriter, frame: &crate::types::Frame) {
		use crate::types::Frame;
		match frame {
			Frame::UnboundedPreceding => writer.push("UNBOUNDED PRECEDING"),
			Frame::Preceding(n) => {
				writer.push(&n.to_string());
				writer.push(" PRECEDING");
			}
			Frame::CurrentRow => writer.push("CURRENT ROW"),
			Frame::Following(n) => {
				writer.push(&n.to_string());
				writer.push(" FOLLOWING");
			}
			Frame::UnboundedFollowing => writer.push("UNBOUNDED FOLLOWING"),
		}
	}
}

impl PostgresQueryBuilder {
	pub(crate) fn build_select_with_writer(
		&self,
		stmt: &SelectStatement,
		mut writer: SqlWriter,
	) -> (String, Values) {
		// WITH clause (Common Table Expressions)
		if !stmt.ctes.is_empty() {
			// Check if any CTE is recursive
			let has_recursive = stmt.ctes.iter().any(|cte| cte.recursive);

			// Write WITH [RECURSIVE]
			writer.push_keyword("WITH");
			writer.push_space();
			if has_recursive {
				writer.push_keyword("RECURSIVE");
				writer.push_space();
			}

			// Write each CTE
			writer.push_list(&stmt.ctes, ", ", |w, cte| {
				// CTE name
				w.push_identifier(&cte.name.to_string(), |s| self.escape_iden(s));
				w.push_space();
				w.push_keyword("AS");
				w.push_space();
				w.push("(");

				// Recursively build the CTE query
				let sub_writer = w.for_subquery();
				let initial_scanner = sub_writer.custom_scanner_snapshot();
				let (cte_sql, cte_values) = self.build_select_with_writer(&cte.query, sub_writer);

				// Adjust placeholders using the full PostgreSQL lexical scanner
				let offset = w.param_index() - 1;
				let adjusted_sql = Self::adjust_placeholder_offsets_with_scanner(
					&cte_sql,
					cte_values.len(),
					offset,
					initial_scanner,
				);

				w.push(&adjusted_sql);
				w.push(")");

				// Merge the values from the CTE query
				w.append_values(&cte_values);
			});

			writer.push_space();
		}

		// SELECT clause
		writer.push("SELECT");
		writer.push_space();

		// DISTINCT clause
		if let Some(distinct) = &stmt.distinct {
			use crate::query::SelectDistinct;
			match distinct {
				SelectDistinct::All => {
					// SELECT ALL - explicit but not required in PostgreSQL
				}
				SelectDistinct::Distinct => {
					writer.push_keyword("DISTINCT");
					writer.push_space();
				}
				SelectDistinct::DistinctRow => {
					panic!("PostgreSQL does not support DISTINCT ROW. Use DISTINCT instead.");
				}
				SelectDistinct::DistinctOn(cols) => {
					writer.push_keyword("DISTINCT ON");
					writer.push_space();
					writer.push("(");
					writer.push_list(cols, ", ", |w, col_ref| {
						self.write_column_ref(w, col_ref);
					});
					writer.push(")");
					writer.push_space();
				}
			}
		}

		if stmt.selects.is_empty() {
			writer.push("*");
		} else {
			writer.push_list(&stmt.selects, ", ", |w, select_expr| {
				self.write_simple_expr(w, &select_expr.expr);
				if let Some(alias) = &select_expr.alias {
					w.push_keyword("AS");
					w.push_space();
					w.push_identifier(&alias.to_string(), |s| self.escape_iden(s));
				}
			});
		}

		// FROM clause
		if !stmt.from.is_empty() {
			writer.push_keyword("FROM");
			writer.push_space();
			writer.push_list(&stmt.from, ", ", |w, table_ref| {
				self.write_table_ref(w, table_ref);
			});
		}

		// JOIN clauses
		for join in &stmt.join {
			writer.push_space();
			self.write_join_expr(&mut writer, join);
		}

		// WHERE clause
		self.write_condition_clause(&mut writer, "WHERE", &stmt.r#where);

		// GROUP BY clause
		if !stmt.groups.is_empty() {
			writer.push_keyword("GROUP BY");
			writer.push_space();
			writer.push_list(&stmt.groups, ", ", |w, expr| {
				self.write_simple_expr(w, expr);
			});
		}

		// HAVING clause
		self.write_condition_clause(&mut writer, "HAVING", &stmt.having);

		// ORDER BY clause
		if !stmt.orders.is_empty() {
			writer.push_keyword("ORDER BY");
			writer.push_space();
			writer.push_list(&stmt.orders, ", ", |w, order_expr| {
				use crate::types::OrderExprKind;
				match &order_expr.expr {
					OrderExprKind::Column(iden) => {
						w.push_identifier(&iden.to_string(), |s| self.escape_iden(s));
					}
					OrderExprKind::TableColumn(table, col) => {
						w.push_identifier(&table.to_string(), |s| self.escape_iden(s));
						w.push(".");
						w.push_identifier(&col.to_string(), |s| self.escape_iden(s));
					}
					OrderExprKind::Expr(expr) => {
						self.write_simple_expr(w, expr);
					}
				}
				match order_expr.order {
					crate::types::Order::Asc => {
						w.push_keyword("ASC");
					}
					crate::types::Order::Desc => {
						w.push_keyword("DESC");
					}
				}
				if let Some(nulls) = order_expr.nulls {
					w.push_space();
					w.push(nulls.as_str());
				}
			});
		}

		// WINDOW clause
		if !stmt.windows.is_empty() {
			writer.push_keyword("WINDOW");
			writer.push_space();
			writer.push_list(&stmt.windows, ", ", |w, (name, window)| {
				w.push_identifier(&name.to_string(), |s| self.escape_iden(s));
				w.push_space();
				w.push_keyword("AS");
				w.push_space();
				w.push("(");
				self.write_window_statement(w, window);
				w.push(")");
			});
		}

		// LIMIT clause
		if let Some(limit) = &stmt.limit {
			writer.push_keyword("LIMIT");
			writer.push_space();
			writer.push_value(limit.clone(), |i| self.placeholder(i));
		} else if let Some(limit) = stmt.literal_limit {
			writer.push_keyword("LIMIT");
			writer.push_space();
			writer.push(&limit.to_string());
		}

		// OFFSET clause
		if let Some(offset) = &stmt.offset {
			writer.push_keyword("OFFSET");
			writer.push_space();
			writer.push_value(offset.clone(), |i| self.placeholder(i));
		}

		// UNION/INTERSECT/EXCEPT clauses
		for (union_type, union_stmt) in &stmt.unions {
			writer.push_space();
			use crate::query::UnionType;
			match union_type {
				UnionType::Distinct => {
					writer.push_keyword("UNION");
				}
				UnionType::All => {
					writer.push_keyword("UNION ALL");
				}
				UnionType::Intersect => {
					writer.push_keyword("INTERSECT");
				}
				UnionType::Except => {
					writer.push_keyword("EXCEPT");
				}
			}
			writer.push_space();

			// Recursively build the union query
			let sub_writer = writer.for_subquery();
			let initial_scanner = sub_writer.custom_scanner_snapshot();
			let (union_sql, union_values) = self.build_select_with_writer(union_stmt, sub_writer);

			// Adjust placeholders using the full PostgreSQL lexical scanner
			let offset = writer.param_index() - 1;
			let union_sql = Self::adjust_placeholder_offsets_with_scanner(
				&union_sql,
				union_values.len(),
				offset,
				initial_scanner,
			);

			// Append the union SQL (wrapped in parentheses if it has unions itself)
			if !union_stmt.unions.is_empty() {
				writer.push("(");
				writer.push(&union_sql);
				writer.push(")");
			} else {
				writer.push(&union_sql);
			}

			// Merge the values from the union query
			writer.append_values(&union_values);
		}

		if let Some(lock) = &stmt.lock {
			use crate::query::{LockBehavior, LockType};

			writer.push_keyword(match lock.r#type {
				LockType::Update => "FOR UPDATE",
				LockType::NoKeyUpdate => "FOR NO KEY UPDATE",
				LockType::Share => "FOR SHARE",
				LockType::KeyShare => "FOR KEY SHARE",
			});
			if !lock.tables.is_empty() {
				writer.push_keyword("OF");
				writer.push_space();
				writer.push_list(&lock.tables, ", ", |w, table| {
					self.write_lock_table_target(w, table);
				});
			}
			if let Some(behavior) = lock.behavior {
				writer.push_keyword(match behavior {
					LockBehavior::Nowait => "NOWAIT",
					LockBehavior::SkipLocked => "SKIP LOCKED",
				});
			}
		}

		writer.finish()
	}

	pub(crate) fn build_insert_with_writer(
		&self,
		stmt: &InsertStatement,
		mut writer: SqlWriter,
	) -> (String, Values) {
		use crate::query::insert::InsertSource;
		assert!(
			stmt.modifier == crate::query::insert::InsertModifier::None,
			"backend-specific INSERT modifier is unsupported by this backend"
		);

		// INSERT INTO clause
		writer.push("INSERT INTO");
		writer.push_space();

		if let Some(table) = &stmt.table {
			self.write_table_ref(&mut writer, table);
		} else {
			// No table specified - this should not happen in valid SQL
			writer.push("(NO_TABLE)");
		}

		// Column list
		if !stmt.columns.is_empty() {
			writer.push_space();
			writer.push("(");
			writer.push_list(&stmt.columns, ", ", |w, col| {
				w.push_identifier(&col.to_string(), |s| self.escape_iden(s));
			});
			writer.push(")");
		}

		if stmt.overriding_system_value {
			writer.push_keyword("OVERRIDING SYSTEM VALUE");
		}

		// VALUES clause or SELECT subquery
		match &stmt.source {
			InsertSource::Values(_) if stmt.default_values => {
				writer.push_keyword("DEFAULT VALUES");
			}
			InsertSource::Values(values) => {
				if let Some(rows) = &stmt.expression_values {
					writer.push_keyword("VALUES");
					writer.push_space();
					writer.push_list(rows, ", ", |w, row| {
						w.push("(");
						w.push_list(row, ", ", |w2, expression| {
							self.write_simple_expr(w2, expression);
						});
						w.push(")");
					});
				} else if !values.is_empty() {
					writer.push_keyword("VALUES");
					writer.push_space();

					writer.push_list(values, ", ", |w, row| {
						w.push("(");
						w.push_list(row, ", ", |w2, value| {
							w2.push_value(value.clone(), |i| self.placeholder(i));
						});
						w.push(")");
					});
				}
			}
			InsertSource::Subquery(select) => {
				writer.push_space();
				let (select_sql, select_values) =
					self.build_select_with_writer(select, writer.for_subquery());
				writer.push(&select_sql);
				writer.append_values(&select_values);
			}
		}

		// ON CONFLICT clause
		if let Some(on_conflict) = &stmt.on_conflict {
			use crate::query::{OnConflictAction, OnConflictTarget};
			let has_target = on_conflict.constraint.is_some()
				|| !matches!(&on_conflict.target, OnConflictTarget::Columns(cols) if cols.is_empty());
			assert!(
				has_target || matches!(on_conflict.action, OnConflictAction::DoNothing),
				"PostgreSQL ON CONFLICT DO UPDATE requires a conflict target"
			);
			writer.push_keyword("ON CONFLICT");

			// Named constraints and column targets are mutually exclusive.
			if let Some(constraint) = &on_conflict.constraint {
				writer.push_keyword("ON CONSTRAINT");
				writer.push_space();
				writer.push_identifier(&constraint.to_string(), |s| self.escape_iden(s));
			} else if has_target {
				writer.push_space();
				writer.push("(");
				match &on_conflict.target {
					OnConflictTarget::Column(col) => {
						writer.push_identifier(&col.to_string(), |s| self.escape_iden(s));
					}
					OnConflictTarget::Columns(cols) => {
						writer.push_list(cols, ", ", |w, col| {
							w.push_identifier(&col.to_string(), |s| self.escape_iden(s));
						});
					}
				}
				writer.push(")");
			}

			// Action
			match &on_conflict.action {
				OnConflictAction::DoNothing => {
					writer.push_keyword("DO NOTHING");
				}
				OnConflictAction::DoUpdate(cols) => {
					writer.push_keyword("DO UPDATE SET");
					writer.push_space();
					writer.push_list(cols, ", ", |w, col| {
						let col_str = col.to_string();
						w.push_identifier(&col_str, |s| self.escape_iden(s));
						w.push(" = EXCLUDED.");
						w.push_identifier(&col_str, |s| self.escape_iden(s));
					});
				}
			}
		}

		if let Some(conflict) = &stmt.on_conflict
			&& let Some(condition) = &conflict.action_condition
		{
			assert!(
				matches!(conflict.action, crate::query::OnConflictAction::DoUpdate(_)),
				"DO NOTHING cannot have an action condition"
			);
			writer.push_keyword("WHERE");
			writer.push_space();
			self.write_simple_expr(&mut writer, condition);
		}

		// RETURNING clause (PostgreSQL specific)
		if let Some(expressions) = &stmt.returning_exprs {
			writer.push_keyword("RETURNING");
			writer.push_space();
			writer.push_list(expressions, ", ", |w, expression| {
				self.write_simple_expr(w, expression);
			});
		} else if let Some(returning) = &stmt.returning {
			writer.push_keyword("RETURNING");
			writer.push_space();

			use crate::query::ReturningClause;
			match returning {
				ReturningClause::All => {
					writer.push("*");
				}
				ReturningClause::Columns(cols) => {
					writer.push_list(cols, ", ", |w, col| {
						self.write_column_ref(w, col);
					});
				}
			}
		}

		writer.finish()
	}

	pub(crate) fn build_update_with_writer(
		&self,
		stmt: &UpdateStatement,
		mut writer: SqlWriter,
	) -> (String, Values) {
		// UPDATE clause
		writer.push("UPDATE");
		writer.push_space();

		if let Some(table) = &stmt.table {
			self.write_table_ref(&mut writer, table);
		} else {
			writer.push("(NO_TABLE)");
		}

		// SET clause
		if !stmt.values.is_empty() {
			writer.push_keyword("SET");
			writer.push_space();

			writer.push_list(&stmt.values, ", ", |w, (col, value)| {
				w.push_identifier(&col.to_string(), |s| self.escape_iden(s));
				w.push(" = ");
				self.write_simple_expr(w, value);
			});
		}

		// WHERE clause
		self.write_condition_clause(&mut writer, "WHERE", &stmt.r#where);

		// RETURNING clause (PostgreSQL specific)
		if let Some(expressions) = &stmt.returning_exprs {
			writer.push_keyword("RETURNING");
			writer.push_space();
			writer.push_list(expressions, ", ", |w, expression| {
				self.write_simple_expr(w, expression);
			});
		} else if let Some(returning) = &stmt.returning {
			writer.push_keyword("RETURNING");
			writer.push_space();

			use crate::query::ReturningClause;
			match returning {
				ReturningClause::All => {
					writer.push("*");
				}
				ReturningClause::Columns(cols) => {
					writer.push_list(cols, ", ", |w, col| {
						self.write_column_ref(w, col);
					});
				}
			}
		}

		writer.finish()
	}

	pub(crate) fn build_delete_with_writer(
		&self,
		stmt: &DeleteStatement,
		mut writer: SqlWriter,
	) -> (String, Values) {
		// DELETE FROM clause
		writer.push("DELETE FROM");
		writer.push_space();

		if let Some(table) = &stmt.table {
			self.write_table_ref(&mut writer, table);
		} else {
			writer.push("(NO_TABLE)");
		}

		// WHERE clause
		self.write_condition_clause(&mut writer, "WHERE", &stmt.r#where);

		// RETURNING clause (PostgreSQL specific)
		if let Some(expressions) = &stmt.returning_exprs {
			writer.push_keyword("RETURNING");
			writer.push_space();
			writer.push_list(expressions, ", ", |w, expression| {
				self.write_simple_expr(w, expression);
			});
		} else if let Some(returning) = &stmt.returning {
			writer.push_keyword("RETURNING");
			writer.push_space();

			use crate::query::ReturningClause;
			match returning {
				ReturningClause::All => {
					writer.push("*");
				}
				ReturningClause::Columns(cols) => {
					writer.push_list(cols, ", ", |w, col| {
						self.write_column_ref(w, col);
					});
				}
			}
		}

		writer.finish()
	}

	pub(crate) fn build_create_table_with_writer(
		&self,
		stmt: &CreateTableStatement,
		mut writer: SqlWriter,
	) -> (String, Values) {
		self.validate_generated_column_dependencies(&stmt.columns);

		writer.push("CREATE TABLE");
		writer.push_space();

		if stmt.if_not_exists {
			writer.push_keyword("IF NOT EXISTS");
			writer.push_space();
		}

		if let Some(table) = &stmt.table {
			self.write_table_ref(&mut writer, table);
		}

		writer.push_space();
		writer.push("(");

		// Columns
		let mut first = true;
		for column in &stmt.columns {
			if !first {
				writer.push(", ");
			}
			first = false;

			self.write_column_definition(&mut writer, column);
		}

		// Table constraints
		for constraint in &stmt.constraints {
			writer.push(", ");
			self.write_table_constraint(&mut writer, constraint);
		}

		writer.push(")");

		writer.finish()
	}

	pub(crate) fn build_alter_table_with_writer(
		&self,
		stmt: &AlterTableStatement,
		writer: SqlWriter,
	) -> (String, Values) {
		self.build_alter_table_with_mode(stmt, writer, false)
	}

	pub(crate) fn build_alter_table_with_mode(
		&self,
		stmt: &AlterTableStatement,
		mut writer: SqlWriter,
		separate_statements: bool,
	) -> (String, Values) {
		// ALTER TABLE table_name
		writer.push("ALTER TABLE");
		writer.push_space();
		if let Some(table) = &stmt.table {
			self.write_table_ref(&mut writer, table);
		}

		// Process operations
		let mut first = true;
		for operation in &stmt.operations {
			if !first {
				if separate_statements {
					writer.push("; ALTER TABLE ");
					if let Some(table) = &stmt.table {
						self.write_table_ref(&mut writer, table);
					}
				} else {
					writer.push(",");
				}
			}
			first = false;
			writer.push_space();

			match operation {
				AlterTableOperation::AddColumn(column_def) => {
					writer.push("ADD COLUMN");
					writer.push_space();
					writer.push_identifier(&column_def.name.to_string(), |s| self.escape_iden(s));
					writer.push_space();
					if let Some(col_type) = &column_def.column_type {
						writer.push(&self.column_type_to_sql(col_type));
					}
					if let Some(identity) = &column_def.identity {
						self.write_identity(&mut writer, identity);
					}
					if let Some(generated) = &column_def.generated {
						self.write_generated_column(&mut writer, generated);
					}
					if column_def.not_null == Some(true) {
						writer.push(" NOT NULL");
					}
					if column_def.unique {
						writer.push(" UNIQUE");
					}
					if let Some(default) = &column_def.default {
						writer.push(" DEFAULT ");
						self.write_simple_expr(&mut writer, default);
					}
					if let Some(check) = &column_def.check {
						writer.push(" CHECK (");
						self.write_simple_expr_unquoted(&mut writer, check);
						writer.push(")");
					}
				}
				AlterTableOperation::DropColumn { name, if_exists } => {
					writer.push("DROP COLUMN");
					writer.push_space();
					if *if_exists {
						writer.push("IF EXISTS");
						writer.push_space();
					}
					writer.push_identifier(&name.to_string(), |s| self.escape_iden(s));
				}
				AlterTableOperation::RenameColumn { old, new } => {
					writer.push("RENAME COLUMN");
					writer.push_space();
					writer.push_identifier(&old.to_string(), |s| self.escape_iden(s));
					writer.push_space();
					writer.push("TO");
					writer.push_space();
					writer.push_identifier(&new.to_string(), |s| self.escape_iden(s));
				}
				AlterTableOperation::ModifyColumn(column_def) => {
					let mut first_change = true;
					let mut start_change = |writer: &mut SqlWriter| {
						if !first_change {
							if separate_statements {
								writer.push("; ALTER TABLE ");
								if let Some(table) = &stmt.table {
									self.write_table_ref(writer, table);
								}
								writer.push_space();
							} else {
								writer.push(", ");
							}
						}
						first_change = false;
						writer.push("ALTER COLUMN ");
						writer
							.push_identifier(&column_def.name.to_string(), |s| self.escape_iden(s));
						writer.push_space();
					};

					// TYPE change
					if let Some(col_type) = &column_def.column_type {
						start_change(&mut writer);
						writer.push("TYPE");
						writer.push_space();
						writer.push(&self.column_type_to_sql(col_type));
					}

					// NOT NULL / NULL
					if let Some(not_null) = column_def.not_null {
						start_change(&mut writer);
						writer.push(if not_null {
							"SET NOT NULL"
						} else {
							"DROP NOT NULL"
						});
					}

					// DEFAULT
					if let Some(default) = &column_def.default {
						start_change(&mut writer);
						writer.push("SET DEFAULT ");
						self.write_simple_expr(&mut writer, default);
					}
				}
				AlterTableOperation::AddIdentity { column, identity } => {
					writer.push("ALTER COLUMN ");
					writer.push_identifier(&column.to_string(), |s| self.escape_iden(s));
					writer.push(" ADD");
					self.write_identity(&mut writer, identity);
				}
				AlterTableOperation::SetIdentity { column, identity } => {
					assert!(
						identity.name.is_none() && identity.schema.is_none(),
						"SET IDENTITY cannot rename its sequence"
					);
					writer.push("ALTER COLUMN ");
					writer.push_identifier(&column.to_string(), |s| self.escape_iden(s));
					writer.push(" SET GENERATED ");
					writer.push(match identity.generation {
						crate::types::IdentityGeneration::Always => "ALWAYS",
						crate::types::IdentityGeneration::ByDefault => "BY DEFAULT",
					});
					let options = &identity.options;
					if let Some(value) = options.increment {
						writer.push(&format!(" SET INCREMENT BY {value}"));
					}
					for (name, value) in [
						("MINVALUE", options.min_value),
						("MAXVALUE", options.max_value),
					] {
						match value {
							Some(Some(value)) => writer.push(&format!(" SET {name} {value}")),
							Some(None) => writer.push(&format!(" SET NO {name}")),
							None => {}
						}
					}
					if let Some(value) = options.start {
						writer.push(&format!(" SET START WITH {value}"));
					}
					if let Some(value) = options.cache {
						writer.push(&format!(" SET CACHE {value}"));
					}
					if let Some(value) = options.cycle {
						writer.push(if value { " SET CYCLE" } else { " SET NO CYCLE" });
					}
				}
				AlterTableOperation::DropIdentity { column } => {
					writer.push("ALTER COLUMN ");
					writer.push_identifier(&column.to_string(), |s| self.escape_iden(s));
					writer.push(" DROP IDENTITY");
				}
				AlterTableOperation::AddConstraint(constraint) => {
					writer.push("ADD ");
					self.write_table_constraint(&mut writer, constraint);
				}
				AlterTableOperation::DropConstraint { name, if_exists } => {
					writer.push("DROP CONSTRAINT");
					writer.push_space();
					if *if_exists {
						writer.push("IF EXISTS");
						writer.push_space();
					}
					writer.push_identifier(&name.to_string(), |s| self.escape_iden(s));
				}
				AlterTableOperation::RenameTable(new_name) => {
					writer.push("RENAME TO");
					writer.push_space();
					writer.push_identifier(&new_name.to_string(), |s| self.escape_iden(s));
				}
				AlterTableOperation::EnableRowLevelSecurity => {
					writer.push_keyword("ENABLE ROW LEVEL SECURITY");
				}
				AlterTableOperation::DisableRowLevelSecurity => {
					writer.push_keyword("DISABLE ROW LEVEL SECURITY");
				}
				AlterTableOperation::ForceRowLevelSecurity => {
					writer.push_keyword("FORCE ROW LEVEL SECURITY");
				}
				AlterTableOperation::NoForceRowLevelSecurity => {
					writer.push_keyword("NO FORCE ROW LEVEL SECURITY");
				}
			}
		}

		writer.finish()
	}

	fn write_policy_target(
		&self,
		writer: &mut SqlWriter,
		name: Option<&DynIden>,
		table: Option<&TableRef>,
	) {
		if let Some(name) = name {
			writer.push_identifier(&name.to_string(), |s| self.escape_iden(s));
		}
		writer.push(" ON ");
		if let Some(table) = table {
			self.write_table_ref(writer, table);
		}
	}

	fn write_policy_body(
		&self,
		writer: &mut SqlWriter,
		roles: &[crate::query::PolicyRole],
		using: Option<&SimpleExpr>,
		with_check: Option<&SimpleExpr>,
	) {
		if !roles.is_empty() {
			writer.push(" TO ");
			writer.push_list(roles, ", ", |writer, role| match role {
				crate::query::PolicyRole::Role(name) => {
					writer.push_identifier(&name.to_string(), |s| self.escape_iden(s));
				}
				crate::query::PolicyRole::Public => writer.push_keyword("PUBLIC"),
			});
		}
		// Policy expressions are DDL, so values are inlined through the writer's
		// inline literal renderer rather than `write_simple_expr_unquoted`, keeping
		// subqueries and pgvector literals intact.
		if let Some(using) = using {
			writer.push(" USING ");
			self.write_grouped_expr(writer, using, true, false);
		}
		if let Some(with_check) = with_check {
			writer.push(" WITH CHECK ");
			self.write_grouped_expr(writer, with_check, true, false);
		}
	}

	pub(crate) fn build_create_policy_with_writer(
		&self,
		stmt: &crate::query::CreatePolicyStatement,
		mut writer: SqlWriter,
	) -> (String, Values) {
		writer.push("CREATE POLICY ");
		self.write_policy_target(&mut writer, stmt.name.as_ref(), stmt.table.as_ref());
		if let Some(kind) = stmt.kind {
			writer.push(" AS ");
			writer.push_keyword(kind.as_sql());
		}
		if let Some(command) = stmt.command {
			writer.push(" FOR ");
			writer.push_keyword(command.as_sql());
		}
		self.write_policy_body(
			&mut writer,
			&stmt.roles,
			stmt.using.as_ref(),
			stmt.with_check.as_ref(),
		);
		writer.finish()
	}

	pub(crate) fn build_alter_policy_with_writer(
		&self,
		stmt: &crate::query::AlterPolicyStatement,
		mut writer: SqlWriter,
	) -> (String, Values) {
		writer.push("ALTER POLICY ");
		self.write_policy_target(&mut writer, stmt.name.as_ref(), stmt.table.as_ref());
		self.write_policy_body(
			&mut writer,
			&stmt.roles,
			stmt.using.as_ref(),
			stmt.with_check.as_ref(),
		);
		writer.finish()
	}

	pub(crate) fn build_drop_policy_with_writer(
		&self,
		stmt: &crate::query::DropPolicyStatement,
		mut writer: SqlWriter,
	) -> (String, Values) {
		writer.push("DROP POLICY ");
		if stmt.if_exists {
			writer.push_keyword("IF EXISTS");
			writer.push_space();
		}
		self.write_policy_target(&mut writer, stmt.name.as_ref(), stmt.table.as_ref());
		if stmt.cascade {
			writer.push(" CASCADE");
		} else if stmt.restrict {
			writer.push(" RESTRICT");
		}
		writer.finish()
	}

	/// Build a CREATE POLICY statement after validating it for PostgreSQL.
	pub fn build_create_policy_checked(
		&self,
		stmt: &crate::query::CreatePolicyStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_create_policy_for_backend(stmt, "PostgreSQL")?;
		Ok(self.build_create_policy(stmt))
	}

	/// Build an ALTER POLICY statement after validating it for PostgreSQL.
	pub fn build_alter_policy_checked(
		&self,
		stmt: &crate::query::AlterPolicyStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_alter_policy_for_backend(stmt, "PostgreSQL")?;
		Ok(self.build_alter_policy(stmt))
	}

	/// Build a DROP POLICY statement after validating it for PostgreSQL.
	pub fn build_drop_policy_checked(
		&self,
		stmt: &crate::query::DropPolicyStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_drop_policy_for_backend(stmt, "PostgreSQL")?;
		Ok(self.build_drop_policy(stmt))
	}

	pub(crate) fn build_create_index_with_writer(
		&self,
		stmt: &CreateIndexStatement,
		mut writer: SqlWriter,
	) -> (String, Values) {
		// CREATE UNIQUE INDEX IF NOT EXISTS
		assert!(
			stmt.columns
				.iter()
				.all(|column| column.prefix_length.is_none()),
			"PostgreSQL does not support index column prefixes"
		);

		writer.push("CREATE");
		writer.push_space();
		if stmt.unique {
			writer.push_keyword("UNIQUE");
			writer.push_space();
		}
		writer.push_keyword("INDEX");
		writer.push_space();
		if stmt.if_not_exists {
			writer.push_keyword("IF NOT EXISTS");
			writer.push_space();
		}

		// Index name
		if let Some(name) = &stmt.name {
			writer.push_identifier(&name.to_string(), |s| self.escape_iden(s));
			writer.push_space();
		}

		// ON table
		writer.push_keyword("ON");
		writer.push_space();
		if let Some(table) = &stmt.table {
			self.write_table_ref(&mut writer, table);
		}
		writer.push_space();

		// USING method
		if let Some(method) = &stmt.using {
			writer.push_keyword("USING");
			writer.push_space();
			writer.push(self.index_method_to_sql(method));
			writer.push_space();
		}

		// (column1 ASC, column2 DESC, ...)
		writer.push("(");
		let mut first = true;
		for col in &stmt.columns {
			if !first {
				writer.push(", ");
			}
			first = false;
			if let Some(expression) = &col.expression {
				writer.push("(");
				self.write_simple_expr(&mut writer, expression);
				writer.push(")");
			} else {
				writer.push_identifier(&col.name.to_string(), |s| self.escape_iden(s));
			}
			if let Some(operator_class) = &col.operator_class {
				writer.push_space();
				writer.push(operator_class);
			}
			if let Some(order) = &col.order {
				writer.push_space();
				match order {
					crate::types::Order::Asc => writer.push("ASC"),
					crate::types::Order::Desc => writer.push("DESC"),
				}
			}
		}
		writer.push(")");

		if let Some(options) = &stmt.options {
			match options {
				crate::query::IndexOptions::Hnsw { m, ef_construction } => {
					let mut rendered = Vec::new();
					if let Some(m) = m {
						rendered.push(format!("m = {m}"));
					}
					if let Some(ef_construction) = ef_construction {
						rendered.push(format!("ef_construction = {ef_construction}"));
					}
					if !rendered.is_empty() {
						writer.push_space();
						writer.push("WITH (");
						writer.push(&rendered.join(", "));
						writer.push(")");
					}
				}
				crate::query::IndexOptions::Ivfflat { lists } => {
					if let Some(lists) = lists {
						writer.push_space();
						writer.push("WITH (lists = ");
						writer.push(&lists.to_string());
						writer.push(")");
					}
				}
			}
		}

		// WHERE clause (partial index)
		if let Some(where_expr) = &stmt.r#where {
			writer.push_space();
			writer.push_keyword("WHERE");
			writer.push_space();
			self.write_simple_expr(&mut writer, where_expr);
		}

		writer.finish()
	}

	pub(crate) fn build_create_view_with_writer(
		&self,
		stmt: &CreateViewStatement,
		mut writer: SqlWriter,
	) -> (String, Values) {
		writer.push("CREATE");

		if stmt.or_replace {
			writer.push_keyword("OR REPLACE");
		}

		if stmt.materialized {
			writer.push_keyword("MATERIALIZED");
		}

		writer.push_keyword("VIEW");

		if stmt.if_not_exists {
			writer.push_keyword("IF NOT EXISTS");
		}

		if let Some(name) = &stmt.name {
			writer.push_space();
			writer.push_identifier(&name.to_string(), |s| self.escape_iden(s));
		}

		if !stmt.columns.is_empty() {
			writer.push_space();
			writer.push("(");
			writer.push_list(stmt.columns.iter(), ", ", |w, col| {
				w.push_identifier(&col.to_string(), |s| self.escape_iden(s));
			});
			writer.push(")");
		}

		writer.push_keyword("AS");

		if let Some(select) = &stmt.select {
			let (select_sql, select_values) =
				self.build_select_with_writer(select, writer.for_subquery());
			writer.push_space();
			writer.push(&crate::query::traits::inline_params(
				&select_sql,
				&select_values,
			));
		}

		writer.finish()
	}

	pub(crate) fn build_create_trigger_with_writer(
		&self,
		stmt: &CreateTriggerStatement,
		mut writer: SqlWriter,
	) -> (String, Values) {
		use crate::types::{TriggerEvent, TriggerScope, TriggerTiming};

		// CREATE TRIGGER
		writer.push("CREATE TRIGGER");

		// Trigger name
		if let Some(name) = &stmt.name {
			writer.push_space();
			writer.push_identifier(&name.to_string(), |s| self.escape_iden(s));
		}

		// Timing: BEFORE / AFTER / INSTEAD OF
		if let Some(timing) = stmt.timing {
			writer.push_space();
			match timing {
				TriggerTiming::Before => writer.push("BEFORE"),
				TriggerTiming::After => writer.push("AFTER"),
				TriggerTiming::InsteadOf => writer.push("INSTEAD OF"),
			}
		}

		// Events: INSERT / UPDATE [OF columns] / DELETE
		if !stmt.events.is_empty() {
			writer.push_space();
			let mut first = true;
			for event in &stmt.events {
				if !first {
					writer.push(" OR ");
				}
				first = false;

				match event {
					TriggerEvent::Insert => writer.push("INSERT"),
					TriggerEvent::Update { columns } => {
						writer.push("UPDATE");
						if let Some(cols) = columns {
							writer.push(" OF ");
							writer.push_list(cols.iter(), ", ", |w, col| {
								w.push_identifier(col, |s| self.escape_iden(s));
							});
						}
					}
					TriggerEvent::Delete => writer.push("DELETE"),
				}
			}
		}

		// ON table
		writer.push_keyword("ON");
		if let Some(table) = &stmt.table {
			writer.push_space();
			self.write_table_ref(&mut writer, table);
		}

		// FOR EACH ROW / FOR EACH STATEMENT
		if let Some(scope) = stmt.scope {
			writer.push_space();
			match scope {
				TriggerScope::Row => writer.push("FOR EACH ROW"),
				TriggerScope::Statement => writer.push("FOR EACH STATEMENT"),
			}
		}

		// WHEN (condition)
		if let Some(when_cond) = &stmt.when_condition {
			writer.push_keyword("WHEN");
			writer.push(" (");
			self.write_simple_expr(&mut writer, when_cond);
			writer.push(")");
		}

		// EXECUTE FUNCTION function_name() or EXECUTE PROCEDURE (older syntax)
		if let Some(body) = &stmt.body {
			writer.push_space();
			match body {
				TriggerBody::PostgresFunction(func_name) => {
					writer.push("EXECUTE FUNCTION ");
					writer.push_identifier(func_name.as_str(), |s| self.escape_iden(s));
					writer.push("()");
				}
				TriggerBody::Single(_) | TriggerBody::Multiple(_) => {
					panic!(
						"PostgreSQL triggers require EXECUTE FUNCTION, not inline SQL statements"
					);
				}
			}
		}

		writer.finish()
	}

	pub(crate) fn build_create_materialized_view_with_writer(
		&self,
		stmt: &crate::query::CreateMaterializedViewStatement,
		mut writer: SqlWriter,
	) -> (String, Values) {
		use crate::types::Iden;

		writer.push_keyword("CREATE MATERIALIZED VIEW");

		// IF NOT EXISTS
		if stmt.def.if_not_exists {
			writer.push_keyword("IF NOT EXISTS");
		}

		// View name
		writer.push_space();
		writer.push_identifier(&Iden::to_string(stmt.def.name.as_ref()), |s| {
			self.escape_iden(s)
		});

		// Column names
		if !stmt.def.columns.is_empty() {
			writer.push_space();
			writer.push("(");
			writer.push_list(&stmt.def.columns, ", ", |w, col| {
				w.push_identifier(&Iden::to_string(col.as_ref()), |s| self.escape_iden(s));
			});
			writer.push(")");
		}

		// TABLESPACE
		if let Some(ref tablespace) = stmt.def.tablespace {
			writer.push_keyword("TABLESPACE");
			writer.push_space();
			writer.push_identifier(&Iden::to_string(tablespace.as_ref()), |s| {
				self.escape_iden(s)
			});
		}

		// AS SELECT
		if let Some(ref select) = stmt.select {
			writer.push_keyword("AS");
			writer.push_space();
			let (select_sql, select_values) =
				self.build_select_with_writer(select, writer.for_subquery());
			writer.push(&select_sql);

			// WITH [NO] DATA
			if let Some(with_data) = stmt.def.with_data {
				writer.push_space();
				if with_data {
					writer.push_keyword("WITH DATA");
				} else {
					writer.push_keyword("WITH NO DATA");
				}
			}

			let (sql, _) = writer.finish();
			return (sql, select_values);
		}

		writer.finish()
	}
}

impl QueryBuilder for PostgresQueryBuilder {
	fn build_select(&self, stmt: &SelectStatement) -> (String, Values) {
		self.build_select_with_writer(stmt, SqlWriter::new())
	}

	fn build_insert(&self, stmt: &InsertStatement) -> (String, Values) {
		self.build_insert_with_writer(stmt, SqlWriter::new())
	}

	fn build_update(&self, stmt: &UpdateStatement) -> (String, Values) {
		self.build_update_with_writer(stmt, SqlWriter::new())
	}

	fn build_delete(&self, stmt: &DeleteStatement) -> (String, Values) {
		self.build_delete_with_writer(stmt, SqlWriter::new())
	}

	fn build_create_table(&self, stmt: &CreateTableStatement) -> (String, Values) {
		self.build_create_table_with_writer(stmt, SqlWriter::new())
	}

	fn build_alter_table(&self, stmt: &AlterTableStatement) -> (String, Values) {
		self.build_alter_table_with_writer(stmt, SqlWriter::new())
	}

	fn build_drop_table(&self, stmt: &DropTableStatement) -> (String, Values) {
		let mut writer = SqlWriter::new();

		// DROP TABLE
		writer.push("DROP TABLE");
		writer.push_space();

		// IF EXISTS clause
		if stmt.if_exists {
			writer.push_keyword("IF EXISTS");
			writer.push_space();
		}

		// Table names
		writer.push_list(&stmt.tables, ", ", |w, table_ref| {
			self.write_table_ref(w, table_ref);
		});

		// CASCADE/RESTRICT clause
		if stmt.cascade {
			writer.push_space();
			writer.push_keyword("CASCADE");
		} else if stmt.restrict {
			writer.push_space();
			writer.push_keyword("RESTRICT");
		}

		writer.finish()
	}

	fn build_create_index(&self, stmt: &CreateIndexStatement) -> (String, Values) {
		self.build_create_index_with_writer(stmt, SqlWriter::new())
	}

	fn build_drop_index(&self, stmt: &DropIndexStatement) -> (String, Values) {
		let mut writer = SqlWriter::new();

		// DROP INDEX
		writer.push("DROP INDEX");
		writer.push_space();

		// IF EXISTS clause
		if stmt.if_exists {
			writer.push_keyword("IF EXISTS");
			writer.push_space();
		}

		// Index name
		if let Some(name) = &stmt.name {
			writer.push_identifier(&name.to_string(), |s| self.escape_iden(s));
		}

		// CASCADE/RESTRICT clause
		if stmt.cascade {
			writer.push_space();
			writer.push_keyword("CASCADE");
		} else if stmt.restrict {
			writer.push_space();
			writer.push_keyword("RESTRICT");
		}

		writer.finish()
	}

	fn build_create_view(&self, stmt: &CreateViewStatement) -> (String, Values) {
		self.build_create_view_with_writer(stmt, SqlWriter::new())
	}

	fn build_drop_view(&self, stmt: &DropViewStatement) -> (String, Values) {
		let mut writer = SqlWriter::new();

		writer.push("DROP");

		if stmt.materialized {
			writer.push_keyword("MATERIALIZED");
		}

		writer.push_keyword("VIEW");

		if stmt.if_exists {
			writer.push_keyword("IF EXISTS");
		}

		writer.push_space();
		writer.push_list(stmt.names.iter(), ", ", |w, name| {
			w.push_identifier(&name.to_string(), |s| self.escape_iden(s));
		});

		if stmt.cascade {
			writer.push_keyword("CASCADE");
		} else if stmt.restrict {
			writer.push_keyword("RESTRICT");
		}

		writer.finish()
	}

	fn build_truncate_table(&self, stmt: &TruncateTableStatement) -> (String, Values) {
		let mut writer = SqlWriter::new();

		// TRUNCATE TABLE
		writer.push("TRUNCATE TABLE");
		writer.push_space();

		// Table names
		writer.push_list(&stmt.tables, ", ", |w, table_ref| {
			self.write_table_ref(w, table_ref);
		});

		// RESTART IDENTITY clause (PostgreSQL-specific)
		if stmt.restart_identity {
			writer.push_space();
			writer.push_keyword("RESTART IDENTITY");
		}

		// CASCADE/RESTRICT clause
		if stmt.cascade {
			writer.push_space();
			writer.push_keyword("CASCADE");
		} else if stmt.restrict {
			writer.push_space();
			writer.push_keyword("RESTRICT");
		}

		writer.finish()
	}

	fn build_create_trigger(&self, stmt: &CreateTriggerStatement) -> (String, Values) {
		self.build_create_trigger_with_writer(stmt, SqlWriter::new())
	}

	fn build_create_policy(&self, stmt: &crate::query::CreatePolicyStatement) -> (String, Values) {
		self.build_create_policy_with_writer(
			stmt,
			SqlWriter::new_inlined(Self::value_to_sql_literal),
		)
	}

	fn build_alter_policy(&self, stmt: &crate::query::AlterPolicyStatement) -> (String, Values) {
		self.build_alter_policy_with_writer(
			stmt,
			SqlWriter::new_inlined(Self::value_to_sql_literal),
		)
	}

	fn build_drop_policy(&self, stmt: &crate::query::DropPolicyStatement) -> (String, Values) {
		self.build_drop_policy_with_writer(stmt, SqlWriter::new())
	}

	fn build_drop_trigger(&self, stmt: &DropTriggerStatement) -> (String, Values) {
		let mut writer = SqlWriter::new();

		// DROP TRIGGER
		writer.push("DROP TRIGGER");

		// IF EXISTS
		if stmt.if_exists {
			writer.push_keyword("IF EXISTS");
		}

		// Trigger name
		if let Some(name) = &stmt.name {
			writer.push_space();
			writer.push_identifier(&name.to_string(), |s| self.escape_iden(s));
		}

		// ON table (optional in PostgreSQL, but recommended)
		if let Some(table) = &stmt.table {
			writer.push_keyword("ON");
			writer.push_space();
			self.write_table_ref(&mut writer, table);
		}

		// CASCADE / RESTRICT
		if stmt.cascade {
			writer.push_keyword("CASCADE");
		} else if stmt.restrict {
			writer.push_keyword("RESTRICT");
		}

		writer.finish()
	}

	fn build_alter_index(&self, stmt: &AlterIndexStatement) -> (String, Values) {
		use crate::types::Iden;

		let mut writer = SqlWriter::new();
		writer.push_keyword("ALTER INDEX");
		writer.push_space();

		if let Some(ref name) = stmt.name {
			writer.push_identifier(&Iden::to_string(name.as_ref()), |s| self.escape_iden(s));
		} else {
			panic!("ALTER INDEX requires an index name");
		}

		// RENAME TO clause
		if let Some(ref new_name) = stmt.rename_to {
			writer.push_space();
			writer.push_keyword("RENAME TO");
			writer.push_space();
			writer.push_identifier(&Iden::to_string(new_name.as_ref()), |s| self.escape_iden(s));
		}

		// SET TABLESPACE clause
		if let Some(ref tablespace) = stmt.set_tablespace {
			writer.push_space();
			writer.push_keyword("SET TABLESPACE");
			writer.push_space();
			writer.push_identifier(&Iden::to_string(tablespace.as_ref()), |s| {
				self.escape_iden(s)
			});
		}

		writer.finish()
	}

	fn build_reindex(&self, stmt: &ReindexStatement) -> (String, Values) {
		use crate::types::Iden;

		let mut writer = SqlWriter::new();
		writer.push_keyword("REINDEX");

		// Options (CONCURRENTLY, VERBOSE, TABLESPACE)
		let mut options = Vec::new();
		if stmt.concurrently {
			options.push("CONCURRENTLY".to_string());
		}
		if stmt.verbose {
			options.push("VERBOSE".to_string());
		}
		if let Some(ref tablespace) = stmt.tablespace {
			let escaped = self.escape_iden(&Iden::to_string(tablespace.as_ref()));
			options.push(format!("TABLESPACE {}", escaped));
		}

		if !options.is_empty() {
			writer.push_space();
			writer.push("(");
			writer.push(&options.join(", "));
			writer.push(")");
		}

		// Target (INDEX, TABLE, SCHEMA, DATABASE, SYSTEM)
		writer.push_space();
		if let Some(target) = stmt.target {
			use crate::query::ReindexTarget;
			match target {
				ReindexTarget::Index => writer.push_keyword("INDEX"),
				ReindexTarget::Table => writer.push_keyword("TABLE"),
				ReindexTarget::Schema => writer.push_keyword("SCHEMA"),
				ReindexTarget::Database => writer.push_keyword("DATABASE"),
				ReindexTarget::System => writer.push_keyword("SYSTEM"),
			}
		} else {
			panic!("REINDEX requires a target");
		}

		// Name
		writer.push_space();
		if let Some(ref name) = stmt.name {
			writer.push_identifier(&Iden::to_string(name.as_ref()), |s| self.escape_iden(s));
		} else {
			panic!("REINDEX requires a name");
		}

		writer.finish()
	}

	fn build_optimize_table(&self, _stmt: &OptimizeTableStatement) -> (String, Values) {
		panic!(
			"OPTIMIZE TABLE is MySQL-specific. PostgreSQL users should use VACUUM ANALYZE instead."
		);
	}

	fn build_repair_table(&self, _stmt: &RepairTableStatement) -> (String, Values) {
		panic!(
			"REPAIR TABLE is not supported in PostgreSQL. PostgreSQL automatically repairs corrupted data during normal operation."
		);
	}

	fn build_check_table(&self, _stmt: &CheckTableStatement) -> (String, Values) {
		panic!(
			"CHECK TABLE is not supported in PostgreSQL. Use pg_catalog system views or pg_stat_* functions to monitor table health."
		);
	}

	fn build_create_function(
		&self,
		stmt: &crate::query::CreateFunctionStatement,
	) -> (String, Values) {
		use crate::types::{
			Iden,
			function::{FunctionBehavior, FunctionLanguage, FunctionSecurity},
		};

		let mut writer = SqlWriter::new();

		// CREATE [OR REPLACE] FUNCTION
		writer.push_keyword("CREATE");
		if stmt.function_def.or_replace {
			writer.push_keyword("OR REPLACE");
		}
		writer.push_keyword("FUNCTION");

		// Function name
		writer.push_space();
		writer.push_identifier(&Iden::to_string(stmt.function_def.name.as_ref()), |s| {
			self.escape_iden(s)
		});

		// Parameters (param1 type1, param2 type2, ...)
		writer.push("(");
		let mut first = true;
		for param in &stmt.function_def.parameters {
			if !first {
				writer.push(", ");
			}
			first = false;

			// Parameter mode (IN, OUT, INOUT, VARIADIC)
			if let Some(mode) = &param.mode {
				use crate::types::function::ParameterMode;
				match mode {
					ParameterMode::In => writer.push("IN "),
					ParameterMode::Out => writer.push("OUT "),
					ParameterMode::InOut => writer.push("INOUT "),
					ParameterMode::Variadic => writer.push("VARIADIC "),
				}
			}

			// Parameter name (optional)
			if let Some(name) = &param.name {
				writer.push_identifier(&Iden::to_string(name.as_ref()), |s| self.escape_iden(s));
				writer.push(" ");
			}

			// Parameter type
			if let Some(param_type) = &param.param_type {
				writer.push(param_type);
			}

			// Default value (optional)
			if let Some(default) = &param.default_value {
				writer.push(" DEFAULT ");
				writer.push(default);
			}
		}
		writer.push(")");

		// RETURNS type
		if let Some(returns) = &stmt.function_def.returns {
			writer.push_keyword("RETURNS");
			writer.push_space();
			writer.push(returns);
		}

		// LANGUAGE
		if let Some(language) = &stmt.function_def.language {
			writer.push_keyword("LANGUAGE");
			writer.push_space();
			match language {
				FunctionLanguage::Sql => writer.push("SQL"),
				FunctionLanguage::PlPgSql => writer.push("PLPGSQL"),
				FunctionLanguage::C => writer.push("C"),
				FunctionLanguage::Custom(lang) => writer.push(lang),
			}
		}

		// Behavior (IMMUTABLE/STABLE/VOLATILE)
		if let Some(behavior) = &stmt.function_def.behavior {
			writer.push_space();
			match behavior {
				FunctionBehavior::Immutable => writer.push_keyword("IMMUTABLE"),
				FunctionBehavior::Stable => writer.push_keyword("STABLE"),
				FunctionBehavior::Volatile => writer.push_keyword("VOLATILE"),
			}
		}

		// Security (SECURITY DEFINER/INVOKER)
		if let Some(security) = &stmt.function_def.security {
			writer.push_space();
			match security {
				FunctionSecurity::Definer => writer.push_keyword("SECURITY DEFINER"),
				FunctionSecurity::Invoker => writer.push_keyword("SECURITY INVOKER"),
			}
		}

		// AS 'body'
		if let Some(body) = &stmt.function_def.body {
			writer.push_keyword("AS");
			writer.push_space();
			let delimiter = generate_safe_dollar_quote_delimiter(body);
			writer.push(&delimiter);
			writer.push(body);
			writer.push(&delimiter);
		}

		writer.finish()
	}

	fn build_alter_function(
		&self,
		stmt: &crate::query::AlterFunctionStatement,
	) -> (String, Values) {
		use crate::query::function::alter_function::AlterFunctionOperation;
		use crate::types::{
			Iden,
			function::{FunctionBehavior, FunctionSecurity},
		};

		let mut writer = SqlWriter::new();

		// ALTER FUNCTION
		writer.push_keyword("ALTER FUNCTION");

		// Function name
		if let Some(name) = &stmt.name {
			writer.push_space();
			writer.push_identifier(&Iden::to_string(name.as_ref()), |s| self.escape_iden(s));
		}

		// Function signature (for overloaded functions)
		if !stmt.parameters.is_empty() {
			writer.push("(");
			let mut first = true;
			for param in &stmt.parameters {
				if !first {
					writer.push(", ");
				}
				first = false;

				// Parameter name (optional in signature)
				if let Some(name) = &param.name {
					let name_str = Iden::to_string(name.as_ref());
					if !name_str.is_empty() {
						writer.push_identifier(&name_str, |s| self.escape_iden(s));
						writer.push(" ");
					}
				}

				// Parameter type
				if let Some(param_type) = &param.param_type {
					writer.push(param_type);
				}
			}
			writer.push(")");
		}

		// ALTER FUNCTION operation
		if let Some(operation) = &stmt.operation {
			writer.push_space();
			match operation {
				AlterFunctionOperation::RenameTo(new_name) => {
					writer.push_keyword("RENAME TO");
					writer.push_space();
					writer.push_identifier(&Iden::to_string(new_name.as_ref()), |s| {
						self.escape_iden(s)
					});
				}
				AlterFunctionOperation::OwnerTo(new_owner) => {
					writer.push_keyword("OWNER TO");
					writer.push_space();
					writer.push_identifier(&Iden::to_string(new_owner.as_ref()), |s| {
						self.escape_iden(s)
					});
				}
				AlterFunctionOperation::SetSchema(new_schema) => {
					writer.push_keyword("SET SCHEMA");
					writer.push_space();
					writer.push_identifier(&Iden::to_string(new_schema.as_ref()), |s| {
						self.escape_iden(s)
					});
				}
				AlterFunctionOperation::SetBehavior(behavior) => match behavior {
					FunctionBehavior::Immutable => writer.push_keyword("IMMUTABLE"),
					FunctionBehavior::Stable => writer.push_keyword("STABLE"),
					FunctionBehavior::Volatile => writer.push_keyword("VOLATILE"),
				},
				AlterFunctionOperation::SetSecurity(security) => match security {
					FunctionSecurity::Definer => writer.push_keyword("SECURITY DEFINER"),
					FunctionSecurity::Invoker => writer.push_keyword("SECURITY INVOKER"),
				},
			}
		}

		writer.finish()
	}

	fn build_drop_function(&self, stmt: &crate::query::DropFunctionStatement) -> (String, Values) {
		use crate::types::Iden;

		let mut writer = SqlWriter::new();

		// DROP FUNCTION
		writer.push_keyword("DROP FUNCTION");

		// IF EXISTS
		if stmt.if_exists {
			writer.push_keyword("IF EXISTS");
		}

		// Function name
		if let Some(name) = &stmt.name {
			writer.push_space();
			writer.push_identifier(&Iden::to_string(name.as_ref()), |s| self.escape_iden(s));
		}

		// Function signature (for overloaded functions)
		if !stmt.parameters.is_empty() {
			writer.push("(");
			let mut first = true;
			for param in &stmt.parameters {
				if !first {
					writer.push(", ");
				}
				first = false;

				// Parameter name (optional in signature)
				if let Some(name) = &param.name {
					let name_str = Iden::to_string(name.as_ref());
					if !name_str.is_empty() {
						writer.push_identifier(&name_str, |s| self.escape_iden(s));
						writer.push(" ");
					}
				}

				// Parameter type
				if let Some(param_type) = &param.param_type {
					writer.push(param_type);
				}
			}
			writer.push(")");
		}

		// CASCADE
		if stmt.cascade {
			writer.push_keyword("CASCADE");
		}

		writer.finish()
	}

	fn build_grant_checked(
		&self,
		stmt: &crate::dcl::GrantStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		Self::build_grant_checked(self, stmt)
	}

	fn build_revoke_checked(
		&self,
		stmt: &crate::dcl::RevokeStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		Self::build_revoke_checked(self, stmt)
	}

	fn build_alter_default_privileges_checked(
		&self,
		stmt: &crate::dcl::AlterDefaultPrivilegesStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		Self::build_alter_default_privileges_checked(self, stmt)
	}

	fn build_grant_role_checked(
		&self,
		stmt: &crate::dcl::GrantRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		Self::build_grant_role_checked(self, stmt)
	}

	fn build_revoke_role_checked(
		&self,
		stmt: &crate::dcl::RevokeRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		Self::build_revoke_role_checked(self, stmt)
	}

	fn build_create_role_checked(
		&self,
		stmt: &crate::dcl::CreateRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		Self::build_create_role_checked(self, stmt)
	}

	fn build_drop_role_checked(
		&self,
		stmt: &crate::dcl::DropRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		Self::build_drop_role_checked(self, stmt)
	}

	fn build_alter_role_checked(
		&self,
		stmt: &crate::dcl::AlterRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		Self::build_alter_role_checked(self, stmt)
	}

	fn build_create_user_checked(
		&self,
		stmt: &crate::dcl::CreateUserStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		Self::build_create_user_checked(self, stmt)
	}

	fn build_drop_user_checked(
		&self,
		stmt: &crate::dcl::DropUserStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		Self::build_drop_user_checked(self, stmt)
	}

	fn build_alter_user_checked(
		&self,
		stmt: &crate::dcl::AlterUserStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		Self::build_alter_user_checked(self, stmt)
	}

	fn build_rename_user_checked(
		&self,
		stmt: &crate::dcl::RenameUserStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		Self::build_rename_user_checked(self, stmt)
	}

	fn build_set_role_checked(
		&self,
		stmt: &crate::dcl::SetRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		Self::build_set_role_checked(self, stmt)
	}

	fn build_reset_role_checked(
		&self,
		stmt: &crate::dcl::ResetRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		Self::build_reset_role_checked(self, stmt)
	}

	fn build_set_default_role_checked(
		&self,
		stmt: &crate::dcl::SetDefaultRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		Self::build_set_default_role_checked(self, stmt)
	}

	fn escape_identifier(&self, ident: &str) -> String {
		self.escape_iden(ident)
	}

	fn format_placeholder(&self, index: usize) -> String {
		self.placeholder(index)
	}

	fn build_create_schema(&self, stmt: &crate::query::CreateSchemaStatement) -> (String, Values) {
		use crate::types::Iden;

		let mut writer = SqlWriter::new();

		// CREATE SCHEMA
		writer.push_keyword("CREATE SCHEMA");

		// IF NOT EXISTS
		if stmt.if_not_exists {
			writer.push_keyword("IF NOT EXISTS");
		}

		// Schema name
		if let Some(name) = &stmt.schema_name {
			writer.push_space();
			writer.push_identifier(&Iden::to_string(name.as_ref()), |s| self.escape_iden(s));
		}

		// AUTHORIZATION owner
		if let Some(owner) = &stmt.authorization {
			writer.push_keyword("AUTHORIZATION");
			writer.push_space();
			writer.push_identifier(&Iden::to_string(owner.as_ref()), |s| self.escape_iden(s));
		}

		writer.finish()
	}

	fn build_alter_schema(&self, stmt: &crate::query::AlterSchemaStatement) -> (String, Values) {
		use crate::query::AlterSchemaOperation;
		use crate::types::Iden;

		let mut writer = SqlWriter::new();

		// ALTER SCHEMA
		writer.push_keyword("ALTER SCHEMA");

		// Schema name
		if let Some(name) = &stmt.schema_name {
			writer.push_space();
			writer.push_identifier(&Iden::to_string(name.as_ref()), |s| self.escape_iden(s));
		}

		// Operation
		if let Some(operation) = &stmt.operation {
			writer.push_space();
			match operation {
				AlterSchemaOperation::RenameTo(new_name) => {
					writer.push_keyword("RENAME TO");
					writer.push_space();
					writer.push_identifier(&Iden::to_string(new_name.as_ref()), |s| {
						self.escape_iden(s)
					});
				}
				AlterSchemaOperation::OwnerTo(new_owner) => {
					writer.push_keyword("OWNER TO");
					writer.push_space();
					writer.push_identifier(&Iden::to_string(new_owner.as_ref()), |s| {
						self.escape_iden(s)
					});
				}
			}
		}

		writer.finish()
	}

	fn build_drop_schema(&self, stmt: &crate::query::DropSchemaStatement) -> (String, Values) {
		use crate::types::Iden;

		let mut writer = SqlWriter::new();

		// DROP SCHEMA
		writer.push_keyword("DROP SCHEMA");

		// IF EXISTS
		if stmt.if_exists {
			writer.push_keyword("IF EXISTS");
		}

		// Schema name
		if let Some(name) = &stmt.schema_name {
			writer.push_space();
			writer.push_identifier(&Iden::to_string(name.as_ref()), |s| self.escape_iden(s));
		}

		// CASCADE or RESTRICT
		if stmt.cascade {
			writer.push_keyword("CASCADE");
		}

		writer.finish()
	}

	fn build_create_sequence(
		&self,
		stmt: &crate::query::CreateSequenceStatement,
	) -> (String, Values) {
		use crate::types::{Iden, sequence::OwnedBy};

		let mut writer = SqlWriter::new();
		let seq_def = &stmt.sequence_def;

		// CREATE SEQUENCE
		writer.push_keyword("CREATE SEQUENCE");

		// IF NOT EXISTS
		if seq_def.if_not_exists {
			writer.push_keyword("IF NOT EXISTS");
		}

		// Sequence name
		writer.push_space();
		if let Some(schema) = &seq_def.schema {
			writer.push_identifier(&schema.to_string(), |s| self.escape_iden(s));
			writer.push(".");
		}
		writer.push_identifier(&Iden::to_string(seq_def.name.as_ref()), |s| {
			self.escape_iden(s)
		});

		if let Some(data_type) = seq_def.data_type {
			writer.push_keyword("AS");
			writer.push_space();
			writer.push(data_type.sql());
		}

		// INCREMENT BY
		if let Some(increment) = seq_def.increment {
			writer.push_keyword("INCREMENT BY");
			writer.push_space();
			writer.push(&increment.to_string());
		}

		// MINVALUE or NO MINVALUE
		if let Some(min_value) = &seq_def.min_value {
			writer.push_space();
			match min_value {
				Some(val) => {
					writer.push_keyword("MINVALUE");
					writer.push_space();
					writer.push(&val.to_string());
				}
				None => {
					writer.push_keyword("NO MINVALUE");
				}
			}
		}

		// MAXVALUE or NO MAXVALUE
		if let Some(max_value) = &seq_def.max_value {
			writer.push_space();
			match max_value {
				Some(val) => {
					writer.push_keyword("MAXVALUE");
					writer.push_space();
					writer.push(&val.to_string());
				}
				None => {
					writer.push_keyword("NO MAXVALUE");
				}
			}
		}

		// START WITH
		if let Some(start) = seq_def.start {
			writer.push_keyword("START WITH");
			writer.push_space();
			writer.push(&start.to_string());
		}

		// CACHE
		if let Some(cache) = seq_def.cache {
			writer.push_keyword("CACHE");
			writer.push_space();
			writer.push(&cache.to_string());
		}

		// CYCLE or NO CYCLE
		if let Some(cycle) = seq_def.cycle {
			writer.push_space();
			if cycle {
				writer.push_keyword("CYCLE");
			} else {
				writer.push_keyword("NO CYCLE");
			}
		}

		// OWNED BY
		if let Some(owned_by) = &seq_def.owned_by {
			writer.push_keyword("OWNED BY");
			writer.push_space();
			match owned_by {
				OwnedBy::SchemaColumn {
					schema,
					table,
					column,
				} => {
					for (index, identifier) in [schema, table, column].iter().enumerate() {
						if index > 0 {
							writer.push(".");
						}
						writer.push_identifier(&identifier.to_string(), |s| self.escape_iden(s));
					}
				}
				OwnedBy::Column { table, column } => {
					writer
						.push_identifier(&Iden::to_string(table.as_ref()), |s| self.escape_iden(s));
					writer.push(".");
					writer.push_identifier(&Iden::to_string(column.as_ref()), |s| {
						self.escape_iden(s)
					});
				}
				OwnedBy::None => {
					writer.push_keyword("NONE");
				}
			}
		}

		writer.finish()
	}

	fn build_alter_sequence(
		&self,
		stmt: &crate::query::AlterSequenceStatement,
	) -> (String, Values) {
		use crate::types::{
			Iden,
			sequence::{OwnedBy, SequenceOption},
		};

		let mut writer = SqlWriter::new();

		// ALTER SEQUENCE
		writer.push_keyword("ALTER SEQUENCE");

		// Sequence name
		writer.push_space();
		if let Some(schema) = &stmt.schema {
			writer.push_identifier(&schema.to_string(), |s| self.escape_iden(s));
			writer.push(".");
		}
		writer.push_identifier(&Iden::to_string(stmt.name.as_ref()), |s| {
			self.escape_iden(s)
		});

		if let Some(name) = &stmt.rename_to {
			assert!(
				stmt.options.is_empty(),
				"sequence rename cannot be combined with option changes"
			);
			writer.push_keyword("RENAME TO");
			writer.push_space();
			writer.push_identifier(&name.to_string(), |s| self.escape_iden(s));
			return writer.finish();
		}

		// Options
		for option in &stmt.options {
			writer.push_space();
			match option {
				SequenceOption::AsType(data_type) => {
					writer.push_keyword("AS");
					writer.push_space();
					writer.push(data_type.sql());
				}
				SequenceOption::StartWith(value) => {
					writer.push_keyword("START WITH");
					writer.push_space();
					writer.push(&value.to_string());
				}
				SequenceOption::Restart(value) => {
					writer.push_keyword("RESTART");
					if let Some(val) = value {
						writer.push_keyword("WITH");
						writer.push_space();
						writer.push(&val.to_string());
					}
				}
				SequenceOption::IncrementBy(value) => {
					writer.push_keyword("INCREMENT BY");
					writer.push_space();
					writer.push(&value.to_string());
				}
				SequenceOption::MinValue(value) => {
					writer.push_keyword("MINVALUE");
					writer.push_space();
					writer.push(&value.to_string());
				}
				SequenceOption::NoMinValue => {
					writer.push_keyword("NO MINVALUE");
				}
				SequenceOption::MaxValue(value) => {
					writer.push_keyword("MAXVALUE");
					writer.push_space();
					writer.push(&value.to_string());
				}
				SequenceOption::NoMaxValue => {
					writer.push_keyword("NO MAXVALUE");
				}
				SequenceOption::Cache(value) => {
					writer.push_keyword("CACHE");
					writer.push_space();
					writer.push(&value.to_string());
				}
				SequenceOption::Cycle => {
					writer.push_keyword("CYCLE");
				}
				SequenceOption::NoCycle => {
					writer.push_keyword("NO CYCLE");
				}
				SequenceOption::OwnedBy(owned_by) => {
					writer.push_keyword("OWNED BY");
					writer.push_space();
					match owned_by {
						OwnedBy::SchemaColumn {
							schema,
							table,
							column,
						} => {
							for (index, identifier) in [schema, table, column].iter().enumerate() {
								if index > 0 {
									writer.push(".");
								}
								writer.push_identifier(&identifier.to_string(), |s| {
									self.escape_iden(s)
								});
							}
						}
						OwnedBy::Column { table, column } => {
							writer.push_identifier(&Iden::to_string(table.as_ref()), |s| {
								self.escape_iden(s)
							});
							writer.push(".");
							writer.push_identifier(&Iden::to_string(column.as_ref()), |s| {
								self.escape_iden(s)
							});
						}
						OwnedBy::None => {
							writer.push_keyword("NONE");
						}
					}
				}
			}
		}

		writer.finish()
	}

	fn build_drop_sequence(&self, stmt: &crate::query::DropSequenceStatement) -> (String, Values) {
		use crate::types::Iden;

		let mut writer = SqlWriter::new();

		// DROP SEQUENCE
		writer.push_keyword("DROP SEQUENCE");

		// IF EXISTS
		if stmt.if_exists {
			writer.push_keyword("IF EXISTS");
		}

		// Sequence name
		writer.push_space();
		if let Some(schema) = &stmt.schema {
			writer.push_identifier(&schema.to_string(), |s| self.escape_iden(s));
			writer.push(".");
		}
		writer.push_identifier(&Iden::to_string(stmt.name.as_ref()), |s| {
			self.escape_iden(s)
		});

		// CASCADE or RESTRICT
		if stmt.cascade {
			writer.push_keyword("CASCADE");
		} else if stmt.restrict {
			writer.push_keyword("RESTRICT");
		}

		writer.finish()
	}

	fn build_comment(&self, stmt: &crate::query::CommentStatement) -> (String, Values) {
		use crate::types::{CommentTarget, Iden};

		let mut writer = SqlWriter::new();

		// COMMENT ON
		writer.push_keyword("COMMENT ON");

		// Target object type and name
		if let Some(target) = &stmt.target {
			writer.push_space();
			match target {
				CommentTarget::Table(table) => {
					writer.push_keyword("TABLE");
					writer.push_space();
					writer
						.push_identifier(&Iden::to_string(table.as_ref()), |s| self.escape_iden(s));
				}
				CommentTarget::Column(table, column) => {
					writer.push_keyword("COLUMN");
					writer.push_space();
					writer
						.push_identifier(&Iden::to_string(table.as_ref()), |s| self.escape_iden(s));
					writer.push(".");
					writer.push_identifier(&Iden::to_string(column.as_ref()), |s| {
						self.escape_iden(s)
					});
				}
				CommentTarget::Index(index) => {
					writer.push_keyword("INDEX");
					writer.push_space();
					writer
						.push_identifier(&Iden::to_string(index.as_ref()), |s| self.escape_iden(s));
				}
				CommentTarget::View(view) => {
					writer.push_keyword("VIEW");
					writer.push_space();
					writer
						.push_identifier(&Iden::to_string(view.as_ref()), |s| self.escape_iden(s));
				}
				CommentTarget::MaterializedView(view) => {
					writer.push_keyword("MATERIALIZED VIEW");
					writer.push_space();
					writer
						.push_identifier(&Iden::to_string(view.as_ref()), |s| self.escape_iden(s));
				}
				CommentTarget::Sequence(seq) => {
					writer.push_keyword("SEQUENCE");
					writer.push_space();
					writer.push_identifier(&Iden::to_string(seq.as_ref()), |s| self.escape_iden(s));
				}
				CommentTarget::Schema(schema) => {
					writer.push_keyword("SCHEMA");
					writer.push_space();
					writer.push_identifier(&Iden::to_string(schema.as_ref()), |s| {
						self.escape_iden(s)
					});
				}
				CommentTarget::Database(db) => {
					writer.push_keyword("DATABASE");
					writer.push_space();
					writer.push_identifier(&Iden::to_string(db.as_ref()), |s| self.escape_iden(s));
				}
				CommentTarget::Function(func) => {
					writer.push_keyword("FUNCTION");
					writer.push_space();
					writer
						.push_identifier(&Iden::to_string(func.as_ref()), |s| self.escape_iden(s));
				}
				CommentTarget::Trigger(trigger, table) => {
					writer.push_keyword("TRIGGER");
					writer.push_space();
					writer.push_identifier(&Iden::to_string(trigger.as_ref()), |s| {
						self.escape_iden(s)
					});
					writer.push_keyword("ON");
					writer.push_space();
					writer
						.push_identifier(&Iden::to_string(table.as_ref()), |s| self.escape_iden(s));
				}
				CommentTarget::Type(typ) => {
					writer.push_keyword("TYPE");
					writer.push_space();
					writer.push_identifier(&Iden::to_string(typ.as_ref()), |s| self.escape_iden(s));
				}
			}
		}

		// IS 'comment' or IS NULL
		writer.push_keyword("IS");
		writer.push_space();
		if stmt.is_null {
			writer.push_keyword("NULL");
		} else if let Some(comment) = &stmt.comment {
			// Escape single quotes in comment text
			let escaped = comment.replace('\'', "''");
			writer.push(&format!("'{}'", escaped));
		}

		writer.finish()
	}

	fn build_create_database(
		&self,
		stmt: &crate::query::CreateDatabaseStatement,
	) -> (String, Values) {
		use crate::types::Iden;

		let mut writer = SqlWriter::new();

		// CREATE DATABASE
		writer.push_keyword("CREATE DATABASE");

		// PostgreSQL does not support IF NOT EXISTS for CREATE DATABASE.

		// Database name
		if let Some(name) = &stmt.database_name {
			writer.push_space();
			writer.push_identifier(&Iden::to_string(name.as_ref()), |s| self.escape_iden(s));
		}

		// OWNER
		if let Some(owner) = &stmt.owner {
			writer.push_keyword("OWNER");
			writer.push_space();
			writer.push_identifier(&Iden::to_string(owner.as_ref()), |s| self.escape_iden(s));
		}

		// TEMPLATE
		if let Some(template) = &stmt.template {
			writer.push_keyword("TEMPLATE");
			writer.push_space();
			writer.push_identifier(&Iden::to_string(template.as_ref()), |s| self.escape_iden(s));
		}

		// ENCODING
		if let Some(encoding) = &stmt.encoding {
			writer.push_keyword("ENCODING");
			writer.push_space();
			let escaped = encoding.replace('\'', "''");
			writer.push(&format!("'{}'", escaped));
		}

		// LC_COLLATE
		if let Some(lc_collate) = &stmt.lc_collate {
			writer.push_keyword("LC_COLLATE");
			writer.push_space();
			let escaped = lc_collate.replace('\'', "''");
			writer.push(&format!("'{}'", escaped));
		}

		// LC_CTYPE
		if let Some(lc_ctype) = &stmt.lc_ctype {
			writer.push_keyword("LC_CTYPE");
			writer.push_space();
			let escaped = lc_ctype.replace('\'', "''");
			writer.push(&format!("'{}'", escaped));
		}

		writer.finish()
	}

	fn build_alter_database(
		&self,
		stmt: &crate::query::AlterDatabaseStatement,
	) -> (String, Values) {
		use crate::types::{DatabaseOperation, Iden};

		let mut writer = SqlWriter::new();

		// ALTER DATABASE
		writer.push_keyword("ALTER DATABASE");

		// Database name
		if let Some(name) = &stmt.database_name {
			writer.push_space();
			writer.push_identifier(&Iden::to_string(name.as_ref()), |s| self.escape_iden(s));
		}

		// Operations
		for (i, operation) in stmt.operations.iter().enumerate() {
			if i == 0 {
				writer.push_space();
			} else {
				writer.push(", ");
			}
			match operation {
				DatabaseOperation::RenameDatabase(new_name) => {
					writer.push_keyword("RENAME TO");
					writer.push_space();
					writer.push_identifier(&Iden::to_string(new_name.as_ref()), |s| {
						self.escape_iden(s)
					});
				}
				DatabaseOperation::OwnerTo(new_owner) => {
					writer.push_keyword("OWNER TO");
					writer.push_space();
					writer.push_identifier(&Iden::to_string(new_owner.as_ref()), |s| {
						self.escape_iden(s)
					});
				}
				// CockroachDB-specific operations are not supported in PostgreSQL
				DatabaseOperation::AddRegion(region) => {
					// For CockroachDB compatibility: ADD REGION 'region-name'
					writer.push_keyword("ADD REGION");
					writer.push_space();
					let escaped = region.replace('\'', "''");
					writer.push(&format!("'{}'", escaped));
				}
				DatabaseOperation::DropRegion(region) => {
					// For CockroachDB compatibility: DROP REGION 'region-name'
					writer.push_keyword("DROP REGION");
					writer.push_space();
					let escaped = region.replace('\'', "''");
					writer.push(&format!("'{}'", escaped));
				}
				DatabaseOperation::SetPrimaryRegion(region) => {
					// For CockroachDB compatibility: PRIMARY REGION 'region-name'
					writer.push_keyword("PRIMARY REGION");
					writer.push_space();
					let escaped = region.replace('\'', "''");
					writer.push(&format!("'{}'", escaped));
				}
				DatabaseOperation::ConfigureZone(zone_config) => {
					// For CockroachDB compatibility: CONFIGURE ZONE USING ...
					writer.push_keyword("CONFIGURE ZONE USING");
					writer.push_space();

					let mut parts = Vec::new();

					if let Some(num_replicas) = zone_config.num_replicas {
						parts.push(format!("num_replicas = {}", num_replicas));
					}

					if !zone_config.constraints.is_empty() {
						let constraints: Vec<String> = zone_config
							.constraints
							.iter()
							.map(ToString::to_string)
							.collect();
						parts.push(format!("constraints = '[{}]'", constraints.join(", ")));
					}

					if !zone_config.lease_preferences.is_empty() {
						let prefs: Vec<String> = zone_config
							.lease_preferences
							.iter()
							.map(|p| format!("[{}]", p))
							.collect();
						parts.push(format!("lease_preferences = '[{}]'", prefs.join(", ")));
					}

					writer.push(&parts.join(", "));
				}
			}
		}

		writer.finish()
	}

	fn build_drop_database(&self, stmt: &crate::query::DropDatabaseStatement) -> (String, Values) {
		use crate::types::Iden;

		let mut writer = SqlWriter::new();

		// DROP DATABASE
		writer.push_keyword("DROP DATABASE");

		// IF EXISTS
		if stmt.if_exists {
			writer.push_keyword("IF EXISTS");
		}

		// Database name
		if let Some(name) = &stmt.database_name {
			writer.push_space();
			writer.push_identifier(&Iden::to_string(name.as_ref()), |s| self.escape_iden(s));
		}

		// WITH (FORCE) - PostgreSQL 13+
		if stmt.force {
			writer.push_space();
			writer.push_keyword("WITH");
			writer.push(" (");
			writer.push("FORCE");
			writer.push(")");
		}

		writer.finish()
	}

	fn build_analyze(&self, stmt: &crate::query::AnalyzeStatement) -> (String, Values) {
		use crate::types::Iden;
		let mut writer = SqlWriter::new();

		writer.push_keyword("ANALYZE");

		if stmt.verbose {
			writer.push_keyword("VERBOSE");
		}

		// Tables and columns
		if !stmt.tables.is_empty() {
			writer.push_space();
			writer.push_list(&stmt.tables, ", ", |w, table| {
				w.push_identifier(&Iden::to_string(table.table.as_ref()), |s| {
					self.escape_iden(s)
				});
				if !table.columns.is_empty() {
					w.push(" (");
					w.push_list(&table.columns, ", ", |w2, col| {
						w2.push_identifier(&Iden::to_string(col.as_ref()), |s| self.escape_iden(s));
					});
					w.push(")");
				}
			});
		}

		writer.finish()
	}

	fn build_vacuum(&self, stmt: &crate::query::VacuumStatement) -> (String, Values) {
		use crate::types::Iden;
		let mut writer = SqlWriter::new();

		writer.push_keyword("VACUUM");

		// Options
		if stmt.full {
			writer.push_keyword("FULL");
		}
		if stmt.freeze {
			writer.push_keyword("FREEZE");
		}
		if stmt.verbose {
			writer.push_keyword("VERBOSE");
		}
		if stmt.analyze {
			writer.push_keyword("ANALYZE");
		}

		// Tables
		if !stmt.tables.is_empty() {
			writer.push_space();
			writer.push_list(&stmt.tables, ", ", |w, table| {
				w.push_identifier(&Iden::to_string(table.as_ref()), |s| self.escape_iden(s));
			});
		}

		writer.finish()
	}

	fn build_create_materialized_view(
		&self,
		stmt: &crate::query::CreateMaterializedViewStatement,
	) -> (String, Values) {
		self.build_create_materialized_view_with_writer(stmt, SqlWriter::new())
	}

	fn build_alter_materialized_view(
		&self,
		stmt: &crate::query::AlterMaterializedViewStatement,
	) -> (String, Values) {
		use crate::types::{Iden, MaterializedViewOperation};
		let mut writer = SqlWriter::new();

		writer.push_keyword("ALTER MATERIALIZED VIEW");

		// View name
		if let Some(ref name) = stmt.name {
			writer.push_space();
			writer.push_identifier(&Iden::to_string(name.as_ref()), |s| self.escape_iden(s));
		}

		// Operations
		for operation in &stmt.operations {
			writer.push_space();
			match operation {
				MaterializedViewOperation::Rename(new_name) => {
					writer.push_keyword("RENAME TO");
					writer.push_space();
					writer.push_identifier(&Iden::to_string(new_name.as_ref()), |s| {
						self.escape_iden(s)
					});
				}
				MaterializedViewOperation::OwnerTo(new_owner) => {
					writer.push_keyword("OWNER TO");
					writer.push_space();
					writer.push_identifier(&Iden::to_string(new_owner.as_ref()), |s| {
						self.escape_iden(s)
					});
				}
				MaterializedViewOperation::SetSchema(schema_name) => {
					writer.push_keyword("SET SCHEMA");
					writer.push_space();
					writer.push_identifier(&Iden::to_string(schema_name.as_ref()), |s| {
						self.escape_iden(s)
					});
				}
			}
		}

		writer.finish()
	}

	fn build_drop_materialized_view(
		&self,
		stmt: &crate::query::DropMaterializedViewStatement,
	) -> (String, Values) {
		use crate::types::Iden;
		let mut writer = SqlWriter::new();

		writer.push_keyword("DROP MATERIALIZED VIEW");

		// IF EXISTS
		if stmt.if_exists {
			writer.push_keyword("IF EXISTS");
		}

		// View names
		writer.push_space();
		writer.push_list(&stmt.names, ", ", |w, name| {
			w.push_identifier(&Iden::to_string(name.as_ref()), |s| self.escape_iden(s));
		});

		// CASCADE or RESTRICT
		if stmt.cascade {
			writer.push_keyword("CASCADE");
		} else if stmt.restrict {
			writer.push_keyword("RESTRICT");
		}

		writer.finish()
	}

	fn build_refresh_materialized_view(
		&self,
		stmt: &crate::query::RefreshMaterializedViewStatement,
	) -> (String, Values) {
		use crate::types::Iden;
		let mut writer = SqlWriter::new();

		writer.push_keyword("REFRESH MATERIALIZED VIEW");

		// CONCURRENTLY
		if stmt.concurrently {
			writer.push_keyword("CONCURRENTLY");
		}

		// View name
		if let Some(ref name) = stmt.name {
			writer.push_space();
			writer.push_identifier(&Iden::to_string(name.as_ref()), |s| self.escape_iden(s));
		}

		// WITH [NO] DATA
		if let Some(with_data) = stmt.with_data {
			writer.push_space();
			if with_data {
				writer.push_keyword("WITH DATA");
			} else {
				writer.push_keyword("WITH NO DATA");
			}
		}

		writer.finish()
	}

	fn build_create_procedure(
		&self,
		stmt: &crate::query::CreateProcedureStatement,
	) -> (String, Values) {
		use crate::types::{
			Iden,
			function::{FunctionBehavior, FunctionLanguage, FunctionSecurity},
		};

		let mut writer = SqlWriter::new();

		// CREATE [OR REPLACE] PROCEDURE
		writer.push_keyword("CREATE");
		if stmt.procedure_def.or_replace {
			writer.push_keyword("OR REPLACE");
		}
		writer.push_keyword("PROCEDURE");

		// Procedure name
		writer.push_space();
		writer.push_identifier(&Iden::to_string(stmt.procedure_def.name.as_ref()), |s| {
			self.escape_iden(s)
		});

		// Parameters (param1 type1, param2 type2, ...)
		writer.push("(");
		let mut first = true;
		for param in &stmt.procedure_def.parameters {
			if !first {
				writer.push(", ");
			}
			first = false;

			// Parameter mode (IN, OUT, INOUT, VARIADIC)
			if let Some(mode) = &param.mode {
				use crate::types::function::ParameterMode;
				match mode {
					ParameterMode::In => writer.push("IN "),
					ParameterMode::Out => writer.push("OUT "),
					ParameterMode::InOut => writer.push("INOUT "),
					ParameterMode::Variadic => writer.push("VARIADIC "),
				}
			}

			// Parameter name (optional)
			if let Some(name) = &param.name {
				writer.push_identifier(&Iden::to_string(name.as_ref()), |s| self.escape_iden(s));
				writer.push(" ");
			}

			// Parameter type
			if let Some(param_type) = &param.param_type {
				writer.push(param_type);
			}

			// Default value (optional)
			if let Some(default) = &param.default_value {
				writer.push(" DEFAULT ");
				writer.push(default);
			}
		}
		writer.push(")");

		// LANGUAGE
		if let Some(language) = &stmt.procedure_def.language {
			writer.push_keyword("LANGUAGE");
			writer.push_space();
			match language {
				FunctionLanguage::Sql => writer.push("SQL"),
				FunctionLanguage::PlPgSql => writer.push("PLPGSQL"),
				FunctionLanguage::C => writer.push("C"),
				FunctionLanguage::Custom(lang) => writer.push(lang),
			}
		}

		// Behavior (IMMUTABLE/STABLE/VOLATILE)
		if let Some(behavior) = &stmt.procedure_def.behavior {
			writer.push_space();
			match behavior {
				FunctionBehavior::Immutable => writer.push_keyword("IMMUTABLE"),
				FunctionBehavior::Stable => writer.push_keyword("STABLE"),
				FunctionBehavior::Volatile => writer.push_keyword("VOLATILE"),
			}
		}

		// Security (SECURITY DEFINER/INVOKER)
		if let Some(security) = &stmt.procedure_def.security {
			writer.push_space();
			match security {
				FunctionSecurity::Definer => writer.push_keyword("SECURITY DEFINER"),
				FunctionSecurity::Invoker => writer.push_keyword("SECURITY INVOKER"),
			}
		}

		// AS 'body'
		if let Some(body) = &stmt.procedure_def.body {
			writer.push_keyword("AS");
			writer.push_space();
			let delimiter = generate_safe_dollar_quote_delimiter(body);
			writer.push(&delimiter);
			writer.push(body);
			writer.push(&delimiter);
		}

		writer.finish()
	}

	fn build_alter_procedure(
		&self,
		stmt: &crate::query::AlterProcedureStatement,
	) -> (String, Values) {
		use crate::types::{
			Iden,
			function::{FunctionBehavior, FunctionSecurity},
			procedure::ProcedureOperation,
		};

		let mut writer = SqlWriter::new();

		// ALTER PROCEDURE
		writer.push_keyword("ALTER PROCEDURE");

		// Procedure name
		if let Some(name) = &stmt.name {
			writer.push_space();
			writer.push_identifier(&Iden::to_string(name.as_ref()), |s| self.escape_iden(s));
		}

		// Procedure signature (for overloaded procedures)
		if !stmt.parameters.is_empty() {
			writer.push("(");
			let mut first = true;
			for param in &stmt.parameters {
				if !first {
					writer.push(", ");
				}
				first = false;

				// Parameter name (optional in signature)
				if let Some(name) = &param.name {
					let name_str = Iden::to_string(name.as_ref());
					if !name_str.is_empty() {
						writer.push_identifier(&name_str, |s| self.escape_iden(s));
						writer.push(" ");
					}
				}

				// Parameter type
				if let Some(param_type) = &param.param_type {
					writer.push(param_type);
				}
			}
			writer.push(")");
		}

		// ALTER PROCEDURE operation
		if let Some(operation) = &stmt.operation {
			writer.push_space();
			match operation {
				ProcedureOperation::RenameTo(new_name) => {
					writer.push_keyword("RENAME TO");
					writer.push_space();
					writer.push_identifier(&Iden::to_string(new_name.as_ref()), |s| {
						self.escape_iden(s)
					});
				}
				ProcedureOperation::OwnerTo(new_owner) => {
					writer.push_keyword("OWNER TO");
					writer.push_space();
					writer.push_identifier(&Iden::to_string(new_owner.as_ref()), |s| {
						self.escape_iden(s)
					});
				}
				ProcedureOperation::SetSchema(new_schema) => {
					writer.push_keyword("SET SCHEMA");
					writer.push_space();
					writer.push_identifier(&Iden::to_string(new_schema.as_ref()), |s| {
						self.escape_iden(s)
					});
				}
				ProcedureOperation::SetBehavior(behavior) => match behavior {
					FunctionBehavior::Immutable => writer.push_keyword("IMMUTABLE"),
					FunctionBehavior::Stable => writer.push_keyword("STABLE"),
					FunctionBehavior::Volatile => writer.push_keyword("VOLATILE"),
				},
				ProcedureOperation::SetSecurity(security) => match security {
					FunctionSecurity::Definer => writer.push_keyword("SECURITY DEFINER"),
					FunctionSecurity::Invoker => writer.push_keyword("SECURITY INVOKER"),
				},
			}
		}

		writer.finish()
	}

	fn build_drop_procedure(
		&self,
		stmt: &crate::query::DropProcedureStatement,
	) -> (String, Values) {
		use crate::types::Iden;

		let mut writer = SqlWriter::new();

		// DROP PROCEDURE
		writer.push_keyword("DROP PROCEDURE");

		// IF EXISTS
		if stmt.if_exists {
			writer.push_keyword("IF EXISTS");
		}

		// Procedure name
		if let Some(name) = &stmt.name {
			writer.push_space();
			writer.push_identifier(&Iden::to_string(name.as_ref()), |s| self.escape_iden(s));
		}

		// Procedure signature (for overloaded procedures)
		if !stmt.parameters.is_empty() {
			writer.push("(");
			let mut first = true;
			for param in &stmt.parameters {
				if !first {
					writer.push(", ");
				}
				first = false;

				// Parameter name (optional in signature)
				if let Some(name) = &param.name {
					let name_str = Iden::to_string(name.as_ref());
					if !name_str.is_empty() {
						writer.push_identifier(&name_str, |s| self.escape_iden(s));
						writer.push(" ");
					}
				}

				// Parameter type
				if let Some(param_type) = &param.param_type {
					writer.push(param_type);
				}
			}
			writer.push(")");
		}

		// CASCADE
		if stmt.cascade {
			writer.push_keyword("CASCADE");
		}

		writer.finish()
	}
	//
	fn build_create_type(&self, stmt: &crate::query::CreateTypeStatement) -> (String, Values) {
		let mut writer = SqlWriter::new();

		writer.push_keyword("CREATE TYPE");
		writer.push_space();

		// Type name
		if let Some(name) = &stmt.name {
			writer.push_identifier(&name.to_string(), |s| self.escape_iden(s));
		}

		// Type definition
		if let Some(kind) = &stmt.kind {
			use crate::types::type_def::TypeKind;
			match kind {
				TypeKind::Enum { values } => {
					writer.push_space();
					writer.push_keyword("AS ENUM");
					writer.push_space();
					writer.push("(");
					writer.push_list(values, ", ", |w, value| {
						w.push("'");
						w.push(&value.replace('\'', "''"));
						w.push("'");
					});
					writer.push(")");
				}
				TypeKind::Composite { attributes } => {
					writer.push_space();
					writer.push_keyword("AS");
					writer.push_space();
					writer.push("(");
					writer.push_list(attributes, ", ", |w, (name, type_name)| {
						w.push_identifier(name, |s| self.escape_iden(s));
						w.push_space();
						w.push(type_name);
					});
					writer.push(")");
				}
				TypeKind::Domain {
					base_type,
					constraint,
					default,
					not_null,
				} => {
					writer.push_space();
					writer.push_keyword("AS");
					writer.push_space();
					writer.push(base_type);

					// DEFAULT clause
					if let Some(default_val) = default {
						writer.push_space();
						writer.push_keyword("DEFAULT");
						writer.push_space();
						writer.push(default_val);
					}

					// CONSTRAINT clause
					if let Some(check) = constraint {
						writer.push_space();
						writer.push(check);
					}

					// NOT NULL clause
					if *not_null {
						writer.push_space();
						writer.push_keyword("NOT NULL");
					}
				}
				TypeKind::Range {
					subtype,
					subtype_diff,
					canonical,
				} => {
					writer.push_space();
					writer.push_keyword("AS RANGE");
					writer.push_space();
					writer.push("(");
					writer.push("SUBTYPE = ");
					writer.push(subtype);

					// SUBTYPE_DIFF clause
					if let Some(diff_fn) = subtype_diff {
						writer.push(", SUBTYPE_DIFF = ");
						writer.push(diff_fn);
					}

					// CANONICAL clause
					if let Some(canonical_fn) = canonical {
						writer.push(", CANONICAL = ");
						writer.push(canonical_fn);
					}

					writer.push(")");
				}
			}
		}

		writer.finish()
	}

	fn build_alter_type(&self, stmt: &crate::query::AlterTypeStatement) -> (String, Values) {
		let mut writer = SqlWriter::new();

		writer.push_keyword("ALTER TYPE");
		writer.push_space();
		writer.push_identifier(&stmt.name.to_string(), |s| self.escape_iden(s));

		// Process operations
		for operation in &stmt.operations {
			writer.push_space();
			use crate::types::type_def::TypeOperation;
			match operation {
				TypeOperation::RenameTo(new_name) => {
					writer.push_keyword("RENAME TO");
					writer.push_space();
					writer.push_identifier(&new_name.to_string(), |s| self.escape_iden(s));
				}
				TypeOperation::OwnerTo(owner) => {
					writer.push_keyword("OWNER TO");
					writer.push_space();
					writer.push_identifier(&owner.to_string(), |s| self.escape_iden(s));
				}
				TypeOperation::SetSchema(schema) => {
					writer.push_keyword("SET SCHEMA");
					writer.push_space();
					writer.push_identifier(&schema.to_string(), |s| self.escape_iden(s));
				}
				TypeOperation::AddValue(value, position) => {
					writer.push_keyword("ADD VALUE");
					writer.push_space();
					writer.push("'");
					writer.push(&value.replace('\'', "''"));
					writer.push("'");

					if let Some(pos) = position {
						writer.push_space();
						writer.push_keyword("BEFORE");
						writer.push_space();
						writer.push("'");
						writer.push(&pos.replace('\'', "''"));
						writer.push("'");
					}
				}
				TypeOperation::RenameValue(old_value, new_value) => {
					writer.push_keyword("RENAME VALUE");
					writer.push_space();
					writer.push("'");
					writer.push(&old_value.replace('\'', "''"));
					writer.push("'");
					writer.push_space();
					writer.push_keyword("TO");
					writer.push_space();
					writer.push("'");
					writer.push(&new_value.replace('\'', "''"));
					writer.push("'");
				}
				TypeOperation::AddConstraint(name, check) => {
					writer.push_keyword("ADD CONSTRAINT");
					writer.push_space();
					writer.push_identifier(name, |s| self.escape_iden(s));
					writer.push_space();
					writer.push(check);
				}
				TypeOperation::DropConstraint(name, if_exists) => {
					writer.push_keyword("DROP CONSTRAINT");
					if *if_exists {
						writer.push_space();
						writer.push_keyword("IF EXISTS");
					}
					writer.push_space();
					writer.push_identifier(name, |s| self.escape_iden(s));
				}
				TypeOperation::SetDefault(value) => {
					writer.push_keyword("SET DEFAULT");
					writer.push_space();
					writer.push(value);
				}
				TypeOperation::DropDefault => {
					writer.push_keyword("DROP DEFAULT");
				}
				TypeOperation::SetNotNull => {
					writer.push_keyword("SET NOT NULL");
				}
				TypeOperation::DropNotNull => {
					writer.push_keyword("DROP NOT NULL");
				}
			}
		}

		writer.finish()
	}

	fn build_drop_type(&self, stmt: &crate::query::DropTypeStatement) -> (String, Values) {
		let mut writer = SqlWriter::new();

		writer.push_keyword("DROP TYPE");
		writer.push_space();

		// IF EXISTS clause
		if stmt.if_exists {
			writer.push_keyword("IF EXISTS");
			writer.push_space();
		}

		// Type name
		writer.push_identifier(&stmt.name.to_string(), |s| self.escape_iden(s));

		// CASCADE/RESTRICT clause
		if stmt.cascade {
			writer.push_space();
			writer.push_keyword("CASCADE");
		} else if stmt.restrict {
			writer.push_space();
			writer.push_keyword("RESTRICT");
		}

		writer.finish()
	}
}

// Helper methods for DDL operations
impl PostgresQueryBuilder {
	/// Convert ColumnType to PostgreSQL SQL type string
	///
	/// Note: The `self` parameter is used in recursive calls for Array types (e.g., INTEGER[]).
	/// The clippy::only_used_in_recursion warning is allowed because this is the intended design
	/// for handling nested array types, and keeping `self` maintains consistency with other
	/// backend implementations.
	#[allow(clippy::only_used_in_recursion)]
	fn column_type_to_sql(&self, col_type: &crate::types::ColumnType) -> String {
		use crate::types::ColumnType;
		match col_type {
			ColumnType::Char(len) => format!("CHAR({})", len.unwrap_or(1)),
			ColumnType::String(len) => {
				if let Some(l) = len {
					format!("VARCHAR({})", l)
				} else {
					"VARCHAR".to_string()
				}
			}
			ColumnType::Text => "TEXT".to_string(),
			ColumnType::TinyInteger => "SMALLINT".to_string(),
			ColumnType::SmallInteger => "SMALLINT".to_string(),
			ColumnType::Integer => "INTEGER".to_string(),
			ColumnType::BigInteger => "BIGINT".to_string(),
			ColumnType::Float => "REAL".to_string(),
			ColumnType::Double => "DOUBLE PRECISION".to_string(),
			ColumnType::Decimal(precision) => {
				// PostgreSQL uses NUMERIC as the canonical name (DECIMAL is an alias)
				if let Some((p, s)) = precision {
					format!("NUMERIC({}, {})", p, s)
				} else {
					"NUMERIC".to_string()
				}
			}
			ColumnType::DateTime => "TIMESTAMP".to_string(),
			ColumnType::Timestamp => "TIMESTAMP".to_string(),
			ColumnType::TimestampWithTimeZone => "TIMESTAMP WITH TIME ZONE".to_string(),
			ColumnType::Time => "TIME".to_string(),
			ColumnType::Date => "DATE".to_string(),
			ColumnType::Binary(_len) => {
				// PostgreSQL BYTEA does not support length modifiers
				"BYTEA".to_string()
			}
			ColumnType::VarBinary(_len) => {
				// PostgreSQL BYTEA does not support length modifiers
				"BYTEA".to_string()
			}
			ColumnType::Blob => "BYTEA".to_string(),
			ColumnType::Boolean => "BOOLEAN".to_string(),
			ColumnType::Json => "JSON".to_string(),
			ColumnType::Jsonb => "JSONB".to_string(),
			ColumnType::Uuid => "UUID".to_string(),
			ColumnType::Array(inner_type) => {
				format!("{}[]", self.column_type_to_sql(inner_type))
			}
			#[cfg(feature = "pgvector")]
			ColumnType::Vector(dimensions) => format!("vector({dimensions})"),
			ColumnType::Custom(name) => name.clone(),
		}
	}

	fn write_table_constraint(
		&self,
		writer: &mut SqlWriter,
		constraint: &crate::types::TableConstraint,
	) {
		use crate::types::TableConstraint;
		match constraint {
			TableConstraint::PrimaryKey { name, columns } => {
				if let Some(n) = name {
					writer.push_keyword("CONSTRAINT");
					writer.push_space();
					writer.push_identifier(&n.to_string(), |s| self.escape_iden(s));
					writer.push_space();
				}
				writer.push_keyword("PRIMARY KEY");
				writer.push_space();
				writer.push("(");
				writer.push_list(columns, ", ", |w, col| {
					w.push_identifier(&col.to_string(), |s| self.escape_iden(s));
				});
				writer.push(")");
			}
			TableConstraint::Unique { name, columns } => {
				if let Some(n) = name {
					writer.push_keyword("CONSTRAINT");
					writer.push_space();
					writer.push_identifier(&n.to_string(), |s| self.escape_iden(s));
					writer.push_space();
				}
				writer.push_keyword("UNIQUE");
				writer.push_space();
				writer.push("(");
				writer.push_list(columns, ", ", |w, col| {
					w.push_identifier(&col.to_string(), |s| self.escape_iden(s));
				});
				writer.push(")");
			}
			TableConstraint::ForeignKey {
				name,
				columns,
				ref_table,
				ref_columns,
				on_delete,
				on_update,
			} => {
				if let Some(n) = name {
					writer.push_keyword("CONSTRAINT");
					writer.push_space();
					writer.push_identifier(&n.to_string(), |s| self.escape_iden(s));
					writer.push_space();
				}
				writer.push_keyword("FOREIGN KEY");
				writer.push_space();
				writer.push("(");
				writer.push_list(columns, ", ", |w, col| {
					w.push_identifier(&col.to_string(), |s| self.escape_iden(s));
				});
				writer.push(")");
				writer.push_space();
				writer.push_keyword("REFERENCES");
				writer.push_space();
				self.write_table_ref(writer, ref_table);
				writer.push_space();
				writer.push("(");
				writer.push_list(ref_columns, ", ", |w, col| {
					w.push_identifier(&col.to_string(), |s| self.escape_iden(s));
				});
				writer.push(")");
				if let Some(action) = on_delete {
					writer.push_space();
					writer.push_keyword("ON DELETE");
					writer.push_space();
					writer.push_keyword(self.foreign_key_action_to_sql(action));
				}
				if let Some(action) = on_update {
					writer.push_space();
					writer.push_keyword("ON UPDATE");
					writer.push_space();
					writer.push_keyword(self.foreign_key_action_to_sql(action));
				}
			}
			TableConstraint::Check { name, expr } => {
				if let Some(n) = name {
					writer.push_keyword("CONSTRAINT");
					writer.push_space();
					writer.push_identifier(&n.to_string(), |s| self.escape_iden(s));
					writer.push_space();
				}
				writer.push_keyword("CHECK");
				writer.push_space();
				writer.push("(");
				self.write_simple_expr(writer, expr);
				writer.push(")");
			}
		}
	}

	fn foreign_key_action_to_sql(&self, action: &crate::types::ForeignKeyAction) -> &'static str {
		use crate::types::ForeignKeyAction;
		match action {
			ForeignKeyAction::Restrict => "RESTRICT",
			ForeignKeyAction::Cascade => "CASCADE",
			ForeignKeyAction::SetNull => "SET NULL",
			ForeignKeyAction::SetDefault => "SET DEFAULT",
			ForeignKeyAction::NoAction => "NO ACTION",
		}
	}

	fn index_method_to_sql(&self, method: &crate::query::IndexMethod) -> &'static str {
		use crate::query::IndexMethod;
		match method {
			IndexMethod::BTree => "BTREE",
			IndexMethod::Hash => "HASH",
			IndexMethod::Gist => "GIST",
			IndexMethod::Gin => "GIN",
			IndexMethod::Brin => "BRIN",
			IndexMethod::FullText => "GIN", // PostgreSQL uses GIN for full-text search
			IndexMethod::Spatial => "GIST", // PostgreSQL uses GIST for spatial indexes
			IndexMethod::Hnsw => "HNSW",
			IndexMethod::Ivfflat => "IVFFLAT",
		}
	}
}

impl PostgresQueryBuilder {
	/// Format a role specification for PostgreSQL
	///
	/// # Arguments
	///
	/// * `spec` - The role specification to format
	///
	pub(super) fn render_grant(&self, stmt: &crate::dcl::GrantStatement) -> (String, Values) {
		let mut writer = SqlWriter::new();

		writer.push("GRANT");
		writer.push_space();
		self.push_privilege_specs(&mut writer, &stmt.privileges);

		writer.push_keyword("ON");
		writer.push_space();
		writer.push(stmt.object_type.as_sql());
		writer.push_space();
		writer.push_list(&stmt.objects, ", ", |w, obj| {
			self.push_object_name(w, obj);
		});

		writer.push_keyword("TO");
		writer.push_space();
		writer.push_list(&stmt.grantees, ", ", |w, grantee| {
			self.push_grantee(w, grantee);
		});

		if stmt.with_grant_option {
			writer.push_keyword("WITH GRANT OPTION");
		}

		if let Some(grantor) = &stmt.granted_by {
			writer.push_keyword("GRANTED BY");
			writer.push_space();
			self.push_role_specification(&mut writer, grantor);
		}

		writer.finish()
	}

	pub(super) fn render_revoke(&self, stmt: &crate::dcl::RevokeStatement) -> (String, Values) {
		let mut writer = SqlWriter::new();

		writer.push("REVOKE");
		writer.push_space();
		if stmt.grant_option_for {
			writer.push("GRANT OPTION FOR");
			writer.push_space();
		}

		self.push_privilege_specs(&mut writer, &stmt.privileges);

		writer.push_keyword("ON");
		writer.push_space();
		writer.push(stmt.object_type.as_sql());
		writer.push_space();
		writer.push_list(&stmt.objects, ", ", |w, obj| {
			self.push_object_name(w, obj);
		});

		writer.push_keyword("FROM");
		writer.push_space();
		writer.push_list(&stmt.grantees, ", ", |w, grantee| {
			self.push_grantee(w, grantee);
		});

		if stmt.cascade {
			writer.push_keyword("CASCADE");
		}

		writer.finish()
	}

	pub(super) fn render_alter_default_privileges(
		&self,
		stmt: &crate::dcl::AlterDefaultPrivilegesStatement,
	) -> (String, Values) {
		use crate::dcl::DefaultPrivilegeAction;

		let Some(object) = stmt.object else {
			unreachable!("validated ALTER DEFAULT PRIVILEGES always sets an object kind")
		};
		let mut writer = SqlWriter::new();
		writer.push("ALTER DEFAULT PRIVILEGES");

		if !stmt.target_roles.is_empty() {
			writer.push_keyword("FOR ROLE");
			writer.push_space();
			writer.push_list(&stmt.target_roles, ", ", |w, role| {
				self.push_role_specification(w, role);
			});
		}

		if !stmt.schemas.is_empty() {
			writer.push_keyword("IN SCHEMA");
			writer.push_space();
			writer.push_list(&stmt.schemas, ", ", |w, schema| {
				w.push_identifier(&schema.to_string(), |s| self.escape_iden(s));
			});
		}

		match stmt.action {
			DefaultPrivilegeAction::Grant { .. } => writer.push_keyword("GRANT"),
			DefaultPrivilegeAction::Revoke {
				grant_option_for, ..
			} => {
				writer.push_keyword("REVOKE");
				if grant_option_for {
					writer.push_keyword("GRANT OPTION FOR");
				}
			}
		}
		writer.push_space();
		writer.push_list(&stmt.privileges, ", ", |w, privilege| {
			w.push(privilege.as_sql());
		});

		writer.push_keyword("ON");
		writer.push_space();
		writer.push(object.as_sql());

		match stmt.action {
			DefaultPrivilegeAction::Grant { .. } => writer.push_keyword("TO"),
			DefaultPrivilegeAction::Revoke { .. } => writer.push_keyword("FROM"),
		}
		writer.push_space();
		writer.push_list(&stmt.grantees, ", ", |w, grantee| {
			self.push_grantee(w, grantee);
		});

		match stmt.action {
			DefaultPrivilegeAction::Grant {
				with_grant_option: true,
			} => writer.push_keyword("WITH GRANT OPTION"),
			DefaultPrivilegeAction::Revoke { cascade: true, .. } => {
				writer.push_keyword("CASCADE");
			}
			_ => {}
		}

		writer.finish()
	}

	pub(super) fn render_grant_role(
		&self,
		stmt: &crate::dcl::GrantRoleStatement,
	) -> (String, Values) {
		let mut writer = SqlWriter::new();

		writer.push("GRANT");
		writer.push_space();
		writer.push_list(&stmt.roles, ", ", |w, role| {
			w.push_identifier(role, |s| self.escape_iden(s));
		});

		writer.push_keyword("TO");
		writer.push_space();
		writer.push_list(&stmt.grantees, ", ", |w, grantee| {
			self.push_role_grantee(w, grantee);
		});

		if stmt.with_admin_option {
			writer.push_keyword("WITH ADMIN OPTION");
		}

		if let Some(ref grantor) = stmt.granted_by {
			writer.push_keyword("GRANTED BY");
			writer.push_space();
			self.push_role_specification(&mut writer, grantor);
		}

		writer.finish()
	}

	pub(super) fn render_revoke_role(
		&self,
		stmt: &crate::dcl::RevokeRoleStatement,
	) -> (String, Values) {
		use crate::dcl::DropBehavior;

		let mut writer = SqlWriter::new();

		writer.push("REVOKE");
		writer.push_space();
		if stmt.admin_option_for {
			writer.push("ADMIN OPTION FOR");
			writer.push_space();
		}

		writer.push_list(&stmt.roles, ", ", |w, role| {
			w.push_identifier(role, |s| self.escape_iden(s));
		});

		writer.push_keyword("FROM");
		writer.push_space();
		writer.push_list(&stmt.grantees, ", ", |w, grantee| {
			self.push_role_grantee(w, grantee);
		});

		if let Some(ref grantor) = stmt.granted_by {
			writer.push_keyword("GRANTED BY");
			writer.push_space();
			self.push_role_specification(&mut writer, grantor);
		}

		if let Some(behavior) = stmt.drop_behavior {
			match behavior {
				DropBehavior::Cascade => writer.push_keyword("CASCADE"),
				DropBehavior::Restrict => writer.push_keyword("RESTRICT"),
			}
		}

		writer.finish()
	}

	pub(super) fn render_create_role(
		&self,
		stmt: &crate::dcl::CreateRoleStatement,
	) -> (String, Values) {
		let mut writer = SqlWriter::new();

		writer.push("CREATE ROLE");
		writer.push_space();
		if stmt.if_not_exists {
			writer.push("IF NOT EXISTS");
			writer.push_space();
		}
		writer.push_identifier(&stmt.role_name, |s| self.escape_iden(s));

		if !stmt.attributes.is_empty() {
			writer.push_keyword("WITH");
			self.push_role_attributes(&mut writer, &stmt.attributes);
		}

		writer.finish()
	}

	pub(super) fn render_drop_role(
		&self,
		stmt: &crate::dcl::DropRoleStatement,
	) -> (String, Values) {
		let mut writer = SqlWriter::new();

		writer.push("DROP ROLE");
		writer.push_space();
		if stmt.if_exists {
			writer.push("IF EXISTS");
			writer.push_space();
		}

		writer.push_list(&stmt.role_names, ", ", |w, role_name| {
			w.push_identifier(role_name, |s| self.escape_iden(s));
		});

		writer.finish()
	}

	pub(super) fn render_alter_role(
		&self,
		stmt: &crate::dcl::AlterRoleStatement,
	) -> (String, Values) {
		let mut writer = SqlWriter::new();

		if let Some(ref new_name) = stmt.rename_to {
			writer.push("ALTER ROLE");
			writer.push_space();
			writer.push_identifier(&stmt.role_name, |s| self.escape_iden(s));
			writer.push_keyword("RENAME TO");
			writer.push_space();
			writer.push_identifier(new_name, |s| self.escape_iden(s));
			return writer.finish();
		}

		writer.push("ALTER ROLE");
		writer.push_space();
		writer.push_identifier(&stmt.role_name, |s| self.escape_iden(s));

		if !stmt.attributes.is_empty() {
			writer.push_keyword("WITH");
			self.push_role_attributes(&mut writer, &stmt.attributes);
		}

		writer.finish()
	}

	pub(super) fn render_create_user(
		&self,
		stmt: &crate::dcl::CreateUserStatement,
	) -> (String, Values) {
		use crate::dcl::{CreateRoleStatement, RoleAttribute, UserTarget};

		let UserTarget::User(user_name) = &stmt.user_name else {
			unreachable!("validated PostgreSQL/CockroachDB CREATE USER rejects user@host accounts")
		};

		let mut create_role = CreateRoleStatement::new()
			.role(user_name)
			.if_not_exists(stmt.if_not_exists)
			.attribute(RoleAttribute::Login);
		for attr in &stmt.attributes {
			create_role = create_role.attribute(attr.clone());
		}

		self.render_create_role(&create_role)
	}

	pub(super) fn render_drop_user(
		&self,
		stmt: &crate::dcl::DropUserStatement,
	) -> (String, Values) {
		use crate::dcl::{DropRoleStatement, UserTarget};

		let mut drop_role = DropRoleStatement::new();
		drop_role.role_names = stmt
			.user_names
			.iter()
			.map(|target| match target {
				UserTarget::User(name) => name.clone(),
				UserTarget::Account { .. } => {
					unreachable!(
						"validated PostgreSQL/CockroachDB DROP USER rejects user@host accounts"
					)
				}
			})
			.collect();
		drop_role.if_exists = stmt.if_exists;

		self.render_drop_role(&drop_role)
	}

	pub(super) fn render_alter_user(
		&self,
		stmt: &crate::dcl::AlterUserStatement,
	) -> (String, Values) {
		use crate::dcl::{AlterRoleStatement, UserTarget};

		let UserTarget::User(user_name) = &stmt.user_name else {
			unreachable!("validated PostgreSQL/CockroachDB ALTER USER rejects user@host accounts")
		};

		let mut alter_role = AlterRoleStatement::new().role(user_name);
		for attr in &stmt.attributes {
			alter_role = alter_role.attribute(attr.clone());
		}

		self.render_alter_role(&alter_role)
	}

	pub(super) fn render_set_role(&self, stmt: &crate::dcl::SetRoleStatement) -> (String, Values) {
		use crate::dcl::RoleTarget;

		let mut writer = SqlWriter::new();
		writer.push("SET ROLE");
		writer.push_space();

		match &stmt.target {
			Some(RoleTarget::Named(name)) => {
				writer.push_identifier(name, |s| self.escape_iden(s));
			}
			Some(RoleTarget::None) => {
				writer.push("NONE");
			}
			_ => {
				unreachable!("validated PostgreSQL/CockroachDB SET ROLE only accepts Named or None")
			}
		}

		writer.finish()
	}

	pub(super) fn render_reset_role(
		&self,
		_stmt: &crate::dcl::ResetRoleStatement,
	) -> (String, Values) {
		let mut writer = SqlWriter::new();
		writer.push("RESET ROLE");
		writer.finish()
	}

	/// Write a DCL [`crate::dcl::ObjectName`], quoting each identifier part separately.
	fn push_object_name(&self, writer: &mut SqlWriter, obj: &crate::dcl::ObjectName) {
		match obj {
			crate::dcl::ObjectName::Unqualified(name) => {
				writer.push_identifier(&name.to_string(), |s| self.escape_iden(s));
			}
			crate::dcl::ObjectName::Qualified(namespace, name) => {
				writer.push_identifier(&namespace.to_string(), |s| self.escape_iden(s));
				writer.push(".");
				writer.push_identifier(&name.to_string(), |s| self.escape_iden(s));
			}
			crate::dcl::ObjectName::DatabasePattern(_) => {
				unreachable!(
					"validated PostgreSQL/CockroachDB GRANT/REVOKE rejects database wildcard patterns"
				)
			}
		}
	}

	/// Write GRANT/REVOKE privileges, each followed by its column list.
	fn push_privilege_specs(&self, writer: &mut SqlWriter, specs: &[crate::dcl::PrivilegeSpec]) {
		writer.push_list(specs, ", ", |w, spec| {
			w.push(spec.privilege().as_sql());
			if let Some(columns) = spec.columns() {
				w.push(" (");
				w.push_list(columns, ", ", |w, column| {
					w.push_identifier(&column.to_string(), |s| self.escape_iden(s));
				});
				w.push(")");
			}
		});
	}

	/// Write a role specification, quoting role names.
	fn push_role_specification(
		&self,
		writer: &mut SqlWriter,
		spec: &crate::dcl::RoleSpecification,
	) {
		use crate::dcl::RoleSpecification;

		match spec {
			RoleSpecification::RoleName(name) => {
				writer.push_identifier(name, |s| self.escape_iden(s));
			}
			RoleSpecification::CurrentRole => writer.push("CURRENT_ROLE"),
			RoleSpecification::CurrentUser => writer.push("CURRENT_USER"),
			RoleSpecification::SessionUser => writer.push("SESSION_USER"),
		}
	}

	/// Write a role membership grantee, quoting role names.
	fn push_role_grantee(&self, writer: &mut SqlWriter, grantee: &crate::dcl::RoleGrantee) {
		use crate::dcl::RoleGrantee;

		match grantee {
			RoleGrantee::Role(name) => writer.push_identifier(name, |s| self.escape_iden(s)),
			RoleGrantee::CurrentRole => writer.push("CURRENT_ROLE"),
			RoleGrantee::CurrentUser => writer.push("CURRENT_USER"),
			RoleGrantee::SessionUser => writer.push("SESSION_USER"),
			RoleGrantee::User(_, _) => {
				unreachable!(
					"validated PostgreSQL/CockroachDB role grant/revoke rejects user@host grantees"
				)
			}
		}
	}

	/// Write a privilege grantee, quoting role names.
	fn push_grantee(&self, writer: &mut SqlWriter, grantee: &crate::dcl::Grantee) {
		use crate::dcl::Grantee;

		match grantee {
			Grantee::Role(name) => writer.push_identifier(name, |s| self.escape_iden(s)),
			Grantee::Public => writer.push("PUBLIC"),
			Grantee::CurrentRole => writer.push("CURRENT_ROLE"),
			Grantee::CurrentUser => writer.push("CURRENT_USER"),
			Grantee::SessionUser => writer.push("SESSION_USER"),
			Grantee::User(_, _) => {
				unreachable!("validated PostgreSQL/CockroachDB DCL rejects user@host grantees")
			}
		}
	}

	/// Write PostgreSQL role attributes for CREATE ROLE / ALTER ROLE.
	fn push_role_attributes(
		&self,
		writer: &mut SqlWriter,
		attributes: &[crate::dcl::RoleAttribute],
	) {
		use crate::dcl::RoleAttribute;
		use crate::value::Value;

		for attr in attributes {
			writer.push_space();
			match attr {
				RoleAttribute::SuperUser => writer.push("SUPERUSER"),
				RoleAttribute::NoSuperUser => writer.push("NOSUPERUSER"),
				RoleAttribute::CreateDb => writer.push("CREATEDB"),
				RoleAttribute::NoCreateDb => writer.push("NOCREATEDB"),
				RoleAttribute::CreateRole => writer.push("CREATEROLE"),
				RoleAttribute::NoCreateRole => writer.push("NOCREATEROLE"),
				RoleAttribute::Inherit => writer.push("INHERIT"),
				RoleAttribute::NoInherit => writer.push("NOINHERIT"),
				RoleAttribute::Login => writer.push("LOGIN"),
				RoleAttribute::NoLogin => writer.push("NOLOGIN"),
				RoleAttribute::Replication => writer.push("REPLICATION"),
				RoleAttribute::NoReplication => writer.push("NOREPLICATION"),
				RoleAttribute::BypassRls => writer.push("BYPASSRLS"),
				RoleAttribute::NoBypassRls => writer.push("NOBYPASSRLS"),
				RoleAttribute::ConnectionLimit(limit) => {
					writer.push("CONNECTION LIMIT");
					writer.push_space();
					writer.push(&limit.to_string());
				}
				RoleAttribute::Password(pwd) => {
					writer.push("PASSWORD");
					writer.push_space();
					writer.push_value(Value::String(Some(Box::new(pwd.clone()))), |i| {
						self.placeholder(i)
					});
				}
				RoleAttribute::EncryptedPassword(pwd) => {
					writer.push("ENCRYPTED PASSWORD");
					writer.push_space();
					writer.push_value(Value::String(Some(Box::new(pwd.clone()))), |i| {
						self.placeholder(i)
					});
				}
				RoleAttribute::UnencryptedPassword(pwd) => {
					writer.push("UNENCRYPTED PASSWORD");
					writer.push_space();
					writer.push_value(Value::String(Some(Box::new(pwd.clone()))), |i| {
						self.placeholder(i)
					});
				}
				RoleAttribute::ValidUntil(timestamp) => {
					// PostgreSQL VALID UNTIL requires a string constant (Sconst),
					// not a bind parameter. Use inline literal with single-quote escaping.
					let escaped = timestamp.replace('\'', "''");
					writer.push("VALID UNTIL");
					writer.push_space();
					writer.push(&format!("'{}'", escaped));
				}
				RoleAttribute::InRole(roles) => {
					writer.push("IN ROLE");
					writer.push_space();
					writer.push_list(roles, ", ", |w, role| {
						w.push_identifier(role, |s| self.escape_iden(s));
					});
				}
				RoleAttribute::Role(roles) => {
					writer.push("ROLE");
					writer.push_space();
					writer.push_list(roles, ", ", |w, role| {
						w.push_identifier(role, |s| self.escape_iden(s));
					});
				}
				RoleAttribute::Admin(roles) => {
					writer.push("ADMIN");
					writer.push_space();
					writer.push_list(roles, ", ", |w, role| {
						w.push_identifier(role, |s| self.escape_iden(s));
					});
				}
			}
		}
	}
}

/// Collect all dollar-quote delimiters present in the body text.
///
/// A dollar-quote delimiter in PostgreSQL has the form `$tag$` where `tag` is
/// either empty or consists of `[a-zA-Z0-9_]` characters not starting with a
/// digit. This function scans the body and returns the set of all such
/// delimiters (including the surrounding `$` signs).
///
/// Using exact delimiter boundary detection instead of substring matching
/// prevents false positives (e.g. `$100` is not a delimiter) and false
/// negatives (e.g. partial overlap with candidate delimiter tags).
fn collect_dollar_quote_delimiters(body: &str) -> std::collections::HashSet<String> {
	let mut delimiters = std::collections::HashSet::new();
	let bytes = body.as_bytes();
	let len = bytes.len();
	let mut i = 0;

	while i < len {
		if bytes[i] == b'$' {
			// Found a '$', try to parse a dollar-quote delimiter
			let start = i;
			i += 1;

			// Empty tag: `$$`
			if i < len && bytes[i] == b'$' {
				delimiters.insert("$$".to_string());
				i += 1;
				continue;
			}

			// Non-empty tag: tag must match [a-zA-Z_][a-zA-Z0-9_]*
			if i < len && (bytes[i].is_ascii_alphabetic() || bytes[i] == b'_') {
				let tag_start = i;
				i += 1;
				while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
					i += 1;
				}
				// Check for closing '$'
				if i < len && bytes[i] == b'$' {
					let delimiter = &body[start..=i];
					delimiters.insert(delimiter.to_string());
					i += 1;
					continue;
				}
				// Not a valid delimiter, continue from after the initial '$'
				i = tag_start;
				continue;
			}

			// '$' followed by a digit or other non-tag character -- not a delimiter
			continue;
		}
		i += 1;
	}

	delimiters
}

/// Generate a safe dollar-quote delimiter that does not appear in the body.
///
/// PostgreSQL dollar-quoting uses `$$` as the default delimiter. If the function
/// body contains `$$`, an attacker could break out of the dollar-quoted string.
/// This function scans for all dollar-quote delimiter patterns in the body and
/// generates a unique delimiter that does not conflict with any of them.
fn generate_safe_dollar_quote_delimiter(body: &str) -> String {
	let existing = collect_dollar_quote_delimiters(body);

	if !existing.contains("$$") {
		return "$$".to_string();
	}

	// Try numbered delimiters: $body_0$, $body_1$, ...
	for i in 0u64.. {
		let candidate = format!("$body_{}$", i);
		if !existing.contains(&candidate) {
			return candidate;
		}
	}

	// Unreachable in practice, but satisfy the compiler
	"$$".to_string()
}

impl crate::query::QueryBuilderTrait for PostgresQueryBuilder {
	fn placeholder(&self) -> (&str, bool) {
		("$", true)
	}

	fn quote_char(&self) -> char {
		'"'
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	#[cfg(feature = "pgvector")]
	use crate::types::{BinOper, PgBinOper};
	use crate::{
		expr::{Expr, ExprTrait, Func, SimpleExpr, TemporalTruncKind, TemporalTruncOutput},
		query::{LockType, Query},
		types::{Alias, ColumnDef, IntoIden},
		value::Value,
	};
	use rstest::rstest;

	#[test]
	fn checked_select_rejects_row_locking_with_group_by_or_having() {
		let builder = PostgresQueryBuilder::new();
		let mut grouped = Query::select();
		grouped
			.column("account_id")
			.from("ledger_entries")
			.group_by_col("account_id")
			.lock(LockType::Update);
		assert_eq!(
			builder.build_select_checked(&grouped),
			Err(crate::QueryBuildError::UnsupportedBackendFeature {
				feature: "row locking with GROUP BY or HAVING queries",
				backend: "PostgreSQL",
			})
		);

		let mut having = Query::select();
		having
			.column("account_id")
			.from("ledger_entries")
			.and_having(Expr::col("account_id").gt(0))
			.lock(LockType::Update);
		assert_eq!(
			builder.build_select_checked(&having),
			Err(crate::QueryBuildError::UnsupportedBackendFeature {
				feature: "row locking with GROUP BY or HAVING queries",
				backend: "PostgreSQL",
			})
		);

		let mut empty_any_having = Query::select();
		empty_any_having
			.column("account_id")
			.from("ledger_entries")
			.cond_having(Condition::any())
			.lock(LockType::Update);
		assert_eq!(
			builder.build_select_checked(&empty_any_having),
			Err(crate::QueryBuildError::UnsupportedBackendFeature {
				feature: "row locking with GROUP BY or HAVING queries",
				backend: "PostgreSQL",
			})
		);

		let mut empty_all_having = Query::select();
		empty_all_having
			.column("account_id")
			.from("ledger_entries")
			.cond_having(Condition::all())
			.lock(LockType::Update);
		assert_eq!(
			builder.build_select_checked(&empty_all_having),
			Ok((
				r#"SELECT "account_id" FROM "ledger_entries" FOR UPDATE"#.to_string(),
				Values(vec![]),
			))
		);
	}

	#[test]
	fn checked_select_rejects_row_locking_with_aggregate_projection() {
		let builder = PostgresQueryBuilder::new();
		let mut statement = Query::select();
		statement
			.expr(Func::count(Expr::col("id").into_simple_expr()))
			.from("accounts")
			.lock(LockType::Update);

		assert_eq!(
			builder.build_select_checked(&statement),
			Err(crate::QueryBuildError::UnsupportedBackendFeature {
				feature: "row locking with aggregate queries",
				backend: "PostgreSQL",
			})
		);
	}

	#[test]
	fn checked_select_rejects_row_locking_with_window_projection() {
		let builder = PostgresQueryBuilder::new();
		let mut statement = Query::select();
		statement
			.expr(Expr::row_number().over(crate::types::WindowStatement::default()))
			.from("accounts")
			.lock(LockType::Update);

		assert_eq!(
			builder.build_select_checked(&statement),
			Err(crate::QueryBuildError::UnsupportedBackendFeature {
				feature: "row locking with window-function queries",
				backend: "PostgreSQL",
			})
		);
	}

	#[test]
	fn checked_select_rejects_lock_targets_on_nullable_outer_join_sides() {
		let builder = PostgresQueryBuilder::new();
		let mut statement = Query::select();
		statement
			.column(("parents", "id"))
			.from("parents")
			.left_join(
				"children",
				Expr::col(("parents", "id")).equals(("children", "parent_id")),
			)
			.lock_tables(["children"]);

		assert_eq!(
			builder.build_select_checked(&statement),
			Err(crate::QueryBuildError::UnsupportedBackendFeature {
				feature: "row lock target on nullable outer-join side",
				backend: "PostgreSQL",
			})
		);
	}

	#[test]
	fn checked_select_rejects_targetless_locking_across_outer_joins() {
		let builder = PostgresQueryBuilder::new();
		let mut statement = Query::select();
		statement
			.column(("parents", "id"))
			.from("parents")
			.left_join(
				"children",
				Expr::col(("parents", "id")).equals(("children", "parent_id")),
			)
			.lock(LockType::Update);

		assert_eq!(
			builder.build_select_checked(&statement),
			Err(crate::QueryBuildError::UnsupportedBackendFeature {
				feature: "row locking across outer joins without explicit targets",
				backend: "PostgreSQL",
			})
		);
	}

	#[test]
	fn checked_dml_rejects_nested_locked_selects() {
		let builder = PostgresQueryBuilder::new();
		let mut source = Query::select();
		source.column("id").from("accounts").lock(LockType::Update);
		let insert = Query::insert()
			.into_table("archive")
			.columns(["account_id"])
			.from_subquery(source.to_owned())
			.to_owned();

		assert!(builder.build_insert_checked(&insert).is_ok());

		let mut invalid_source = Query::select();
		invalid_source
			.expr(Func::count(Expr::col("id").into_simple_expr()))
			.from("accounts")
			.lock(LockType::Update);
		let invalid_insert = Query::insert()
			.into_table("archive")
			.columns(["account_id"])
			.from_subquery(invalid_source.to_owned())
			.to_owned();

		assert_eq!(
			builder.build_insert_checked(&invalid_insert),
			Err(crate::QueryBuildError::UnsupportedBackendFeature {
				feature: "row locking with aggregate queries",
				backend: "PostgreSQL",
			})
		);

		let update = Query::update()
			.table("archive")
			.value_expr("account_id", Expr::subquery(invalid_source.clone()))
			.to_owned();
		assert_eq!(
			builder.build_update_checked(&update),
			Err(crate::QueryBuildError::UnsupportedBackendFeature {
				feature: "row locking with aggregate queries",
				backend: "PostgreSQL",
			})
		);

		let delete = Query::delete()
			.from_table("archive")
			.and_where(Expr::exists(invalid_source))
			.to_owned();
		assert_eq!(
			builder.build_delete_checked(&delete),
			Err(crate::QueryBuildError::UnsupportedBackendFeature {
				feature: "row locking with aggregate queries",
				backend: "PostgreSQL",
			})
		);
	}

	#[test]
	fn test_escape_identifier() {
		let builder = PostgresQueryBuilder::new();
		assert_eq!(builder.escape_identifier("user"), "\"user\"");
		assert_eq!(builder.escape_identifier("table_name"), "\"table_name\"");
	}

	#[test]
	fn test_escape_identifier_with_quotes() {
		let builder = PostgresQueryBuilder::new();
		assert_eq!(builder.escape_identifier("user\"name"), "\"user\"\"name\"");
	}

	#[test]
	fn test_format_placeholder() {
		let builder = PostgresQueryBuilder::new();
		assert_eq!(builder.format_placeholder(1), "$1");
		assert_eq!(builder.format_placeholder(2), "$2");
		assert_eq!(builder.format_placeholder(10), "$10");
	}

	#[test]
	fn test_select_basic() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("id").column("name").from("users");

		let (sql, values) = builder.build_select(&stmt);
		assert_eq!(sql, "SELECT \"id\", \"name\" FROM \"users\"");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_checked_select_rejects_direct_invalid_temporal_date_truncation() {
		let mut stmt = Query::select();
		stmt.expr(SimpleExpr::TemporalTrunc {
			expr: Box::new(Expr::col("occurred_on").into_simple_expr()),
			kind: TemporalTruncKind::Hour,
			time_zone: None,
			output: TemporalTruncOutput::Date,
		})
		.from("events");

		let error = PostgresQueryBuilder
			.build_select_checked(&stmt.to_owned())
			.expect_err("PostgreSQL must reject hourly date truncation");

		assert!(matches!(
			error,
			crate::QueryBuildError::InvalidTemporalTruncation {
				kind: "hour",
				output: "date"
			}
		));
	}

	#[rstest]
	fn checked_ddl_builders_reject_direct_invalid_temporal_date_truncation() {
		let invalid_projection = SimpleExpr::TemporalTrunc {
			expr: Box::new(Expr::col("occurred_on").into_simple_expr()),
			kind: TemporalTruncKind::Hour,
			time_zone: None,
			output: TemporalTruncOutput::Date,
		};
		let mut create = Query::create_table();
		create.table("events").col(
			ColumnDef::new("bucket")
				.date()
				.default(invalid_projection.clone()),
		);
		let mut alter = Query::alter_table();
		alter
			.table("events")
			.add_column(ColumnDef::new("bucket").date().default(invalid_projection));

		let expected_error = crate::QueryBuildError::InvalidTemporalTruncation {
			kind: "hour",
			output: "date",
		};
		assert_eq!(
			PostgresQueryBuilder.build_create_table_checked(&create),
			Err(expected_error.clone())
		);
		assert_eq!(
			PostgresQueryBuilder.build_alter_table_checked(&alter),
			Err(expected_error)
		);
	}

	#[test]
	fn test_select_asterisk() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.from("users");

		let (sql, values) = builder.build_select(&stmt);
		assert_eq!(sql, "SELECT * FROM \"users\"");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_select_with_where() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("id")
			.from("users")
			.and_where(Expr::col("active").eq(true));

		let (sql, _values) = builder.build_select(&stmt);
		// Note: The exact WHERE clause format depends on Expr implementation
		assert!(sql.contains("SELECT"));
		assert!(sql.contains("FROM"));
		assert!(sql.contains("WHERE"));
	}

	#[test]
	fn test_select_with_limit_offset() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("id").from("users").limit(10).offset(20);

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("SELECT"));
		assert!(sql.contains("FROM"));
		assert!(sql.contains("LIMIT"));
		assert!(sql.contains("OFFSET"));
		assert_eq!(values.len(), 2);
	}

	#[test]
	fn test_insert_basic() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::insert();
		stmt.into_table("users")
			.columns(["name", "email"])
			.values_panic(["Alice", "alice@example.com"]);

		let (sql, values) = builder.build_insert(&stmt);
		assert_eq!(
			sql,
			"INSERT INTO \"users\" (\"name\", \"email\") VALUES ($1, $2)"
		);
		assert_eq!(values.len(), 2);
	}

	#[test]
	fn test_insert_overriding_system_value() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::insert();
		stmt.into_table("users")
			.columns(["id", "name"])
			.values_panic(vec![Value::from(1), Value::from("Alice")])
			.overriding_system_value();

		let (sql, values) = builder.build_insert(&stmt);
		assert_eq!(
			sql,
			"INSERT INTO \"users\" (\"id\", \"name\") OVERRIDING SYSTEM VALUE VALUES ($1, $2)"
		);
		assert_eq!(values.len(), 2);
	}

	#[test]
	fn test_insert_multiple_rows() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::insert();
		stmt.into_table("users")
			.columns(["name", "email"])
			.values_panic(["Alice", "alice@example.com"])
			.values_panic(["Bob", "bob@example.com"]);

		let (sql, values) = builder.build_insert(&stmt);
		assert_eq!(
			sql,
			"INSERT INTO \"users\" (\"name\", \"email\") VALUES ($1, $2), ($3, $4)"
		);
		assert_eq!(values.len(), 4);
	}

	#[test]
	fn test_insert_with_returning() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::insert();
		stmt.into_table("users")
			.columns(["name"])
			.values_panic(["Alice"])
			.returning(["id", "created_at"]);

		let (sql, values) = builder.build_insert(&stmt);
		assert!(sql.contains("INSERT INTO"));
		assert!(sql.contains("VALUES"));
		assert!(sql.contains("RETURNING"));
		assert!(sql.contains("\"id\""));
		assert!(sql.contains("\"created_at\""));
		assert_eq!(values.len(), 1);
	}

	#[test]
	fn test_insert_with_returning_expressions() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::insert();
		stmt.into_table("users")
			.columns(["display_name"])
			.values_panic(["Alice"])
			.returning_exprs([Expr::col("display_name").expr_as("name")]);

		let (sql, values) = builder.build_insert(&stmt);
		assert_eq!(
			sql,
			"INSERT INTO \"users\" (\"display_name\") VALUES ($1) RETURNING \"display_name\" AS \"name\""
		);
		assert_eq!(values.len(), 1);
	}

	#[test]
	fn test_insert_with_returning_all() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::insert();
		stmt.into_table("users")
			.columns(["name"])
			.values_panic(["Alice"])
			.returning_all();

		let (sql, values) = builder.build_insert(&stmt);
		assert!(sql.contains("RETURNING *"));
		assert_eq!(values.len(), 1);
	}

	#[test]
	fn test_insert_from_subquery() {
		let builder = PostgresQueryBuilder::new();

		// Create a SELECT subquery
		let select = Query::select()
			.column("name")
			.column("email")
			.from("temp_users")
			.to_owned();

		// Create an INSERT with subquery
		let mut stmt = Query::insert();
		stmt.into_table("users")
			.columns(["name", "email"])
			.from_subquery(select);

		let (sql, values) = builder.build_insert(&stmt);
		assert!(sql.contains("INSERT INTO \"users\""));
		assert!(sql.contains("\"name\", \"email\""));
		assert!(sql.contains("SELECT \"name\", \"email\" FROM \"temp_users\""));
		assert!(!sql.contains("VALUES"));
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_insert_from_subquery_with_where() {
		let builder = PostgresQueryBuilder::new();

		// Create a SELECT subquery with WHERE clause
		let select = Query::select()
			.column("name")
			.column("email")
			.from("temp_users")
			.and_where(Expr::col("active").eq(true))
			.to_owned();

		// Create an INSERT with subquery
		let mut stmt = Query::insert();
		stmt.into_table("users")
			.columns(["name", "email"])
			.from_subquery(select);

		let (sql, values) = builder.build_insert(&stmt);
		assert!(sql.contains("INSERT INTO \"users\""));
		assert!(sql.contains("SELECT"));
		assert!(sql.contains("FROM \"temp_users\""));
		assert!(sql.contains("WHERE"));
		assert_eq!(values.len(), 1); // true value from WHERE clause
	}

	#[test]
	fn test_update_basic() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::update();
		stmt.table("users")
			.value("name", "Alice")
			.value("email", "alice@example.com");

		let (sql, values) = builder.build_update(&stmt);
		assert_eq!(sql, "UPDATE \"users\" SET \"name\" = $1, \"email\" = $2");
		assert_eq!(values.len(), 2);
	}

	#[test]
	fn test_update_with_where() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::update();
		stmt.table("users")
			.value("active", false)
			.and_where(Expr::col("id").eq(1));

		let (sql, values) = builder.build_update(&stmt);
		assert!(sql.contains("UPDATE"));
		assert!(sql.contains("SET"));
		assert!(sql.contains("WHERE"));
		assert_eq!(values.len(), 2); // false + 1
	}

	#[test]
	fn test_update_with_returning() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::update();
		stmt.table("users")
			.value("active", false)
			.and_where(Expr::col("id").eq(1))
			.returning(["id", "updated_at"]);

		let (sql, values) = builder.build_update(&stmt);
		assert!(sql.contains("UPDATE"));
		assert!(sql.contains("RETURNING"));
		assert!(sql.contains("\"id\""));
		assert!(sql.contains("\"updated_at\""));
		assert_eq!(values.len(), 2);
	}

	#[test]
	fn test_delete_basic() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::delete();
		stmt.from_table("users")
			.and_where(Expr::col("active").eq(false));

		let (sql, values) = builder.build_delete(&stmt);
		assert!(sql.contains("DELETE FROM"));
		assert!(sql.contains("\"users\""));
		assert!(sql.contains("WHERE"));
		assert_eq!(values.len(), 1); // false
	}

	#[test]
	fn test_delete_no_where() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::delete();
		stmt.from_table("users");

		let (sql, values) = builder.build_delete(&stmt);
		assert_eq!(sql, "DELETE FROM \"users\"");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_delete_with_returning() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::delete();
		stmt.from_table("users")
			.and_where(Expr::col("id").eq(1))
			.returning(["id", "name"]);

		let (sql, values) = builder.build_delete(&stmt);
		assert!(sql.contains("DELETE FROM"));
		assert!(sql.contains("RETURNING"));
		assert!(sql.contains("\"id\""));
		assert!(sql.contains("\"name\""));
		assert_eq!(values.len(), 1);
	}

	#[test]
	fn test_delete_with_returning_all() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::delete();
		stmt.from_table("users")
			.and_where(Expr::col("id").eq(1))
			.returning_all();

		let (sql, values) = builder.build_delete(&stmt);
		assert!(sql.contains("RETURNING *"));
		assert_eq!(values.len(), 1);
	}

	// JOIN tests

	#[test]
	fn test_inner_join_simple() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("users.name")
			.column("orders.amount")
			.from("users")
			.inner_join(
				"orders",
				Expr::col(("users", "id")).eq(Expr::col(("orders", "user_id"))),
			);

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.contains("FROM \"users\""));
		assert!(sql.contains("INNER JOIN \"orders\""));
		assert!(sql.contains("ON \"users\".\"id\" = \"orders\".\"user_id\""));
	}

	#[test]
	fn test_left_join() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("users.name")
			.column("profiles.bio")
			.from("users")
			.left_join(
				"profiles",
				Expr::col(("users", "id")).eq(Expr::col(("profiles", "user_id"))),
			);

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.contains("LEFT JOIN \"profiles\""));
		assert!(sql.contains("ON \"users\".\"id\" = \"profiles\".\"user_id\""));
	}

	#[test]
	fn test_right_join() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("users.name")
			.column("orders.amount")
			.from("users")
			.right_join(
				"orders",
				Expr::col(("users", "id")).eq(Expr::col(("orders", "user_id"))),
			);

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.contains("RIGHT JOIN \"orders\""));
		assert!(sql.contains("ON \"users\".\"id\" = \"orders\".\"user_id\""));
	}

	#[test]
	fn test_full_outer_join() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("users.name")
			.column("orders.amount")
			.from("users")
			.full_outer_join(
				"orders",
				Expr::col(("users", "id")).eq(Expr::col(("orders", "user_id"))),
			);

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.contains("FULL OUTER JOIN \"orders\""));
		assert!(sql.contains("ON \"users\".\"id\" = \"orders\".\"user_id\""));
	}

	#[test]
	fn test_cross_join() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("users.name")
			.column("roles.title")
			.from("users")
			.cross_join("roles");

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.contains("CROSS JOIN \"roles\""));
		assert!(!sql.contains("ON"));
	}

	#[test]
	fn test_multiple_joins() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("users.name")
			.column("orders.amount")
			.column("products.title")
			.from("users")
			.inner_join(
				"orders",
				Expr::col(("users", "id")).eq(Expr::col(("orders", "user_id"))),
			)
			.inner_join(
				"products",
				Expr::col(("orders", "product_id")).eq(Expr::col(("products", "id"))),
			);

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.contains("INNER JOIN \"orders\""));
		assert!(sql.contains("INNER JOIN \"products\""));
		assert!(sql.contains("\"users\".\"id\" = \"orders\".\"user_id\""));
		assert!(sql.contains("\"orders\".\"product_id\" = \"products\".\"id\""));
	}

	#[test]
	fn test_join_with_complex_condition() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("users.name")
			.column("orders.amount")
			.from("users")
			.inner_join(
				"orders",
				Expr::col(("users", "id"))
					.eq(Expr::col(("orders", "user_id")))
					.and(Expr::col(("orders", "status")).eq("active")),
			);

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("INNER JOIN \"orders\""));
		assert!(sql.contains("ON"));
		assert!(sql.contains("\"users\".\"id\" = \"orders\".\"user_id\""));
		assert!(sql.contains("AND"));
		assert!(sql.contains("\"orders\".\"status\" = $"));
		assert_eq!(values.len(), 1);
	}

	// GROUP BY / HAVING tests

	#[test]
	fn test_group_by_single_column() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("category")
			.from("products")
			.group_by("category");

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.contains("GROUP BY \"category\""));
	}

	#[test]
	fn test_group_by_multiple_columns() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("category")
			.column("brand")
			.from("products")
			.group_by("category")
			.group_by("brand");

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.contains("GROUP BY \"category\", \"brand\""));
	}

	#[test]
	fn test_group_by_with_count() {
		use crate::expr::SimpleExpr;
		use crate::types::{ColumnRef, IntoIden};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("category")
			.expr(SimpleExpr::FunctionCall(
				"COUNT".into_iden(),
				vec![SimpleExpr::Column(ColumnRef::Asterisk)],
			))
			.from("products")
			.group_by("category");

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.contains("COUNT(*)"));
		assert!(sql.contains("GROUP BY \"category\""));
	}

	#[test]
	fn test_having_simple() {
		use crate::expr::SimpleExpr;
		use crate::types::{BinOper, ColumnRef, IntoIden};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		let count_expr = SimpleExpr::FunctionCall(
			"COUNT".into_iden(),
			vec![SimpleExpr::Column(ColumnRef::Asterisk)],
		);

		stmt.column("category")
			.expr(count_expr.clone())
			.from("products")
			.group_by("category")
			.and_having(SimpleExpr::Binary(
				Box::new(count_expr),
				BinOper::GreaterThan,
				Box::new(SimpleExpr::Value(5.into())),
			));

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("GROUP BY \"category\""));
		assert!(sql.contains("HAVING"));
		assert!(sql.contains("COUNT(*)"));
		assert!(sql.contains(">"));
		assert_eq!(values.len(), 1);
	}

	#[test]
	fn test_group_by_having_with_sum() {
		use crate::expr::SimpleExpr;
		use crate::types::{BinOper, ColumnRef, IntoIden};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		let sum_expr = SimpleExpr::FunctionCall(
			"SUM".into_iden(),
			vec![SimpleExpr::Column(ColumnRef::column("amount"))],
		);

		stmt.column("user_id")
			.expr(sum_expr.clone())
			.from("orders")
			.group_by("user_id")
			.and_having(SimpleExpr::Binary(
				Box::new(sum_expr),
				BinOper::GreaterThan,
				Box::new(SimpleExpr::Value(1000.into())),
			));

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("SUM(\"amount\")"));
		assert!(sql.contains("GROUP BY \"user_id\""));
		assert!(sql.contains("HAVING"));
		assert_eq!(values.len(), 1);
	}

	#[test]
	fn test_select_distinct() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("category").from("products").distinct();

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.starts_with("SELECT DISTINCT"));
		assert!(sql.contains("\"category\""));
		assert!(sql.contains("FROM \"products\""));
	}

	#[test]
	fn test_select_distinct_on() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("id")
			.column("name")
			.from("users")
			.distinct_on(vec!["category"])
			.order_by("category", crate::types::Order::Asc);

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.contains("SELECT DISTINCT ON (\"category\")"));
		assert!(sql.contains("\"id\""));
		assert!(sql.contains("\"name\""));
		assert!(sql.contains("ORDER BY \"category\" ASC"));
	}

	#[test]
	#[should_panic(expected = "PostgreSQL does not support DISTINCT ROW")]
	fn test_select_distinct_row_panics() {
		use crate::query::SelectDistinct;

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("name").from("products");
		stmt.distinct = Some(SelectDistinct::DistinctRow);

		let _ = builder.build_select(&stmt);
	}

	#[test]
	fn test_select_union() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt1 = Query::select();
		stmt1.column("id").from("users");

		let mut stmt2 = Query::select();
		stmt2.column("id").from("customers");

		stmt1.union(stmt2);

		let (sql, _values) = builder.build_select(&stmt1);
		assert!(sql.contains("SELECT \"id\" FROM \"users\""));
		assert!(sql.contains("UNION SELECT \"id\" FROM \"customers\""));
	}

	#[test]
	fn test_select_union_all() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt1 = Query::select();
		stmt1.column("name").from("products");

		let mut stmt2 = Query::select();
		stmt2.column("name").from("archived_products");

		stmt1.union_all(stmt2);

		let (sql, _values) = builder.build_select(&stmt1);
		assert!(sql.contains("SELECT \"name\" FROM \"products\""));
		assert!(sql.contains("UNION ALL SELECT \"name\" FROM \"archived_products\""));
	}

	#[test]
	fn test_select_intersect() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt1 = Query::select();
		stmt1.column("email").from("subscribers");

		let mut stmt2 = Query::select();
		stmt2.column("email").from("customers");

		stmt1.intersect(stmt2);

		let (sql, _values) = builder.build_select(&stmt1);
		assert!(sql.contains("SELECT \"email\" FROM \"subscribers\""));
		assert!(sql.contains("INTERSECT SELECT \"email\" FROM \"customers\""));
	}

	#[test]
	fn test_select_except() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt1 = Query::select();
		stmt1.column("id").from("all_users");

		let mut stmt2 = Query::select();
		stmt2.column("id").from("banned_users");

		stmt1.except(stmt2);

		let (sql, _values) = builder.build_select(&stmt1);
		assert!(sql.contains("SELECT \"id\" FROM \"all_users\""));
		assert!(sql.contains("EXCEPT SELECT \"id\" FROM \"banned_users\""));
	}

	#[test]
	fn test_select_multiple_unions() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt1 = Query::select();
		stmt1.column("id").from("table1");

		let mut stmt2 = Query::select();
		stmt2.column("id").from("table2");

		let mut stmt3 = Query::select();
		stmt3.column("id").from("table3");

		stmt1.union(stmt2);
		stmt1.union_all(stmt3);

		let (sql, _values) = builder.build_select(&stmt1);
		assert!(sql.contains("SELECT \"id\" FROM \"table1\""));
		assert!(sql.contains("UNION SELECT \"id\" FROM \"table2\""));
		assert!(sql.contains("UNION ALL SELECT \"id\" FROM \"table3\""));
	}

	#[test]
	fn test_select_exists_subquery() {
		use crate::expr::Expr;

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();

		// Main query
		stmt.column("name").from("users");

		// Subquery
		let mut subquery = Query::select();
		subquery
			.column("id")
			.from("orders")
			.and_where(Expr::col(("orders", "user_id")).eq(Expr::col(("users", "id"))));

		// Add EXISTS condition
		stmt.and_where(Expr::exists(subquery));

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.contains("SELECT \"name\" FROM \"users\""));
		assert!(sql.contains("WHERE"));
		assert!(sql.contains("EXISTS"));
		assert!(sql.contains("SELECT \"id\" FROM \"orders\""));
	}

	#[test]
	fn test_select_in_subquery() {
		use crate::expr::Expr;

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();

		// Main query
		stmt.column("name").from("users");

		// Subquery
		let mut subquery = Query::select();
		subquery.column("user_id").from("premium_users");

		// Add IN condition
		stmt.and_where(Expr::col("id").in_subquery(subquery));

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.contains("SELECT \"name\" FROM \"users\""));
		assert!(sql.contains("WHERE"));
		assert!(sql.contains("\"id\""));
		assert!(sql.contains("IN"));
		assert!(sql.contains("SELECT \"user_id\" FROM \"premium_users\""));
	}

	#[test]
	fn test_select_not_exists_subquery() {
		use crate::expr::Expr;

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();

		// Main query
		stmt.column("email").from("users");

		// Subquery
		let mut subquery = Query::select();
		subquery
			.column("id")
			.from("banned_users")
			.and_where(Expr::col(("banned_users", "user_id")).eq(Expr::col(("users", "id"))));

		// Add NOT EXISTS condition
		stmt.and_where(Expr::not_exists(subquery));

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.contains("SELECT \"email\" FROM \"users\""));
		assert!(sql.contains("WHERE"));
		assert!(sql.contains("NOT EXISTS"));
		assert!(sql.contains("SELECT \"id\" FROM \"banned_users\""));
	}

	// --- Phase 5: Subquery Edge Case Tests ---

	#[test]
	fn test_not_in_subquery() {
		let builder = PostgresQueryBuilder::new();

		let mut subquery = Query::select();
		subquery
			.column("user_id")
			.from("blocked_users")
			.and_where(Expr::col("reason").eq("spam"));

		let mut stmt = Query::select();
		stmt.column("name")
			.from("users")
			.and_where(Expr::col("id").not_in_subquery(subquery));

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("NOT IN"));
		assert!(sql.contains("SELECT \"user_id\" FROM \"blocked_users\""));
		assert!(sql.contains("\"reason\" = $"));
		assert_eq!(values.len(), 1);
	}

	#[test]
	fn test_subquery_in_select_list() {
		let builder = PostgresQueryBuilder::new();

		let mut subquery = Query::select();
		subquery
			.expr(Expr::col("count"))
			.from("order_counts")
			.and_where(Expr::col(("order_counts", "user_id")).eq(Expr::col(("users", "id"))));

		let mut stmt = Query::select();
		stmt.column("name")
			.expr(Expr::subquery(subquery))
			.from("users");

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.contains("\"name\""));
		assert!(sql.contains("(SELECT \"count\" FROM \"order_counts\""));
		assert!(sql.contains("\"order_counts\".\"user_id\" = \"users\".\"id\""));
	}

	#[test]
	fn test_multiple_exists_conditions() {
		let builder = PostgresQueryBuilder::new();

		let mut sub1 = Query::select();
		sub1.column("id")
			.from("orders")
			.and_where(Expr::col(("orders", "user_id")).eq(Expr::col(("users", "id"))));

		let mut sub2 = Query::select();
		sub2.column("id")
			.from("reviews")
			.and_where(Expr::col(("reviews", "user_id")).eq(Expr::col(("users", "id"))));

		let mut stmt = Query::select();
		stmt.column("name")
			.from("users")
			.and_where(Expr::exists(sub1))
			.and_where(Expr::exists(sub2));

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.contains("EXISTS (SELECT \"id\" FROM \"orders\""));
		assert!(sql.contains("EXISTS (SELECT \"id\" FROM \"reviews\""));
	}

	#[test]
	fn test_nested_subquery() {
		let builder = PostgresQueryBuilder::new();

		let mut inner_subquery = Query::select();
		inner_subquery
			.column("department_id")
			.from("top_departments")
			.and_where(Expr::col("revenue").gt(1000000));

		let mut outer_subquery = Query::select();
		outer_subquery
			.column("id")
			.from("employees")
			.and_where(Expr::col("department_id").in_subquery(inner_subquery));

		let mut stmt = Query::select();
		stmt.column("name")
			.from("users")
			.and_where(Expr::col("employee_id").in_subquery(outer_subquery));

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("IN (SELECT \"id\" FROM \"employees\""));
		assert!(sql.contains("IN (SELECT \"department_id\" FROM \"top_departments\""));
		assert!(sql.contains("\"revenue\" > $"));
		assert_eq!(values.len(), 1);
	}

	#[test]
	fn test_subquery_with_complex_where() {
		let builder = PostgresQueryBuilder::new();

		let mut subquery = Query::select();
		subquery
			.column("product_id")
			.from("inventory")
			.and_where(Expr::col("quantity").gt(0))
			.and_where(Expr::col("warehouse").eq("main"))
			.and_where(Expr::col("status").eq("available"));

		let mut stmt = Query::select();
		stmt.column("name")
			.column("price")
			.from("products")
			.and_where(Expr::col("id").in_subquery(subquery))
			.and_where(Expr::col("active").eq(true));

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("IN (SELECT \"product_id\" FROM \"inventory\""));
		assert!(sql.contains("\"quantity\" > $"));
		assert!(sql.contains("\"warehouse\" = $"));
		assert!(sql.contains("\"status\" = $"));
		assert!(sql.contains("\"active\" = $"));
		assert_eq!(values.len(), 4); // 0, "main", "available", true
	}

	#[test]
	fn test_from_subquery_preserves_parameter_values() {
		let builder = PostgresQueryBuilder::new();

		// Arrange
		let mut subquery = Query::select();
		subquery
			.column("id")
			.column("name")
			.from("users")
			.and_where(Expr::col("active").eq(true))
			.and_where(Expr::col("role").eq("admin"));

		let mut stmt = Query::select();
		stmt.column("name")
			.from_subquery(subquery, Alias::new("active_admins"))
			.and_where(Expr::col("name").like("A%"));

		// Act
		let (sql, values) = builder.build_select(&stmt);

		// Assert
		assert!(sql.contains("(SELECT"));
		assert!(sql.contains(") AS \"active_admins\""));
		// Subquery params (true, "admin") + outer param ("A%") = 3 values
		assert_eq!(values.len(), 3);
	}

	#[test]
	fn test_from_subquery_postgres_placeholder_renumbering() {
		let builder = PostgresQueryBuilder::new();

		// Arrange: outer query has params before the FROM subquery
		let mut subquery = Query::select();
		subquery
			.column("id")
			.from("users")
			.and_where(Expr::col("role").eq("admin"));

		let mut stmt = Query::select();
		stmt.column("name")
			.from_subquery(subquery, Alias::new("sub"))
			.and_where(Expr::col("status").eq("active"));

		// Act
		let (sql, values) = builder.build_select(&stmt);

		// Assert: subquery param should be $1, outer param should be $2
		assert!(sql.contains("$1"));
		assert!(sql.contains("$2"));
		assert_eq!(values.len(), 2);
	}

	// --- Phase 5: NULL Handling Tests ---

	#[test]
	fn test_where_is_null() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("name")
			.from("users")
			.and_where(Expr::col("deleted_at").is_null());

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("\"deleted_at\" IS"));
		assert!(sql.to_uppercase().contains("NULL"));
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_where_is_not_null() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("name")
			.from("users")
			.and_where(Expr::col("email").is_not_null());

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("\"email\" IS NOT"));
		assert!(sql.to_uppercase().contains("NULL"));
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_is_null_combined_with_other_conditions() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("name")
			.from("users")
			.and_where(Expr::col("active").eq(true))
			.and_where(Expr::col("deleted_at").is_null())
			.and_where(Expr::col("email").is_not_null());

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("\"active\" = $"));
		assert!(sql.contains("\"deleted_at\" IS"));
		assert!(sql.contains("\"email\" IS NOT"));
		assert_eq!(values.len(), 1);
	}

	#[test]
	fn test_is_null_with_join() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column(("users", "name"))
			.from("users")
			.left_join(
				"profiles",
				Expr::col(("users", "id")).eq(Expr::col(("profiles", "user_id"))),
			)
			.and_where(Expr::col(("profiles", "id")).is_null());

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("LEFT JOIN \"profiles\""));
		assert!(sql.contains("\"profiles\".\"id\" IS"));
		assert_eq!(values.len(), 0);
	}

	// --- Phase 5: Complex WHERE Clause Tests ---
	#[test]
	fn test_where_or_condition() {
		use crate::expr::Condition;

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("name").from("users").cond_where(
			Condition::any()
				.add(Expr::col("status").eq("active"))
				.add(Expr::col("status").eq("pending")),
		);

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("\"status\" = $"));
		assert!(sql.contains(" OR "));
		assert_eq!(values.len(), 2);
	}

	#[test]
	fn test_where_between() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("name")
			.from("products")
			.and_where(Expr::col("price").between(100, 500));

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("\"price\" BETWEEN $"));
		assert!(sql.contains("AND $"));
		assert_eq!(values.len(), 2);
	}

	#[test]
	fn test_where_not_between() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("name")
			.from("products")
			.and_where(Expr::col("price").not_between(0, 10));

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("\"price\" NOT BETWEEN $"));
		assert!(sql.contains("AND $"));
		assert_eq!(values.len(), 2);
	}

	#[test]
	fn test_where_like() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("name")
			.from("users")
			.and_where(Expr::col("email").like("%@gmail.com"));

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("\"email\" LIKE $"));
		assert_eq!(values.len(), 1);
	}

	#[test]
	fn test_where_in_values() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("name")
			.from("users")
			.and_where(Expr::col("role").is_in(vec!["admin", "moderator", "editor"]));

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("\"role\" IN"));
		assert_eq!(values.len(), 3);
	}

	#[test]
	fn test_insert_with_null_value() {
		use crate::value::Value;

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::insert();
		stmt.into_table("users")
			.columns(vec!["name", "email", "phone"])
			.values(vec![
				Value::String(Some(Box::new("John".to_string()))),
				Value::String(Some(Box::new("john@example.com".to_string()))),
				Value::String(None),
			])
			.unwrap();

		let (sql, values) = builder.build_insert(&stmt);
		assert!(sql.contains("INSERT INTO \"users\""));
		assert!(sql.contains("\"name\""));
		assert!(sql.contains("\"email\""));
		assert!(sql.contains("\"phone\""));
		// NULL values are inlined directly, not parameterized
		assert!(sql.contains("NULL"));
		assert_eq!(values.len(), 2);
	}

	#[test]
	fn test_select_with_single_cte() {
		let builder = PostgresQueryBuilder::new();

		// Create CTE query
		let mut cte_query = Query::select();
		cte_query
			.column("id")
			.column("name")
			.from("employees")
			.and_where(Expr::col("department").eq("Engineering"));

		// Main query using the CTE
		let mut stmt = Query::select();
		stmt.with_cte("eng_employees", cte_query)
			.column("name")
			.from("eng_employees");

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.contains("WITH"));
		assert!(sql.contains("\"eng_employees\""));
		assert!(sql.contains("AS"));
		assert!(sql.contains("SELECT \"id\", \"name\" FROM \"employees\""));
		assert!(sql.contains("SELECT \"name\" FROM \"eng_employees\""));
	}

	#[test]
	fn test_select_with_multiple_ctes() {
		let builder = PostgresQueryBuilder::new();

		// First CTE
		let mut cte1 = Query::select();
		cte1.column("id")
			.column("name")
			.from("employees")
			.and_where(Expr::col("department").eq("Engineering"));

		// Second CTE
		let mut cte2 = Query::select();
		cte2.column("id")
			.column("name")
			.from("employees")
			.and_where(Expr::col("department").eq("Sales"));

		// Main query using both CTEs
		let mut stmt = Query::select();
		stmt.with_cte("eng_emp", cte1)
			.with_cte("sales_emp", cte2)
			.column("name")
			.from("eng_emp");

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.contains("WITH"));
		assert!(sql.contains("\"eng_emp\""));
		assert!(sql.contains("\"sales_emp\""));
		assert!(sql.contains("AS"));
		// Both CTEs should be present, and there should be a comma between them
		assert!(sql.contains("\"eng_emp\" AS"));
		assert!(sql.contains("\"sales_emp\" AS"));
	}

	#[test]
	fn test_select_with_recursive_cte() {
		let builder = PostgresQueryBuilder::new();

		// Recursive CTE for organizational hierarchy
		let mut cte_query = Query::select();
		cte_query
			.column("id")
			.column("name")
			.column("manager_id")
			.from("employees");

		// Main query using recursive CTE
		let mut stmt = Query::select();
		stmt.with_recursive_cte("employee_hierarchy", cte_query)
			.column("name")
			.from("employee_hierarchy");

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.contains("WITH RECURSIVE"));
		assert!(sql.contains("\"employee_hierarchy\""));
		assert!(sql.contains("AS"));
		assert!(sql.contains("SELECT \"id\", \"name\", \"manager_id\" FROM \"employees\""));
		assert!(sql.contains("SELECT \"name\" FROM \"employee_hierarchy\""));
	}

	// Window function tests

	#[test]
	fn test_window_row_number_with_partition_and_order() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();

		let window = WindowStatement {
			partition_by: vec![Expr::col("department").into_simple_expr()],
			order_by: vec![OrderExpr {
				expr: OrderExprKind::Column("salary".into_iden()),
				order: Order::Desc,
				nulls: None,
			}],
			frame: None,
		};

		stmt.expr(Expr::row_number().over(window))
			.column("name")
			.from("employees");

		let (sql, _values) = builder.build_select(&stmt);
		assert_eq!(
			sql,
			r#"SELECT ROW_NUMBER() OVER ( PARTITION BY "department" ORDER BY "salary" DESC ), "name" FROM "employees""#
		);
	}

	#[test]
	fn test_window_row_number_order_only() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();

		let window = WindowStatement {
			partition_by: vec![],
			order_by: vec![OrderExpr {
				expr: OrderExprKind::Column("id".into_iden()),
				order: Order::Asc,
				nulls: None,
			}],
			frame: None,
		};

		stmt.expr(Expr::row_number().over(window)).from("users");

		let (sql, _values) = builder.build_select(&stmt);
		assert_eq!(
			sql,
			r#"SELECT ROW_NUMBER() OVER ( ORDER BY "id" ASC ) FROM "users""#
		);
	}

	#[test]
	fn test_window_rank_basic() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();

		let window = WindowStatement {
			partition_by: vec![],
			order_by: vec![OrderExpr {
				expr: OrderExprKind::Column("score".into_iden()),
				order: Order::Desc,
				nulls: None,
			}],
			frame: None,
		};

		stmt.expr(Expr::rank().over(window))
			.column("name")
			.from("students");

		let (sql, _values) = builder.build_select(&stmt);
		assert_eq!(
			sql,
			r#"SELECT RANK() OVER ( ORDER BY "score" DESC ), "name" FROM "students""#
		);
	}

	#[test]
	fn test_window_rank_with_partition() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();

		let window = WindowStatement {
			partition_by: vec![Expr::col("class").into_simple_expr()],
			order_by: vec![OrderExpr {
				expr: OrderExprKind::Column("score".into_iden()),
				order: Order::Desc,
				nulls: None,
			}],
			frame: None,
		};

		stmt.expr(Expr::rank().over(window))
			.column("name")
			.from("students");

		let (sql, _values) = builder.build_select(&stmt);
		assert_eq!(
			sql,
			r#"SELECT RANK() OVER ( PARTITION BY "class" ORDER BY "score" DESC ), "name" FROM "students""#
		);
	}

	#[test]
	fn test_window_dense_rank_basic() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();

		let window = WindowStatement {
			partition_by: vec![],
			order_by: vec![OrderExpr {
				expr: OrderExprKind::Column("points".into_iden()),
				order: Order::Desc,
				nulls: None,
			}],
			frame: None,
		};

		stmt.expr(Expr::dense_rank().over(window))
			.column("player")
			.from("scores");

		let (sql, _values) = builder.build_select(&stmt);
		assert_eq!(
			sql,
			r#"SELECT DENSE_RANK() OVER ( ORDER BY "points" DESC ), "player" FROM "scores""#
		);
	}

	#[test]
	fn test_window_dense_rank_with_partition() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();

		let window = WindowStatement {
			partition_by: vec![Expr::col("league").into_simple_expr()],
			order_by: vec![OrderExpr {
				expr: OrderExprKind::Column("points".into_iden()),
				order: Order::Desc,
				nulls: None,
			}],
			frame: None,
		};

		stmt.expr(Expr::dense_rank().over(window))
			.column("player")
			.from("scores");

		let (sql, _values) = builder.build_select(&stmt);
		assert_eq!(
			sql,
			r#"SELECT DENSE_RANK() OVER ( PARTITION BY "league" ORDER BY "points" DESC ), "player" FROM "scores""#
		);
	}

	#[test]
	fn test_window_ntile_four_buckets() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();

		let window = WindowStatement {
			partition_by: vec![],
			order_by: vec![OrderExpr {
				expr: OrderExprKind::Column("salary".into_iden()),
				order: Order::Asc,
				nulls: None,
			}],
			frame: None,
		};

		stmt.expr(Expr::ntile(4).over(window))
			.column("name")
			.from("employees");

		let (sql, _values) = builder.build_select(&stmt);
		assert_eq!(
			sql,
			r#"SELECT NTILE($1) OVER ( ORDER BY "salary" ASC ), "name" FROM "employees""#
		);
	}

	#[test]
	fn test_window_ntile_custom_buckets() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();

		let window = WindowStatement {
			partition_by: vec![Expr::col("department").into_simple_expr()],
			order_by: vec![OrderExpr {
				expr: OrderExprKind::Column("salary".into_iden()),
				order: Order::Desc,
				nulls: None,
			}],
			frame: None,
		};

		stmt.expr(Expr::ntile(3).over(window))
			.column("name")
			.from("employees");

		let (sql, _values) = builder.build_select(&stmt);
		assert_eq!(
			sql,
			r#"SELECT NTILE($1) OVER ( PARTITION BY "department" ORDER BY "salary" DESC ), "name" FROM "employees""#
		);
	}

	#[test]
	fn test_window_lead_basic() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();

		let window = WindowStatement {
			partition_by: vec![],
			order_by: vec![OrderExpr {
				expr: OrderExprKind::Column("date".into_iden()),
				order: Order::Asc,
				nulls: None,
			}],
			frame: None,
		};

		stmt.expr(Expr::lead(Expr::col("price").into_simple_expr(), None, None).over(window))
			.column("date")
			.from("stocks");

		let (sql, values) = builder.build_select(&stmt);
		assert_eq!(
			sql,
			r#"SELECT LEAD("price") OVER ( ORDER BY "date" ASC ), "date" FROM "stocks""#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_window_lead_with_offset_and_default() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();

		let window = WindowStatement {
			partition_by: vec![Expr::col("ticker").into_simple_expr()],
			order_by: vec![OrderExpr {
				expr: OrderExprKind::Column("date".into_iden()),
				order: Order::Asc,
				nulls: None,
			}],
			frame: None,
		};

		stmt.expr(
			Expr::lead(
				Expr::col("price").into_simple_expr(),
				Some(2),
				Some(0.0.into()),
			)
			.over(window),
		)
		.column("date")
		.from("stocks");

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("LEAD"));
		assert!(sql.contains("OVER"));
		assert!(sql.contains(r#"PARTITION BY "ticker""#));
		assert!(sql.contains(r#"ORDER BY "date" ASC"#));
		assert_eq!(values.len(), 2);
	}

	#[test]
	fn test_window_lag_basic() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();

		let window = WindowStatement {
			partition_by: vec![],
			order_by: vec![OrderExpr {
				expr: OrderExprKind::Column("month".into_iden()),
				order: Order::Asc,
				nulls: None,
			}],
			frame: None,
		};

		stmt.expr(Expr::lag(Expr::col("revenue").into_simple_expr(), None, None).over(window))
			.column("month")
			.from("sales");

		let (sql, values) = builder.build_select(&stmt);
		assert_eq!(
			sql,
			r#"SELECT LAG("revenue") OVER ( ORDER BY "month" ASC ), "month" FROM "sales""#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_window_lag_with_offset_and_default() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();

		let window = WindowStatement {
			partition_by: vec![Expr::col("product").into_simple_expr()],
			order_by: vec![OrderExpr {
				expr: OrderExprKind::Column("month".into_iden()),
				order: Order::Asc,
				nulls: None,
			}],
			frame: None,
		};

		stmt.expr(
			Expr::lag(
				Expr::col("revenue").into_simple_expr(),
				Some(3),
				Some(0.0.into()),
			)
			.over(window),
		)
		.column("month")
		.from("sales");

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("LAG"));
		assert!(sql.contains("OVER"));
		assert!(sql.contains(r#"PARTITION BY "product""#));
		assert!(sql.contains(r#"ORDER BY "month" ASC"#));
		assert_eq!(values.len(), 2);
	}

	#[test]
	fn test_window_first_value() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();

		let window = WindowStatement {
			partition_by: vec![Expr::col("category").into_simple_expr()],
			order_by: vec![OrderExpr {
				expr: OrderExprKind::Column("price".into_iden()),
				order: Order::Asc,
				nulls: None,
			}],
			frame: None,
		};

		stmt.expr(Expr::first_value(Expr::col("name").into_simple_expr()).over(window))
			.column("name")
			.from("products");

		let (sql, _values) = builder.build_select(&stmt);
		assert_eq!(
			sql,
			r#"SELECT FIRST_VALUE("name") OVER ( PARTITION BY "category" ORDER BY "price" ASC ), "name" FROM "products""#
		);
	}

	#[test]
	fn test_window_last_value() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();

		let window = WindowStatement {
			partition_by: vec![Expr::col("category").into_simple_expr()],
			order_by: vec![OrderExpr {
				expr: OrderExprKind::Column("price".into_iden()),
				order: Order::Desc,
				nulls: None,
			}],
			frame: None,
		};

		stmt.expr(Expr::last_value(Expr::col("name").into_simple_expr()).over(window))
			.column("name")
			.from("products");

		let (sql, _values) = builder.build_select(&stmt);
		assert_eq!(
			sql,
			r#"SELECT LAST_VALUE("name") OVER ( PARTITION BY "category" ORDER BY "price" DESC ), "name" FROM "products""#
		);
	}

	#[test]
	fn test_window_nth_value() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();

		let window = WindowStatement {
			partition_by: vec![Expr::col("department").into_simple_expr()],
			order_by: vec![OrderExpr {
				expr: OrderExprKind::Column("salary".into_iden()),
				order: Order::Desc,
				nulls: None,
			}],
			frame: None,
		};

		stmt.expr(Expr::nth_value(Expr::col("name").into_simple_expr(), 2).over(window))
			.column("name")
			.from("employees");

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("NTH_VALUE"));
		assert!(sql.contains(r#"PARTITION BY "department""#));
		assert!(sql.contains(r#"ORDER BY "salary" DESC"#));
		assert_eq!(values.len(), 1); // The "2" parameter
	}

	#[test]
	fn test_window_row_number_multiple_partition_columns() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();

		let window = WindowStatement {
			partition_by: vec![
				Expr::col("country").into_simple_expr(),
				Expr::col("city").into_simple_expr(),
			],
			order_by: vec![OrderExpr {
				expr: OrderExprKind::Column("population".into_iden()),
				order: Order::Desc,
				nulls: None,
			}],
			frame: None,
		};

		stmt.expr(Expr::row_number().over(window))
			.column("name")
			.from("cities");

		let (sql, _values) = builder.build_select(&stmt);
		assert_eq!(
			sql,
			r#"SELECT ROW_NUMBER() OVER ( PARTITION BY "country", "city" ORDER BY "population" DESC ), "name" FROM "cities""#
		);
	}

	#[test]
	fn test_window_ntile_with_partition() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();

		let window = WindowStatement {
			partition_by: vec![Expr::col("region").into_simple_expr()],
			order_by: vec![OrderExpr {
				expr: OrderExprKind::Column("revenue".into_iden()),
				order: Order::Desc,
				nulls: None,
			}],
			frame: None,
		};

		stmt.expr(Expr::ntile(5).over(window))
			.column("store_name")
			.from("stores");

		let (sql, _values) = builder.build_select(&stmt);
		assert_eq!(
			sql,
			r#"SELECT NTILE($1) OVER ( PARTITION BY "region" ORDER BY "revenue" DESC ), "store_name" FROM "stores""#
		);
	}

	#[test]
	fn test_window_lead_with_offset_no_default() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();

		let window = WindowStatement {
			partition_by: vec![],
			order_by: vec![OrderExpr {
				expr: OrderExprKind::Column("quarter".into_iden()),
				order: Order::Asc,
				nulls: None,
			}],
			frame: None,
		};

		stmt.expr(Expr::lead(Expr::col("sales").into_simple_expr(), Some(2), None).over(window))
			.column("quarter")
			.from("quarterly_sales");

		let (sql, _values) = builder.build_select(&stmt);
		assert_eq!(
			sql,
			r#"SELECT LEAD("sales", $1) OVER ( ORDER BY "quarter" ASC ), "quarter" FROM "quarterly_sales""#
		);
	}

	#[test]
	fn test_window_lag_with_different_offset() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();

		let window = WindowStatement {
			partition_by: vec![Expr::col("sensor_id").into_simple_expr()],
			order_by: vec![OrderExpr {
				expr: OrderExprKind::Column("timestamp".into_iden()),
				order: Order::Asc,
				nulls: None,
			}],
			frame: None,
		};

		stmt.expr(Expr::lag(Expr::col("reading").into_simple_expr(), Some(5), None).over(window))
			.column("timestamp")
			.from("sensor_data");

		let (sql, values) = builder.build_select(&stmt);
		assert_eq!(
			sql,
			r#"SELECT LAG("reading", $1) OVER ( PARTITION BY "sensor_id" ORDER BY "timestamp" ASC ), "timestamp" FROM "sensor_data""#
		);
		assert_eq!(values.len(), 1);
	}

	#[test]
	fn test_window_multiple_functions_in_query() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();

		let window1 = WindowStatement {
			partition_by: vec![Expr::col("department").into_simple_expr()],
			order_by: vec![OrderExpr {
				expr: OrderExprKind::Column("salary".into_iden()),
				order: Order::Desc,
				nulls: None,
			}],
			frame: None,
		};

		let window2 = WindowStatement {
			partition_by: vec![],
			order_by: vec![OrderExpr {
				expr: OrderExprKind::Column("hire_date".into_iden()),
				order: Order::Asc,
				nulls: None,
			}],
			frame: None,
		};

		stmt.expr(Expr::row_number().over(window1))
			.expr(Expr::rank().over(window2))
			.column("name")
			.from("employees");

		let (sql, _values) = builder.build_select(&stmt);
		assert!(
			sql.contains(
				r#"ROW_NUMBER() OVER ( PARTITION BY "department" ORDER BY "salary" DESC )"#
			)
		);
		assert!(sql.contains(r#"RANK() OVER ( ORDER BY "hire_date" ASC )"#));
		assert!(sql.contains(r#""name""#));
		assert!(sql.contains(r#"FROM "employees""#));
	}

	// JOIN enhancement tests

	#[test]
	fn test_join_three_tables() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column(("users", "name"))
			.column(("orders", "order_date"))
			.column(("products", "product_name"))
			.from("users")
			.inner_join(
				"orders",
				Expr::col(("users", "id")).eq(Expr::col(("orders", "user_id"))),
			)
			.inner_join(
				"products",
				Expr::col(("orders", "product_id")).eq(Expr::col(("products", "id"))),
			);

		let (sql, _values) = builder.build_select(&stmt);
		assert_eq!(
			sql,
			r#"SELECT "users"."name", "orders"."order_date", "products"."product_name" FROM "users" INNER JOIN "orders" ON "users"."id" = "orders"."user_id" INNER JOIN "products" ON "orders"."product_id" = "products"."id""#
		);
	}

	#[test]
	fn test_self_join() {
		use crate::types::TableRef;

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column(("e1", "name"))
			.column(("e2", "name"))
			.from(TableRef::table_alias("employees", "e1"))
			.inner_join(
				TableRef::table_alias("employees", "e2"),
				Expr::col(("e1", "manager_id")).eq(Expr::col(("e2", "id"))),
			);

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.contains(r#"FROM "employees" AS "e1""#));
		assert!(sql.contains(r#"INNER JOIN "employees" AS "e2""#));
		assert!(sql.contains(r#"ON "e1"."manager_id" = "e2"."id""#));
	}

	#[test]
	fn test_join_complex_conditions() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.from("orders").left_join(
			"customers",
			Expr::col(("orders", "customer_id"))
				.eq(Expr::col(("customers", "id")))
				.and(Expr::col(("customers", "active")).eq(true))
				.and(
					Expr::col(("orders", "created_at"))
						.gt(Expr::col(("customers", "registered_at"))),
				),
		);

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("LEFT JOIN \"customers\""));
		assert!(sql.contains("\"orders\".\"customer_id\" = \"customers\".\"id\""));
		assert!(sql.contains("AND \"customers\".\"active\" = $"));
		assert!(sql.contains("AND \"orders\".\"created_at\" > \"customers\".\"registered_at\""));
		assert_eq!(values.len(), 1); // true value
	}

	#[test]
	fn test_join_with_subquery_in_condition() {
		let builder = PostgresQueryBuilder::new();

		let mut subquery = Query::select();
		subquery.expr(Expr::col("max_id")).from("user_stats");

		let mut stmt = Query::select();
		stmt.from("users").inner_join(
			"profiles",
			Expr::col(("users", "id"))
				.eq(Expr::col(("profiles", "user_id")))
				.and(Expr::col(("users", "id")).in_subquery(subquery)),
		);

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.contains("INNER JOIN \"profiles\""));
		assert!(sql.contains("\"users\".\"id\" = \"profiles\".\"user_id\""));
		assert!(sql.contains("IN"));
		assert!(sql.contains("SELECT \"max_id\" FROM \"user_stats\""));
	}

	#[test]
	fn test_multiple_left_joins() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column(("users", "name"))
			.column(("profiles", "bio"))
			.column(("addresses", "city"))
			.column(("phone_numbers", "number"))
			.from("users")
			.left_join(
				"profiles",
				Expr::col(("users", "id")).eq(Expr::col(("profiles", "user_id"))),
			)
			.left_join(
				"addresses",
				Expr::col(("users", "id")).eq(Expr::col(("addresses", "user_id"))),
			)
			.left_join(
				"phone_numbers",
				Expr::col(("users", "id")).eq(Expr::col(("phone_numbers", "user_id"))),
			);

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.contains("LEFT JOIN \"profiles\""));
		assert!(sql.contains("LEFT JOIN \"addresses\""));
		assert!(sql.contains("LEFT JOIN \"phone_numbers\""));
	}

	#[test]
	fn test_mixed_join_types() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column(("users", "name"))
			.from("users")
			.inner_join(
				"orders",
				Expr::col(("users", "id")).eq(Expr::col(("orders", "user_id"))),
			)
			.left_join(
				"reviews",
				Expr::col(("orders", "id")).eq(Expr::col(("reviews", "order_id"))),
			)
			.right_join(
				"refunds",
				Expr::col(("orders", "id")).eq(Expr::col(("refunds", "order_id"))),
			);

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.contains("INNER JOIN \"orders\""));
		assert!(sql.contains("LEFT JOIN \"reviews\""));
		assert!(sql.contains("RIGHT JOIN \"refunds\""));
	}

	#[test]
	fn test_join_with_group_by() {
		use crate::expr::SimpleExpr;
		use crate::types::{BinOper, ColumnRef, IntoIden};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		let count_expr = SimpleExpr::FunctionCall(
			"COUNT".into_iden(),
			vec![SimpleExpr::Column(ColumnRef::Asterisk)],
		);

		stmt.column(("users", "name"))
			.expr(count_expr.clone())
			.from("users")
			.inner_join(
				"orders",
				Expr::col(("users", "id")).eq(Expr::col(("orders", "user_id"))),
			)
			.group_by(("users", "name"))
			.and_having(SimpleExpr::Binary(
				Box::new(count_expr),
				BinOper::GreaterThan,
				Box::new(SimpleExpr::Value(5.into())),
			));

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("INNER JOIN \"orders\""));
		assert!(sql.contains("GROUP BY \"users\".\"name\""));
		assert!(sql.contains("HAVING"));
		assert!(sql.contains("COUNT(*) > $"));
		assert_eq!(values.len(), 1);
	}

	#[test]
	fn test_join_with_window_function() {
		use crate::types::{IntoIden, Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();

		let window = WindowStatement {
			partition_by: vec![Expr::col(("departments", "name")).into_simple_expr()],
			order_by: vec![OrderExpr {
				expr: OrderExprKind::TableColumn("employees".into_iden(), "salary".into_iden()),
				order: Order::Desc,
				nulls: None,
			}],
			frame: None,
		};

		stmt.column(("employees", "name"))
			.expr(Expr::row_number().over(window))
			.from("employees")
			.inner_join(
				"departments",
				Expr::col(("employees", "department_id")).eq(Expr::col(("departments", "id"))),
			);

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.contains("INNER JOIN \"departments\""));
		assert!(sql.contains("ROW_NUMBER() OVER"));
		assert!(sql.contains(r#"PARTITION BY "departments"."name""#));
	}

	#[test]
	fn test_four_table_join() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column(("users", "name"))
			.column(("orders", "order_date"))
			.column(("products", "product_name"))
			.column(("categories", "category_name"))
			.from("users")
			.inner_join(
				"orders",
				Expr::col(("users", "id")).eq(Expr::col(("orders", "user_id"))),
			)
			.inner_join(
				"products",
				Expr::col(("orders", "product_id")).eq(Expr::col(("products", "id"))),
			)
			.inner_join(
				"categories",
				Expr::col(("products", "category_id")).eq(Expr::col(("categories", "id"))),
			);

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.contains("FROM \"users\""));
		assert!(sql.contains("INNER JOIN \"orders\""));
		assert!(sql.contains("INNER JOIN \"products\""));
		assert!(sql.contains("INNER JOIN \"categories\""));
	}

	#[test]
	fn test_join_with_cte() {
		use crate::types::TableRef;

		let builder = PostgresQueryBuilder::new();

		let mut cte = Query::select();
		cte.column("user_id")
			.expr(Expr::col("total"))
			.from("order_totals")
			.and_where(Expr::col("total").gt(1000));

		let mut stmt = Query::select();
		stmt.with_cte("high_value_customers", cte)
			.column(("users", "name"))
			.column(("hvc", "total"))
			.from("users")
			.inner_join(
				TableRef::table_alias("high_value_customers", "hvc"),
				Expr::col(("users", "id")).eq(Expr::col(("hvc", "user_id"))),
			);

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("WITH \"high_value_customers\" AS"));
		assert!(sql.contains("INNER JOIN \"high_value_customers\" AS \"hvc\""));
		assert_eq!(values.len(), 1); // 1000
	}

	#[test]
	fn test_cte_with_where_and_params() {
		let builder = PostgresQueryBuilder::new();

		let mut cte_query = Query::select();
		cte_query
			.column("id")
			.column("total")
			.from("orders")
			.and_where(Expr::col("status").eq("completed"))
			.and_where(Expr::col("amount").gt(1000));

		let mut stmt = Query::select();
		stmt.with_cte("large_orders", cte_query)
			.column("id")
			.column("total")
			.from("large_orders");

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("WITH"));
		assert!(sql.contains(r#""large_orders" AS"#));
		assert!(sql.contains(r#""status" = $"#));
		assert!(sql.contains(r#""amount" > $"#));
		assert_eq!(values.len(), 2);
	}

	#[test]
	fn test_cte_used_in_join() {
		use crate::types::TableRef;

		let builder = PostgresQueryBuilder::new();

		let mut cte_query = Query::select();
		cte_query
			.column("user_id")
			.column("order_count")
			.from("orders")
			.group_by("user_id");

		let mut stmt = Query::select();
		stmt.with_cte("user_orders", cte_query)
			.column(("users", "name"))
			.column(("uo", "order_count"))
			.from("users")
			.inner_join(
				TableRef::table_alias("user_orders", "uo"),
				Expr::col(("users", "id")).eq(Expr::col(("uo", "user_id"))),
			);

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("WITH"));
		assert!(sql.contains(r#""user_orders" AS"#));
		assert!(sql.contains(r#"INNER JOIN "user_orders" AS "uo""#));
		assert!(sql.contains(r#""users"."id" = "uo"."user_id""#));
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_cte_with_aggregation() {
		use crate::expr::SimpleExpr;
		use crate::types::{ColumnRef, IntoIden};

		let builder = PostgresQueryBuilder::new();

		let mut cte_query = Query::select();
		cte_query
			.column("category")
			.expr(SimpleExpr::FunctionCall(
				"COUNT".into_iden(),
				vec![SimpleExpr::Column(ColumnRef::Asterisk)],
			))
			.expr(SimpleExpr::FunctionCall(
				"SUM".into_iden(),
				vec![SimpleExpr::Column(ColumnRef::column("price"))],
			))
			.from("products")
			.group_by("category");

		let mut stmt = Query::select();
		stmt.with_cte("category_stats", cte_query)
			.column("category")
			.from("category_stats");

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("WITH"));
		assert!(sql.contains(r#""category_stats" AS"#));
		assert!(sql.contains("COUNT(*)"));
		assert!(sql.contains(r#"SUM("price")"#));
		assert!(sql.contains(r#"GROUP BY "category""#));
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_cte_with_subquery() {
		let builder = PostgresQueryBuilder::new();

		let mut sub = Query::select();
		sub.column("user_id").from("vip_users");

		let mut cte_query = Query::select();
		cte_query
			.column("id")
			.column("total")
			.from("orders")
			.and_where(Expr::col("user_id").in_subquery(sub))
			.and_where(Expr::col("status").eq("shipped"));

		let mut stmt = Query::select();
		stmt.with_cte("vip_orders", cte_query)
			.column("id")
			.column("total")
			.from("vip_orders");

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("WITH"));
		assert!(sql.contains(r#""vip_orders" AS"#));
		assert!(sql.contains("IN"));
		assert!(sql.contains(r#"SELECT "user_id" FROM "vip_users""#));
		assert!(sql.contains(r#""status" = $"#));
		assert_eq!(values.len(), 1);
	}

	#[test]
	fn test_multiple_recursive_and_regular_ctes() {
		let builder = PostgresQueryBuilder::new();

		// Regular CTE
		let mut regular_cte = Query::select();
		regular_cte
			.column("id")
			.column("name")
			.from("departments")
			.and_where(Expr::col("active").eq(true));

		// Recursive CTE
		let mut recursive_cte = Query::select();
		recursive_cte
			.column("id")
			.column("name")
			.column("parent_id")
			.from("categories");

		// Main query
		let mut stmt = Query::select();
		stmt.with_cte("active_depts", regular_cte)
			.with_recursive_cte("category_tree", recursive_cte)
			.column("name")
			.from("category_tree");

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("WITH RECURSIVE"));
		assert!(sql.contains(r#""active_depts" AS"#));
		assert!(sql.contains(r#""category_tree" AS"#));
		assert!(sql.contains(r#""active" = $"#));
		assert!(sql.contains(r#"FROM "category_tree""#));
		assert_eq!(values.len(), 1);
	}

	// CASE expression tests

	#[test]
	fn test_case_simple_when_else() {
		let builder = PostgresQueryBuilder::new();

		let case_expr = Expr::case()
			.when(Expr::col("status").eq("active"), "Active")
			.else_result("Inactive");

		let mut stmt = Query::select();
		stmt.expr_as(case_expr, "status_label").from("users");

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("CASE"));
		assert!(sql.contains("WHEN"));
		assert!(sql.contains(r#""status" = $"#));
		assert!(sql.contains("THEN"));
		assert!(sql.contains("ELSE"));
		assert!(sql.contains("END"));
		assert!(sql.contains(r#"AS "status_label""#));
		assert_eq!(values.len(), 3);
	}

	#[test]
	fn test_case_multiple_when_clauses() {
		let builder = PostgresQueryBuilder::new();

		let case_expr = Expr::case()
			.when(Expr::col("score").gte(90), "A")
			.when(Expr::col("score").gte(80), "B")
			.when(Expr::col("score").gte(70), "C")
			.else_result("F");

		let mut stmt = Query::select();
		stmt.expr_as(case_expr, "grade").from("students");

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("CASE"));
		// Verify multiple WHEN clauses
		let when_count = sql.matches("WHEN").count();
		assert_eq!(when_count, 3);
		let then_count = sql.matches("THEN").count();
		assert_eq!(then_count, 3);
		assert!(sql.contains("ELSE"));
		assert!(sql.contains("END"));
		// 3 score comparisons + 3 THEN values + 1 ELSE value = 7
		assert_eq!(values.len(), 7);
	}

	#[test]
	fn test_case_without_else() {
		let builder = PostgresQueryBuilder::new();

		let case_expr = Expr::case()
			.when(Expr::col("type").eq("admin"), "Administrator")
			.when(Expr::col("type").eq("user"), "Regular User")
			.build();

		let mut stmt = Query::select();
		stmt.expr_as(case_expr, "type_label").from("accounts");

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("CASE"));
		assert!(sql.contains("WHEN"));
		assert!(sql.contains("THEN"));
		assert!(!sql.contains("ELSE"));
		assert!(sql.contains("END"));
		assert_eq!(values.len(), 4);
	}

	#[test]
	fn test_case_in_where_clause() {
		let builder = PostgresQueryBuilder::new();

		let case_expr = Expr::case()
			.when(Expr::col("role").eq("admin"), 1)
			.else_result(0);

		let mut stmt = Query::select();
		stmt.column("name").from("users").and_where(case_expr.eq(1));

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("WHERE"));
		assert!(sql.contains("CASE"));
		assert!(sql.contains("WHEN"));
		assert!(sql.contains("END"));
		assert!(values.len() >= 3);
	}

	#[test]
	fn test_case_in_order_by() {
		let builder = PostgresQueryBuilder::new();

		let case_expr = Expr::case()
			.when(Expr::col("priority").eq("high"), 1)
			.when(Expr::col("priority").eq("medium"), 2)
			.else_result(3);

		let mut stmt = Query::select();
		stmt.column("name")
			.column("priority")
			.from("tasks")
			.order_by_expr(case_expr, crate::types::Order::Asc);

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("ORDER BY"));
		assert!(sql.contains("CASE"));
		assert!(sql.contains("WHEN"));
		assert!(sql.contains("END"));
		assert!(sql.contains("ASC"));
		assert_eq!(values.len(), 5);
	}

	// ORDER BY / LIMIT edge case tests

	#[test]
	fn test_order_by_multiple_columns_mixed() {
		let builder = PostgresQueryBuilder::new();

		let mut stmt = Query::select();
		stmt.column("name")
			.column("age")
			.column("score")
			.from("students")
			.order_by("name", crate::types::Order::Asc)
			.order_by("age", crate::types::Order::Desc)
			.order_by("score", crate::types::Order::Asc);

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.contains("ORDER BY"));
		assert!(sql.contains(r#""name" ASC"#));
		assert!(sql.contains(r#""age" DESC"#));
		assert!(sql.contains(r#""score" ASC"#));
	}

	#[test]
	fn test_order_by_nulls_first() {
		use crate::types::{IntoColumnRef, NullOrdering, OrderExpr, OrderExprKind};

		let builder = PostgresQueryBuilder::new();

		let mut stmt = Query::select();
		stmt.column("name").column("created_at").from("events");
		stmt.orders.push(OrderExpr {
			expr: OrderExprKind::Expr(Box::new(SimpleExpr::Column("created_at".into_column_ref()))),
			order: crate::types::Order::Desc,
			nulls: Some(NullOrdering::First),
		});

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.contains("ORDER BY"));
		assert!(sql.contains("DESC"));
		assert!(sql.contains("NULLS FIRST"));
	}

	#[test]
	fn test_order_by_nulls_last() {
		use crate::types::{IntoColumnRef, NullOrdering, OrderExpr, OrderExprKind};

		let builder = PostgresQueryBuilder::new();

		let mut stmt = Query::select();
		stmt.column("name").column("updated_at").from("posts");
		stmt.orders.push(OrderExpr {
			expr: OrderExprKind::Expr(Box::new(SimpleExpr::Column("updated_at".into_column_ref()))),
			order: crate::types::Order::Asc,
			nulls: Some(NullOrdering::Last),
		});

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.contains("ORDER BY"));
		assert!(sql.contains("ASC"));
		assert!(sql.contains("NULLS LAST"));
	}

	#[test]
	fn test_limit_without_offset() {
		let builder = PostgresQueryBuilder::new();

		let mut stmt = Query::select();
		stmt.column("id").from("items").limit(5);

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("LIMIT"));
		assert!(!sql.contains("OFFSET"));
		assert_eq!(values.len(), 1);
	}

	// Arithmetic / string operation tests

	#[test]
	fn test_arithmetic_add_sub() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("name").from("products");
		stmt.and_where(Expr::col("price").add(10i32).gt(100i32));

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains(r#""price" + $1"#));
		assert!(sql.contains("> $2"));
		assert_eq!(values.len(), 2);
	}

	#[test]
	fn test_arithmetic_mul_div_mod() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("name").from("items");
		stmt.and_where(
			Expr::col("quantity")
				.mul(Expr::col("unit_price"))
				.gt(1000i32),
		);

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains(r#""quantity" * "unit_price""#));
		assert!(sql.contains("> $1"));
		assert_eq!(values.len(), 1);
	}

	#[test]
	fn test_like_ilike_pattern() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("name").from("users");
		stmt.and_where(Expr::col("email").like("%@example.com"));

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains(r#""email" LIKE $1"#));
		assert_eq!(values.len(), 1);
	}

	#[test]
	fn test_pg_concat_operator() {
		use crate::types::{BinOper, IntoColumnRef, PgBinOper};
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.expr(SimpleExpr::Binary(
			Box::new(SimpleExpr::Column("first_name".into_column_ref())),
			BinOper::PgOperator(PgBinOper::Concatenate),
			Box::new(SimpleExpr::Column("last_name".into_column_ref())),
		));
		stmt.from("users");

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.contains(r#""first_name" || "last_name""#));
	}

	// DDL Tests

	#[test]
	fn test_drop_table_basic() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::drop_table();
		stmt.table("users");

		let (sql, values) = builder.build_drop_table(&stmt);
		assert_eq!(sql, "DROP TABLE \"users\"");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_drop_table_if_exists() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::drop_table();
		stmt.table("users").if_exists();

		let (sql, values) = builder.build_drop_table(&stmt);
		assert_eq!(sql, "DROP TABLE IF EXISTS \"users\"");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_drop_table_cascade() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::drop_table();
		stmt.table("users").cascade();

		let (sql, values) = builder.build_drop_table(&stmt);
		assert_eq!(sql, "DROP TABLE \"users\" CASCADE");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_drop_table_restrict() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::drop_table();
		stmt.table("users").restrict();

		let (sql, values) = builder.build_drop_table(&stmt);
		assert_eq!(sql, "DROP TABLE \"users\" RESTRICT");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_drop_table_multiple() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::drop_table();
		stmt.table("users").table("posts");

		let (sql, values) = builder.build_drop_table(&stmt);
		assert_eq!(sql, "DROP TABLE \"users\", \"posts\"");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_drop_index_basic() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::drop_index();
		stmt.name("idx_email");

		let (sql, values) = builder.build_drop_index(&stmt);
		assert_eq!(sql, "DROP INDEX \"idx_email\"");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_drop_index_if_exists() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::drop_index();
		stmt.name("idx_email").if_exists();

		let (sql, values) = builder.build_drop_index(&stmt);
		assert_eq!(sql, "DROP INDEX IF EXISTS \"idx_email\"");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_drop_index_cascade() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::drop_index();
		stmt.name("idx_email").cascade();

		let (sql, values) = builder.build_drop_index(&stmt);
		assert_eq!(sql, "DROP INDEX \"idx_email\" CASCADE");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_drop_index_restrict() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::drop_index();
		stmt.name("idx_email").restrict();

		let (sql, values) = builder.build_drop_index(&stmt);
		assert_eq!(sql, "DROP INDEX \"idx_email\" RESTRICT");
		assert_eq!(values.len(), 0);
	}

	// CREATE TABLE tests

	#[test]
	fn test_create_table_basic() {
		use crate::types::{ColumnDef, ColumnType};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_table();
		stmt.table("users");
		stmt.columns.push(ColumnDef {
			name: "id".into_iden(),
			column_type: Some(ColumnType::Integer),
			not_null: None,
			unique: false,
			primary_key: false,
			auto_increment: false,
			default: None,
			check: None,
			generated: None,
			identity: None,
			comment: None,
		});
		stmt.columns.push(ColumnDef {
			name: "name".into_iden(),
			column_type: Some(ColumnType::String(Some(255))),
			not_null: None,
			unique: false,
			primary_key: false,
			auto_increment: false,
			default: None,
			check: None,
			generated: None,
			identity: None,
			comment: None,
		});

		let (sql, values) = builder.build_create_table(&stmt);
		assert!(sql.contains("CREATE TABLE \"users\""));
		assert!(sql.contains("\"id\" INTEGER"));
		assert!(sql.contains("\"name\" VARCHAR(255)"));
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_table_if_not_exists() {
		use crate::types::{ColumnDef, ColumnType};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_table();
		stmt.table("users").if_not_exists();
		stmt.columns.push(ColumnDef {
			name: "id".into_iden(),
			column_type: Some(ColumnType::Integer),
			not_null: None,
			unique: false,
			primary_key: false,
			auto_increment: false,
			default: None,
			check: None,
			generated: None,
			identity: None,
			comment: None,
		});

		let (sql, values) = builder.build_create_table(&stmt);
		assert!(sql.contains("CREATE TABLE IF NOT EXISTS \"users\""));
		assert!(sql.contains("\"id\" INTEGER"));
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_table_with_primary_key() {
		use crate::types::{ColumnDef, ColumnType};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_table();
		stmt.table("users");
		stmt.columns.push(ColumnDef {
			name: "id".into_iden(),
			column_type: Some(ColumnType::Integer),
			not_null: None,
			unique: false,
			primary_key: true,
			auto_increment: false,
			default: None,
			check: None,
			generated: None,
			identity: None,
			comment: None,
		});

		let (sql, values) = builder.build_create_table(&stmt);
		assert!(sql.contains("CREATE TABLE \"users\""));
		assert!(sql.contains("\"id\" INTEGER PRIMARY KEY"));
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_table_with_not_null() {
		use crate::types::{ColumnDef, ColumnType};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_table();
		stmt.table("users");
		stmt.columns.push(ColumnDef {
			name: "email".into_iden(),
			column_type: Some(ColumnType::String(Some(255))),
			not_null: Some(true),
			unique: false,
			primary_key: false,
			auto_increment: false,
			default: None,
			check: None,
			generated: None,
			identity: None,
			comment: None,
		});

		let (sql, values) = builder.build_create_table(&stmt);
		assert!(sql.contains("\"email\" VARCHAR(255) NOT NULL"));
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_table_with_unique() {
		use crate::types::{ColumnDef, ColumnType};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_table();
		stmt.table("users");
		stmt.columns.push(ColumnDef {
			name: "username".into_iden(),
			column_type: Some(ColumnType::String(Some(50))),
			not_null: None,
			unique: true,
			primary_key: false,
			auto_increment: false,
			default: None,
			check: None,
			generated: None,
			identity: None,
			comment: None,
		});

		let (sql, values) = builder.build_create_table(&stmt);
		assert!(sql.contains("\"username\" VARCHAR(50) UNIQUE"));
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_table_with_default() {
		use crate::types::{ColumnDef, ColumnType};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_table();
		stmt.table("users");
		stmt.columns.push(ColumnDef {
			name: "active".into_iden(),
			column_type: Some(ColumnType::Boolean),
			not_null: None,
			unique: false,
			primary_key: false,
			auto_increment: false,
			default: Some(Expr::value(true).into_simple_expr()),
			check: None,
			generated: None,
			identity: None,
			comment: None,
		});

		let (sql, values) = builder.build_create_table(&stmt);
		assert!(sql.contains("\"active\" BOOLEAN DEFAULT"));
		assert_eq!(values.len(), 1);
	}

	#[test]
	fn test_create_table_with_check() {
		use crate::types::{ColumnDef, ColumnType};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_table();
		stmt.table("users");
		stmt.columns.push(ColumnDef {
			name: "age".into_iden(),
			column_type: Some(ColumnType::Integer),
			not_null: None,
			unique: false,
			primary_key: false,
			auto_increment: false,
			default: None,
			check: Some(Expr::col("age").gte(0).into_simple_expr()),
			generated: None,
			identity: None,
			comment: None,
		});

		let (sql, values) = builder.build_create_table(&stmt);
		// CHECK constraints use inlined values (not parameters) in PostgreSQL
		assert!(sql.contains("\"age\" INTEGER CHECK"));
		assert!(sql.contains(">= 0"));
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_table_with_stored_generated_column() {
		use crate::types::{ColumnDef, SchemaExpr};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_table();
		stmt.table("users");
		stmt.col(
			ColumnDef::new("full_name")
				.string_len(201)
				.generated_stored(SchemaExpr::concat([
					SchemaExpr::col("first_name"),
					SchemaExpr::val(" "),
					SchemaExpr::col("last_name"),
				])),
		);

		let (sql, values) = builder.build_create_table(&stmt);
		assert!(sql.contains(
			r#""full_name" VARCHAR(201) GENERATED ALWAYS AS ("first_name" || ' ' || "last_name") STORED"#
		));
		assert_eq!(values.len(), 0);
	}

	#[test]
	#[should_panic(
		expected = "PostgreSQL generated column `search_name` cannot reference generated column `full_name`"
	)]
	fn test_create_table_rejects_generated_column_chains() {
		use crate::types::{ColumnDef, SchemaExpr};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_table();
		stmt.table("users");
		stmt.col(
			ColumnDef::new("full_name")
				.string_len(201)
				.generated_stored(SchemaExpr::concat([
					SchemaExpr::col("first_name"),
					SchemaExpr::val(" "),
					SchemaExpr::col("last_name"),
				])),
		);
		stmt.col(
			ColumnDef::new("search_name")
				.string_len(201)
				.generated_stored(SchemaExpr::col("full_name")),
		);

		let _ = builder.build_create_table(&stmt);
	}

	#[test]
	fn test_create_table_with_table_constraint() {
		use crate::types::{ColumnDef, ColumnType, TableConstraint};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_table();
		stmt.table("users");
		stmt.columns.push(ColumnDef {
			name: "id".into_iden(),
			column_type: Some(ColumnType::Integer),
			not_null: None,
			unique: false,
			primary_key: false,
			auto_increment: false,
			default: None,
			check: None,
			generated: None,
			identity: None,
			comment: None,
		});
		stmt.columns.push(ColumnDef {
			name: "email".into_iden(),
			column_type: Some(ColumnType::String(Some(255))),
			not_null: None,
			unique: false,
			primary_key: false,
			auto_increment: false,
			default: None,
			check: None,
			generated: None,
			identity: None,
			comment: None,
		});
		stmt.constraints.push(TableConstraint::PrimaryKey {
			name: Some("pk_users".into_iden()),
			columns: vec!["id".into_iden()],
		});

		let (sql, values) = builder.build_create_table(&stmt);
		assert!(sql.contains("CONSTRAINT \"pk_users\" PRIMARY KEY (\"id\")"));
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_table_with_foreign_key() {
		use crate::types::{
			ColumnDef, ColumnType, ForeignKeyAction, IntoTableRef, TableConstraint,
		};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_table();
		stmt.table("posts");
		stmt.columns.push(ColumnDef {
			name: "id".into_iden(),
			column_type: Some(ColumnType::Integer),
			not_null: None,
			unique: false,
			primary_key: true,
			auto_increment: false,
			default: None,
			check: None,
			generated: None,
			identity: None,
			comment: None,
		});
		stmt.columns.push(ColumnDef {
			name: "user_id".into_iden(),
			column_type: Some(ColumnType::Integer),
			not_null: None,
			unique: false,
			primary_key: false,
			auto_increment: false,
			default: None,
			check: None,
			generated: None,
			identity: None,
			comment: None,
		});
		stmt.constraints.push(TableConstraint::ForeignKey {
			name: Some("fk_user".into_iden()),
			columns: vec!["user_id".into_iden()],
			ref_table: Box::new("users".into_table_ref()),
			ref_columns: vec!["id".into_iden()],
			on_delete: Some(ForeignKeyAction::Cascade),
			on_update: Some(ForeignKeyAction::Restrict),
		});

		let (sql, values) = builder.build_create_table(&stmt);
		assert!(sql.contains("CONSTRAINT \"fk_user\" FOREIGN KEY (\"user_id\")"));
		assert!(sql.contains("REFERENCES \"users\" (\"id\")"));
		assert!(sql.contains("ON DELETE CASCADE"));
		assert!(sql.contains("ON UPDATE RESTRICT"));
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_index_basic() {
		use crate::query::IndexColumn;

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_index();
		stmt.name("idx_users_email");
		stmt.table("users");
		stmt.columns.push(IndexColumn {
			name: "email".into_iden(),
			expression: None,
			order: None,
			operator_class: None,
			prefix_length: None,
		});

		let (sql, values) = builder.build_create_index(&stmt);
		assert_eq!(
			sql,
			r#"CREATE INDEX "idx_users_email" ON "users" ("email")"#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_index_unique() {
		use crate::query::IndexColumn;

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_index();
		stmt.name("idx_users_username");
		stmt.table("users");
		stmt.unique = true;
		stmt.columns.push(IndexColumn {
			name: "username".into_iden(),
			expression: None,
			order: None,
			operator_class: None,
			prefix_length: None,
		});

		let (sql, values) = builder.build_create_index(&stmt);
		assert_eq!(
			sql,
			r#"CREATE UNIQUE INDEX "idx_users_username" ON "users" ("username")"#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_index_if_not_exists() {
		use crate::query::IndexColumn;

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_index();
		stmt.name("idx_users_email");
		stmt.table("users");
		stmt.if_not_exists = true;
		stmt.columns.push(IndexColumn {
			name: "email".into_iden(),
			expression: None,
			order: None,
			operator_class: None,
			prefix_length: None,
		});

		let (sql, values) = builder.build_create_index(&stmt);
		assert_eq!(
			sql,
			r#"CREATE INDEX IF NOT EXISTS "idx_users_email" ON "users" ("email")"#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_index_with_order() {
		use crate::query::IndexColumn;
		use crate::types::Order;

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_index();
		stmt.name("idx_users_created");
		stmt.table("users");
		stmt.columns.push(IndexColumn {
			name: "created_at".into_iden(),
			expression: None,
			order: Some(Order::Desc),
			operator_class: None,
			prefix_length: None,
		});

		let (sql, values) = builder.build_create_index(&stmt);
		assert_eq!(
			sql,
			r#"CREATE INDEX "idx_users_created" ON "users" ("created_at" DESC)"#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_index_multiple_columns() {
		use crate::query::IndexColumn;
		use crate::types::Order;

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_index();
		stmt.name("idx_users_name");
		stmt.table("users");
		stmt.columns.push(IndexColumn {
			name: "last_name".into_iden(),
			expression: None,
			order: Some(Order::Asc),
			operator_class: None,
			prefix_length: None,
		});
		stmt.columns.push(IndexColumn {
			name: "first_name".into_iden(),
			expression: None,
			order: Some(Order::Asc),
			operator_class: None,
			prefix_length: None,
		});

		let (sql, values) = builder.build_create_index(&stmt);
		assert_eq!(
			sql,
			r#"CREATE INDEX "idx_users_name" ON "users" ("last_name" ASC, "first_name" ASC)"#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_index_with_using_btree() {
		use crate::query::{IndexColumn, IndexMethod};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_index();
		stmt.name("idx_users_id");
		stmt.table("users");
		stmt.using = Some(IndexMethod::BTree);
		stmt.columns.push(IndexColumn {
			name: "id".into_iden(),
			expression: None,
			order: None,
			operator_class: None,
			prefix_length: None,
		});

		let (sql, values) = builder.build_create_index(&stmt);
		assert_eq!(
			sql,
			r#"CREATE INDEX "idx_users_id" ON "users" USING BTREE ("id")"#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_index_with_using_gin() {
		use crate::query::{IndexColumn, IndexMethod};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_index();
		stmt.name("idx_posts_tags");
		stmt.table("posts");
		stmt.using = Some(IndexMethod::Gin);
		stmt.columns.push(IndexColumn {
			name: "tags".into_iden(),
			expression: None,
			order: None,
			operator_class: None,
			prefix_length: None,
		});

		let (sql, values) = builder.build_create_index(&stmt);
		assert_eq!(
			sql,
			r#"CREATE INDEX "idx_posts_tags" ON "posts" USING GIN ("tags")"#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_index_partial_with_where() {
		use crate::query::IndexColumn;

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_index();
		stmt.name("idx_users_active_email");
		stmt.table("users");
		stmt.columns.push(IndexColumn {
			name: "email".into_iden(),
			expression: None,
			order: None,
			operator_class: None,
			prefix_length: None,
		});
		stmt.r#where = Some(Expr::col("active").eq(true).into_simple_expr());

		let (sql, values) = builder.build_create_index(&stmt);
		assert_eq!(
			sql,
			r#"CREATE INDEX "idx_users_active_email" ON "users" ("email") WHERE "active" = $1"#
		);
		assert_eq!(values.len(), 1);
	}

	#[test]
	fn test_alter_table_add_column() {
		use crate::query::AlterTableOperation;
		use crate::types::{ColumnDef, ColumnType};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::alter_table();
		stmt.table("users");
		stmt.operations
			.push(AlterTableOperation::AddColumn(ColumnDef {
				name: "age".into_iden(),
				column_type: Some(ColumnType::Integer),
				not_null: None,
				unique: false,
				primary_key: false,
				auto_increment: false,
				default: None,
				check: None,
				generated: None,
				identity: None,
				comment: None,
			}));

		let (sql, values) = builder.build_alter_table(&stmt);
		assert_eq!(sql, r#"ALTER TABLE "users" ADD COLUMN "age" INTEGER"#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_table_add_stored_generated_column() {
		use crate::types::{ColumnDef, SchemaExpr};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::alter_table();
		stmt.table("users");
		stmt.add_column(
			ColumnDef::new("full_name")
				.string_len(201)
				.generated_stored(SchemaExpr::concat([
					SchemaExpr::col("first_name"),
					SchemaExpr::val(" "),
					SchemaExpr::col("last_name"),
				])),
		);

		let (sql, values) = builder.build_alter_table(&stmt);
		assert_eq!(
			sql,
			r#"ALTER TABLE "users" ADD COLUMN "full_name" VARCHAR(201) GENERATED ALWAYS AS ("first_name" || ' ' || "last_name") STORED"#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_table_drop_column() {
		use crate::query::AlterTableOperation;

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::alter_table();
		stmt.table("users");
		stmt.operations.push(AlterTableOperation::DropColumn {
			name: "age".into_iden(),
			if_exists: false,
		});

		let (sql, values) = builder.build_alter_table(&stmt);
		assert_eq!(sql, r#"ALTER TABLE "users" DROP COLUMN "age""#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_table_drop_column_if_exists() {
		use crate::query::AlterTableOperation;

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::alter_table();
		stmt.table("users");
		stmt.operations.push(AlterTableOperation::DropColumn {
			name: "age".into_iden(),
			if_exists: true,
		});

		let (sql, values) = builder.build_alter_table(&stmt);
		assert_eq!(sql, r#"ALTER TABLE "users" DROP COLUMN IF EXISTS "age""#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_table_rename_column() {
		use crate::query::AlterTableOperation;

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::alter_table();
		stmt.table("users");
		stmt.operations.push(AlterTableOperation::RenameColumn {
			old: "email".into_iden(),
			new: "email_address".into_iden(),
		});

		let (sql, values) = builder.build_alter_table(&stmt);
		assert_eq!(
			sql,
			r#"ALTER TABLE "users" RENAME COLUMN "email" TO "email_address""#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_table_modify_column_type() {
		use crate::query::AlterTableOperation;
		use crate::types::{ColumnDef, ColumnType};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::alter_table();
		stmt.table("users");
		stmt.operations
			.push(AlterTableOperation::ModifyColumn(ColumnDef {
				name: "age".into_iden(),
				column_type: Some(ColumnType::BigInteger),
				not_null: None,
				unique: false,
				primary_key: false,
				auto_increment: false,
				default: None,
				check: None,
				generated: None,
				identity: None,
				comment: None,
			}));

		let (sql, values) = builder.build_alter_table(&stmt);
		assert_eq!(sql, r#"ALTER TABLE "users" ALTER COLUMN "age" TYPE BIGINT"#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_table_add_constraint() {
		use crate::query::AlterTableOperation;
		use crate::types::TableConstraint;

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::alter_table();
		stmt.table("users");
		stmt.operations.push(AlterTableOperation::AddConstraint(
			TableConstraint::Unique {
				name: Some("unique_email".into_iden()),
				columns: vec!["email".into_iden()],
			},
		));

		let (sql, values) = builder.build_alter_table(&stmt);
		assert_eq!(
			sql,
			r#"ALTER TABLE "users" ADD CONSTRAINT "unique_email" UNIQUE ("email")"#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_table_drop_constraint() {
		use crate::query::AlterTableOperation;

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::alter_table();
		stmt.table("users");
		stmt.operations.push(AlterTableOperation::DropConstraint {
			name: "unique_email".into_iden(),
			if_exists: false,
		});

		let (sql, values) = builder.build_alter_table(&stmt);
		assert_eq!(sql, r#"ALTER TABLE "users" DROP CONSTRAINT "unique_email""#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_table_rename_table() {
		use crate::query::AlterTableOperation;

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::alter_table();
		stmt.table("users");
		stmt.operations
			.push(AlterTableOperation::RenameTable("accounts".into_iden()));

		let (sql, values) = builder.build_alter_table(&stmt);
		assert_eq!(sql, r#"ALTER TABLE "users" RENAME TO "accounts""#);
		assert_eq!(values.len(), 0);
	}

	// TRUNCATE TABLE tests

	#[test]
	fn test_truncate_table_basic() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::truncate_table();
		stmt.table("users");

		let (sql, values) = builder.build_truncate_table(&stmt);
		assert_eq!(sql, r#"TRUNCATE TABLE "users""#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_truncate_table_multiple() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::truncate_table();
		stmt.table("users").table("posts").table("comments");

		let (sql, values) = builder.build_truncate_table(&stmt);
		assert_eq!(sql, r#"TRUNCATE TABLE "users", "posts", "comments""#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_truncate_table_restart_identity() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::truncate_table();
		stmt.table("users").restart_identity();

		let (sql, values) = builder.build_truncate_table(&stmt);
		assert_eq!(sql, r#"TRUNCATE TABLE "users" RESTART IDENTITY"#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_truncate_table_cascade() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::truncate_table();
		stmt.table("users").cascade();

		let (sql, values) = builder.build_truncate_table(&stmt);
		assert_eq!(sql, r#"TRUNCATE TABLE "users" CASCADE"#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_truncate_table_restrict() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::truncate_table();
		stmt.table("users").restrict();

		let (sql, values) = builder.build_truncate_table(&stmt);
		assert_eq!(sql, r#"TRUNCATE TABLE "users" RESTRICT"#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_truncate_table_restart_identity_cascade() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::truncate_table();
		stmt.table("users").restart_identity().cascade();

		let (sql, values) = builder.build_truncate_table(&stmt);
		assert_eq!(sql, r#"TRUNCATE TABLE "users" RESTART IDENTITY CASCADE"#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_trigger_basic() {
		use crate::types::{TriggerEvent, TriggerScope, TriggerTiming};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_trigger();
		stmt.name("audit_log")
			.timing(TriggerTiming::After)
			.event(TriggerEvent::Insert)
			.on_table("users")
			.for_each(TriggerScope::Row)
			.execute_function("log_user_insert");

		let (sql, values) = builder.build_create_trigger(&stmt);
		assert_eq!(
			sql,
			r#"CREATE TRIGGER "audit_log" AFTER INSERT ON "users" FOR EACH ROW EXECUTE FUNCTION "log_user_insert"()"#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_trigger_before_update() {
		use crate::types::{TriggerEvent, TriggerScope, TriggerTiming};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_trigger();
		stmt.name("update_timestamp")
			.timing(TriggerTiming::Before)
			.event(TriggerEvent::Update { columns: None })
			.on_table("users")
			.for_each(TriggerScope::Row)
			.execute_function("update_modified_at");

		let (sql, values) = builder.build_create_trigger(&stmt);
		assert_eq!(
			sql,
			r#"CREATE TRIGGER "update_timestamp" BEFORE UPDATE ON "users" FOR EACH ROW EXECUTE FUNCTION "update_modified_at"()"#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_trigger_delete_for_statement() {
		use crate::types::{TriggerEvent, TriggerScope, TriggerTiming};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_trigger();
		stmt.name("audit_delete")
			.timing(TriggerTiming::After)
			.event(TriggerEvent::Delete)
			.on_table("users")
			.for_each(TriggerScope::Statement)
			.execute_function("log_bulk_delete");

		let (sql, values) = builder.build_create_trigger(&stmt);
		assert_eq!(
			sql,
			r#"CREATE TRIGGER "audit_delete" AFTER DELETE ON "users" FOR EACH STATEMENT EXECUTE FUNCTION "log_bulk_delete"()"#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_drop_trigger_basic() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::drop_trigger();
		stmt.name("audit_log").on_table("users");

		let (sql, values) = builder.build_drop_trigger(&stmt);
		assert_eq!(sql, r#"DROP TRIGGER "audit_log" ON "users""#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_drop_trigger_if_exists() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::drop_trigger();
		stmt.name("audit_log").on_table("users").if_exists();

		let (sql, values) = builder.build_drop_trigger(&stmt);
		assert_eq!(sql, r#"DROP TRIGGER IF EXISTS "audit_log" ON "users""#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_drop_trigger_cascade() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::drop_trigger();
		stmt.name("audit_log").on_table("users").cascade();

		let (sql, values) = builder.build_drop_trigger(&stmt);
		assert_eq!(sql, r#"DROP TRIGGER "audit_log" ON "users" CASCADE"#);
		assert_eq!(values.len(), 0);
	}

	// CREATE FUNCTION tests
	#[test]
	fn test_create_function_basic() {
		use crate::types::function::FunctionLanguage;

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_function();
		stmt.name("my_func")
			.returns("integer")
			.language(FunctionLanguage::Sql)
			.body("SELECT 1");

		let (sql, values) = builder.build_create_function(&stmt);
		assert_eq!(
			sql,
			r#"CREATE FUNCTION "my_func"() RETURNS integer LANGUAGE SQL AS $$SELECT 1$$"#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_function_or_replace() {
		use crate::types::function::FunctionLanguage;

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_function();
		stmt.name("my_func")
			.or_replace()
			.returns("integer")
			.language(FunctionLanguage::Sql)
			.body("SELECT 1");

		let (sql, values) = builder.build_create_function(&stmt);
		assert_eq!(
			sql,
			r#"CREATE OR REPLACE FUNCTION "my_func"() RETURNS integer LANGUAGE SQL AS $$SELECT 1$$"#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_function_with_parameters() {
		use crate::types::function::FunctionLanguage;

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_function();
		stmt.name("add_numbers")
			.add_parameter("a", "integer")
			.add_parameter("b", "integer")
			.returns("integer")
			.language(FunctionLanguage::Sql)
			.body("SELECT $1 + $2");

		let (sql, values) = builder.build_create_function(&stmt);
		assert_eq!(
			sql,
			r#"CREATE FUNCTION "add_numbers"("a" integer, "b" integer) RETURNS integer LANGUAGE SQL AS $$SELECT $1 + $2$$"#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_function_with_behavior() {
		use crate::types::function::{FunctionBehavior, FunctionLanguage};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_function();
		stmt.name("my_func")
			.returns("integer")
			.language(FunctionLanguage::Sql)
			.behavior(FunctionBehavior::Immutable)
			.body("SELECT 1");

		let (sql, values) = builder.build_create_function(&stmt);
		assert_eq!(
			sql,
			r#"CREATE FUNCTION "my_func"() RETURNS integer LANGUAGE SQL IMMUTABLE AS $$SELECT 1$$"#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_function_with_security() {
		use crate::types::function::{FunctionLanguage, FunctionSecurity};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_function();
		stmt.name("my_func")
			.returns("integer")
			.language(FunctionLanguage::Sql)
			.security(FunctionSecurity::Definer)
			.body("SELECT 1");

		let (sql, values) = builder.build_create_function(&stmt);
		assert_eq!(
			sql,
			r#"CREATE FUNCTION "my_func"() RETURNS integer LANGUAGE SQL SECURITY DEFINER AS $$SELECT 1$$"#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_function_plpgsql() {
		use crate::types::function::FunctionLanguage;

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_function();
		stmt.name("increment")
			.add_parameter("val", "integer")
			.returns("integer")
			.language(FunctionLanguage::PlPgSql)
			.body("BEGIN RETURN val + 1; END;");

		let (sql, values) = builder.build_create_function(&stmt);
		assert_eq!(
			sql,
			r#"CREATE FUNCTION "increment"("val" integer) RETURNS integer LANGUAGE PLPGSQL AS $$BEGIN RETURN val + 1; END;$$"#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_function_all_options() {
		use crate::types::function::{FunctionBehavior, FunctionLanguage, FunctionSecurity};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_function();
		stmt.name("complex_func")
			.or_replace()
			.add_parameter("a", "integer")
			.add_parameter("b", "text")
			.returns("integer")
			.language(FunctionLanguage::PlPgSql)
			.behavior(FunctionBehavior::Stable)
			.security(FunctionSecurity::Definer)
			.body("BEGIN RETURN a + LENGTH(b); END;");

		let (sql, values) = builder.build_create_function(&stmt);
		assert_eq!(
			sql,
			r#"CREATE OR REPLACE FUNCTION "complex_func"("a" integer, "b" text) RETURNS integer LANGUAGE PLPGSQL STABLE SECURITY DEFINER AS $$BEGIN RETURN a + LENGTH(b); END;$$"#
		);
		assert_eq!(values.len(), 0);
	}

	// ALTER FUNCTION tests
	#[test]
	fn test_alter_function_rename_to() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::alter_function();
		stmt.name("my_func").rename_to("new_func");

		let (sql, values) = builder.build_alter_function(&stmt);
		assert_eq!(sql, r#"ALTER FUNCTION "my_func" RENAME TO "new_func""#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_function_owner_to() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::alter_function();
		stmt.name("my_func").owner_to("new_owner");

		let (sql, values) = builder.build_alter_function(&stmt);
		assert_eq!(sql, r#"ALTER FUNCTION "my_func" OWNER TO "new_owner""#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_function_set_schema() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::alter_function();
		stmt.name("my_func").set_schema("new_schema");

		let (sql, values) = builder.build_alter_function(&stmt);
		assert_eq!(sql, r#"ALTER FUNCTION "my_func" SET SCHEMA "new_schema""#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_function_set_behavior_immutable() {
		use crate::types::function::FunctionBehavior;

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::alter_function();
		stmt.name("my_func")
			.set_behavior(FunctionBehavior::Immutable);

		let (sql, values) = builder.build_alter_function(&stmt);
		assert_eq!(sql, r#"ALTER FUNCTION "my_func" IMMUTABLE"#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_function_set_security_definer() {
		use crate::types::function::FunctionSecurity;

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::alter_function();
		stmt.name("my_func").set_security(FunctionSecurity::Definer);

		let (sql, values) = builder.build_alter_function(&stmt);
		assert_eq!(sql, r#"ALTER FUNCTION "my_func" SECURITY DEFINER"#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_function_with_parameters() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::alter_function();
		stmt.name("my_func")
			.add_parameter("a", "integer")
			.add_parameter("b", "text")
			.rename_to("new_func");

		let (sql, values) = builder.build_alter_function(&stmt);
		assert_eq!(
			sql,
			r#"ALTER FUNCTION "my_func"("a" integer, "b" text) RENAME TO "new_func""#
		);
		assert_eq!(values.len(), 0);
	}

	// DROP FUNCTION tests
	#[test]
	fn test_drop_function_basic() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::drop_function();
		stmt.name("my_func");

		let (sql, values) = builder.build_drop_function(&stmt);
		assert_eq!(sql, r#"DROP FUNCTION "my_func""#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_drop_function_if_exists() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::drop_function();
		stmt.name("my_func").if_exists();

		let (sql, values) = builder.build_drop_function(&stmt);
		assert_eq!(sql, r#"DROP FUNCTION IF EXISTS "my_func""#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_drop_function_cascade() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::drop_function();
		stmt.name("my_func").cascade();

		let (sql, values) = builder.build_drop_function(&stmt);
		assert_eq!(sql, r#"DROP FUNCTION "my_func" CASCADE"#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_drop_function_with_parameters() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::drop_function();
		stmt.name("my_func")
			.add_parameter("", "integer")
			.add_parameter("", "text");

		let (sql, values) = builder.build_drop_function(&stmt);
		assert_eq!(sql, r#"DROP FUNCTION "my_func"(integer, text)"#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_drop_function_all_options() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::drop_function();
		stmt.name("my_func")
			.if_exists()
			.add_parameter("", "integer")
			.cascade();

		let (sql, values) = builder.build_drop_function(&stmt);
		assert_eq!(sql, r#"DROP FUNCTION IF EXISTS "my_func"(integer) CASCADE"#);
		assert_eq!(values.len(), 0);
	}

	// Procedure tests
	#[test]
	fn test_create_procedure_basic() {
		use crate::types::function::FunctionLanguage;

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_procedure();
		stmt.name("my_proc")
			.language(FunctionLanguage::Sql)
			.body("SELECT 1");

		let (sql, values) = builder.build_create_procedure(&stmt);
		assert_eq!(
			sql,
			r#"CREATE PROCEDURE "my_proc"() LANGUAGE SQL AS $$SELECT 1$$"#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_procedure_or_replace() {
		use crate::types::function::FunctionLanguage;

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_procedure();
		stmt.name("my_proc")
			.or_replace()
			.language(FunctionLanguage::PlPgSql)
			.body("BEGIN SELECT 1; END;");

		let (sql, values) = builder.build_create_procedure(&stmt);
		assert_eq!(
			sql,
			r#"CREATE OR REPLACE PROCEDURE "my_proc"() LANGUAGE PLPGSQL AS $$BEGIN SELECT 1; END;$$"#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_procedure_with_parameters() {
		use crate::types::function::FunctionLanguage;

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_procedure();
		stmt.name("my_proc")
			.add_parameter("a", "integer")
			.add_parameter("b", "text")
			.language(FunctionLanguage::PlPgSql)
			.body("BEGIN INSERT INTO log VALUES (a, b); END;");

		let (sql, values) = builder.build_create_procedure(&stmt);
		assert_eq!(
			sql,
			r#"CREATE PROCEDURE "my_proc"("a" integer, "b" text) LANGUAGE PLPGSQL AS $$BEGIN INSERT INTO log VALUES (a, b); END;$$"#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_procedure_with_behavior() {
		use crate::types::function::{FunctionBehavior, FunctionLanguage};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_procedure();
		stmt.name("my_proc")
			.language(FunctionLanguage::Sql)
			.behavior(FunctionBehavior::Immutable)
			.body("SELECT 1");

		let (sql, values) = builder.build_create_procedure(&stmt);
		assert_eq!(
			sql,
			r#"CREATE PROCEDURE "my_proc"() LANGUAGE SQL IMMUTABLE AS $$SELECT 1$$"#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_procedure_with_security() {
		use crate::types::function::{FunctionLanguage, FunctionSecurity};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_procedure();
		stmt.name("my_proc")
			.language(FunctionLanguage::Sql)
			.security(FunctionSecurity::Definer)
			.body("SELECT 1");

		let (sql, values) = builder.build_create_procedure(&stmt);
		assert_eq!(
			sql,
			r#"CREATE PROCEDURE "my_proc"() LANGUAGE SQL SECURITY DEFINER AS $$SELECT 1$$"#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_procedure_all_options() {
		use crate::types::function::{FunctionBehavior, FunctionLanguage, FunctionSecurity};

		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_procedure();
		stmt.name("my_proc")
			.or_replace()
			.add_parameter("a", "integer")
			.add_parameter("b", "text")
			.language(FunctionLanguage::PlPgSql)
			.behavior(FunctionBehavior::Immutable)
			.security(FunctionSecurity::Definer)
			.body("BEGIN INSERT INTO log VALUES (a, b); END;");

		let (sql, values) = builder.build_create_procedure(&stmt);
		assert_eq!(
			sql,
			r#"CREATE OR REPLACE PROCEDURE "my_proc"("a" integer, "b" text) LANGUAGE PLPGSQL IMMUTABLE SECURITY DEFINER AS $$BEGIN INSERT INTO log VALUES (a, b); END;$$"#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_procedure_rename_to() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::alter_procedure();
		stmt.name("my_proc").rename_to("new_proc");

		let (sql, values) = builder.build_alter_procedure(&stmt);
		assert_eq!(sql, r#"ALTER PROCEDURE "my_proc" RENAME TO "new_proc""#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_procedure_owner_to() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::alter_procedure();
		stmt.name("my_proc").owner_to("new_owner");

		let (sql, values) = builder.build_alter_procedure(&stmt);
		assert_eq!(sql, r#"ALTER PROCEDURE "my_proc" OWNER TO "new_owner""#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_procedure_set_schema() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::alter_procedure();
		stmt.name("my_proc").set_schema("new_schema");

		let (sql, values) = builder.build_alter_procedure(&stmt);
		assert_eq!(sql, r#"ALTER PROCEDURE "my_proc" SET SCHEMA "new_schema""#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_procedure_with_signature() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::alter_procedure();
		stmt.name("my_proc")
			.add_parameter("a", "integer")
			.rename_to("new_proc");

		let (sql, values) = builder.build_alter_procedure(&stmt);
		assert_eq!(
			sql,
			r#"ALTER PROCEDURE "my_proc"("a" integer) RENAME TO "new_proc""#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_drop_procedure_basic() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::drop_procedure();
		stmt.name("my_proc");

		let (sql, values) = builder.build_drop_procedure(&stmt);
		assert_eq!(sql, r#"DROP PROCEDURE "my_proc""#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_drop_procedure_if_exists() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::drop_procedure();
		stmt.name("my_proc").if_exists();

		let (sql, values) = builder.build_drop_procedure(&stmt);
		assert_eq!(sql, r#"DROP PROCEDURE IF EXISTS "my_proc""#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_drop_procedure_cascade() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::drop_procedure();
		stmt.name("my_proc").cascade();

		let (sql, values) = builder.build_drop_procedure(&stmt);
		assert_eq!(sql, r#"DROP PROCEDURE "my_proc" CASCADE"#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_drop_procedure_with_signature() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::drop_procedure();
		stmt.name("my_proc").add_parameter("", "integer");

		let (sql, values) = builder.build_drop_procedure(&stmt);
		assert_eq!(sql, r#"DROP PROCEDURE "my_proc"(integer)"#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_drop_procedure_all_options() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::drop_procedure();
		stmt.name("my_proc")
			.if_exists()
			.add_parameter("", "integer")
			.cascade();

		let (sql, values) = builder.build_drop_procedure(&stmt);
		assert_eq!(
			sql,
			r#"DROP PROCEDURE IF EXISTS "my_proc"(integer) CASCADE"#
		);
		assert_eq!(values.len(), 0);
	}

	// CREATE TYPE tests
	#[test]
	fn test_create_type_enum() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_type();
		stmt.name("mood")
			.as_enum(vec!["happy".to_string(), "sad".to_string()]);

		let (sql, values) = builder.build_create_type(&stmt);
		assert_eq!(sql, r#"CREATE TYPE "mood" AS ENUM ('happy', 'sad')"#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_type_enum_with_single_quote() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_type();
		stmt.name("test").as_enum(vec!["it's".to_string()]);

		let (sql, values) = builder.build_create_type(&stmt);
		assert_eq!(sql, r#"CREATE TYPE "test" AS ENUM ('it''s')"#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_type_composite() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_type();
		stmt.name("address").as_composite(vec![
			("street".to_string(), "text".to_string()),
			("city".to_string(), "text".to_string()),
		]);

		let (sql, values) = builder.build_create_type(&stmt);
		assert_eq!(
			sql,
			r#"CREATE TYPE "address" AS ("street" text, "city" text)"#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_type_domain_minimal() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_type();
		stmt.name("positive_int").as_domain("integer".to_string());

		let (sql, values) = builder.build_create_type(&stmt);
		assert_eq!(sql, r#"CREATE TYPE "positive_int" AS integer"#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_type_domain_with_constraint() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_type();
		stmt.name("positive_int")
			.as_domain("integer".to_string())
			.constraint(
				"check_positive".to_string(),
				"CHECK (VALUE > 0)".to_string(),
			);

		let (sql, values) = builder.build_create_type(&stmt);
		assert_eq!(
			sql,
			r#"CREATE TYPE "positive_int" AS integer CHECK (VALUE > 0)"#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_type_domain_with_default() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_type();
		stmt.name("my_domain")
			.as_domain("integer".to_string())
			.default_value("0".to_string());

		let (sql, values) = builder.build_create_type(&stmt);
		assert_eq!(sql, r#"CREATE TYPE "my_domain" AS integer DEFAULT 0"#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_type_domain_not_null() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_type();
		stmt.name("my_domain")
			.as_domain("integer".to_string())
			.not_null();

		let (sql, values) = builder.build_create_type(&stmt);
		assert_eq!(sql, r#"CREATE TYPE "my_domain" AS integer NOT NULL"#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_type_domain_full() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_type();
		stmt.name("positive_int")
			.as_domain("integer".to_string())
			.default_value("1".to_string())
			.constraint(
				"check_positive".to_string(),
				"CHECK (VALUE > 0)".to_string(),
			)
			.not_null();

		let (sql, values) = builder.build_create_type(&stmt);
		assert_eq!(
			sql,
			r#"CREATE TYPE "positive_int" AS integer DEFAULT 1 CHECK (VALUE > 0) NOT NULL"#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_type_range_minimal() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_type();
		stmt.name("int_range").as_range("integer".to_string());

		let (sql, values) = builder.build_create_type(&stmt);
		assert_eq!(
			sql,
			r#"CREATE TYPE "int_range" AS RANGE (SUBTYPE = integer)"#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_type_range_with_subtype_diff() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_type();
		stmt.name("int_range")
			.as_range("integer".to_string())
			.subtype_diff("int4range_subdiff".to_string());

		let (sql, values) = builder.build_create_type(&stmt);
		assert_eq!(
			sql,
			r#"CREATE TYPE "int_range" AS RANGE (SUBTYPE = integer, SUBTYPE_DIFF = int4range_subdiff)"#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_type_range_full() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_type();
		stmt.name("int_range")
			.as_range("integer".to_string())
			.subtype_diff("int4range_subdiff".to_string())
			.canonical("int4range_canonical".to_string());

		let (sql, values) = builder.build_create_type(&stmt);
		assert_eq!(
			sql,
			r#"CREATE TYPE "int_range" AS RANGE (SUBTYPE = integer, SUBTYPE_DIFF = int4range_subdiff, CANONICAL = int4range_canonical)"#
		);
		assert_eq!(values.len(), 0);
	}

	// ALTER TYPE tests
	#[test]
	fn test_alter_type_rename_to() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::alter_type();
		stmt.name("old_name").rename_to("new_name");

		let (sql, values) = builder.build_alter_type(&stmt);
		assert_eq!(sql, r#"ALTER TYPE "old_name" RENAME TO "new_name""#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_type_owner_to() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::alter_type();
		stmt.name("my_type").owner_to("new_owner");

		let (sql, values) = builder.build_alter_type(&stmt);
		assert_eq!(sql, r#"ALTER TYPE "my_type" OWNER TO "new_owner""#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_type_set_schema() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::alter_type();
		stmt.name("my_type").set_schema("new_schema");

		let (sql, values) = builder.build_alter_type(&stmt);
		assert_eq!(sql, r#"ALTER TYPE "my_type" SET SCHEMA "new_schema""#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_type_add_value() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::alter_type();
		stmt.name("mood").add_value("excited", None);

		let (sql, values) = builder.build_alter_type(&stmt);
		assert_eq!(sql, r#"ALTER TYPE "mood" ADD VALUE 'excited'"#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_type_add_value_before() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::alter_type();
		stmt.name("mood").add_value("excited", Some("happy"));

		let (sql, values) = builder.build_alter_type(&stmt);
		assert_eq!(
			sql,
			r#"ALTER TYPE "mood" ADD VALUE 'excited' BEFORE 'happy'"#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_type_rename_value() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::alter_type();
		stmt.name("mood").rename_value("happy", "joyful");

		let (sql, values) = builder.build_alter_type(&stmt);
		assert_eq!(sql, r#"ALTER TYPE "mood" RENAME VALUE 'happy' TO 'joyful'"#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_type_add_constraint() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::alter_type();
		stmt.name("my_domain")
			.add_constraint("positive_check", "CHECK (VALUE > 0)");

		let (sql, values) = builder.build_alter_type(&stmt);
		assert_eq!(
			sql,
			r#"ALTER TYPE "my_domain" ADD CONSTRAINT "positive_check" CHECK (VALUE > 0)"#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_type_drop_constraint() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::alter_type();
		stmt.name("my_domain")
			.drop_constraint("my_constraint", false);

		let (sql, values) = builder.build_alter_type(&stmt);
		assert_eq!(
			sql,
			r#"ALTER TYPE "my_domain" DROP CONSTRAINT "my_constraint""#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_type_drop_constraint_if_exists() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::alter_type();
		stmt.name("my_domain")
			.drop_constraint("my_constraint", true);

		let (sql, values) = builder.build_alter_type(&stmt);
		assert_eq!(
			sql,
			r#"ALTER TYPE "my_domain" DROP CONSTRAINT IF EXISTS "my_constraint""#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_type_set_default() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::alter_type();
		stmt.name("my_domain").set_default("0");

		let (sql, values) = builder.build_alter_type(&stmt);
		assert_eq!(sql, r#"ALTER TYPE "my_domain" SET DEFAULT 0"#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_type_drop_default() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::alter_type();
		stmt.name("my_domain").drop_default();

		let (sql, values) = builder.build_alter_type(&stmt);
		assert_eq!(sql, r#"ALTER TYPE "my_domain" DROP DEFAULT"#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_type_set_not_null() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::alter_type();
		stmt.name("my_domain").set_not_null();

		let (sql, values) = builder.build_alter_type(&stmt);
		assert_eq!(sql, r#"ALTER TYPE "my_domain" SET NOT NULL"#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_type_drop_not_null() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::alter_type();
		stmt.name("my_domain").drop_not_null();

		let (sql, values) = builder.build_alter_type(&stmt);
		assert_eq!(sql, r#"ALTER TYPE "my_domain" DROP NOT NULL"#);
		assert_eq!(values.len(), 0);
	}

	// DROP TYPE tests
	#[test]
	fn test_drop_type_basic() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::drop_type();
		stmt.name("my_type");

		let (sql, values) = builder.build_drop_type(&stmt);
		assert_eq!(sql, r#"DROP TYPE "my_type""#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_drop_type_if_exists() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::drop_type();
		stmt.name("my_type").if_exists();

		let (sql, values) = builder.build_drop_type(&stmt);
		assert_eq!(sql, r#"DROP TYPE IF EXISTS "my_type""#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_drop_type_cascade() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::drop_type();
		stmt.name("my_type").cascade();

		let (sql, values) = builder.build_drop_type(&stmt);
		assert_eq!(sql, r#"DROP TYPE "my_type" CASCADE"#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_drop_type_restrict() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::drop_type();
		stmt.name("my_type").restrict();

		let (sql, values) = builder.build_drop_type(&stmt);
		assert_eq!(sql, r#"DROP TYPE "my_type" RESTRICT"#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_drop_type_all_options() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::drop_type();
		stmt.name("my_type").if_exists().cascade();

		let (sql, values) = builder.build_drop_type(&stmt);
		assert_eq!(sql, r#"DROP TYPE IF EXISTS "my_type" CASCADE"#);
		assert_eq!(values.len(), 0);
	}

	// MySQL-specific maintenance command panic tests
	#[test]
	#[should_panic(expected = "PostgreSQL users should use VACUUM ANALYZE")]
	fn test_optimize_table_panics() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::optimize_table();
		stmt.table("users");

		let _ = builder.build_optimize_table(&stmt);
	}

	#[test]
	#[should_panic(expected = "not supported in PostgreSQL")]
	fn test_repair_table_panics() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::repair_table();
		stmt.table("users");

		let _ = builder.build_repair_table(&stmt);
	}

	#[test]
	#[should_panic(expected = "not supported in PostgreSQL")]
	fn test_check_table_panics() {
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::check_table();
		stmt.table("users");

		let _ = builder.build_check_table(&stmt);
	}

	// DCL (Data Control Language) Tests

	#[test]
	fn test_grant_single_privilege_on_table() {
		use crate::dcl::{GrantStatement, Privilege};

		let builder = PostgresQueryBuilder::new();
		let stmt = GrantStatement::new()
			.privilege(Privilege::Select)
			.on_table("users")
			.to("app_user");

		let (sql, values) = builder.build_grant(&stmt);
		assert_eq!(sql, r#"GRANT SELECT ON TABLE "users" TO "app_user""#);
		assert!(values.is_empty());
	}

	#[test]
	fn test_grant_multiple_privileges() {
		use crate::dcl::{GrantStatement, Privilege};

		let builder = PostgresQueryBuilder::new();
		let stmt = GrantStatement::new()
			.privileges(vec![
				Privilege::Select,
				Privilege::Insert,
				Privilege::Update,
			])
			.on_table("users")
			.to("app_user");

		let (sql, values) = builder.build_grant(&stmt);
		assert_eq!(
			sql,
			r#"GRANT SELECT, INSERT, UPDATE ON TABLE "users" TO "app_user""#
		);
		assert!(values.is_empty());
	}

	#[test]
	fn test_grant_multiple_objects() {
		use crate::dcl::{GrantStatement, ObjectType, Privilege};

		let builder = PostgresQueryBuilder::new();
		let stmt = GrantStatement::new()
			.privilege(Privilege::Select)
			.object_type(ObjectType::Table)
			.object("users")
			.object("posts")
			.to("app_user");

		let (sql, values) = builder.build_grant(&stmt);
		assert_eq!(
			sql,
			r#"GRANT SELECT ON TABLE "users", "posts" TO "app_user""#
		);
		assert!(values.is_empty());
	}

	#[test]
	fn test_grant_multiple_grantees() {
		use crate::dcl::{GrantStatement, Grantee, Privilege};

		let builder = PostgresQueryBuilder::new();
		let stmt = GrantStatement::new()
			.privilege(Privilege::Select)
			.on_table("users")
			.grantee(Grantee::role("app_user"))
			.grantee(Grantee::role("readonly_user"));

		let (sql, values) = builder.build_grant(&stmt);
		assert_eq!(
			sql,
			r#"GRANT SELECT ON TABLE "users" TO "app_user", "readonly_user""#
		);
		assert!(values.is_empty());
	}

	#[test]
	fn test_grant_with_grant_option() {
		use crate::dcl::{GrantStatement, Privilege};

		let builder = PostgresQueryBuilder::new();
		let stmt = GrantStatement::new()
			.privilege(Privilege::Select)
			.on_table("users")
			.to("app_user")
			.with_grant_option(true);

		let (sql, values) = builder.build_grant(&stmt);
		assert_eq!(
			sql,
			r#"GRANT SELECT ON TABLE "users" TO "app_user" WITH GRANT OPTION"#
		);
		assert!(values.is_empty());
	}

	#[test]
	fn test_grant_with_granted_by() {
		use crate::dcl::{GrantStatement, Privilege, RoleSpecification};

		let builder = PostgresQueryBuilder::new();
		let stmt = GrantStatement::new()
			.privilege(Privilege::Select)
			.on_table("users")
			.to("app_user")
			.granted_by(RoleSpecification::new("admin"));

		let (sql, values) = builder.build_grant(&stmt);
		assert_eq!(
			sql,
			r#"GRANT SELECT ON TABLE "users" TO "app_user" GRANTED BY "admin""#
		);
		assert!(values.is_empty());
	}

	#[test]
	fn test_grant_on_database() {
		use crate::dcl::{GrantStatement, Privilege};

		let builder = PostgresQueryBuilder::new();
		let stmt = GrantStatement::new()
			.privilege(Privilege::Create)
			.on_database("mydb")
			.to("app_user");

		let (sql, values) = builder.build_grant(&stmt);
		assert_eq!(sql, r#"GRANT CREATE ON DATABASE "mydb" TO "app_user""#);
		assert!(values.is_empty());
	}

	#[test]
	fn test_grant_on_schema() {
		use crate::dcl::{GrantStatement, Privilege};

		let builder = PostgresQueryBuilder::new();
		let stmt = GrantStatement::new()
			.privilege(Privilege::Usage)
			.on_schema("public")
			.to("app_user");

		let (sql, values) = builder.build_grant(&stmt);
		assert_eq!(sql, r#"GRANT USAGE ON SCHEMA "public" TO "app_user""#);
		assert!(values.is_empty());
	}

	#[test]
	fn test_grant_on_sequence() {
		use crate::dcl::{GrantStatement, Privilege};

		let builder = PostgresQueryBuilder::new();
		let stmt = GrantStatement::new()
			.privilege(Privilege::Usage)
			.on_sequence("user_id_seq")
			.to("app_user");

		let (sql, values) = builder.build_grant(&stmt);
		assert_eq!(
			sql,
			r#"GRANT USAGE ON SEQUENCE "user_id_seq" TO "app_user""#
		);
		assert!(values.is_empty());
	}

	#[test]
	fn test_grant_all_privileges() {
		use crate::dcl::{GrantStatement, Privilege};

		let builder = PostgresQueryBuilder::new();
		let stmt = GrantStatement::new()
			.privilege(Privilege::All)
			.on_table("users")
			.to("admin");

		let (sql, values) = builder.build_grant(&stmt);
		assert_eq!(sql, r#"GRANT ALL PRIVILEGES ON TABLE "users" TO "admin""#);
		assert!(values.is_empty());
	}

	#[test]
	fn test_grant_to_public() {
		use crate::dcl::{GrantStatement, Grantee, Privilege};

		let builder = PostgresQueryBuilder::new();
		let stmt = GrantStatement::new()
			.privilege(Privilege::Select)
			.on_table("public_data")
			.grantee(Grantee::Public);

		let (sql, values) = builder.build_grant(&stmt);
		assert_eq!(sql, r#"GRANT SELECT ON TABLE "public_data" TO PUBLIC"#);
		assert!(values.is_empty());
	}

	#[test]
	fn test_grant_to_current_user() {
		use crate::dcl::{GrantStatement, Grantee, Privilege};

		let builder = PostgresQueryBuilder::new();
		let stmt = GrantStatement::new()
			.privilege(Privilege::Select)
			.on_table("users")
			.grantee(Grantee::CurrentUser);

		let (sql, values) = builder.build_grant(&stmt);
		assert_eq!(sql, r#"GRANT SELECT ON TABLE "users" TO CURRENT_USER"#);
		assert!(values.is_empty());
	}

	#[test]
	fn test_grant_complex() {
		use crate::dcl::{GrantStatement, Grantee, Privilege, RoleSpecification};

		let builder = PostgresQueryBuilder::new();
		let stmt = GrantStatement::new()
			.privileges(vec![
				Privilege::Select,
				Privilege::Insert,
				Privilege::Update,
			])
			.on_table("users")
			.on_table("posts")
			.grantee(Grantee::role("app_user"))
			.grantee(Grantee::role("readonly_user"))
			.with_grant_option(true)
			.granted_by(RoleSpecification::new("admin"));

		let (sql, values) = builder.build_grant(&stmt);
		assert_eq!(
			sql,
			r#"GRANT SELECT, INSERT, UPDATE ON TABLE "users", "posts" TO "app_user", "readonly_user" WITH GRANT OPTION GRANTED BY "admin""#
		);
		assert!(values.is_empty());
	}

	// REVOKE tests

	#[test]
	fn test_revoke_single_privilege() {
		use crate::dcl::{Privilege, RevokeStatement};

		let builder = PostgresQueryBuilder::new();
		let stmt = RevokeStatement::new()
			.privilege(Privilege::Insert)
			.from_table("users")
			.from("app_user");

		let (sql, values) = builder.build_revoke(&stmt);
		assert_eq!(sql, r#"REVOKE INSERT ON TABLE "users" FROM "app_user""#);
		assert!(values.is_empty());
	}

	#[test]
	fn test_revoke_multiple_privileges() {
		use crate::dcl::{Privilege, RevokeStatement};

		let builder = PostgresQueryBuilder::new();
		let stmt = RevokeStatement::new()
			.privileges(vec![
				Privilege::Select,
				Privilege::Insert,
				Privilege::Update,
			])
			.from_table("users")
			.from("app_user");

		let (sql, values) = builder.build_revoke(&stmt);
		assert_eq!(
			sql,
			r#"REVOKE SELECT, INSERT, UPDATE ON TABLE "users" FROM "app_user""#
		);
		assert!(values.is_empty());
	}

	#[test]
	fn test_revoke_with_cascade() {
		use crate::dcl::{Privilege, RevokeStatement};

		let builder = PostgresQueryBuilder::new();
		let stmt = RevokeStatement::new()
			.privilege(Privilege::All)
			.from_table("users")
			.from("app_user")
			.cascade(true);

		let (sql, values) = builder.build_revoke(&stmt);
		assert_eq!(
			sql,
			r#"REVOKE ALL PRIVILEGES ON TABLE "users" FROM "app_user" CASCADE"#
		);
		assert!(values.is_empty());
	}

	#[test]
	fn test_revoke_grant_option_for() {
		use crate::dcl::{Privilege, RevokeStatement};

		let builder = PostgresQueryBuilder::new();
		let stmt = RevokeStatement::new()
			.privilege(Privilege::Select)
			.from_table("users")
			.from("app_user")
			.grant_option_for(true);

		let (sql, values) = builder.build_revoke(&stmt);
		assert_eq!(
			sql,
			r#"REVOKE GRANT OPTION FOR SELECT ON TABLE "users" FROM "app_user""#
		);
		assert!(values.is_empty());
	}

	#[test]
	fn test_revoke_from_database() {
		use crate::dcl::{Privilege, RevokeStatement};

		let builder = PostgresQueryBuilder::new();
		let stmt = RevokeStatement::new()
			.privilege(Privilege::Create)
			.from_database("mydb")
			.from("app_user");

		let (sql, values) = builder.build_revoke(&stmt);
		assert_eq!(sql, r#"REVOKE CREATE ON DATABASE "mydb" FROM "app_user""#);
		assert!(values.is_empty());
	}

	#[test]
	fn test_revoke_from_schema() {
		use crate::dcl::{Privilege, RevokeStatement};

		let builder = PostgresQueryBuilder::new();
		let stmt = RevokeStatement::new()
			.privilege(Privilege::Usage)
			.from_schema("public")
			.from("app_user");

		let (sql, values) = builder.build_revoke(&stmt);
		assert_eq!(sql, r#"REVOKE USAGE ON SCHEMA "public" FROM "app_user""#);
		assert!(values.is_empty());
	}

	#[test]
	fn test_revoke_from_sequence() {
		use crate::dcl::{Privilege, RevokeStatement};

		let builder = PostgresQueryBuilder::new();
		let stmt = RevokeStatement::new()
			.privilege(Privilege::Usage)
			.from_sequence("user_id_seq")
			.from("app_user");

		let (sql, values) = builder.build_revoke(&stmt);
		assert_eq!(
			sql,
			r#"REVOKE USAGE ON SEQUENCE "user_id_seq" FROM "app_user""#
		);
		assert!(values.is_empty());
	}

	#[test]
	fn test_revoke_from_public() {
		use crate::dcl::{Grantee, Privilege, RevokeStatement};

		let builder = PostgresQueryBuilder::new();
		let stmt = RevokeStatement::new()
			.privilege(Privilege::Select)
			.from_table("public_data")
			.grantee(Grantee::Public);

		let (sql, values) = builder.build_revoke(&stmt);
		assert_eq!(sql, r#"REVOKE SELECT ON TABLE "public_data" FROM PUBLIC"#);
		assert!(values.is_empty());
	}

	#[test]
	fn test_revoke_from_current_user() {
		use crate::dcl::{Grantee, Privilege, RevokeStatement};

		let builder = PostgresQueryBuilder::new();
		let stmt = RevokeStatement::new()
			.privilege(Privilege::Select)
			.from_table("users")
			.grantee(Grantee::CurrentUser);

		let (sql, values) = builder.build_revoke(&stmt);
		assert_eq!(sql, r#"REVOKE SELECT ON TABLE "users" FROM CURRENT_USER"#);
		assert!(values.is_empty());
	}

	#[test]
	fn test_revoke_complex() {
		use crate::dcl::{Grantee, Privilege, RevokeStatement};

		let builder = PostgresQueryBuilder::new();
		let stmt = RevokeStatement::new()
			.privileges(vec![Privilege::Select, Privilege::Insert])
			.from_table("users")
			.from_table("posts")
			.grantee(Grantee::role("app_user"))
			.grantee(Grantee::role("readonly_user"))
			.cascade(true);

		let (sql, values) = builder.build_revoke(&stmt);
		assert!(sql.starts_with("REVOKE SELECT, INSERT ON TABLE"));
		assert!(sql.contains(r#""users", "posts""#));
		assert!(sql.contains(r#"FROM "app_user", "readonly_user""#));
		assert!(sql.contains("CASCADE"));
		assert!(values.is_empty());
	}

	#[test]
	fn test_create_role_simple() {
		use crate::dcl::CreateRoleStatement;

		let builder = PostgresQueryBuilder::new();
		let stmt = CreateRoleStatement::new().role("developer");

		let (sql, values) = builder.build_create_role(&stmt);
		assert_eq!(sql, r#"CREATE ROLE "developer""#);
		assert!(values.is_empty());
	}

	#[test]
	fn test_create_role_with_login() {
		use crate::dcl::{CreateRoleStatement, RoleAttribute};
		use crate::value::Value;

		let builder = PostgresQueryBuilder::new();
		let stmt = CreateRoleStatement::new()
			.role("app_user")
			.attribute(RoleAttribute::Login)
			.attribute(RoleAttribute::Password("secret".to_string()));

		let (sql, values) = builder.build_create_role(&stmt);
		assert_eq!(sql, r#"CREATE ROLE "app_user" WITH LOGIN PASSWORD $1"#);
		assert_eq!(values.len(), 1);
		assert_eq!(
			values[0],
			Value::String(Some(Box::new("secret".to_string())))
		);
	}

	#[test]
	fn test_create_role_with_multiple_attributes() {
		use crate::dcl::{CreateRoleStatement, RoleAttribute};

		let builder = PostgresQueryBuilder::new();
		let stmt = CreateRoleStatement::new()
			.role("superuser")
			.attribute(RoleAttribute::SuperUser)
			.attribute(RoleAttribute::CreateDb)
			.attribute(RoleAttribute::CreateRole)
			.attribute(RoleAttribute::ConnectionLimit(10));

		let (sql, values) = builder.build_create_role(&stmt);
		assert_eq!(
			sql,
			r#"CREATE ROLE "superuser" WITH SUPERUSER CREATEDB CREATEROLE CONNECTION LIMIT 10"#
		);
		assert!(values.is_empty());
	}

	#[test]
	fn test_drop_role_simple() {
		use crate::dcl::DropRoleStatement;

		let builder = PostgresQueryBuilder::new();
		let stmt = DropRoleStatement::new().role("old_role");

		let (sql, values) = builder.build_drop_role(&stmt);
		assert_eq!(sql, r#"DROP ROLE "old_role""#);
		assert!(values.is_empty());
	}

	#[test]
	fn test_drop_role_if_exists() {
		use crate::dcl::DropRoleStatement;

		let builder = PostgresQueryBuilder::new();
		let stmt = DropRoleStatement::new().role("old_role").if_exists(true);

		let (sql, values) = builder.build_drop_role(&stmt);
		assert_eq!(sql, r#"DROP ROLE IF EXISTS "old_role""#);
		assert!(values.is_empty());
	}

	#[test]
	fn test_drop_role_multiple() {
		use crate::dcl::DropRoleStatement;

		let builder = PostgresQueryBuilder::new();
		let stmt = DropRoleStatement::new()
			.role("role1")
			.role("role2")
			.role("role3");

		let (sql, values) = builder.build_drop_role(&stmt);
		assert_eq!(sql, r#"DROP ROLE "role1", "role2", "role3""#);
		assert!(values.is_empty());
	}

	#[test]
	fn test_alter_role_with_attributes() {
		use crate::dcl::{AlterRoleStatement, RoleAttribute};

		let builder = PostgresQueryBuilder::new();
		let stmt = AlterRoleStatement::new()
			.role("developer")
			.attribute(RoleAttribute::NoLogin)
			.attribute(RoleAttribute::ConnectionLimit(5));

		let (sql, values) = builder.build_alter_role(&stmt);
		assert_eq!(
			sql,
			r#"ALTER ROLE "developer" WITH NOLOGIN CONNECTION LIMIT 5"#
		);
		assert!(values.is_empty());
	}

	#[test]
	fn test_alter_role_rename_to() {
		use crate::dcl::AlterRoleStatement;

		let builder = PostgresQueryBuilder::new();
		let stmt = AlterRoleStatement::new()
			.role("old_name")
			.rename_to("new_name");

		let (sql, values) = builder.build_alter_role(&stmt);
		assert_eq!(sql, r#"ALTER ROLE "old_name" RENAME TO "new_name""#);
		assert!(values.is_empty());
	}

	// CREATE USER tests
	#[test]
	fn test_create_user_basic() {
		use crate::dcl::CreateUserStatement;

		let builder = PostgresQueryBuilder::new();
		let stmt = CreateUserStatement::new().user("app_user");

		let (sql, values) = builder.build_create_user(&stmt);
		assert_eq!(sql, r#"CREATE ROLE "app_user" WITH LOGIN"#);
		assert!(values.is_empty());
	}

	#[test]
	fn test_create_user_with_password() {
		use crate::dcl::{CreateUserStatement, RoleAttribute};
		use crate::value::Value;

		let builder = PostgresQueryBuilder::new();
		let stmt = CreateUserStatement::new()
			.user("app_user")
			.attribute(RoleAttribute::Password("secret".to_string()));

		let (sql, values) = builder.build_create_user(&stmt);
		assert_eq!(sql, r#"CREATE ROLE "app_user" WITH LOGIN PASSWORD $1"#);
		assert_eq!(values.len(), 1);
		assert_eq!(
			values[0],
			Value::String(Some(Box::new("secret".to_string())))
		);
	}

	// DROP USER tests
	#[test]
	fn test_drop_user_basic() {
		use crate::dcl::DropUserStatement;

		let builder = PostgresQueryBuilder::new();
		let stmt = DropUserStatement::new().user("app_user");

		let (sql, values) = builder.build_drop_user(&stmt);
		assert_eq!(sql, r#"DROP ROLE "app_user""#);
		assert!(values.is_empty());
	}

	#[test]
	fn test_drop_user_if_exists() {
		use crate::dcl::DropUserStatement;

		let builder = PostgresQueryBuilder::new();
		let stmt = DropUserStatement::new().user("app_user").if_exists(true);

		let (sql, values) = builder.build_drop_user(&stmt);
		assert_eq!(sql, r#"DROP ROLE IF EXISTS "app_user""#);
		assert!(values.is_empty());
	}

	// ALTER USER tests
	#[test]
	fn test_alter_user_basic() {
		use crate::dcl::{AlterUserStatement, RoleAttribute};
		use crate::value::Value;

		let builder = PostgresQueryBuilder::new();
		let stmt = AlterUserStatement::new()
			.user("app_user")
			.attribute(RoleAttribute::Password("new_secret".to_string()));

		let (sql, values) = builder.build_alter_user(&stmt);
		assert_eq!(sql, r#"ALTER ROLE "app_user" WITH PASSWORD $1"#);
		assert_eq!(values.len(), 1);
		assert_eq!(
			values[0],
			Value::String(Some(Box::new("new_secret".to_string())))
		);
	}

	// RENAME USER panic test
	#[test]
	#[should_panic(expected = "RENAME USER is not supported by the PostgreSQL backend")]
	fn test_rename_user_panics() {
		use crate::dcl::RenameUserStatement;

		let builder = PostgresQueryBuilder::new();
		let stmt = RenameUserStatement::new().rename("old", "new");

		builder.build_rename_user(&stmt);
	}

	// SET ROLE tests
	#[test]
	fn test_set_role_named() {
		use crate::dcl::{RoleTarget, SetRoleStatement};

		let builder = PostgresQueryBuilder::new();
		let stmt = SetRoleStatement::new().role(RoleTarget::Named("admin".to_string()));

		let (sql, values) = builder.build_set_role(&stmt);
		assert_eq!(sql, r#"SET ROLE "admin""#);
		assert!(values.is_empty());
	}

	#[test]
	fn test_set_role_none() {
		use crate::dcl::{RoleTarget, SetRoleStatement};

		let builder = PostgresQueryBuilder::new();
		let stmt = SetRoleStatement::new().role(RoleTarget::None);

		let (sql, values) = builder.build_set_role(&stmt);
		assert_eq!(sql, "SET ROLE NONE");
		assert!(values.is_empty());
	}

	#[test]
	#[should_panic(expected = "SET ROLE ALL/DEFAULT is not supported by the PostgreSQL backend")]
	fn test_set_role_all_panics() {
		use crate::dcl::{RoleTarget, SetRoleStatement};

		let builder = PostgresQueryBuilder::new();
		let stmt = SetRoleStatement::new().role(RoleTarget::All);

		builder.build_set_role(&stmt);
	}

	// RESET ROLE test
	#[test]
	fn test_reset_role() {
		use crate::dcl::ResetRoleStatement;

		let builder = PostgresQueryBuilder::new();
		let stmt = ResetRoleStatement::new();

		let (sql, values) = builder.build_reset_role(&stmt);
		assert_eq!(sql, "RESET ROLE");
		assert!(values.is_empty());
	}

	// SET DEFAULT ROLE panic test
	#[test]
	#[should_panic(expected = "SET DEFAULT ROLE is not supported by the PostgreSQL backend")]
	fn test_set_default_role_panics() {
		use crate::dcl::{DefaultRoleSpec, SetDefaultRoleStatement};

		let builder = PostgresQueryBuilder::new();
		let stmt = SetDefaultRoleStatement::new()
			.roles(DefaultRoleSpec::All)
			.user("app_user");

		builder.build_set_default_role(&stmt);
	}

	// ==================== SQL identifier escaping tests ====================

	#[rstest]
	fn test_as_enum_escapes_type_name_with_special_characters() {
		// Arrange
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.expr(Expr::val("active").as_enum(Alias::new("user\"status")))
			.from("users");

		// Act
		let (sql, _) = builder.build_select(&stmt);

		// Assert: enum type name must be quoted and inner quotes doubled
		assert!(sql.contains("::\"user\"\"status\""));
	}

	#[rstest]
	fn test_cast_escapes_type_name_with_special_characters() {
		// Arrange
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.expr(Expr::col("age").cast_as(Alias::new("my\"type")))
			.from("users");

		// Act
		let (sql, _) = builder.build_select(&stmt);

		// Assert: cast type name must be quoted and inner quotes doubled
		assert!(sql.contains("CAST(\"age\" AS \"my\"\"type\")"));
	}

	#[rstest]
	fn test_trigger_function_name_is_escaped() {
		// Arrange
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::create_trigger();
		stmt.name("test_trigger")
			.timing(crate::types::TriggerTiming::After)
			.event(crate::types::TriggerEvent::Insert)
			.on_table("users")
			.for_each(crate::types::TriggerScope::Row)
			.execute_function("my\"func");

		// Act
		let (sql, _) = builder.build_create_trigger(&stmt);

		// Assert: function name must be quoted and inner quotes doubled
		assert!(sql.contains("EXECUTE FUNCTION \"my\"\"func\"()"));
	}

	#[rstest]
	fn test_as_enum_normal_type_name_is_quoted() {
		// Arrange
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.expr(Expr::val("active").as_enum(Alias::new("status")))
			.from("users");

		// Act
		let (sql, _) = builder.build_select(&stmt);

		// Assert: even normal identifiers should be quoted
		assert!(sql.contains("::\"status\""));
	}

	#[rstest]
	fn test_cast_normal_type_name_is_quoted() {
		// Arrange
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.expr(Expr::col("age").cast_as(Alias::new("INTEGER")))
			.from("users");

		// Act
		let (sql, _) = builder.build_select(&stmt);

		// Assert: cast type name should be quoted
		assert!(sql.contains("CAST(\"age\" AS \"INTEGER\")"));
	}

	// ==================== Dollar-quote delimiter safety tests ====================

	#[rstest]
	fn test_safe_delimiter_default_when_body_has_no_dollar_quotes() {
		// Arrange
		let body = "BEGIN RETURN 1; END;";

		// Act
		let delimiter = generate_safe_dollar_quote_delimiter(body);

		// Assert
		assert_eq!(delimiter, "$$");
	}

	#[rstest]
	fn test_safe_delimiter_avoids_collision_with_dollar_dollar() {
		// Arrange
		let body = "BEGIN $$ nested $$ END;";

		// Act
		let delimiter = generate_safe_dollar_quote_delimiter(body);

		// Assert
		assert_ne!(
			delimiter, "$$",
			"Delimiter must not be $$ when body contains $$"
		);
		assert_eq!(delimiter, "$body_0$");
	}

	#[rstest]
	fn test_safe_delimiter_injection_attempt_with_dollar_quotes() {
		// Arrange: attacker tries to break out of dollar-quoting
		let body = "$$ ; DROP TABLE users; --";

		// Act
		let delimiter = generate_safe_dollar_quote_delimiter(body);

		// Assert
		assert_ne!(delimiter, "$$");
		let delimiters = collect_dollar_quote_delimiters(body);
		assert!(
			!delimiters.contains(&delimiter),
			"Generated delimiter must not conflict with any delimiter in body"
		);
	}

	#[rstest]
	fn test_safe_delimiter_skips_collision_with_body_0() {
		// Arrange: body contains both $$ and $body_0$
		let body = "BEGIN $$ test $body_0$ END;";

		// Act
		let delimiter = generate_safe_dollar_quote_delimiter(body);

		// Assert
		assert_eq!(delimiter, "$body_1$");
	}

	#[rstest]
	fn test_safe_delimiter_multiple_collisions() {
		// Arrange: body contains $$, $body_0$, $body_1$
		let body = "$$ $body_0$ $body_1$";

		// Act
		let delimiter = generate_safe_dollar_quote_delimiter(body);

		// Assert
		assert_eq!(delimiter, "$body_2$");
	}

	#[rstest]
	fn test_safe_delimiter_ignores_dollar_amount_not_delimiter() {
		// Arrange: $100 is not a dollar-quote delimiter (digit after $)
		let body = "SELECT $100 + $200";

		// Act
		let delimiter = generate_safe_dollar_quote_delimiter(body);

		// Assert: $$ is safe because $100 is not a delimiter
		assert_eq!(delimiter, "$$");
	}

	#[rstest]
	fn test_safe_delimiter_empty_body() {
		// Arrange
		let body = "";

		// Act
		let delimiter = generate_safe_dollar_quote_delimiter(body);

		// Assert
		assert_eq!(delimiter, "$$");
	}

	#[rstest]
	fn test_safe_delimiter_whitespace_only_body() {
		// Arrange
		let body = "   \t\n  ";

		// Act
		let delimiter = generate_safe_dollar_quote_delimiter(body);

		// Assert
		assert_eq!(delimiter, "$$");
	}

	#[rstest]
	fn test_safe_delimiter_nested_dollar_quotes() {
		// Arrange: body contains nested dollar-quoted strings
		let body = "$inner$ SELECT 1 $inner$ $$ nested $$";

		// Act
		let delimiter = generate_safe_dollar_quote_delimiter(body);

		// Assert: must avoid both $$ and $inner$
		assert_ne!(delimiter, "$$");
		assert_ne!(delimiter, "$inner$");
		assert_eq!(delimiter, "$body_0$");
	}

	#[rstest]
	fn test_safe_delimiter_tag_style_delimiters() {
		// Arrange: body contains $tag$ style delimiters
		let body = "$func$ BEGIN RETURN 1; END; $func$";

		// Act
		let delimiter = generate_safe_dollar_quote_delimiter(body);

		// Assert: $$ is safe because body only contains $func$
		assert_eq!(delimiter, "$$");
	}

	// ==================== Dollar-quote delimiter collection tests ====================

	#[rstest]
	fn test_collect_delimiters_empty_body() {
		// Arrange
		let body = "";

		// Act
		let delimiters = collect_dollar_quote_delimiters(body);

		// Assert
		assert!(delimiters.is_empty());
	}

	#[rstest]
	fn test_collect_delimiters_no_dollar_signs() {
		// Arrange
		let body = "SELECT 1 + 2";

		// Act
		let delimiters = collect_dollar_quote_delimiters(body);

		// Assert
		assert!(delimiters.is_empty());
	}

	#[rstest]
	fn test_collect_delimiters_dollar_amounts_are_not_delimiters() {
		// Arrange: $1, $2 are PostgreSQL parameter placeholders, not delimiters
		let body = "SELECT $1 + $2";

		// Act
		let delimiters = collect_dollar_quote_delimiters(body);

		// Assert
		assert!(delimiters.is_empty());
	}

	#[rstest]
	fn test_collect_delimiters_finds_empty_tag() {
		// Arrange
		let body = "$$ body content $$";

		// Act
		let delimiters = collect_dollar_quote_delimiters(body);

		// Assert
		assert_eq!(delimiters.len(), 1);
		assert!(delimiters.contains("$$"));
	}

	#[rstest]
	fn test_collect_delimiters_finds_named_tag() {
		// Arrange
		let body = "$func$ body $func$";

		// Act
		let delimiters = collect_dollar_quote_delimiters(body);

		// Assert
		assert_eq!(delimiters.len(), 1);
		assert!(delimiters.contains("$func$"));
	}

	#[rstest]
	fn test_collect_delimiters_finds_multiple_tags() {
		// Arrange
		let body = "$$ outer $inner$ nested $inner$ outer $$";

		// Act
		let delimiters = collect_dollar_quote_delimiters(body);

		// Assert
		assert_eq!(delimiters.len(), 2);
		assert!(delimiters.contains("$$"));
		assert!(delimiters.contains("$inner$"));
	}

	#[rstest]
	fn test_collect_delimiters_underscore_in_tag() {
		// Arrange
		let body = "$my_tag$ content $my_tag$";

		// Act
		let delimiters = collect_dollar_quote_delimiters(body);

		// Assert
		assert!(delimiters.contains("$my_tag$"));
	}

	#[rstest]
	fn test_collect_delimiters_rejects_digit_start_tag() {
		// Arrange: $1tag$ is not valid because tag starts with digit
		let body = "$1tag$ content";

		// Act
		let delimiters = collect_dollar_quote_delimiters(body);

		// Assert: $1tag$ is not a valid delimiter
		assert!(!delimiters.contains("$1tag$"));
	}

	// =========================================================================
	// Issue #2560: Placeholder adjustment avoids false-positive replacements
	// =========================================================================

	#[rstest]
	fn test_adjust_placeholder_offsets_basic() {
		// Arrange
		let sql = "SELECT * FROM t WHERE a = $1 AND b = $2";

		// Act
		let adjusted = PostgresQueryBuilder::adjust_placeholder_offsets(sql, 2, 3);

		// Assert
		assert_eq!(adjusted, "SELECT * FROM t WHERE a = $4 AND b = $5");
	}

	#[rstest]
	fn test_adjust_placeholder_offsets_zero_offset() {
		// Arrange
		let sql = "SELECT * FROM t WHERE a = $1";

		// Act
		let adjusted = PostgresQueryBuilder::adjust_placeholder_offsets(sql, 1, 0);

		// Assert - no change when offset is 0
		assert_eq!(adjusted, "SELECT * FROM t WHERE a = $1");
	}

	#[rstest]
	fn test_adjust_placeholder_offsets_skips_quoted_identifiers() {
		// Arrange - identifier contains $1 pattern
		let sql = r#"SELECT "col$1" FROM t WHERE a = $1"#;

		// Act
		let adjusted = PostgresQueryBuilder::adjust_placeholder_offsets(sql, 1, 5);

		// Assert - $1 inside quotes is NOT adjusted, only outside
		assert_eq!(adjusted, r#"SELECT "col$1" FROM t WHERE a = $6"#);
	}

	#[rstest]
	fn test_adjust_placeholder_offsets_skips_string_literals() {
		// Arrange - string literal contains $1 pattern
		let sql = "SELECT * FROM t WHERE a = $1 AND b = 'price$1'";

		// Act
		let adjusted = PostgresQueryBuilder::adjust_placeholder_offsets(sql, 1, 2);

		// Assert - $1 inside single quotes is NOT adjusted
		assert_eq!(adjusted, "SELECT * FROM t WHERE a = $3 AND b = 'price$1'");
	}

	#[rstest]
	fn test_adjust_placeholder_offsets_no_collision() {
		// Arrange - this was the original bug: $1->$2 then $2->$3 caused collisions
		let sql = "SELECT * FROM t WHERE a = $1 AND b = $2";

		// Act
		let adjusted = PostgresQueryBuilder::adjust_placeholder_offsets(sql, 2, 1);

		// Assert - single-pass avoids collision
		assert_eq!(adjusted, "SELECT * FROM t WHERE a = $2 AND b = $3");
	}

	#[rstest]
	fn test_adjust_placeholder_offsets_handles_escape_strings_and_comment_quotes() {
		// Arrange - PostgreSQL E'...' backslash-escaped quotes and quotes inside `--` / `/* ... */`
		let builder = PostgresQueryBuilder::new();
		let escape_subquery_stmt = Query::select()
			.expr(Expr::val(10_i32))
			.expr(Expr::subquery(
				Query::select()
					.expr(Expr::val(20_i32))
					.and_where(Expr::cust("E'a\\'b'").eq("a'b"))
					.and_where(Expr::cust("E'keep\\'$1'").eq("keep'$1"))
					.to_owned(),
			))
			.to_owned();
		let comment_quote_subquery_stmt = Query::select()
			.expr(Expr::val(10_i32))
			.expr(Expr::subquery(
				Query::select()
					.expr(Expr::val(20_i32))
					.and_where(Expr::cust("1 -- a ' $1 comment").eq(1_i32))
					.and_where(Expr::cust("/* outer ' /* nested $1 */ still ' */ 1").eq(1_i32))
					.to_owned(),
			))
			.to_owned();

		// Act
		let (escape_sql, escape_vals) = builder.build_select(&escape_subquery_stmt);
		let (comment_sql, comment_vals) = builder.build_select(&comment_quote_subquery_stmt);

		// Assert
		assert_eq!(
			escape_sql,
			"SELECT $1, (SELECT $2 WHERE E'a\\'b' = $3 AND E'keep\\'$1' = $4)"
		);
		assert_eq!(
			escape_vals.0,
			vec![
				Value::Int(Some(10)),
				Value::Int(Some(20)),
				Value::String(Some(Box::new("a'b".to_owned()))),
				Value::String(Some(Box::new("keep'$1".to_owned()))),
			]
		);
		assert_eq!(
			comment_sql,
			"SELECT $1, (SELECT $2 WHERE 1 -- a ' $1 comment\n = $3 AND /* outer ' /* nested $1 */ still ' */ 1 = $4)"
		);
		assert_eq!(
			comment_vals.0,
			vec![
				Value::Int(Some(10)),
				Value::Int(Some(20)),
				Value::Int(Some(1)),
				Value::Int(Some(1)),
			]
		);

		// PostgreSQL §4.1.2.2 continued escape strings (`E'prefix'\n'quote\' $1 end'`,
		// including intervening `--` line comments) retain escape-string mode across
		// newline-separated segments, while non-continuation ordinary strings (`||\n'ordinary\'`)
		// and same-line non-continued quotes use standard non-escaping mode.
		let continued_escape_stmt = Query::select()
			.expr(Expr::val(10_i32))
			.expr(Expr::subquery(
				Query::select()
					.expr(Expr::val(20_i32))
					.and_where(Expr::cust("E'prefix'\n'quote\\' $1 end'").eq("prefixquote' $1 end"))
					.and_where(
						Expr::cust("E'seg1' -- mid comment\n  'seg2\\' $1'").eq("seg1seg2' $1"),
					)
					.and_where(Expr::cust("E'prefix' ||\n'ordinary\\'").eq("prefixordinary\\"))
					.to_owned(),
			))
			.to_owned();
		let (cont_sql, cont_vals) = builder.build_select(&continued_escape_stmt);
		assert_eq!(
			cont_sql,
			"SELECT $1, (SELECT $2 WHERE E'prefix'\n'quote\\' $1 end' = $3 AND E'seg1' -- mid comment\n  'seg2\\' $1' = $4 AND E'prefix' ||\n'ordinary\\' = $5)"
		);
		assert_eq!(
			cont_vals.0,
			vec![
				Value::Int(Some(10)),
				Value::Int(Some(20)),
				Value::String(Some(Box::new("prefixquote' $1 end".to_owned()))),
				Value::String(Some(Box::new("seg1seg2' $1".to_owned()))),
				Value::String(Some(Box::new("prefixordinary\\".to_owned()))),
			]
		);
	}

	#[rstest]
	fn test_deep_left_associated_binary_chain_renders_linearly() {
		// Run on an explicit 16 MiB stack so unoptimized debug frames and Box<SimpleExpr>
		// recursive drop do not hit Rust's 2 MiB test-thread stack limit at depth 2,000.
		std::thread::Builder::new()
			.stack_size(16 * 1024 * 1024)
			.spawn(|| {
				// Arrange - 2,000 left-associated additions (no quadratic subtree rescan)
				let builder = PostgresQueryBuilder::new();
				let count = 2_000usize;
				let mut plain_chain = Expr::val(0_i32).into_simple_expr();
				let mut custom_chain = Expr::cust("0 -- lead").into_simple_expr();
				for i in 1..=count as i32 {
					plain_chain = plain_chain.add(Expr::val(i));
					custom_chain = custom_chain.add(Expr::val(i));
				}
				let plain_stmt = Query::select().expr(plain_chain).to_owned();
				let custom_stmt = Query::select().expr(custom_chain).to_owned();

				// Act
				let start = std::time::Instant::now();
				let (plain_sql, plain_vals) = builder.build_select(&plain_stmt);
				let (custom_sql, custom_vals) = builder.build_select(&custom_stmt);
				let elapsed = start.elapsed();

				// Assert
				assert_eq!(plain_vals.len(), count + 1);
				assert_eq!(custom_vals.len(), count);
				assert!(plain_sql.starts_with("SELECT $1 + $2 + $3"));
				assert!(custom_sql.starts_with("SELECT 0 -- lead\n + $1 + $2"));
				assert!(
					elapsed < std::time::Duration::from_secs(2),
					"deep binary chain took too long ({elapsed:?}), indicating non-linear rendering"
				);
			})
			.expect("16 MiB test thread must spawn")
			.join()
			.expect("deep binary chain test must succeed");
	}

	// =========================================================================
	// Issue #2570: expr_as renders AS alias (not ::type_cast)
	// =========================================================================

	#[rstest]
	fn test_expr_as_renders_as_alias() {
		// Arrange
		let builder = PostgresQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.expr(Expr::col("name").expr_as("display_name"))
			.from("users");

		// Act
		let (sql, _) = builder.build_select(&stmt);

		// Assert - should contain AS alias, not ::type_cast
		assert!(
			sql.contains("AS \"display_name\""),
			"Expected AS alias in SQL, got: {}",
			sql
		);
		assert!(
			!sql.contains("::\"display_name\""),
			"Should NOT contain type cast syntax, got: {}",
			sql
		);
	}

	#[cfg(feature = "pgvector")]
	#[test]
	fn vector_columns_and_distance_values_render_for_postgres() {
		// A missing pgvector SQL representation or an inlined value would make this fail.
		let column_sql = ColumnDef::new("embedding")
			.vector(1536)
			.not_null(true)
			.unique(true)
			.to_string(PostgresQueryBuilder);
		let mut statement = Query::select();
		statement
			.expr(crate::expr::SimpleExpr::Binary(
				Box::new(Expr::col("embedding").into()),
				BinOper::PgOperator(PgBinOper::CosineDistance),
				Box::new(crate::expr::SimpleExpr::Value(Value::Vector(Some(
					Box::new(vec![1.0, 2.0, 3.0]),
				)))),
			))
			.from("documents");

		let (sql, values) = PostgresQueryBuilder::new().build_select(&statement);

		assert_eq!(column_sql, "\"embedding\" vector(1536) NOT NULL UNIQUE");
		assert_eq!(sql, "SELECT \"embedding\" <=> $1 FROM \"documents\"");
		assert_eq!(
			values,
			vec![Value::Vector(Some(Box::new(vec![1.0, 2.0, 3.0])))].into()
		);
	}

	#[test]
	fn column_definition_renders_constraints_and_expressions() {
		let column_sql = ColumnDef::new("score")
			.integer()
			.not_null(true)
			.unique(true)
			.primary_key(true)
			.default(Expr::val(0).into())
			.check(Expr::col("score").gte(Expr::val(0)))
			.to_string(PostgresQueryBuilder);

		assert_eq!(
			column_sql,
			"\"score\" INTEGER NOT NULL UNIQUE PRIMARY KEY DEFAULT $1 CHECK (\"score\" >= 0)"
		);
	}

	#[cfg(feature = "pgvector")]
	#[test]
	fn checked_postgres_ddl_rejects_invalid_vector_dimensions() {
		let builder = PostgresQueryBuilder::new();
		let mut create = Query::create_table();
		create
			.table("documents")
			.col(ColumnDef::new("embedding").vector(0));
		let mut alter = Query::alter_table();
		alter
			.table("documents")
			.add_column(ColumnDef::new("embedding").vector(2001));

		assert_eq!(
			builder.build_create_table_checked(&create),
			Err(crate::QueryBuildError::InvalidPgvectorDimensions { dimensions: 0 })
		);
		assert_eq!(
			builder.build_alter_table_checked(&alter),
			Err(crate::QueryBuildError::InvalidPgvectorDimensions { dimensions: 2001 })
		);
	}

	#[rstest::rstest]
	fn case_else_trailing_comment_renders_valid_select_and_policy_sql() {
		// Arrange
		let builder = PostgresQueryBuilder::new();
		let select_case = crate::expr::SimpleExpr::Case(Box::new(
			crate::expr::CaseStatement::new()
				.when(
					crate::expr::SimpleExpr::Value(Value::Bool(Some(false))),
					crate::expr::SimpleExpr::Value(Value::Int(Some(1))),
				)
				.else_result(crate::expr::SimpleExpr::Custom(
					"2 -- trailing comment".to_owned(),
				)),
		));
		let mut select = Query::select();
		select.expr(select_case.clone());

		let mut policy = Query::create_policy();
		policy
			.name("case_comment_policy")
			.on_table("documents")
			.using(crate::expr::SimpleExpr::Case(Box::new(
				crate::expr::CaseStatement::new()
					.when(
						crate::expr::SimpleExpr::Value(Value::Bool(Some(true))),
						crate::expr::SimpleExpr::Value(Value::Bool(Some(true))),
					)
					.else_result(crate::expr::SimpleExpr::Custom(
						"FALSE -- trailing ddl comment".to_owned(),
					)),
			)));

		// Act
		let (select_sql, select_values) = builder.build_select(&select);
		let (policy_sql, policy_values) = builder
			.build_create_policy_checked(&policy)
			.expect("policy with CASE ELSE trailing comment must build");

		// Assert
		assert!(PostgresQueryBuilder::expr_contains_custom(&select_case));
		assert_eq!(
			select_sql,
			"SELECT CASE WHEN $1 THEN $2 ELSE 2 -- trailing comment\n END"
		);
		assert_eq!(
			select_values.0,
			vec![Value::Bool(Some(false)), Value::Int(Some(1))]
		);
		assert_eq!(
			policy_sql,
			"CREATE POLICY \"case_comment_policy\" ON \"documents\" USING ( CASE WHEN TRUE THEN TRUE ELSE FALSE -- trailing ddl comment\n END)"
		);
		assert_eq!(policy_values.0, Vec::<Value>::new());
	}

	#[rstest::rstest]
	fn composed_custom_trailing_comment_preserves_following_comparisons_arithmetic_and_args() {
		use crate::expr::{Expr, ExprTrait, Func};

		// Arrange
		let builder = PostgresQueryBuilder::new();
		let composed_false_case = crate::expr::SimpleExpr::Case(Box::new(
			crate::expr::CaseStatement::new()
				.when(
					crate::expr::SimpleExpr::Value(Value::Bool(Some(false))),
					crate::expr::SimpleExpr::Value(Value::Bool(Some(false))),
				)
				.else_result(Expr::cust("TRUE -- trailing comment").eq(false)),
		));

		let mut select = Query::select();
		select
			.expr(composed_false_case.clone())
			.expr(Expr::cust("10 -- arithmetic comment").add(5_i32))
			.expr(Func::coalesce(vec![
				Expr::cust("NULL -- arg comment").into_simple_expr(),
				Expr::val(42_i32).into_simple_expr(),
			]))
			.expr(Expr::cust("'-- literal not a comment'").eq("-- literal not a comment"));

		let mut create_policy = Query::create_policy();
		create_policy
			.name("composed_comment_policy")
			.on_table("documents")
			.using(composed_false_case.clone());

		let mut alter_policy = Query::alter_policy();
		alter_policy
			.name("composed_comment_policy")
			.on_table("documents")
			.using(composed_false_case);

		// Act
		let (select_sql, select_values) = builder.build_select(&select);
		let (create_sql, create_values) = builder
			.build_create_policy_checked(&create_policy)
			.expect("CREATE POLICY with composed custom trailing comment must build");
		let (alter_sql, alter_values) = builder
			.build_alter_policy_checked(&alter_policy)
			.expect("ALTER POLICY with composed custom trailing comment must build");

		// Assert — line comments are terminated at the custom-fragment boundary
		// BEFORE `= $3` / `= FALSE`, `+ $4`, and `, $5`, while `'-- literal...'`
		// inside string quotes receives no spurious newline.
		assert_eq!(
			select_sql,
			"SELECT CASE WHEN $1 THEN $2 ELSE TRUE -- trailing comment\n = $3 END, 10 -- arithmetic comment\n + $4, COALESCE(NULL -- arg comment\n, $5), '-- literal not a comment' = $6"
		);
		assert_eq!(
			select_values.0,
			vec![
				Value::Bool(Some(false)),
				Value::Bool(Some(false)),
				Value::Bool(Some(false)),
				Value::Int(Some(5)),
				Value::Int(Some(42)),
				Value::String(Some(Box::new("-- literal not a comment".to_owned()))),
			]
		);

		assert_eq!(
			create_sql,
			"CREATE POLICY \"composed_comment_policy\" ON \"documents\" USING ( CASE WHEN FALSE THEN FALSE ELSE TRUE -- trailing comment\n = FALSE END)"
		);
		assert_eq!(create_values.0, Vec::<Value>::new());
		assert_eq!(
			alter_sql,
			"ALTER POLICY \"composed_comment_policy\" ON \"documents\" USING ( CASE WHEN FALSE THEN FALSE ELSE TRUE -- trailing comment\n = FALSE END)"
		);
		assert_eq!(alter_values.0, Vec::<Value>::new());
	}
}
