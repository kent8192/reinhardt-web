//! MySQL query builder backend
//!
//! This module implements the SQL generation backend for MySQL.

use super::{QueryBuilder, SqlWriter, write_binary_operand, write_not_operand};
use crate::{
	expr::{
		Condition, ConditionHolder, JsonPathSegment, JsonReadType, Keyword, SimpleExpr,
		TemporalTimeZone, TemporalTruncKind, TemporalTruncOutput, format_json_path,
	},
	query::{
		AlterIndexStatement, AlterTableOperation, AlterTableStatement, CheckTableStatement,
		CreateIndexStatement, CreateTableStatement, CreateTriggerStatement, CreateViewStatement,
		DeleteStatement, DropIndexStatement, DropTableStatement, DropTriggerStatement,
		DropViewStatement, InsertStatement, OptimizeTableStatement, ReindexStatement,
		RepairTableStatement, SelectStatement, TruncateTableStatement, UpdateStatement,
	},
	types::{
		BinOper, ColumnRef, GeneratedColumn, NullOrdering, SchemaBinOper, SchemaExpr, SchemaFunc,
		TableRef,
	},
	value::{Value, Values},
};

/// MySQL query builder
///
/// This struct implements SQL generation for MySQL, using the following conventions:
/// - Identifiers: Backticks (`` `table_name` ``)
/// - Placeholders: Question marks (`?`)
/// - Arithmetic: Parentheses preserve nested operand precedence and associativity
///
/// # Examples
///
/// ```rust,ignore
/// use reinhardt_query::backend::{MySqlQueryBuilder, QueryBuilder};
/// use reinhardt_query::prelude::*;
///
/// let builder = MySqlQueryBuilder::new();
/// let stmt = Query::select()
///     .column("id")
///     .from("users");
///
/// let (sql, values) = builder.build_select(&stmt);
/// // sql: SELECT `id` FROM `users`
/// ```
///
/// # Limitations
///
/// MySQL has the following limitations compared to PostgreSQL:
/// - RETURNING clause is not supported (will panic if used)
/// - FULL OUTER JOIN is not supported (will panic if used in future implementations)
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MySqlQueryBuilder;

/// Mode-configured MySQL query builder for session or server settings that alter
/// SQL string-literal escaping (`NO_BACKSLASH_ESCAPES`) or database-level
/// privilege wildcard interpretation (`partial_revokes`).
///
/// Construct via [`MySqlQueryBuilder::with_no_backslash_escapes`],
/// [`MySqlQueryBuilder::with_partial_revokes`], or
/// [`ConfiguredMySqlQueryBuilder::new`]. Defaults match a standard MySQL 8.0
/// installation (`no_backslash_escapes = false`, `partial_revokes = false`).
///
/// # WASM/Native API Parity (`P2`)
///
/// Driver-free SQL AST construction and rendering behave identically on native
/// targets and `wasm32-unknown-unknown`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConfiguredMySqlQueryBuilder {
	no_backslash_escapes: bool,
	partial_revokes: bool,
}

/// Quote a single component (`user` or `host`) of a MySQL account name.
///
/// Components containing a backslash are quoted as MySQL backtick identifiers
/// (doubling embedded backticks) so backslashes and single quotes are preserved
/// regardless of `NO_BACKSLASH_ESCAPES` or `ANSI_QUOTES`. Components without
/// backslashes use `'...'` (doubling embedded single quotes), which is likewise
/// `sql_mode`-independent and permits `''` for anonymous usernames.
fn format_mysql_account_part(part: &str) -> String {
	if part.contains('\\') {
		format!("`{}`", part.replace('`', "``"))
	} else {
		format!("'{}'", part.replace('\'', "''"))
	}
}

/// Format a MySQL account specification (`'user'@'host'`, or backtick-quoted
/// components when backslashes are present).
fn format_mysql_account(user: &str, host: &str) -> String {
	format!(
		"{}@{}",
		format_mysql_account_part(user),
		format_mysql_account_part(host)
	)
}

/// Format a MySQL single-quoted string literal, respecting `NO_BACKSLASH_ESCAPES`.
fn format_mysql_string_literal(value: &str, no_backslash_escapes: bool) -> String {
	if no_backslash_escapes {
		format!("'{}'", value.replace('\'', "''"))
	} else {
		format!("'{}'", value.replace('\\', "\\\\").replace('\'', "''"))
	}
}

/// Format a MySQL database-level `ON <db>.*` target.
///
/// When `partial_revokes` is disabled (the MySQL 8.0 default), literal database
/// names ([`crate::dcl::ObjectName::Unqualified`]) escape `\`, `%`, and `_` so
/// `_` and `%` cannot match unintended sibling databases, while explicit
/// [`crate::dcl::ObjectName::DatabasePattern`] targets preserve wildcard
/// characters. When `partial_revokes` is enabled, MySQL interprets `%` and `_`
/// literally at the database level, so literal database names use ordinary
/// backtick quoting.
fn format_mysql_database_target(obj: &crate::dcl::ObjectName, partial_revokes: bool) -> String {
	match obj {
		crate::dcl::ObjectName::Unqualified(name) => {
			let raw = name.to_string();
			if partial_revokes {
				format!("`{}`", raw.replace('`', "``"))
			} else {
				let mut escaped = String::with_capacity(raw.len() + 2);
				escaped.push('`');
				for ch in raw.chars() {
					match ch {
						'`' => escaped.push_str("``"),
						'\\' => escaped.push_str("\\\\"),
						'%' => escaped.push_str("\\%"),
						'_' => escaped.push_str("\\_"),
						other => escaped.push(other),
					}
				}
				escaped.push('`');
				escaped
			}
		}
		crate::dcl::ObjectName::DatabasePattern(pattern) => {
			debug_assert!(
				!partial_revokes,
				"validated MySQL GRANT/REVOKE rejects DatabasePattern when partial_revokes is enabled"
			);
			format!("`{}`", pattern.replace('`', "``"))
		}
		crate::dcl::ObjectName::Qualified(_, _) => {
			unreachable!("validated DATABASE target cannot be schema-qualified")
		}
	}
}

/// Format a [`crate::dcl::UserTarget`] as a MySQL `'user'@'host'` account
/// specification, defaulting hostless targets to `'%'`.
fn format_mysql_user_target(target: &crate::dcl::UserTarget) -> String {
	match target {
		crate::dcl::UserTarget::User(name) => format_mysql_account(name, "%"),
		crate::dcl::UserTarget::Account { user, host } => format_mysql_account(user, host),
	}
}

impl MySqlQueryBuilder {
	/// Create a new MySQL query builder
	pub fn new() -> Self {
		Self
	}

	/// Return a mode-configured MySQL query builder that formats string literals
	/// for sessions with (`enabled = true`) or without (`enabled = false`)
	/// `NO_BACKSLASH_ESCAPES` in `sql_mode`.
	pub const fn with_no_backslash_escapes(self, enabled: bool) -> ConfiguredMySqlQueryBuilder {
		ConfiguredMySqlQueryBuilder {
			no_backslash_escapes: enabled,
			partial_revokes: false,
		}
	}

	/// Return a mode-configured MySQL query builder that renders database-level
	/// `GRANT` and `REVOKE` targets for servers with (`enabled = true`) or
	/// without (`enabled = false`) MySQL `partial_revokes` enabled.
	pub const fn with_partial_revokes(self, enabled: bool) -> ConfiguredMySqlQueryBuilder {
		ConfiguredMySqlQueryBuilder {
			no_backslash_escapes: false,
			partial_revokes: enabled,
		}
	}

	fn write_datetime_in_zone(
		&self,
		writer: &mut SqlWriter,
		expr: &SimpleExpr,
		time_zone: Option<&TemporalTimeZone>,
	) {
		writer.push("CONVERT_TZ(");
		self.write_simple_expr(writer, expr);
		writer.push(", '+00:00', ");
		let zone = match time_zone {
			Some(TemporalTimeZone::Named(zone)) => zone.clone(),
			Some(TemporalTimeZone::Utc) | None => "+00:00".to_string(),
		};
		writer.push_value(
			crate::value::Value::String(Some(Box::new(zone))),
			|_index| self.placeholder(0),
		);
		writer.push(")");
	}

	fn write_week_start(
		&self,
		writer: &mut SqlWriter,
		expr: &SimpleExpr,
		time_zone: Option<&TemporalTimeZone>,
		output: TemporalTruncOutput,
	) {
		writer.push("STR_TO_DATE(DATE_FORMAT(");
		if output == TemporalTruncOutput::DateTime {
			self.write_datetime_in_zone(writer, expr, time_zone);
		} else {
			self.write_simple_expr(writer, expr);
		}
		writer.push(", '%x-%v Monday'), '%x-%v %W')");
	}

	fn write_temporal_trunc(
		&self,
		writer: &mut SqlWriter,
		expr: &SimpleExpr,
		kind: TemporalTruncKind,
		time_zone: Option<&TemporalTimeZone>,
		output: TemporalTruncOutput,
	) {
		if kind == TemporalTruncKind::Week {
			writer.push("CAST(");
			self.write_week_start(writer, expr, time_zone, output);
			writer.push(match output {
				TemporalTruncOutput::Date => " AS DATE)",
				TemporalTruncOutput::DateTime => " AS DATETIME)",
			});
			return;
		}

		let format = match (kind, output) {
			(TemporalTruncKind::Year, TemporalTruncOutput::Date) => "%Y-01-01",
			(TemporalTruncKind::Month, TemporalTruncOutput::Date) => "%Y-%m-01",
			(TemporalTruncKind::Day, TemporalTruncOutput::Date) => "%Y-%m-%d",
			(TemporalTruncKind::Year, TemporalTruncOutput::DateTime) => "%Y-01-01 00:00:00",
			(TemporalTruncKind::Month, TemporalTruncOutput::DateTime) => "%Y-%m-01 00:00:00",
			(TemporalTruncKind::Day, TemporalTruncOutput::DateTime) => "%Y-%m-%d 00:00:00",
			(TemporalTruncKind::Hour, TemporalTruncOutput::DateTime) => "%Y-%m-%d %H:00:00",
			(TemporalTruncKind::Minute, TemporalTruncOutput::DateTime) => "%Y-%m-%d %H:%i:00",
			(TemporalTruncKind::Second, TemporalTruncOutput::DateTime) => "%Y-%m-%d %H:%i:%s",
			_ => unreachable!("invalid temporal truncation kind and output"),
		};
		writer.push("CAST(DATE_FORMAT(");
		if output == TemporalTruncOutput::DateTime {
			self.write_datetime_in_zone(writer, expr, time_zone);
		} else {
			self.write_simple_expr(writer, expr);
		}
		writer.push(", '");
		writer.push(format);
		writer.push("') AS ");
		writer.push(match output {
			TemporalTruncOutput::Date => "DATE)",
			TemporalTruncOutput::DateTime => "DATETIME)",
		});
	}

	/// Build a typed ANALYZE statement after checking backend capabilities.
	///
	/// Native and WASM construction/rendering behavior is identical.
	pub fn build_analyze_checked(
		&self,
		statement: &crate::query::AnalyzeStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_analyze_for_backend(statement, "MySQL")?;
		Ok(self.build_analyze(statement))
	}

	/// Build a GRANT statement after validating it for MySQL.
	pub fn build_grant_checked(
		&self,
		statement: &crate::dcl::GrantStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_grant_for_backend_with_options(statement, "MySQL", false)?;
		Ok(self.render_grant(statement, false))
	}

	/// Build a REVOKE statement after validating it for MySQL.
	pub fn build_revoke_checked(
		&self,
		statement: &crate::dcl::RevokeStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_revoke_for_backend_with_options(statement, "MySQL", false)?;
		Ok(self.render_revoke(statement, false))
	}

	/// Build an ALTER DEFAULT PRIVILEGES statement after validating it for MySQL.
	pub fn build_alter_default_privileges_checked(
		&self,
		statement: &crate::dcl::AlterDefaultPrivilegesStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_alter_default_privileges_for_backend(statement, "MySQL")?;
		unreachable!("validate_alter_default_privileges_for_backend always rejects MySQL")
	}

	/// Build a GRANT role membership statement after validating it for MySQL.
	pub fn build_grant_role_checked(
		&self,
		statement: &crate::dcl::GrantRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_grant_role_for_backend(statement, "MySQL")?;
		Ok(self.render_grant_role(statement))
	}

	/// Build a REVOKE role membership statement after validating it for MySQL.
	pub fn build_revoke_role_checked(
		&self,
		statement: &crate::dcl::RevokeRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_revoke_role_for_backend(statement, "MySQL")?;
		Ok(self.render_revoke_role(statement))
	}

	/// Build a CREATE ROLE statement after validating it for MySQL.
	pub fn build_create_role_checked(
		&self,
		statement: &crate::dcl::CreateRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_create_role_for_backend(statement, "MySQL")?;
		Ok(self.render_create_role(statement))
	}

	/// Build a DROP ROLE statement after validating it for MySQL.
	pub fn build_drop_role_checked(
		&self,
		statement: &crate::dcl::DropRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_drop_role_for_backend(statement, "MySQL")?;
		Ok(self.render_drop_role(statement))
	}

	/// Build an ALTER ROLE statement after validating it for MySQL.
	pub fn build_alter_role_checked(
		&self,
		statement: &crate::dcl::AlterRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_alter_role_for_backend(statement, "MySQL")?;
		unreachable!("validate_alter_role_for_backend always rejects MySQL")
	}

	/// Build a CREATE USER statement after validating it for MySQL.
	pub fn build_create_user_checked(
		&self,
		statement: &crate::dcl::CreateUserStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_create_user_for_backend(statement, "MySQL")?;
		Ok(self.render_create_user(statement, false))
	}

	/// Build a DROP USER statement after validating it for MySQL.
	pub fn build_drop_user_checked(
		&self,
		statement: &crate::dcl::DropUserStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_drop_user_for_backend(statement, "MySQL")?;
		Ok(self.render_drop_user(statement))
	}

	/// Build an ALTER USER statement after validating it for MySQL.
	pub fn build_alter_user_checked(
		&self,
		statement: &crate::dcl::AlterUserStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_alter_user_for_backend(statement, "MySQL")?;
		Ok(self.render_alter_user(statement, false))
	}

	/// Build a RENAME USER statement after validating it for MySQL.
	pub fn build_rename_user_checked(
		&self,
		statement: &crate::dcl::RenameUserStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_rename_user_for_backend(statement, "MySQL")?;
		Ok(self.render_rename_user(statement))
	}

	/// Build a SET ROLE statement after validating it for MySQL.
	pub fn build_set_role_checked(
		&self,
		statement: &crate::dcl::SetRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_set_role_for_backend(statement, "MySQL")?;
		Ok(self.render_set_role(statement))
	}

	/// Build a RESET ROLE statement after validating it for MySQL.
	pub fn build_reset_role_checked(
		&self,
		statement: &crate::dcl::ResetRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_reset_role_for_backend(statement, "MySQL")?;
		unreachable!("validate_reset_role_for_backend always rejects MySQL")
	}

	/// Build a SET DEFAULT ROLE statement after validating it for MySQL.
	pub fn build_set_default_role_checked(
		&self,
		statement: &crate::dcl::SetDefaultRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_set_default_role_for_backend(statement, "MySQL")?;
		Ok(self.render_set_default_role(statement))
	}

	/// Build a SELECT statement after rejecting PostgreSQL-only vector features.
	pub fn build_select_checked(
		&self,
		stmt: &SelectStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_select_lock_for_backend(stmt, "MySQL")?;
		crate::error::validate_select_for_backend(stmt, "MySQL")?;
		Ok(self.build_select(stmt))
	}

	/// Build a CREATE TABLE statement after rejecting PostgreSQL-only vector features.
	pub fn build_create_table_checked(
		&self,
		stmt: &CreateTableStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_create_table_for_backend(stmt, "MySQL")?;
		Ok(self.build_create_table(stmt))
	}

	/// Build a CREATE INDEX statement after rejecting PostgreSQL-only vector features.
	pub fn build_create_index_checked(
		&self,
		stmt: &CreateIndexStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_create_index_for_backend(stmt, "MySQL")?;
		stmt.validate_for_backend("MySQL", false)?;
		Ok(self.build_create_index(stmt))
	}

	/// Build an INSERT statement after rejecting PostgreSQL-only vector features.
	pub fn build_insert_checked(
		&self,
		stmt: &InsertStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_insert_for_backend(stmt, "MySQL")?;
		Ok(self.build_insert(stmt))
	}

	/// Build an UPDATE statement after rejecting PostgreSQL-only vector features.
	pub fn build_update_checked(
		&self,
		stmt: &UpdateStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_update_for_backend(stmt, "MySQL")?;
		Ok(self.build_update(stmt))
	}

	/// Build a DELETE statement after rejecting PostgreSQL-only vector features.
	pub fn build_delete_checked(
		&self,
		stmt: &DeleteStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_delete_for_backend(stmt, "MySQL")?;
		Ok(self.build_delete(stmt))
	}

	/// Build an ALTER TABLE statement after rejecting PostgreSQL-only vector features.
	pub fn build_alter_table_checked(
		&self,
		stmt: &AlterTableStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_alter_table_for_backend(stmt, "MySQL")?;
		Ok(self.build_alter_table(stmt))
	}

	/// Return [`crate::QueryBuildError::UnsupportedBackendFeature`]: MySQL has no row security policies.
	pub fn build_create_policy_checked(
		&self,
		stmt: &crate::query::CreatePolicyStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_create_policy_for_backend(stmt, "MySQL")?;
		Ok(self.build_create_policy(stmt))
	}

	/// Return [`crate::QueryBuildError::UnsupportedBackendFeature`]: MySQL has no row security policies.
	pub fn build_alter_policy_checked(
		&self,
		stmt: &crate::query::AlterPolicyStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_alter_policy_for_backend(stmt, "MySQL")?;
		Ok(self.build_alter_policy(stmt))
	}

	/// Return [`crate::QueryBuildError::UnsupportedBackendFeature`]: MySQL has no row security policies.
	pub fn build_drop_policy_checked(
		&self,
		stmt: &crate::query::DropPolicyStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_drop_policy_for_backend(stmt, "MySQL")?;
		Ok(self.build_drop_policy(stmt))
	}

	/// Escape an identifier for MySQL
	///
	/// MySQL uses backticks for identifiers.
	///
	/// # Arguments
	///
	/// * `ident` - The identifier to escape
	///
	/// # Returns
	///
	/// The escaped identifier (e.g., `` `user` ``)
	fn escape_iden(&self, ident: &str) -> String {
		// Escape backticks within the identifier
		let escaped = ident.replace('`', "``");
		format!("`{}`", escaped)
	}

	/// Format a placeholder for MySQL
	///
	/// MySQL uses question mark placeholders (`?`).
	///
	/// # Arguments
	///
	/// * `_index` - The parameter index (ignored for MySQL)
	///
	/// # Returns
	///
	/// The placeholder string (always `?`)
	#[allow(clippy::unused_self)]
	fn placeholder(&self, _index: usize) -> String {
		"?".to_string()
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
				let (subquery_sql, subquery_values) =
					writer.with_pending_subquery(|| self.build_select(query));

				// MySQL uses ? placeholders, no adjustment needed
				writer.push(&subquery_sql);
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
				SchemaFunc::Concat if args.is_empty() => writer.push("''"),
				SchemaFunc::Concat | SchemaFunc::Coalesce => {
					let func_name = match func {
						SchemaFunc::Concat => "CONCAT",
						SchemaFunc::Coalesce => "COALESCE",
					};
					writer.push(func_name);
					writer.push("(");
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
				writer.push(&self.column_type_to_cast_sql(ty));
				writer.push(")");
			}
		}
	}

	/// Write generated-column DDL.
	fn write_generated_column(&self, writer: &mut SqlWriter, generated: &GeneratedColumn) {
		generated
			.validate()
			.expect("invalid generated-column metadata");
		writer.push(" GENERATED ALWAYS AS (");
		if let Some(expr) = &generated.expr {
			self.write_schema_expr(writer, expr);
		} else if let Some(raw_sql) = &generated.raw_sql {
			writer.push(raw_sql);
		}
		writer.push(") ");
		writer.push(generated.storage.as_str());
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
				writer.push_value(value.clone(), |_i| self.placeholder(0));
			}
			SimpleExpr::Binary(left, op, right) => match (op, right.as_ref()) {
				(BinOper::Between | BinOper::NotBetween, SimpleExpr::Tuple(items))
					if items.len() == 2 =>
				{
					self.write_binary_operand(writer, left, *op, false);
					writer.push_space();
					writer.push(op.as_str());
					writer.push_space();
					self.write_binary_operand(writer, &items[0], *op, true);
					writer.push(" AND ");
					self.write_binary_operand(writer, &items[1], *op, true);
				}
				(BinOper::In | BinOper::NotIn, SimpleExpr::Tuple(items)) => {
					self.write_binary_operand(writer, left, *op, false);
					writer.push_space();
					writer.push(op.as_str());
					writer.push(" (");
					writer.push_list(items, ", ", |w, item| {
						self.write_simple_expr(w, item);
					});
					writer.push(")");
				}
				_ => {
					self.write_binary_operand(writer, left, *op, false);
					writer.push_space();
					writer.push(op.as_str());
					writer.push_space();
					self.write_binary_operand(writer, right, *op, true);
				}
			},
			SimpleExpr::Unary(op, expr) => {
				writer.push(op.as_str());
				writer.push_space();
				write_not_operand(writer, expr, &["--", "#"], |w, expr| {
					self.write_simple_expr(w, expr);
				});
			}
			SimpleExpr::FunctionCall(func_name, args) => {
				writer.push(&super::safe_function_name(func_name, '`'));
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
				let (subquery_sql, subquery_values) =
					writer.with_pending_subquery(|| self.build_select(select_stmt));

				// MySQL uses ? placeholders, no adjustment needed
				writer.push(&subquery_sql);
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
					self.write_simple_expr(writer, condition);
					writer.push_space();
					writer.push_keyword("THEN");
					writer.push_space();
					self.write_simple_expr(writer, result);
				}
				if let Some(else_result) = &case.else_clause {
					writer.push_space();
					writer.push_keyword("ELSE");
					writer.push_space();
					self.write_simple_expr(writer, else_result);
				}
				writer.push_space();
				writer.push_keyword("END");
			}
			SimpleExpr::Custom(sql) => {
				super::push_custom_sql_fragment(writer, sql, super::SqlCommentDialect::MySql);
			}
			SimpleExpr::LikeWithEscape(expr, pattern) => {
				self.write_binary_operand(writer, expr, BinOper::Like, false);
				writer.push(" LIKE ");
				self.write_binary_operand(writer, pattern, BinOper::Like, true);
				// A hex literal is valid with either string-literal backslash mode.
				writer.push(" ESCAPE 0x5C");
			}
			SimpleExpr::InsensitiveLikeWithEscape(expr, pattern) => {
				writer.push("(LOWER(");
				self.write_simple_expr(writer, expr);
				writer.push(") LIKE LOWER(");
				self.write_simple_expr(writer, pattern);
				writer.push(") ESCAPE 0x5C)");
			}
			SimpleExpr::CustomWithExpr(template, exprs) => {
				let template = if template == "? LIKE ? ESCAPE '\\'" {
					"? LIKE ? ESCAPE 0x5C"
				} else {
					template
				};
				super::write_custom_with_expr(
					writer,
					template,
					exprs,
					super::SqlCommentDialect::MySql,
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
			SimpleExpr::AsEnum(_name, expr) => {
				// MySQL does not support PostgreSQL-style enum casting (::type),
				// so we render only the inner expression.
				self.write_simple_expr(writer, expr);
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
				writer.push(" AS CHAR)");
			}
			SimpleExpr::SignedIntegerCast(expr) => {
				writer.push("CAST(");
				self.write_simple_expr(writer, expr);
				writer.push(" AS SIGNED)");
			}
			SimpleExpr::Cast(expr, type_name) => {
				writer.push("CAST(");
				self.write_simple_expr(writer, expr);
				writer.push(" AS ");
				writer.push_identifier(&type_name.to_string(), |s| self.escape_iden(s));
				writer.push(")");
			}
			SimpleExpr::PgExtractEpoch(_) => {
				panic!("PostgreSQL numeric epoch extraction is not supported by mysql")
			}
			SimpleExpr::PgAdvisoryXactLock(_) => {
				panic!("PostgreSQL advisory locks are not supported by mysql")
			}
			SimpleExpr::MySqlLastInsertId(value) => {
				writer.push("CAST(LAST_INSERT_ID(");
				if let Some(value) = value {
					self.write_simple_expr(writer, value);
				}
				writer.push(") AS SIGNED)");
			}
			SimpleExpr::EmptyJsonObject => {
				writer.push("(JSON_OBJECT())");
			}
			SimpleExpr::CurrentUnixTimestamp => {
				writer.push("(UNIX_TIMESTAMP())");
			}
			SimpleExpr::TemporalTrunc {
				expr,
				kind,
				time_zone,
				output,
			} => self.write_temporal_trunc(writer, expr, *kind, time_zone.as_ref(), *output),
			SimpleExpr::JsonExtract {
				expr,
				path,
				read_as,
			} => self.write_json_extract(writer, expr, path, *read_as),
			SimpleExpr::JsonExists { expr, path } => {
				if path.is_empty() {
					self.write_simple_expr(writer, expr);
					writer.push(" IS NOT NULL");
				} else {
					writer.push("CASE WHEN ");
					self.write_json_container_guards(writer, expr, path);
					writer.push(" THEN ");
					self.write_json_extract_fn(writer, expr, path);
					writer.push(" IS NOT NULL ELSE FALSE END");
				}
			}
			SimpleExpr::JsonIsNull { expr, path } => {
				if path.is_empty() {
					writer.push("JSON_TYPE(");
					self.write_simple_expr(writer, expr);
					writer.push(") = 'NULL'");
				} else {
					writer.push("(");
					self.write_json_container_guards(writer, expr, path);
					writer.push(" AND JSON_TYPE(");
					self.write_json_extract_fn(writer, expr, path);
					writer.push(") = 'NULL')");
				}
			}
			SimpleExpr::JsonContains { expr, entries } => {
				// MySQL's JSON_CONTAINS also matches a candidate object or
				// scalar inside a stored array. PostgreSQL's `@>` and the SQLite
				// rendering do not, so require objects along every candidate
				// path and a non-array value at each leaf.
				writer.push("(JSON_TYPE(");
				self.write_simple_expr(writer, expr);
				writer.push(") = 'OBJECT'");
				for (path, _) in entries {
					if path.len() > 1 {
						writer.push(" AND ");
						self.write_json_container_guards(writer, expr, path);
					}
					if !path.is_empty() {
						writer.push(" AND JSON_TYPE(");
						self.write_json_extract_fn(writer, expr, path);
						writer.push(") <> 'ARRAY'");
					}
				}
				writer.push(" AND JSON_CONTAINS(");
				self.write_simple_expr(writer, expr);
				writer.push(", ");
				let doc_value = super::json_contains_document_value(entries);
				let needs_cast = matches!(doc_value, Value::String(_));
				if needs_cast {
					writer.push("CAST(");
				}
				writer.push_value(doc_value, |_i| self.placeholder(0));
				if needs_cast {
					writer.push(" AS JSON)");
				}
				writer.push("))");
			}
			SimpleExpr::Regex {
				expr,
				pattern,
				case_insensitive,
			} => {
				writer.push("REGEXP_LIKE(");
				self.write_simple_expr(writer, expr);
				writer.push(", ");
				self.write_simple_expr(writer, pattern);
				writer.push(if *case_insensitive {
					", 'i')"
				} else {
					", 'c')"
				});
			}
		}
	}

	fn write_json_extract_fn(
		&self,
		writer: &mut SqlWriter,
		expr: &SimpleExpr,
		path: &[JsonPathSegment],
	) {
		let path_value = Value::String(Some(Box::new(format_json_path(path))));
		writer.push("JSON_EXTRACT(");
		self.write_simple_expr(writer, expr);
		writer.push(", ");
		writer.push_value(path_value, |_i| self.placeholder(0));
		writer.push(")");
	}

	fn write_json_unquote_fn(
		&self,
		writer: &mut SqlWriter,
		expr: &SimpleExpr,
		path: &[JsonPathSegment],
	) {
		writer.push("JSON_UNQUOTE(");
		self.write_json_extract_fn(writer, expr, path);
		writer.push(")");
	}

	fn write_json_container_guards(
		&self,
		writer: &mut SqlWriter,
		expr: &SimpleExpr,
		path: &[JsonPathSegment],
	) {
		for (idx, segment) in path.iter().enumerate() {
			if idx > 0 {
				writer.push(" AND ");
			}
			writer.push("JSON_TYPE(");
			if idx == 0 {
				self.write_simple_expr(writer, expr);
			} else {
				self.write_json_extract_fn(writer, expr, &path[..idx]);
			}
			writer.push(") = '");
			writer.push(match segment {
				JsonPathSegment::Key(_) => "OBJECT",
				JsonPathSegment::Index(_) => "ARRAY",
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
	) {
		writer.push("CASE WHEN ");
		if !path.is_empty() {
			self.write_json_container_guards(writer, expr, path);
			writer.push(" AND ");
		}
		writer.push("JSON_TYPE(");
		self.write_json_extract_fn(writer, expr, path);
		match read_as {
			JsonReadType::Text => {
				writer.push(") = 'STRING' THEN ");
				self.write_json_unquote_fn(writer, expr, path);
				writer.push(" COLLATE utf8mb4_bin");
			}
			JsonReadType::Float64 => {
				writer.push(") IN ('INTEGER', 'UNSIGNED INTEGER', 'DOUBLE', 'DECIMAL') THEN CAST(");
				self.write_json_unquote_fn(writer, expr, path);
				writer.push(" AS DOUBLE)");
			}
			JsonReadType::Int64 => {
				writer.push(") = 'INTEGER' THEN CAST(");
				self.write_json_unquote_fn(writer, expr, path);
				writer.push(" AS SIGNED) WHEN ");
				// MySQL may store a non-negative integer as UNSIGNED INTEGER even
				// when it fits in i64.
				if !path.is_empty() {
					self.write_json_container_guards(writer, expr, path);
					writer.push(" AND ");
				}
				writer.push("JSON_TYPE(");
				self.write_json_extract_fn(writer, expr, path);
				writer.push(") = 'UNSIGNED INTEGER' AND CAST(");
				self.write_json_unquote_fn(writer, expr, path);
				writer.push(" AS UNSIGNED) <= 9223372036854775807 THEN CAST(");
				self.write_json_unquote_fn(writer, expr, path);
				writer.push(" AS SIGNED) WHEN ");
				if !path.is_empty() {
					self.write_json_container_guards(writer, expr, path);
					writer.push(" AND ");
				}
				writer.push("JSON_TYPE(");
				self.write_json_extract_fn(writer, expr, path);
				writer.push(") IN ('DOUBLE', 'DECIMAL') AND CAST(");
				self.write_json_unquote_fn(writer, expr, path);
				writer.push(" AS DOUBLE) = TRUNCATE(CAST(");
				self.write_json_unquote_fn(writer, expr, path);
				writer.push(" AS DOUBLE), 0) AND CAST(");
				self.write_json_unquote_fn(writer, expr, path);
				writer.push(" AS DOUBLE) >= -9223372036854775808.0 AND CAST(");
				self.write_json_unquote_fn(writer, expr, path);
				writer.push(" AS DOUBLE) < 9223372036854775808.0 THEN CAST(CAST(");
				self.write_json_unquote_fn(writer, expr, path);
				writer.push(" AS DOUBLE) AS SIGNED)");
			}
			JsonReadType::Bool => {
				writer.push(") = 'BOOLEAN' THEN (");
				self.write_json_extract_fn(writer, expr, path);
				writer.push(" = true)");
			}
			JsonReadType::Timestamp => {
				writer.push(") = 'STRING' AND REGEXP_LIKE(");
				self.write_json_unquote_fn(writer, expr, path);
				writer.push(", '");
				writer.push(super::RFC3339_TIMESTAMP_REGEX);
				writer.push("', 'c') THEN TIMESTAMPADD(MINUTE, IF(RIGHT(");
				self.write_json_unquote_fn(writer, expr, path);
				writer.push(", 1) IN ('Z', 'z'), 0, IF(SUBSTRING(RIGHT(");
				self.write_json_unquote_fn(writer, expr, path);
				writer.push(", 6), 1, 1) = '+', -1, 1) * (CAST(SUBSTRING(RIGHT(");
				self.write_json_unquote_fn(writer, expr, path);
				writer.push(", 6), 2, 2) AS SIGNED) * 60 + CAST(SUBSTRING(RIGHT(");
				self.write_json_unquote_fn(writer, expr, path);
				writer.push(", 6), 5, 2) AS SIGNED))), CAST(REPLACE(REPLACE(LEFT(IF(RIGHT(");
				self.write_json_unquote_fn(writer, expr, path);
				writer.push(", 1) IN ('Z', 'z'), LEFT(");
				self.write_json_unquote_fn(writer, expr, path);
				writer.push(", CHAR_LENGTH(");
				self.write_json_unquote_fn(writer, expr, path);
				writer.push(") - 1), LEFT(");
				self.write_json_unquote_fn(writer, expr, path);
				writer.push(", CHAR_LENGTH(");
				self.write_json_unquote_fn(writer, expr, path);
				writer.push(") - 6)), 26), 'T', ' '), 't', ' ') AS DATETIME(6)))");
			}
		}
		writer.push(" END");
	}

	/// Write an operand of a binary operator, preserving the expression tree's grouping.
	fn write_binary_operand(
		&self,
		writer: &mut SqlWriter,
		expr: &SimpleExpr,
		parent: BinOper,
		right_operand: bool,
	) {
		write_binary_operand(
			writer,
			expr,
			parent,
			right_operand,
			&["--", "#"],
			|w, expr| {
				self.write_simple_expr(w, expr);
			},
		);
	}

	/// Write a condition
	///
	/// `parent` is the logical operator that joins this condition to its
	/// siblings, or `None` when the condition stands alone.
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
					self.write_binary_operand(writer, expr, parent, false);
				} else {
					self.write_simple_expr(writer, expr);
				}
			}
		}
	}

	/// Write a JOIN expression
	fn write_join_expr(&self, writer: &mut SqlWriter, join: &crate::types::JoinExpr) {
		use crate::types::{JoinOn, JoinType};

		// MySQL does not support FULL OUTER JOIN
		if matches!(join.join, JoinType::FullOuterJoin) {
			panic!(
				"MySQL does not support FULL OUTER JOIN. Use LEFT JOIN and RIGHT JOIN with UNION instead."
			);
		}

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

	/// Write a window statement (PARTITION BY ... ORDER BY ... frame_clause)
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

	/// Write a frame clause (ROWS/RANGE BETWEEN ... AND ...)
	fn write_frame_clause(&self, writer: &mut SqlWriter, frame: &crate::types::FrameClause) {
		use crate::types::FrameType;

		// Frame type (ROWS, RANGE)
		match frame.frame_type {
			FrameType::Rows => writer.push_keyword("ROWS"),
			FrameType::Range => writer.push_keyword("RANGE"),
			FrameType::Groups => {
				panic!("MySQL does not support GROUPS frame type. Use ROWS or RANGE instead.");
			}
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

impl QueryBuilder for MySqlQueryBuilder {
	fn build_select(&self, stmt: &SelectStatement) -> (String, Values) {
		let mut writer = SqlWriter::new();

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
				let (cte_sql, cte_values) =
					w.with_pending_subquery(|| self.build_select(&cte.query));

				// MySQL uses ? placeholders, no adjustment needed
				w.push(&cte_sql);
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
					// SELECT ALL - explicit but not required in MySQL
				}
				SelectDistinct::Distinct => {
					writer.push_keyword("DISTINCT");
					writer.push_space();
				}
				SelectDistinct::DistinctRow => {
					writer.push_keyword("DISTINCTROW");
					writer.push_space();
				}
				SelectDistinct::DistinctOn(_cols) => {
					panic!("MySQL does not support DISTINCT ON. Use DISTINCT instead.");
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
				let write_order_target = |w: &mut SqlWriter| match &order_expr.expr {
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
				};
				if let Some(nulls) = order_expr.nulls {
					// MySQL has no NULLS FIRST / NULLS LAST syntax; emulate with a leading IS NULL sort key.
					w.push("(");
					write_order_target(w);
					w.push(" IS NULL) ");
					w.push_keyword(match nulls {
						NullOrdering::Last => "ASC",
						NullOrdering::First => "DESC",
					});
					w.push(", ");
				}
				write_order_target(w);
				match order_expr.order {
					crate::types::Order::Asc => {
						w.push_keyword("ASC");
					}
					crate::types::Order::Desc => {
						w.push_keyword("DESC");
					}
				}
			});
		}

		// WINDOW clause (named windows)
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
			writer.push_value(limit.clone(), |_i| self.placeholder(0));
		} else if let Some(limit) = stmt.literal_limit {
			writer.push_keyword("LIMIT");
			writer.push_space();
			writer.push(&limit.to_string());
		}

		// OFFSET clause
		if let Some(offset) = &stmt.offset {
			writer.push_keyword("OFFSET");
			writer.push_space();
			writer.push_value(offset.clone(), |_i| self.placeholder(0));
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
					panic!("MySQL does not support INTERSECT. Use UNION with DISTINCT instead.");
				}
				UnionType::Except => {
					panic!("MySQL does not support EXCEPT. Use LEFT JOIN with IS NULL instead.");
				}
			}
			writer.push_space();

			// Recursively build the union query
			let (union_sql, union_values) =
				writer.with_pending_subquery(|| self.build_select(union_stmt));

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

	fn build_insert(&self, stmt: &InsertStatement) -> (String, Values) {
		use crate::query::insert::{InsertModifier, InsertSource};
		assert!(
			matches!(
				stmt.modifier,
				InsertModifier::None | InsertModifier::MySqlIgnore
			),
			"SQLite INSERT modifier is unsupported by this backend"
		);

		let mut writer = SqlWriter::new();

		// INSERT INTO clause
		writer.push(if stmt.modifier == InsertModifier::MySqlIgnore {
			"INSERT IGNORE INTO"
		} else {
			"INSERT INTO"
		});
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
		} else if matches!(
			&stmt.source,
			InsertSource::Values(rows) if !rows.is_empty() && rows.iter().all(Vec::is_empty)
		) {
			// MySQL requires an explicit empty column list for default-only rows.
			writer.push(" ()");
		}

		// VALUES clause or SELECT subquery
		match &stmt.source {
			InsertSource::Values(_) if stmt.default_values => {
				writer.push_keyword("() VALUES ()");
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
							w2.push_value(value.clone(), |_i| self.placeholder(0));
						});
						w.push(")");
					});
				}
			}
			InsertSource::Subquery(select) => {
				writer.push_space();
				let (select_sql, select_values) =
					writer.with_pending_subquery(|| self.build_select(select));
				writer.push(&select_sql);
				writer.append_values(&select_values);
			}
		}

		// ON DUPLICATE KEY UPDATE clause (MySQL equivalent of ON CONFLICT)
		if let Some(on_conflict) = &stmt.on_conflict {
			use crate::query::{OnConflictAction, OnConflictTarget};
			assert!(
				on_conflict.constraint.is_none(),
				"MySQL does not support ON CONFLICT ON CONSTRAINT"
			);
			assert!(
				on_conflict.action_condition.is_none(),
				"MySQL does not support ON CONFLICT DO UPDATE WHERE"
			);
			match &on_conflict.action {
				OnConflictAction::DoNothing => {
					// MySQL doesn't have DO NOTHING directly;
					// use ON DUPLICATE KEY UPDATE with no-op pattern
					let no_op_column = stmt.columns.first().or_else(|| match &on_conflict.target {
						OnConflictTarget::Column(column) => Some(column),
						OnConflictTarget::Columns(columns) => columns.first(),
					});
					if let Some(column) = no_op_column {
						let col_str = column.to_string();
						writer.push_keyword("ON DUPLICATE KEY UPDATE");
						writer.push_space();
						writer.push_identifier(&col_str, |s| self.escape_iden(s));
						writer.push(" = ");
						writer.push_identifier(&col_str, |s| self.escape_iden(s));
					}
				}
				OnConflictAction::DoUpdate(cols) => {
					writer.push_keyword("ON DUPLICATE KEY UPDATE");
					writer.push_space();
					writer.push_list(cols, ", ", |w, col| {
						let col_str = col.to_string();
						w.push_identifier(&col_str, |s| self.escape_iden(s));
						w.push(" = VALUES(");
						w.push_identifier(&col_str, |s| self.escape_iden(s));
						w.push(")");
					});
				}
			}
		}

		// RETURNING clause - NOT SUPPORTED in MySQL
		if stmt.returning.is_some() || stmt.returning_exprs.is_some() {
			panic!("MySQL does not support RETURNING clause. Use LAST_INSERT_ID() instead.");
		}

		writer.finish()
	}

	fn build_update(&self, stmt: &UpdateStatement) -> (String, Values) {
		let mut writer = SqlWriter::new();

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

		// RETURNING clause - NOT SUPPORTED in MySQL
		if stmt.returning.is_some() || stmt.returning_exprs.is_some() {
			panic!("MySQL does not support RETURNING clause.");
		}

		writer.finish()
	}

	fn build_delete(&self, stmt: &DeleteStatement) -> (String, Values) {
		let mut writer = SqlWriter::new();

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

		// RETURNING clause - NOT SUPPORTED in MySQL
		if stmt.returning.is_some() || stmt.returning_exprs.is_some() {
			panic!("MySQL does not support RETURNING clause.");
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

		// IF NOT EXISTS
		if stmt.if_not_exists {
			writer.push_keyword("IF NOT EXISTS");
		}

		// Database name
		if let Some(name) = &stmt.database_name {
			writer.push_space();
			writer.push_identifier(&Iden::to_string(name.as_ref()), |s| self.escape_iden(s));
		}

		// CHARACTER SET
		if let Some(charset) = &stmt.character_set {
			writer.push_keyword("CHARACTER SET");
			writer.push_space();
			writer.push_identifier(charset, |s| self.escape_iden(s));
		}

		// COLLATE
		if let Some(collate) = &stmt.collate {
			writer.push_keyword("COLLATE");
			writer.push_space();
			writer.push_identifier(collate, |s| self.escape_iden(s));
		}

		writer.finish()
	}

	fn build_alter_database(
		&self,
		_stmt: &crate::query::AlterDatabaseStatement,
	) -> (String, Values) {
		panic!(
			"MySQL does not support full ALTER DATABASE syntax. Use ALTER DATABASE name CHARACTER SET charset or ALTER DATABASE name COLLATE collation instead."
		);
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

		writer.finish()
	}

	fn build_create_table(&self, stmt: &CreateTableStatement) -> (String, Values) {
		let mut writer = SqlWriter::new();

		// CREATE TABLE
		writer.push("CREATE TABLE");
		writer.push_space();

		// IF NOT EXISTS clause
		if stmt.if_not_exists {
			writer.push_keyword("IF NOT EXISTS");
			writer.push_space();
		}

		// Table name
		if let Some(table) = &stmt.table {
			self.write_table_ref(&mut writer, table);
		}

		writer.push_space();
		writer.push("(");

		// Column definitions
		let mut first = true;
		for column in &stmt.columns {
			if !first {
				writer.push(", ");
			}
			first = false;

			// Column name
			writer.push_identifier(&column.name.to_string(), |s| self.escape_iden(s));
			writer.push_space();

			// Column type
			if let Some(col_type) = &column.column_type {
				writer.push(&self.column_type_to_sql(col_type));
			}

			if let Some(generated) = &column.generated {
				self.write_generated_column(&mut writer, generated);
			}

			// NOT NULL
			if column.not_null == Some(true) {
				writer.push(" NOT NULL");
			}

			// AUTO_INCREMENT
			if column.auto_increment {
				writer.push(" AUTO_INCREMENT");
			}

			// UNIQUE
			if column.unique {
				writer.push(" UNIQUE");
			}

			// PRIMARY KEY
			if column.primary_key {
				writer.push(" PRIMARY KEY");
			}

			// DEFAULT
			if let Some(default) = &column.default {
				writer.push(" DEFAULT ");
				self.write_simple_expr(&mut writer, default);
			}

			// CHECK constraint
			if let Some(check) = &column.check {
				writer.push(" CHECK (");
				self.write_simple_expr(&mut writer, check);
				writer.push(")");
			}

			// COMMENT
			if let Some(comment) = &column.comment {
				writer.push(" COMMENT ");
				writer.push_value(comment.clone().into(), |_| "?".to_string());
			}
		}

		// Table constraints
		for constraint in &stmt.constraints {
			writer.push(", ");
			self.write_table_constraint(&mut writer, constraint);
		}

		writer.push(")");

		writer.finish()
	}

	fn build_alter_table(&self, stmt: &AlterTableStatement) -> (String, Values) {
		let mut writer = SqlWriter::new();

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
				writer.push(",");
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
					if let Some(generated) = &column_def.generated {
						self.write_generated_column(&mut writer, generated);
					}
					if column_def.not_null == Some(true) {
						writer.push(" NOT NULL");
					}
					if column_def.unique {
						writer.push(" UNIQUE");
					}
					if column_def.auto_increment {
						writer.push(" AUTO_INCREMENT");
					}
					if let Some(default) = &column_def.default {
						writer.push(" DEFAULT ");
						self.write_simple_expr(&mut writer, default);
					}
					if let Some(check) = &column_def.check {
						writer.push(" CHECK (");
						self.write_simple_expr(&mut writer, check);
						writer.push(")");
					}
					if let Some(comment) = &column_def.comment {
						writer.push(" COMMENT ");
						writer.push_value(comment.clone().into(), |_| "?".to_string());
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
					// MySQL 8.0+ supports RENAME COLUMN
					writer.push("RENAME COLUMN");
					writer.push_space();
					writer.push_identifier(&old.to_string(), |s| self.escape_iden(s));
					writer.push_space();
					writer.push("TO");
					writer.push_space();
					writer.push_identifier(&new.to_string(), |s| self.escape_iden(s));
				}
				AlterTableOperation::ModifyColumn(column_def) => {
					// MySQL uses MODIFY COLUMN instead of ALTER COLUMN
					writer.push("MODIFY COLUMN");
					writer.push_space();
					writer.push_identifier(&column_def.name.to_string(), |s| self.escape_iden(s));
					writer.push_space();
					if let Some(col_type) = &column_def.column_type {
						writer.push(&self.column_type_to_sql(col_type));
					}
					if column_def.not_null == Some(true) {
						writer.push(" NOT NULL");
					}
					if let Some(default) = &column_def.default {
						writer.push(" DEFAULT ");
						self.write_simple_expr(&mut writer, default);
					}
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
				AlterTableOperation::AddIdentity { .. }
				| AlterTableOperation::SetIdentity { .. }
				| AlterTableOperation::DropIdentity { .. } => {
					panic!("mysql does not support PostgreSQL identity operations");
				}
				AlterTableOperation::EnableRowLevelSecurity
				| AlterTableOperation::DisableRowLevelSecurity
				| AlterTableOperation::ForceRowLevelSecurity
				| AlterTableOperation::NoForceRowLevelSecurity => {
					panic!("MySQL does not support row security");
				}
				AlterTableOperation::RenameTable(new_name) => {
					writer.push("RENAME TO");
					writer.push_space();
					writer.push_identifier(&new_name.to_string(), |s| self.escape_iden(s));
				}
			}
		}

		writer.finish()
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

		// Note: MySQL does not support CASCADE/RESTRICT for DROP TABLE

		writer.finish()
	}

	fn build_create_index(&self, stmt: &CreateIndexStatement) -> (String, Values) {
		assert!(
			stmt.columns
				.iter()
				.all(|column| column.expression.is_none()),
			"typed expression indexes are not supported by MySQL"
		);
		let mut writer = SqlWriter::new();

		// CREATE [UNIQUE] INDEX
		writer.push("CREATE");
		writer.push_space();
		if stmt.unique {
			writer.push_keyword("UNIQUE");
			writer.push_space();
		}
		writer.push_keyword("INDEX");
		writer.push_space();

		// MySQL does NOT support IF NOT EXISTS for CREATE INDEX
		// (not supported in MySQL 8.0 or earlier).
		// See recorder.rs ensure_schema_table_internal() for check-then-create workaround.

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

		// (column1 ASC, column2 DESC, ...)
		writer.push("(");
		let mut first = true;
		for col in &stmt.columns {
			if !first {
				writer.push(", ");
			}
			first = false;
			writer.push_identifier(&col.name.to_string(), |s| self.escape_iden(s));
			if let Some(length) = col.prefix_length {
				writer.push("(");
				writer.push(&length.get().to_string());
				writer.push(")");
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

		// USING method (MySQL: BTREE, HASH, FULLTEXT)
		if let Some(method) = &stmt.using {
			writer.push_space();
			writer.push_keyword("USING");
			writer.push_space();
			writer.push(self.index_method_to_sql(method));
		}

		// WHERE clause is NOT supported in MySQL - ignore stmt.where

		writer.finish()
	}

	fn build_drop_index(&self, stmt: &DropIndexStatement) -> (String, Values) {
		let mut writer = SqlWriter::new();

		// DROP INDEX index_name ON table_name
		writer.push("DROP INDEX");
		writer.push_space();

		// Index name
		if let Some(name) = &stmt.name {
			writer.push_identifier(&name.to_string(), |s| self.escape_iden(s));
		}

		// ON table_name (required in MySQL)
		if let Some(table) = &stmt.table {
			writer.push_space();
			writer.push_keyword("ON");
			writer.push_space();
			self.write_table_ref(&mut writer, table);
		}

		writer.finish()
	}

	fn build_create_view(&self, stmt: &CreateViewStatement) -> (String, Values) {
		let mut writer = SqlWriter::new();

		// MySQL does not support MATERIALIZED views
		if stmt.materialized {
			panic!("MySQL does not support MATERIALIZED views");
		}

		writer.push("CREATE");

		if stmt.or_replace {
			writer.push_keyword("OR REPLACE");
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
				writer.with_pending_subquery(|| self.build_select(select));
			writer.push_space();
			writer.push(&crate::query::traits::inline_params(
				&select_sql,
				&select_values,
			));
		}

		writer.finish()
	}

	fn build_drop_view(&self, stmt: &DropViewStatement) -> (String, Values) {
		let mut writer = SqlWriter::new();

		// MySQL does not support MATERIALIZED views
		if stmt.materialized {
			panic!("MySQL does not support MATERIALIZED views");
		}

		// MySQL does not support CASCADE/RESTRICT for DROP VIEW
		if stmt.cascade || stmt.restrict {
			panic!("MySQL does not support CASCADE/RESTRICT for DROP VIEW");
		}

		writer.push("DROP");
		writer.push_keyword("VIEW");

		if stmt.if_exists {
			writer.push_keyword("IF EXISTS");
		}

		writer.push_space();
		writer.push_list(stmt.names.iter(), ", ", |w, name| {
			w.push_identifier(&name.to_string(), |s| self.escape_iden(s));
		});

		writer.finish()
	}

	fn build_truncate_table(&self, stmt: &TruncateTableStatement) -> (String, Values) {
		// MySQL does not support truncating multiple tables in a single statement
		if stmt.tables.len() > 1 {
			panic!(
				"MySQL does not support truncating multiple tables in a single TRUNCATE statement"
			);
		}

		// MySQL does not support RESTART IDENTITY, CASCADE, or RESTRICT for TRUNCATE TABLE
		if stmt.restart_identity {
			panic!("MySQL does not support RESTART IDENTITY for TRUNCATE TABLE");
		}
		if stmt.cascade {
			panic!("MySQL does not support CASCADE for TRUNCATE TABLE");
		}
		if stmt.restrict {
			panic!("MySQL does not support RESTRICT for TRUNCATE TABLE");
		}

		let mut writer = SqlWriter::new();

		// TRUNCATE TABLE
		writer.push("TRUNCATE TABLE");
		writer.push_space();

		// Table name (single table only)
		if let Some(table_ref) = stmt.tables.first() {
			self.write_table_ref(&mut writer, table_ref);
		}

		writer.finish()
	}

	fn build_create_trigger(&self, stmt: &CreateTriggerStatement) -> (String, Values) {
		use crate::types::{TriggerBody, TriggerEvent, TriggerOrder, TriggerScope, TriggerTiming};

		// MySQL only supports a single event per trigger
		if stmt.events.len() > 1 {
			panic!("MySQL does not support multiple events in a single trigger");
		}

		// MySQL does not support INSTEAD OF triggers
		if matches!(stmt.timing, Some(TriggerTiming::InsteadOf)) {
			panic!("MySQL does not support INSTEAD OF triggers");
		}

		// MySQL only supports FOR EACH ROW
		if matches!(stmt.scope, Some(TriggerScope::Statement)) {
			panic!("MySQL only supports FOR EACH ROW triggers");
		}

		// MySQL does not support WHEN clause
		if stmt.when_condition.is_some() {
			panic!("MySQL does not support WHEN clause in triggers");
		}

		let mut writer = SqlWriter::new();

		// CREATE TRIGGER
		writer.push("CREATE TRIGGER");

		// Trigger name
		if let Some(name) = &stmt.name {
			writer.push_space();
			writer.push_identifier(&name.to_string(), |s| self.escape_iden(s));
		}

		// Timing: BEFORE / AFTER
		if let Some(timing) = stmt.timing {
			writer.push_space();
			match timing {
				TriggerTiming::Before => writer.push("BEFORE"),
				TriggerTiming::After => writer.push("AFTER"),
				TriggerTiming::InsteadOf => unreachable!(), // Already checked above
			}
		}

		// Event: INSERT / UPDATE / DELETE (single event only)
		if let Some(event) = stmt.events.first() {
			writer.push_space();
			match event {
				TriggerEvent::Insert => writer.push("INSERT"),
				TriggerEvent::Update { columns } => {
					writer.push("UPDATE");
					if columns.is_some() {
						panic!("MySQL does not support UPDATE OF columns syntax");
					}
				}
				TriggerEvent::Delete => writer.push("DELETE"),
			}
		}

		// ON table
		writer.push_keyword("ON");
		if let Some(table) = &stmt.table {
			writer.push_space();
			self.write_table_ref(&mut writer, table);
		}

		// FOR EACH ROW
		writer.push_keyword("FOR EACH ROW");

		// FOLLOWS / PRECEDES (MySQL-specific)
		if let Some(order) = &stmt.order {
			writer.push_space();
			match order {
				TriggerOrder::Follows(trigger_name) => {
					writer.push("FOLLOWS ");
					writer.push_identifier(trigger_name.as_str(), |s| self.escape_iden(s));
				}
				TriggerOrder::Precedes(trigger_name) => {
					writer.push("PRECEDES ");
					writer.push_identifier(trigger_name.as_str(), |s| self.escape_iden(s));
				}
			}
		}

		// BEGIN ... END block
		if let Some(body) = &stmt.body {
			writer.push_space();
			match body {
				TriggerBody::Single(sql) => {
					writer.push("BEGIN ");
					writer.push(sql.as_str());
					writer.push("; END");
				}
				TriggerBody::Multiple(statements) => {
					writer.push("BEGIN ");
					for (i, stmt) in statements.iter().enumerate() {
						if i > 0 {
							writer.push(" ");
						}
						writer.push(stmt);
						writer.push(";");
					}
					writer.push(" END");
				}
				TriggerBody::PostgresFunction(_) => {
					panic!("MySQL does not support EXECUTE FUNCTION syntax");
				}
			}
		}

		writer.finish()
	}

	fn build_create_policy(&self, _stmt: &crate::query::CreatePolicyStatement) -> (String, Values) {
		panic!("MySQL does not support row security policies");
	}

	fn build_alter_policy(&self, _stmt: &crate::query::AlterPolicyStatement) -> (String, Values) {
		panic!("MySQL does not support row security policies");
	}

	fn build_drop_policy(&self, _stmt: &crate::query::DropPolicyStatement) -> (String, Values) {
		panic!("MySQL does not support row security policies");
	}

	fn build_drop_trigger(&self, stmt: &DropTriggerStatement) -> (String, Values) {
		// MySQL requires table name for DROP TRIGGER
		if stmt.table.is_none() {
			panic!("MySQL requires table name (ON table) for DROP TRIGGER");
		}

		// MySQL does not support CASCADE/RESTRICT
		if stmt.cascade || stmt.restrict {
			panic!("MySQL does not support CASCADE/RESTRICT for DROP TRIGGER");
		}

		let mut writer = SqlWriter::new();

		// DROP TRIGGER
		writer.push("DROP TRIGGER");

		// IF EXISTS
		if stmt.if_exists {
			writer.push_keyword("IF EXISTS");
		}

		// table.trigger_name (MySQL syntax)
		if let Some(table) = &stmt.table {
			writer.push_space();
			self.write_table_ref(&mut writer, table);
			writer.push(".");
		}

		// Trigger name
		if let Some(name) = &stmt.name {
			writer.push_identifier(&name.to_string(), |s| self.escape_iden(s));
		}

		writer.finish()
	}

	fn build_alter_index(&self, stmt: &AlterIndexStatement) -> (String, Values) {
		use crate::types::Iden;

		// MySQL does not support SET TABLESPACE for indexes
		if stmt.set_tablespace.is_some() {
			panic!("MySQL does not support SET TABLESPACE for indexes");
		}

		// MySQL requires table name for RENAME INDEX
		let table = stmt
			.table
			.as_ref()
			.expect("MySQL requires table name for ALTER INDEX RENAME");

		// MySQL only supports RENAME INDEX via ALTER TABLE
		if let Some(ref new_name) = stmt.rename_to {
			let mut writer = SqlWriter::new();

			// ALTER TABLE
			writer.push_keyword("ALTER TABLE");
			writer.push_space();
			writer.push_identifier(&Iden::to_string(table.as_ref()), |s| self.escape_iden(s));

			// RENAME INDEX
			writer.push_space();
			writer.push_keyword("RENAME INDEX");
			writer.push_space();

			// Old index name
			if let Some(ref name) = stmt.name {
				writer.push_identifier(&Iden::to_string(name.as_ref()), |s| self.escape_iden(s));
			} else {
				panic!("ALTER INDEX requires an index name");
			}

			// TO new_name
			writer.push_space();
			writer.push_keyword("TO");
			writer.push_space();
			writer.push_identifier(&Iden::to_string(new_name.as_ref()), |s| self.escape_iden(s));

			writer.finish()
		} else {
			panic!("MySQL ALTER INDEX only supports RENAME operation");
		}
	}

	fn build_reindex(&self, _stmt: &ReindexStatement) -> (String, Values) {
		panic!("MySQL does not support REINDEX. Use OPTIMIZE TABLE or DROP/CREATE INDEX instead.");
	}

	fn build_optimize_table(&self, stmt: &OptimizeTableStatement) -> (String, Values) {
		use crate::types::Iden;

		let mut writer = SqlWriter::new();

		// OPTIMIZE
		writer.push_keyword("OPTIMIZE");

		// NO_WRITE_TO_BINLOG or LOCAL
		if stmt.no_write_to_binlog {
			writer.push_keyword("NO_WRITE_TO_BINLOG");
		} else if stmt.local {
			writer.push_keyword("LOCAL");
		}

		// TABLE
		writer.push_keyword("TABLE");

		// Table names
		let mut first = true;
		for table in &stmt.tables {
			if !first {
				writer.push(",");
			}
			writer.push_space();
			writer.push_identifier(&Iden::to_string(table.as_ref()), |s| self.escape_iden(s));
			first = false;
		}

		writer.finish()
	}

	fn build_repair_table(&self, stmt: &RepairTableStatement) -> (String, Values) {
		use crate::types::Iden;

		let mut writer = SqlWriter::new();

		// REPAIR
		writer.push_keyword("REPAIR");

		// NO_WRITE_TO_BINLOG or LOCAL
		if stmt.no_write_to_binlog {
			writer.push_keyword("NO_WRITE_TO_BINLOG");
		} else if stmt.local {
			writer.push_keyword("LOCAL");
		}

		// TABLE
		writer.push_keyword("TABLE");

		// Table names
		let mut first = true;
		for table in &stmt.tables {
			if !first {
				writer.push(",");
			}
			writer.push_space();
			writer.push_identifier(&Iden::to_string(table.as_ref()), |s| self.escape_iden(s));
			first = false;
		}

		// Options
		if stmt.quick {
			writer.push_keyword("QUICK");
		}
		if stmt.extended {
			writer.push_keyword("EXTENDED");
		}
		if stmt.use_frm {
			writer.push_keyword("USE_FRM");
		}

		writer.finish()
	}

	fn build_check_table(&self, stmt: &CheckTableStatement) -> (String, Values) {
		use crate::types::{CheckTableOption, Iden};

		let mut writer = SqlWriter::new();

		// CHECK TABLE
		writer.push_keyword("CHECK TABLE");

		// Table names
		let mut first = true;
		for table in &stmt.tables {
			if !first {
				writer.push(",");
			}
			writer.push_space();
			writer.push_identifier(&Iden::to_string(table.as_ref()), |s| self.escape_iden(s));
			first = false;
		}

		// Option
		match stmt.option {
			CheckTableOption::ForUpgrade => {
				writer.push_keyword("FOR UPGRADE");
			}
			CheckTableOption::Quick => {
				writer.push_keyword("QUICK");
			}
			CheckTableOption::Fast => {
				writer.push_keyword("FAST");
			}
			CheckTableOption::Medium => {
				writer.push_keyword("MEDIUM");
			}
			CheckTableOption::Extended => {
				writer.push_keyword("EXTENDED");
			}
			CheckTableOption::Changed => {
				writer.push_keyword("CHANGED");
			}
		}

		writer.finish()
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

		// CREATE FUNCTION
		writer.push_keyword("CREATE FUNCTION");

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

			// Parameter name (required in MySQL)
			if let Some(name) = &param.name {
				writer.push_identifier(&Iden::to_string(name.as_ref()), |s| self.escape_iden(s));
				writer.push(" ");
			}

			// Parameter type
			if let Some(param_type) = &param.param_type {
				writer.push(param_type);
			}
		}
		writer.push(")");

		// RETURNS type
		if let Some(returns) = &stmt.function_def.returns {
			writer.push_keyword("RETURNS");
			writer.push_space();
			writer.push(returns);
		}

		// Behavior: DETERMINISTIC or NOT DETERMINISTIC (MySQL specific)
		// Map PostgreSQL behavior to MySQL:
		// - IMMUTABLE -> DETERMINISTIC
		// - STABLE/VOLATILE -> NOT DETERMINISTIC
		if let Some(behavior) = &stmt.function_def.behavior {
			writer.push_space();
			match behavior {
				FunctionBehavior::Immutable => writer.push_keyword("DETERMINISTIC"),
				FunctionBehavior::Stable | FunctionBehavior::Volatile => {
					writer.push_keyword("NOT DETERMINISTIC")
				}
			}
		}

		// Language (MySQL only supports SQL for user-defined functions)
		if let Some(language) = &stmt.function_def.language {
			match language {
				FunctionLanguage::Sql => {
					// SQL is the default for MySQL, no need to specify
				}
				_ => {
					// MySQL only supports SQL language for user-defined functions
					panic!("MySQL only supports SQL language for user-defined functions");
				}
			}
		}

		// Security (SQL SECURITY DEFINER/INVOKER)
		if let Some(security) = &stmt.function_def.security {
			writer.push_space();
			match security {
				FunctionSecurity::Definer => writer.push_keyword("SQL SECURITY DEFINER"),
				FunctionSecurity::Invoker => writer.push_keyword("SQL SECURITY INVOKER"),
			}
		}

		// Function body (BEGIN...END)
		if let Some(body) = &stmt.function_def.body {
			writer.push_space();
			writer.push("BEGIN");
			writer.push_space();
			writer.push(body);
			writer.push_space();
			writer.push("END");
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

		// ALTER FUNCTION operation
		if let Some(operation) = &stmt.operation {
			writer.push_space();
			match operation {
				AlterFunctionOperation::RenameTo(_) => {
					// MySQL doesn't support RENAME TO for functions directly
					panic!(
						"MySQL does not support RENAME TO for functions. Use DROP + CREATE instead."
					);
				}
				AlterFunctionOperation::OwnerTo(_) => {
					// MySQL doesn't have OWNER TO concept
					panic!("MySQL does not support OWNER TO for functions.");
				}
				AlterFunctionOperation::SetSchema(_) => {
					// MySQL doesn't have schemas in the same way as PostgreSQL
					panic!("MySQL does not support SET SCHEMA for functions.");
				}
				AlterFunctionOperation::SetBehavior(behavior) => match behavior {
					FunctionBehavior::Immutable => writer.push_keyword("DETERMINISTIC"),
					FunctionBehavior::Stable | FunctionBehavior::Volatile => {
						writer.push_keyword("NOT DETERMINISTIC")
					}
				},
				AlterFunctionOperation::SetSecurity(security) => match security {
					FunctionSecurity::Definer => writer.push_keyword("SQL SECURITY DEFINER"),
					FunctionSecurity::Invoker => writer.push_keyword("SQL SECURITY INVOKER"),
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

		// Note: MySQL doesn't support CASCADE for DROP FUNCTION
		if stmt.cascade {
			panic!("MySQL does not support CASCADE for DROP FUNCTION");
		}

		// Note: MySQL doesn't require parameter signature for DROP FUNCTION
		// (function names must be unique within a database)
		if !stmt.parameters.is_empty() {
			// MySQL doesn't support parameters in DROP FUNCTION
			// Function overloading is not supported in MySQL
			panic!("MySQL does not support function overloading or parameters in DROP FUNCTION");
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

	fn build_create_schema(&self, _stmt: &crate::query::CreateSchemaStatement) -> (String, Values) {
		panic!("MySQL does not support CREATE SCHEMA. Use CREATE DATABASE instead.");
	}

	fn build_alter_schema(&self, _stmt: &crate::query::AlterSchemaStatement) -> (String, Values) {
		panic!("MySQL does not support ALTER SCHEMA. Use ALTER DATABASE instead.");
	}

	fn build_drop_schema(&self, _stmt: &crate::query::DropSchemaStatement) -> (String, Values) {
		panic!("MySQL does not support DROP SCHEMA. Use DROP DATABASE instead.");
	}

	fn build_create_sequence(
		&self,
		_stmt: &crate::query::CreateSequenceStatement,
	) -> (String, Values) {
		panic!("MySQL does not support sequences. Use AUTO_INCREMENT instead.");
	}

	fn build_alter_sequence(
		&self,
		_stmt: &crate::query::AlterSequenceStatement,
	) -> (String, Values) {
		panic!("MySQL does not support sequences.");
	}

	fn build_drop_sequence(&self, _stmt: &crate::query::DropSequenceStatement) -> (String, Values) {
		panic!("MySQL does not support sequences.");
	}

	fn build_comment(&self, _stmt: &crate::query::CommentStatement) -> (String, Values) {
		panic!(
			"MySQL does not support COMMENT ON statement. Use table/column COMMENT attribute instead."
		);
	}

	fn build_analyze(&self, statement: &crate::query::AnalyzeStatement) -> (String, Values) {
		assert!(
			!statement.verbose
				&& statement
					.tables
					.iter()
					.all(|table| table.columns.is_empty()),
			"MySQL ANALYZE does not support verbose or column options"
		);
		let mut writer = SqlWriter::new();
		writer.push_keyword("ANALYZE TABLE");
		if !statement.tables.is_empty() {
			writer.push_space();
			writer.push_list(&statement.tables, ", ", |writer, table| {
				writer.push_identifier(&table.table.to_string(), |name| self.escape_iden(name));
			});
		}
		writer.finish()
	}

	fn build_vacuum(&self, _stmt: &crate::query::VacuumStatement) -> (String, Values) {
		panic!("MySQL does not support VACUUM. Use OPTIMIZE TABLE instead.");
	}

	fn build_create_materialized_view(
		&self,
		_stmt: &crate::query::CreateMaterializedViewStatement,
	) -> (String, Values) {
		panic!(
			"MySQL does not support materialized views natively. Use regular views or tables with triggers."
		);
	}

	fn build_alter_materialized_view(
		&self,
		_stmt: &crate::query::AlterMaterializedViewStatement,
	) -> (String, Values) {
		panic!("MySQL does not support materialized views.");
	}

	fn build_drop_materialized_view(
		&self,
		_stmt: &crate::query::DropMaterializedViewStatement,
	) -> (String, Values) {
		panic!("MySQL does not support materialized views.");
	}

	fn build_refresh_materialized_view(
		&self,
		_stmt: &crate::query::RefreshMaterializedViewStatement,
	) -> (String, Values) {
		panic!("MySQL does not support materialized views.");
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

		// CREATE PROCEDURE
		writer.push_keyword("CREATE PROCEDURE");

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

			// Parameter mode (IN, OUT, INOUT)
			// MySQL doesn't support VARIADIC
			if let Some(mode) = &param.mode {
				use crate::types::function::ParameterMode;
				match mode {
					ParameterMode::In => writer.push("IN "),
					ParameterMode::Out => writer.push("OUT "),
					ParameterMode::InOut => writer.push("INOUT "),
					ParameterMode::Variadic => {
						panic!("MySQL does not support VARIADIC parameters");
					}
				}
			}

			// Parameter name (required in MySQL)
			if let Some(name) = &param.name {
				writer.push_identifier(&Iden::to_string(name.as_ref()), |s| self.escape_iden(s));
				writer.push(" ");
			}

			// Parameter type
			if let Some(param_type) = &param.param_type {
				writer.push(param_type);
			}
		}
		writer.push(")");

		// Behavior: DETERMINISTIC or NOT DETERMINISTIC (MySQL specific)
		// Map PostgreSQL behavior to MySQL:
		// - IMMUTABLE -> DETERMINISTIC
		// - STABLE/VOLATILE -> NOT DETERMINISTIC
		if let Some(behavior) = &stmt.procedure_def.behavior {
			writer.push_space();
			match behavior {
				FunctionBehavior::Immutable => writer.push_keyword("DETERMINISTIC"),
				FunctionBehavior::Stable | FunctionBehavior::Volatile => {
					writer.push_keyword("NOT DETERMINISTIC")
				}
			}
		}

		// Language (MySQL only supports SQL for user-defined procedures)
		if let Some(language) = &stmt.procedure_def.language {
			match language {
				FunctionLanguage::Sql => {
					// SQL is the default for MySQL, no need to specify
				}
				_ => {
					// MySQL only supports SQL language for user-defined procedures
					panic!("MySQL only supports SQL language for user-defined procedures");
				}
			}
		}

		// Security (SQL SECURITY DEFINER/INVOKER)
		if let Some(security) = &stmt.procedure_def.security {
			writer.push_space();
			match security {
				FunctionSecurity::Definer => writer.push_keyword("SQL SECURITY DEFINER"),
				FunctionSecurity::Invoker => writer.push_keyword("SQL SECURITY INVOKER"),
			}
		}

		// Procedure body (BEGIN...END)
		if let Some(body) = &stmt.procedure_def.body {
			writer.push_space();
			writer.push("BEGIN");
			writer.push_space();
			writer.push(body);
			writer.push_space();
			writer.push("END");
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

		// ALTER PROCEDURE operation
		if let Some(operation) = &stmt.operation {
			writer.push_space();
			match operation {
				ProcedureOperation::RenameTo(_) => {
					// MySQL doesn't support RENAME TO for procedures directly
					panic!(
						"MySQL does not support RENAME TO for procedures. Use DROP + CREATE instead."
					);
				}
				ProcedureOperation::OwnerTo(_) => {
					// MySQL doesn't have OWNER TO concept
					panic!("MySQL does not support OWNER TO for procedures.");
				}
				ProcedureOperation::SetSchema(_) => {
					// MySQL doesn't have schemas in the same way as PostgreSQL
					panic!("MySQL does not support SET SCHEMA for procedures.");
				}
				ProcedureOperation::SetBehavior(behavior) => match behavior {
					FunctionBehavior::Immutable => writer.push_keyword("DETERMINISTIC"),
					FunctionBehavior::Stable | FunctionBehavior::Volatile => {
						writer.push_keyword("NOT DETERMINISTIC")
					}
				},
				ProcedureOperation::SetSecurity(security) => match security {
					FunctionSecurity::Definer => writer.push_keyword("SQL SECURITY DEFINER"),
					FunctionSecurity::Invoker => writer.push_keyword("SQL SECURITY INVOKER"),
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

		// Note: MySQL doesn't support CASCADE for DROP PROCEDURE
		if stmt.cascade {
			panic!("MySQL does not support CASCADE for DROP PROCEDURE");
		}

		// Note: MySQL doesn't require parameter signature for DROP PROCEDURE
		// (procedure names must be unique within a database)
		if !stmt.parameters.is_empty() {
			// MySQL doesn't support parameters in DROP PROCEDURE
			// Procedure overloading is not supported in MySQL
			panic!("MySQL does not support procedure overloading or parameters in DROP PROCEDURE");
		}

		writer.finish()
	}
	//
	fn build_create_type(&self, _stmt: &crate::query::CreateTypeStatement) -> (String, Values) {
		panic!("CREATE TYPE not supported. Use ENUM column type.");
	}

	fn build_alter_type(&self, _stmt: &crate::query::AlterTypeStatement) -> (String, Values) {
		panic!("ALTER TYPE not supported. Use ENUM column type.");
	}

	fn build_drop_type(&self, _stmt: &crate::query::DropTypeStatement) -> (String, Values) {
		panic!("DROP TYPE not supported. Use ENUM column type.");
	}
}

// Helper methods for CREATE TABLE
impl MySqlQueryBuilder {
	/// Convert ColumnType to MySQL SQL type string
	fn column_type_to_sql(&self, col_type: &crate::types::ColumnType) -> String {
		use crate::types::ColumnType;
		use ColumnType::*;

		match col_type {
			Char(len) => format!("CHAR({})", len.unwrap_or(1)),
			String(len) => format!("VARCHAR({})", len.unwrap_or(255)),
			Text => "TEXT".to_string(),
			TinyInteger => "TINYINT".to_string(),
			SmallInteger => "SMALLINT".to_string(),
			Integer => "INT".to_string(),
			BigInteger => "BIGINT".to_string(),
			Float => "FLOAT".to_string(),
			Double => "DOUBLE".to_string(),
			Decimal(precision) => {
				if let Some((p, s)) = precision {
					format!("DECIMAL({}, {})", p, s)
				} else {
					"DECIMAL".to_string()
				}
			}
			Boolean => "TINYINT(1)".to_string(),
			Date => "DATE".to_string(),
			Time => "TIME".to_string(),
			DateTime => "DATETIME".to_string(),
			Timestamp => "TIMESTAMP".to_string(),
			TimestampWithTimeZone => "TIMESTAMP".to_string(), // MySQL TIMESTAMP handles timezone
			Binary(len) => {
				if let Some(l) = len {
					format!("BLOB({})", l)
				} else {
					"BLOB".to_string()
				}
			}
			VarBinary(len) => format!("VARBINARY({})", len),
			Blob => "BLOB".to_string(),
			Uuid => "CHAR(36)".to_string(), // UUID as CHAR(36) in MySQL
			Json => "JSON".to_string(),
			Jsonb => "JSON".to_string(),    // MySQL JSON is binary
			Array(_) => "JSON".to_string(), // MySQL doesn't have ARRAY, use JSON
			#[cfg(feature = "pgvector")]
			Vector(_) => "JSON".to_string(),
			Custom(name) => name.clone(),
		}
	}

	fn column_type_to_cast_sql(&self, col_type: &crate::types::ColumnType) -> String {
		use crate::types::ColumnType;
		use ColumnType::*;

		match col_type {
			Char(len) => format!("CHAR({})", len.unwrap_or(1)),
			String(Some(len)) => format!("CHAR({len})"),
			String(None) | Text => "CHAR".to_string(),
			TinyInteger | SmallInteger | Integer | BigInteger => "SIGNED".to_string(),
			Float => "FLOAT".to_string(),
			Double => "DOUBLE".to_string(),
			Decimal(Some((precision, scale))) => format!("DECIMAL({precision}, {scale})"),
			Decimal(None) => "DECIMAL".to_string(),
			Boolean => "UNSIGNED".to_string(),
			Date => "DATE".to_string(),
			Time => "TIME".to_string(),
			DateTime | Timestamp | TimestampWithTimeZone => "DATETIME".to_string(),
			Binary(Some(len)) => format!("BINARY({len})"),
			Binary(None) | Blob => "BINARY".to_string(),
			VarBinary(len) => format!("BINARY({len})"),
			Uuid => "CHAR(36)".to_string(),
			Json | Jsonb | Array(_) => "JSON".to_string(),
			#[cfg(feature = "pgvector")]
			Vector(_) => "JSON".to_string(),
			Custom(name) => name.clone(),
		}
	}

	/// Write table constraint to SQL writer
	fn write_table_constraint(
		&self,
		writer: &mut SqlWriter,
		constraint: &crate::types::TableConstraint,
	) {
		use crate::types::TableConstraint;
		use TableConstraint::*;

		match constraint {
			PrimaryKey { name, columns } => {
				if let Some(constraint_name) = name {
					writer.push_keyword("CONSTRAINT");
					writer.push_space();
					writer.push_identifier(&constraint_name.to_string(), |s| self.escape_iden(s));
					writer.push_space();
				}
				writer.push_keyword("PRIMARY KEY");
				writer.push(" (");
				writer.push_list(columns, ", ", |w, col| {
					w.push_identifier(&col.to_string(), |s| self.escape_iden(s));
				});
				writer.push(")");
			}
			ForeignKey {
				name,
				columns,
				ref_table,
				ref_columns,
				on_delete,
				on_update,
			} => {
				if let Some(constraint_name) = name {
					writer.push_keyword("CONSTRAINT");
					writer.push_space();
					writer.push_identifier(&constraint_name.to_string(), |s| self.escape_iden(s));
					writer.push_space();
				}
				writer.push_keyword("FOREIGN KEY");
				writer.push(" (");
				writer.push_list(columns, ", ", |w, col| {
					w.push_identifier(&col.to_string(), |s| self.escape_iden(s));
				});
				writer.push(")");
				writer.push_space();
				writer.push_keyword("REFERENCES");
				writer.push_space();
				self.write_table_ref(writer, ref_table);
				writer.push(" (");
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
			Unique { name, columns } => {
				if let Some(constraint_name) = name {
					writer.push_keyword("CONSTRAINT");
					writer.push_space();
					writer.push_identifier(&constraint_name.to_string(), |s| self.escape_iden(s));
					writer.push_space();
				}
				writer.push_keyword("UNIQUE");
				writer.push(" (");
				writer.push_list(columns, ", ", |w, col| {
					w.push_identifier(&col.to_string(), |s| self.escape_iden(s));
				});
				writer.push(")");
			}
			Check { name, expr } => {
				if let Some(constraint_name) = name {
					writer.push_keyword("CONSTRAINT");
					writer.push_space();
					writer.push_identifier(&constraint_name.to_string(), |s| self.escape_iden(s));
					writer.push_space();
				}
				writer.push_keyword("CHECK");
				writer.push(" (");
				self.write_simple_expr(writer, expr);
				writer.push(")");
			}
		}
	}

	/// Convert ForeignKeyAction to SQL keyword
	fn foreign_key_action_to_sql(&self, action: &crate::types::ForeignKeyAction) -> &'static str {
		use crate::types::ForeignKeyAction;
		use ForeignKeyAction::*;

		match action {
			Cascade => "CASCADE",
			Restrict => "RESTRICT",
			SetNull => "SET NULL",
			SetDefault => "SET DEFAULT",
			NoAction => "NO ACTION",
		}
	}

	fn index_method_to_sql(&self, method: &crate::query::IndexMethod) -> &'static str {
		use crate::query::IndexMethod;
		match method {
			IndexMethod::BTree => "BTREE",
			IndexMethod::Hash => "HASH",
			IndexMethod::FullText => "FULLTEXT",
			// MySQL doesn't support GIST, GIN, BRIN, Spatial - use BTREE as default
			IndexMethod::Gist | IndexMethod::Gin | IndexMethod::Brin | IndexMethod::Spatial => {
				"BTREE"
			}
			IndexMethod::Hnsw | IndexMethod::Ivfflat => "BTREE",
		}
	}
}

impl MySqlQueryBuilder {
	fn render_grant(
		&self,
		stmt: &crate::dcl::GrantStatement,
		partial_revokes: bool,
	) -> (String, Values) {
		let mut writer = SqlWriter::new();

		writer.push("GRANT");
		writer.push_space();
		self.push_privilege_specs(&mut writer, &stmt.privileges);
		self.push_on_clause(
			&mut writer,
			stmt.object_type,
			&stmt.objects,
			partial_revokes,
		);

		writer.push_keyword("TO");
		writer.push_space();
		writer.push_list(&stmt.grantees, ", ", |w, grantee| {
			self.push_grantee(w, grantee);
		});

		if stmt.with_grant_option {
			writer.push_keyword("WITH GRANT OPTION");
		}

		writer.finish()
	}

	fn render_revoke(
		&self,
		stmt: &crate::dcl::RevokeStatement,
		partial_revokes: bool,
	) -> (String, Values) {
		let mut writer = SqlWriter::new();

		writer.push("REVOKE");
		writer.push_space();
		self.push_privilege_specs(&mut writer, &stmt.privileges);
		self.push_on_clause(
			&mut writer,
			stmt.object_type,
			&stmt.objects,
			partial_revokes,
		);

		writer.push_keyword("FROM");
		writer.push_space();
		writer.push_list(&stmt.grantees, ", ", |w, grantee| {
			self.push_grantee(w, grantee);
		});

		writer.finish()
	}

	fn render_grant_role(&self, stmt: &crate::dcl::GrantRoleStatement) -> (String, Values) {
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

		writer.finish()
	}

	fn render_revoke_role(&self, stmt: &crate::dcl::RevokeRoleStatement) -> (String, Values) {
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

		writer.finish()
	}

	fn render_create_role(&self, stmt: &crate::dcl::CreateRoleStatement) -> (String, Values) {
		let mut writer = SqlWriter::new();

		writer.push("CREATE ROLE");
		writer.push_space();
		if stmt.if_not_exists {
			writer.push("IF NOT EXISTS");
			writer.push_space();
		}
		writer.push_identifier(&stmt.role_name, |s| self.escape_iden(s));

		writer.finish()
	}

	fn render_drop_role(&self, stmt: &crate::dcl::DropRoleStatement) -> (String, Values) {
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

	fn render_create_user(
		&self,
		stmt: &crate::dcl::CreateUserStatement,
		no_backslash_escapes: bool,
	) -> (String, Values) {
		let mut writer = SqlWriter::new();

		writer.push("CREATE USER");
		writer.push_space();
		if stmt.if_not_exists {
			writer.push("IF NOT EXISTS");
			writer.push_space();
		}
		writer.push(&format_mysql_user_target(&stmt.user_name));
		self.push_user_options(&mut writer, &stmt.options, no_backslash_escapes);

		if !stmt.default_roles.is_empty() {
			writer.push_space();
			writer.push("DEFAULT ROLE");
			writer.push_space();
			writer.push_list(&stmt.default_roles, ", ", |w, role| {
				w.push_identifier(role, |s| self.escape_iden(s));
			});
		}

		writer.finish()
	}

	fn render_drop_user(&self, stmt: &crate::dcl::DropUserStatement) -> (String, Values) {
		let mut writer = SqlWriter::new();

		writer.push("DROP USER");
		writer.push_space();
		if stmt.if_exists {
			writer.push("IF EXISTS");
			writer.push_space();
		}
		writer.push_list(&stmt.user_names, ", ", |w, user| {
			w.push(&format_mysql_user_target(user));
		});

		writer.finish()
	}

	fn render_alter_user(
		&self,
		stmt: &crate::dcl::AlterUserStatement,
		no_backslash_escapes: bool,
	) -> (String, Values) {
		let mut writer = SqlWriter::new();

		writer.push("ALTER USER");
		writer.push_space();
		if stmt.if_exists {
			writer.push("IF EXISTS");
			writer.push_space();
		}
		writer.push(&format_mysql_user_target(&stmt.user_name));
		self.push_user_options(&mut writer, &stmt.options, no_backslash_escapes);

		if !stmt.default_roles.is_empty() {
			writer.push_space();
			writer.push("DEFAULT ROLE");
			writer.push_space();
			writer.push_list(&stmt.default_roles, ", ", |w, role| {
				w.push_identifier(role, |s| self.escape_iden(s));
			});
		}

		writer.finish()
	}

	fn render_rename_user(&self, stmt: &crate::dcl::RenameUserStatement) -> (String, Values) {
		let mut writer = SqlWriter::new();

		writer.push("RENAME USER");
		writer.push_space();
		writer.push_list(&stmt.renames, ", ", |w, (old, new)| {
			w.push(&format_mysql_user_target(old));
			w.push_space();
			w.push("TO");
			w.push_space();
			w.push(&format_mysql_user_target(new));
		});

		writer.finish()
	}

	fn render_set_role(&self, stmt: &crate::dcl::SetRoleStatement) -> (String, Values) {
		use crate::dcl::RoleTarget;

		let mut writer = SqlWriter::new();
		writer.push("SET ROLE");
		writer.push_space();

		match &stmt.target {
			Some(RoleTarget::Named(name)) => {
				writer.push_identifier(name, |s| self.escape_iden(s));
			}
			Some(RoleTarget::None) => writer.push("NONE"),
			Some(RoleTarget::All) => writer.push("ALL"),
			Some(RoleTarget::AllExcept(roles)) => {
				writer.push("ALL EXCEPT");
				writer.push_space();
				writer.push_list(roles, ", ", |w, role| {
					w.push_identifier(role, |s| self.escape_iden(s));
				});
			}
			Some(RoleTarget::Default) => writer.push("DEFAULT"),
			None => unreachable!("validated SET ROLE always specifies a target"),
		}

		writer.finish()
	}

	fn render_set_default_role(
		&self,
		stmt: &crate::dcl::SetDefaultRoleStatement,
	) -> (String, Values) {
		use crate::dcl::DefaultRoleSpec;

		let mut writer = SqlWriter::new();
		writer.push("SET DEFAULT ROLE");
		writer.push_space();

		match &stmt.role_spec {
			Some(DefaultRoleSpec::RoleList(roles)) => {
				writer.push_list(roles, ", ", |w, role| {
					w.push_identifier(role, |s| self.escape_iden(s));
				});
			}
			Some(DefaultRoleSpec::All) => writer.push("ALL"),
			Some(DefaultRoleSpec::None) => writer.push("NONE"),
			None => unreachable!("validated SET DEFAULT ROLE always specifies a role spec"),
		}

		writer.push_space();
		writer.push("TO");
		writer.push_space();
		writer.push_list(&stmt.user_names, ", ", |w, user| {
			w.push(&format_mysql_user_target(user));
		});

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
				unreachable!("validated non-DATABASE target rejects DatabasePattern")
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

	/// Write the MySQL `ON` clause for GRANT / REVOKE statements.
	///
	/// Database-level privileges render as ``ON `db`.*`` without a `DATABASE`
	/// keyword; table, function, and procedure targets include their object keyword.
	fn push_on_clause(
		&self,
		writer: &mut SqlWriter,
		object_type: crate::dcl::ObjectType,
		objects: &[crate::dcl::ObjectName],
		partial_revokes: bool,
	) {
		writer.push_keyword("ON");
		writer.push_space();
		if object_type == crate::dcl::ObjectType::Database {
			writer.push_list(objects, ", ", |w, obj| {
				w.push(&format_mysql_database_target(obj, partial_revokes));
				w.push(".*");
			});
		} else {
			writer.push(object_type.as_sql());
			writer.push_space();
			writer.push_list(objects, ", ", |w, obj| {
				self.push_object_name(w, obj);
			});
		}
	}

	/// Write a privilege grantee for MySQL GRANT / REVOKE.
	fn push_grantee(&self, writer: &mut SqlWriter, grantee: &crate::dcl::Grantee) {
		use crate::dcl::Grantee;

		match grantee {
			Grantee::Role(name) => writer.push_identifier(name, |s| self.escape_iden(s)),
			Grantee::User(username, host) => writer.push(&format_mysql_account(username, host)),
			Grantee::CurrentUser => writer.push("CURRENT_USER"),
			Grantee::Public | Grantee::CurrentRole | Grantee::SessionUser => {
				unreachable!(
					"validated MySQL GRANT/REVOKE rejects PUBLIC, CURRENT_ROLE, and SESSION_USER"
				)
			}
		}
	}

	/// Write a role membership grantee for MySQL GRANT / REVOKE role.
	fn push_role_grantee(&self, writer: &mut SqlWriter, grantee: &crate::dcl::RoleGrantee) {
		use crate::dcl::RoleGrantee;

		match grantee {
			RoleGrantee::Role(name) => writer.push_identifier(name, |s| self.escape_iden(s)),
			RoleGrantee::User(username, host) => writer.push(&format_mysql_account(username, host)),
			RoleGrantee::CurrentUser => writer.push("CURRENT_USER"),
			RoleGrantee::CurrentRole | RoleGrantee::SessionUser => {
				unreachable!(
					"validated MySQL role grant/revoke rejects CURRENT_ROLE and SESSION_USER"
				)
			}
		}
	}

	/// Write MySQL user options for CREATE USER / ALTER USER.
	fn push_user_options(
		&self,
		writer: &mut SqlWriter,
		options: &[crate::dcl::UserOption],
		no_backslash_escapes: bool,
	) {
		use crate::dcl::UserOption;
		use crate::value::Value;

		for option in options {
			writer.push_space();
			match option {
				UserOption::Password(pwd) => {
					writer.push("IDENTIFIED BY");
					writer.push_space();
					writer.push_value(Value::String(Some(Box::new(pwd.clone()))), |_i| {
						self.placeholder(0)
					});
				}
				UserOption::AuthPlugin { plugin, by, as_ } => {
					writer.push("IDENTIFIED WITH");
					writer.push_space();
					writer.push(&format_mysql_string_literal(plugin, no_backslash_escapes));
					if let Some(auth) = by {
						writer.push_space();
						writer.push("BY");
						writer.push_space();
						writer.push_value(Value::String(Some(Box::new(auth.clone()))), |_i| {
							self.placeholder(0)
						});
					} else if let Some(auth) = as_ {
						writer.push_space();
						writer.push("AS");
						writer.push_space();
						writer.push_value(Value::String(Some(Box::new(auth.clone()))), |_i| {
							self.placeholder(0)
						});
					}
				}
				UserOption::AccountLock => writer.push("ACCOUNT LOCK"),
				UserOption::AccountUnlock => writer.push("ACCOUNT UNLOCK"),
				UserOption::PasswordExpire => writer.push("PASSWORD EXPIRE"),
				UserOption::PasswordExpireDefault => writer.push("PASSWORD EXPIRE DEFAULT"),
				UserOption::PasswordExpireNever => writer.push("PASSWORD EXPIRE NEVER"),
				UserOption::PasswordExpireInterval(days) => {
					writer.push("PASSWORD EXPIRE INTERVAL");
					writer.push_space();
					writer.push(&days.to_string());
					writer.push_space();
					writer.push("DAY");
				}
				UserOption::PasswordHistoryDefault => writer.push("PASSWORD HISTORY DEFAULT"),
				UserOption::PasswordHistory(count) => {
					writer.push("PASSWORD HISTORY");
					writer.push_space();
					writer.push(&count.to_string());
				}
				UserOption::PasswordReuseIntervalDefault => {
					writer.push("PASSWORD REUSE INTERVAL DEFAULT");
				}
				UserOption::PasswordReuseInterval(days) => {
					writer.push("PASSWORD REUSE INTERVAL");
					writer.push_space();
					writer.push(&days.to_string());
					writer.push_space();
					writer.push("DAY");
				}
				UserOption::PasswordRequireCurrentDefault => {
					writer.push("PASSWORD REQUIRE CURRENT DEFAULT");
				}
				UserOption::PasswordRequireCurrentOptional => {
					writer.push("PASSWORD REQUIRE CURRENT OPTIONAL");
				}
				UserOption::PasswordRequireCurrent => writer.push("PASSWORD REQUIRE CURRENT"),
				UserOption::FailedLoginAttempts(count) => {
					writer.push("FAILED_LOGIN_ATTEMPTS");
					writer.push_space();
					writer.push(&count.to_string());
				}
				UserOption::PasswordLockTime(days) => {
					writer.push("PASSWORD_LOCK_TIME");
					writer.push_space();
					writer.push(&days.to_string());
				}
				UserOption::PasswordLockTimeUnbounded => {
					writer.push("PASSWORD_LOCK_TIME UNBOUNDED");
				}
				UserOption::Comment(text) => {
					writer.push("COMMENT");
					writer.push_space();
					writer.push(&format_mysql_string_literal(text, no_backslash_escapes));
				}
				UserOption::Attribute(json) => {
					writer.push("ATTRIBUTE");
					writer.push_space();
					writer.push(&format_mysql_string_literal(json, no_backslash_escapes));
				}
			}
		}
	}
}

impl ConfiguredMySqlQueryBuilder {
	/// Create a MySQL query builder with default MySQL 8.0 mode settings
	/// (`no_backslash_escapes = false`, `partial_revokes = false`).
	pub const fn new() -> Self {
		Self {
			no_backslash_escapes: false,
			partial_revokes: false,
		}
	}

	/// Configure whether the target MySQL session enables `NO_BACKSLASH_ESCAPES`.
	pub const fn with_no_backslash_escapes(mut self, enabled: bool) -> Self {
		self.no_backslash_escapes = enabled;
		self
	}

	/// Configure whether the target MySQL server enables `partial_revokes`.
	pub const fn with_partial_revokes(mut self, enabled: bool) -> Self {
		self.partial_revokes = enabled;
		self
	}

	/// Return whether `NO_BACKSLASH_ESCAPES` formatting is enabled.
	pub const fn no_backslash_escapes(&self) -> bool {
		self.no_backslash_escapes
	}

	/// Return whether `partial_revokes` database-grant rendering is enabled.
	pub const fn partial_revokes(&self) -> bool {
		self.partial_revokes
	}

	/// Build a GRANT statement after validating it for MySQL and `partial_revokes`.
	pub fn build_grant_checked(
		&self,
		statement: &crate::dcl::GrantStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_grant_for_backend_with_options(
			statement,
			"MySQL",
			self.partial_revokes,
		)?;
		Ok(MySqlQueryBuilder.render_grant(statement, self.partial_revokes))
	}

	/// Build a REVOKE statement after validating it for MySQL and `partial_revokes`.
	pub fn build_revoke_checked(
		&self,
		statement: &crate::dcl::RevokeStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_revoke_for_backend_with_options(
			statement,
			"MySQL",
			self.partial_revokes,
		)?;
		Ok(MySqlQueryBuilder.render_revoke(statement, self.partial_revokes))
	}

	/// Build an ALTER DEFAULT PRIVILEGES statement after validating it for MySQL.
	pub fn build_alter_default_privileges_checked(
		&self,
		statement: &crate::dcl::AlterDefaultPrivilegesStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		MySqlQueryBuilder.build_alter_default_privileges_checked(statement)
	}

	/// Build a GRANT role membership statement after validating it for MySQL.
	pub fn build_grant_role_checked(
		&self,
		statement: &crate::dcl::GrantRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		MySqlQueryBuilder.build_grant_role_checked(statement)
	}

	/// Build a REVOKE role membership statement after validating it for MySQL.
	pub fn build_revoke_role_checked(
		&self,
		statement: &crate::dcl::RevokeRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		MySqlQueryBuilder.build_revoke_role_checked(statement)
	}

	/// Build a CREATE ROLE statement after validating it for MySQL.
	pub fn build_create_role_checked(
		&self,
		statement: &crate::dcl::CreateRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		MySqlQueryBuilder.build_create_role_checked(statement)
	}

	/// Build a DROP ROLE statement after validating it for MySQL.
	pub fn build_drop_role_checked(
		&self,
		statement: &crate::dcl::DropRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		MySqlQueryBuilder.build_drop_role_checked(statement)
	}

	/// Build an ALTER ROLE statement after validating it for MySQL.
	pub fn build_alter_role_checked(
		&self,
		statement: &crate::dcl::AlterRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		MySqlQueryBuilder.build_alter_role_checked(statement)
	}

	/// Build a CREATE USER statement after validating it for MySQL, formatting
	/// inline string options according to `no_backslash_escapes`.
	pub fn build_create_user_checked(
		&self,
		statement: &crate::dcl::CreateUserStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_create_user_for_backend(statement, "MySQL")?;
		Ok(MySqlQueryBuilder.render_create_user(statement, self.no_backslash_escapes))
	}

	/// Build a DROP USER statement after validating it for MySQL.
	pub fn build_drop_user_checked(
		&self,
		statement: &crate::dcl::DropUserStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		MySqlQueryBuilder.build_drop_user_checked(statement)
	}

	/// Build an ALTER USER statement after validating it for MySQL, formatting
	/// inline string options according to `no_backslash_escapes`.
	pub fn build_alter_user_checked(
		&self,
		statement: &crate::dcl::AlterUserStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		crate::error::validate_alter_user_for_backend(statement, "MySQL")?;
		Ok(MySqlQueryBuilder.render_alter_user(statement, self.no_backslash_escapes))
	}

	/// Build a RENAME USER statement after validating it for MySQL.
	pub fn build_rename_user_checked(
		&self,
		statement: &crate::dcl::RenameUserStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		MySqlQueryBuilder.build_rename_user_checked(statement)
	}

	/// Build a SET ROLE statement after validating it for MySQL.
	pub fn build_set_role_checked(
		&self,
		statement: &crate::dcl::SetRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		MySqlQueryBuilder.build_set_role_checked(statement)
	}

	/// Build a RESET ROLE statement after validating it for MySQL.
	pub fn build_reset_role_checked(
		&self,
		statement: &crate::dcl::ResetRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		MySqlQueryBuilder.build_reset_role_checked(statement)
	}

	/// Build a SET DEFAULT ROLE statement after validating it for MySQL.
	pub fn build_set_default_role_checked(
		&self,
		statement: &crate::dcl::SetDefaultRoleStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		MySqlQueryBuilder.build_set_default_role_checked(statement)
	}

	/// Build a typed ANALYZE statement after checking backend capabilities.
	pub fn build_analyze_checked(
		&self,
		statement: &crate::query::AnalyzeStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		MySqlQueryBuilder.build_analyze_checked(statement)
	}

	/// Build a SELECT statement after rejecting PostgreSQL-only vector features.
	pub fn build_select_checked(
		&self,
		stmt: &SelectStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		MySqlQueryBuilder.build_select_checked(stmt)
	}

	/// Build a CREATE TABLE statement after rejecting PostgreSQL-only vector features.
	pub fn build_create_table_checked(
		&self,
		stmt: &CreateTableStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		MySqlQueryBuilder.build_create_table_checked(stmt)
	}

	/// Build a CREATE INDEX statement after rejecting PostgreSQL-only vector features.
	pub fn build_create_index_checked(
		&self,
		stmt: &CreateIndexStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		MySqlQueryBuilder.build_create_index_checked(stmt)
	}

	/// Build an INSERT statement after rejecting PostgreSQL-only vector features.
	pub fn build_insert_checked(
		&self,
		stmt: &InsertStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		MySqlQueryBuilder.build_insert_checked(stmt)
	}

	/// Build an UPDATE statement after rejecting PostgreSQL-only vector features.
	pub fn build_update_checked(
		&self,
		stmt: &UpdateStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		MySqlQueryBuilder.build_update_checked(stmt)
	}

	/// Build a DELETE statement after rejecting PostgreSQL-only vector features.
	pub fn build_delete_checked(
		&self,
		stmt: &DeleteStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		MySqlQueryBuilder.build_delete_checked(stmt)
	}

	/// Build an ALTER TABLE statement after rejecting PostgreSQL-only vector features.
	pub fn build_alter_table_checked(
		&self,
		stmt: &AlterTableStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		MySqlQueryBuilder.build_alter_table_checked(stmt)
	}

	/// Return [`crate::QueryBuildError::UnsupportedBackendFeature`]: MySQL has no row security policies.
	pub fn build_create_policy_checked(
		&self,
		stmt: &crate::query::CreatePolicyStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		MySqlQueryBuilder.build_create_policy_checked(stmt)
	}

	/// Return [`crate::QueryBuildError::UnsupportedBackendFeature`]: MySQL has no row security policies.
	pub fn build_alter_policy_checked(
		&self,
		stmt: &crate::query::AlterPolicyStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		MySqlQueryBuilder.build_alter_policy_checked(stmt)
	}

	/// Return [`crate::QueryBuildError::UnsupportedBackendFeature`]: MySQL has no row security policies.
	pub fn build_drop_policy_checked(
		&self,
		stmt: &crate::query::DropPolicyStatement,
	) -> Result<(String, Values), crate::QueryBuildError> {
		MySqlQueryBuilder.build_drop_policy_checked(stmt)
	}
}

impl QueryBuilder for ConfiguredMySqlQueryBuilder {
	fn build_select(&self, stmt: &SelectStatement) -> (String, Values) {
		MySqlQueryBuilder.build_select(stmt)
	}

	fn build_insert(&self, stmt: &InsertStatement) -> (String, Values) {
		MySqlQueryBuilder.build_insert(stmt)
	}

	fn build_update(&self, stmt: &UpdateStatement) -> (String, Values) {
		MySqlQueryBuilder.build_update(stmt)
	}

	fn build_delete(&self, stmt: &DeleteStatement) -> (String, Values) {
		MySqlQueryBuilder.build_delete(stmt)
	}

	fn build_create_database(
		&self,
		stmt: &crate::query::CreateDatabaseStatement,
	) -> (String, Values) {
		MySqlQueryBuilder.build_create_database(stmt)
	}

	fn build_alter_database(
		&self,
		stmt: &crate::query::AlterDatabaseStatement,
	) -> (String, Values) {
		MySqlQueryBuilder.build_alter_database(stmt)
	}

	fn build_drop_database(&self, stmt: &crate::query::DropDatabaseStatement) -> (String, Values) {
		MySqlQueryBuilder.build_drop_database(stmt)
	}

	fn build_create_table(&self, stmt: &CreateTableStatement) -> (String, Values) {
		MySqlQueryBuilder.build_create_table(stmt)
	}

	fn build_alter_table(&self, stmt: &AlterTableStatement) -> (String, Values) {
		MySqlQueryBuilder.build_alter_table(stmt)
	}

	fn build_drop_table(&self, stmt: &DropTableStatement) -> (String, Values) {
		MySqlQueryBuilder.build_drop_table(stmt)
	}

	fn build_create_index(&self, stmt: &CreateIndexStatement) -> (String, Values) {
		MySqlQueryBuilder.build_create_index(stmt)
	}

	fn build_drop_index(&self, stmt: &DropIndexStatement) -> (String, Values) {
		MySqlQueryBuilder.build_drop_index(stmt)
	}

	fn build_create_view(&self, stmt: &CreateViewStatement) -> (String, Values) {
		MySqlQueryBuilder.build_create_view(stmt)
	}

	fn build_drop_view(&self, stmt: &DropViewStatement) -> (String, Values) {
		MySqlQueryBuilder.build_drop_view(stmt)
	}

	fn build_truncate_table(&self, stmt: &TruncateTableStatement) -> (String, Values) {
		MySqlQueryBuilder.build_truncate_table(stmt)
	}

	fn build_create_trigger(&self, stmt: &CreateTriggerStatement) -> (String, Values) {
		MySqlQueryBuilder.build_create_trigger(stmt)
	}

	fn build_create_policy(&self, stmt: &crate::query::CreatePolicyStatement) -> (String, Values) {
		MySqlQueryBuilder.build_create_policy(stmt)
	}

	fn build_alter_policy(&self, stmt: &crate::query::AlterPolicyStatement) -> (String, Values) {
		MySqlQueryBuilder.build_alter_policy(stmt)
	}

	fn build_drop_policy(&self, stmt: &crate::query::DropPolicyStatement) -> (String, Values) {
		MySqlQueryBuilder.build_drop_policy(stmt)
	}

	fn build_drop_trigger(&self, stmt: &DropTriggerStatement) -> (String, Values) {
		MySqlQueryBuilder.build_drop_trigger(stmt)
	}

	fn build_alter_index(&self, stmt: &AlterIndexStatement) -> (String, Values) {
		MySqlQueryBuilder.build_alter_index(stmt)
	}

	fn build_reindex(&self, stmt: &ReindexStatement) -> (String, Values) {
		MySqlQueryBuilder.build_reindex(stmt)
	}

	fn build_optimize_table(&self, stmt: &OptimizeTableStatement) -> (String, Values) {
		MySqlQueryBuilder.build_optimize_table(stmt)
	}

	fn build_repair_table(&self, stmt: &RepairTableStatement) -> (String, Values) {
		MySqlQueryBuilder.build_repair_table(stmt)
	}

	fn build_check_table(&self, stmt: &CheckTableStatement) -> (String, Values) {
		MySqlQueryBuilder.build_check_table(stmt)
	}

	fn build_create_function(
		&self,
		stmt: &crate::query::CreateFunctionStatement,
	) -> (String, Values) {
		MySqlQueryBuilder.build_create_function(stmt)
	}

	fn build_alter_function(
		&self,
		stmt: &crate::query::AlterFunctionStatement,
	) -> (String, Values) {
		MySqlQueryBuilder.build_alter_function(stmt)
	}

	fn build_drop_function(&self, stmt: &crate::query::DropFunctionStatement) -> (String, Values) {
		MySqlQueryBuilder.build_drop_function(stmt)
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
		MySqlQueryBuilder.escape_identifier(ident)
	}

	fn format_placeholder(&self, index: usize) -> String {
		MySqlQueryBuilder.format_placeholder(index)
	}

	fn build_create_schema(&self, stmt: &crate::query::CreateSchemaStatement) -> (String, Values) {
		MySqlQueryBuilder.build_create_schema(stmt)
	}

	fn build_alter_schema(&self, stmt: &crate::query::AlterSchemaStatement) -> (String, Values) {
		MySqlQueryBuilder.build_alter_schema(stmt)
	}

	fn build_drop_schema(&self, stmt: &crate::query::DropSchemaStatement) -> (String, Values) {
		MySqlQueryBuilder.build_drop_schema(stmt)
	}

	fn build_create_sequence(
		&self,
		stmt: &crate::query::CreateSequenceStatement,
	) -> (String, Values) {
		MySqlQueryBuilder.build_create_sequence(stmt)
	}

	fn build_alter_sequence(
		&self,
		stmt: &crate::query::AlterSequenceStatement,
	) -> (String, Values) {
		MySqlQueryBuilder.build_alter_sequence(stmt)
	}

	fn build_drop_sequence(&self, stmt: &crate::query::DropSequenceStatement) -> (String, Values) {
		MySqlQueryBuilder.build_drop_sequence(stmt)
	}

	fn build_comment(&self, stmt: &crate::query::CommentStatement) -> (String, Values) {
		MySqlQueryBuilder.build_comment(stmt)
	}

	fn build_analyze(&self, statement: &crate::query::AnalyzeStatement) -> (String, Values) {
		MySqlQueryBuilder.build_analyze(statement)
	}

	fn build_vacuum(&self, stmt: &crate::query::VacuumStatement) -> (String, Values) {
		MySqlQueryBuilder.build_vacuum(stmt)
	}

	fn build_create_materialized_view(
		&self,
		stmt: &crate::query::CreateMaterializedViewStatement,
	) -> (String, Values) {
		MySqlQueryBuilder.build_create_materialized_view(stmt)
	}

	fn build_alter_materialized_view(
		&self,
		stmt: &crate::query::AlterMaterializedViewStatement,
	) -> (String, Values) {
		MySqlQueryBuilder.build_alter_materialized_view(stmt)
	}

	fn build_drop_materialized_view(
		&self,
		stmt: &crate::query::DropMaterializedViewStatement,
	) -> (String, Values) {
		MySqlQueryBuilder.build_drop_materialized_view(stmt)
	}

	fn build_refresh_materialized_view(
		&self,
		stmt: &crate::query::RefreshMaterializedViewStatement,
	) -> (String, Values) {
		MySqlQueryBuilder.build_refresh_materialized_view(stmt)
	}

	fn build_create_procedure(
		&self,
		stmt: &crate::query::CreateProcedureStatement,
	) -> (String, Values) {
		MySqlQueryBuilder.build_create_procedure(stmt)
	}

	fn build_alter_procedure(
		&self,
		stmt: &crate::query::AlterProcedureStatement,
	) -> (String, Values) {
		MySqlQueryBuilder.build_alter_procedure(stmt)
	}

	fn build_drop_procedure(
		&self,
		stmt: &crate::query::DropProcedureStatement,
	) -> (String, Values) {
		MySqlQueryBuilder.build_drop_procedure(stmt)
	}

	fn build_create_type(&self, stmt: &crate::query::CreateTypeStatement) -> (String, Values) {
		MySqlQueryBuilder.build_create_type(stmt)
	}

	fn build_alter_type(&self, stmt: &crate::query::AlterTypeStatement) -> (String, Values) {
		MySqlQueryBuilder.build_alter_type(stmt)
	}

	fn build_drop_type(&self, stmt: &crate::query::DropTypeStatement) -> (String, Values) {
		MySqlQueryBuilder.build_drop_type(stmt)
	}
}

impl crate::query::QueryBuilderTrait for ConfiguredMySqlQueryBuilder {
	fn placeholder(&self) -> (&str, bool) {
		("?", false)
	}

	fn quote_char(&self) -> char {
		'`'
	}
}

impl crate::query::QueryBuilderTrait for MySqlQueryBuilder {
	fn placeholder(&self) -> (&str, bool) {
		("?", false)
	}

	fn quote_char(&self) -> char {
		'`'
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::Value;
	#[cfg(feature = "pgvector")]
	use crate::{
		QueryBuildError,
		types::{BinOper, PgBinOper, TableRef, WindowStatement},
		value::ArrayType,
	};
	use crate::{
		expr::{Expr, ExprTrait},
		query::Query,
		types::{Alias, IntoIden},
	};
	use rstest::rstest;

	#[cfg(feature = "pgvector")]
	fn vector_value() -> Value {
		Value::Vector(Some(Box::new(vec![1.0, 2.0, 3.0])))
	}

	#[cfg(feature = "pgvector")]
	fn vector_subquery_table() -> TableRef {
		let mut vector_select = Query::select();
		vector_select
			.expr(crate::expr::SimpleExpr::Value(vector_value()))
			.from("vector_source");
		TableRef::SubQuery(
			Box::new(vector_select),
			Alias::new("vector_source").into_iden(),
		)
	}

	#[cfg(feature = "pgvector")]
	fn assert_mysql_vector_value_rejection(
		result: Result<(String, crate::value::Values), QueryBuildError>,
	) {
		assert_eq!(
			result,
			Err(QueryBuildError::UnsupportedBackendFeature {
				feature: "pgvector values",
				backend: "MySQL",
			})
		);
	}

	#[test]
	fn test_escape_identifier() {
		let builder = MySqlQueryBuilder::new();
		assert_eq!(builder.escape_identifier("user"), "`user`");
		assert_eq!(builder.escape_identifier("table_name"), "`table_name`");
	}

	#[test]
	fn test_escape_identifier_with_backticks() {
		let builder = MySqlQueryBuilder::new();
		assert_eq!(builder.escape_identifier("user`name"), "`user``name`");
	}

	#[test]
	fn test_format_placeholder() {
		let builder = MySqlQueryBuilder::new();
		assert_eq!(builder.format_placeholder(1), "?");
		assert_eq!(builder.format_placeholder(2), "?");
		assert_eq!(builder.format_placeholder(10), "?");
	}

	#[test]
	fn test_select_basic() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("id").column("name").from("users");

		let (sql, values) = builder.build_select(&stmt);
		assert_eq!(sql, "SELECT `id`, `name` FROM `users`");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_select_asterisk() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.from("users");

		let (sql, values) = builder.build_select(&stmt);
		assert_eq!(sql, "SELECT * FROM `users`");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_select_with_where() {
		let builder = MySqlQueryBuilder::new();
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
		let builder = MySqlQueryBuilder::new();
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
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::insert();
		stmt.into_table("users")
			.columns(["name", "email"])
			.values_panic(["Alice", "alice@example.com"]);

		let (sql, values) = builder.build_insert(&stmt);
		assert_eq!(sql, "INSERT INTO `users` (`name`, `email`) VALUES (?, ?)");
		assert_eq!(values.len(), 2);
	}

	#[test]
	fn test_insert_multiple_rows() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::insert();
		stmt.into_table("users")
			.columns(["name", "email"])
			.values_panic(["Alice", "alice@example.com"])
			.values_panic(["Bob", "bob@example.com"]);

		let (sql, values) = builder.build_insert(&stmt);
		assert_eq!(
			sql,
			"INSERT INTO `users` (`name`, `email`) VALUES (?, ?), (?, ?)"
		);
		assert_eq!(values.len(), 4);
	}

	#[rstest::rstest]
	#[case(1, "INSERT INTO `users` () VALUES ()")]
	#[case(3, "INSERT INTO `users` () VALUES (), (), ()")]
	fn insert_default_only_rows(#[case] rows: usize, #[case] expected: &str) {
		// Arrange
		let mut statement = Query::insert();
		statement.into_table("users");
		for _ in 0..rows {
			statement.values_panic(Vec::<crate::value::Value>::new());
		}
		// Act
		let (sql, values) = MySqlQueryBuilder::new().build_insert(&statement);
		// Assert
		assert_eq!(sql, expected);
		assert!(values.is_empty());
	}

	#[test]
	#[should_panic(expected = "MySQL does not support RETURNING clause")]
	fn test_insert_with_returning_panics() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::insert();
		stmt.into_table("users")
			.columns(["name"])
			.values_panic(["Alice"])
			.returning(["id", "created_at"]);

		let _ = builder.build_insert(&stmt);
	}

	#[test]
	#[should_panic(expected = "MySQL does not support RETURNING clause")]
	fn test_insert_with_returning_expressions_panics() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::insert();
		stmt.into_table("users")
			.columns(["name"])
			.values_panic(["Alice"])
			.returning_exprs([Expr::col("name").expr_as("display_name")]);

		let _ = builder.build_insert(&stmt);
	}

	#[test]
	fn test_insert_from_subquery() {
		let builder = MySqlQueryBuilder::new();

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
		assert!(sql.contains("INSERT INTO `users`"));
		assert!(sql.contains("`name`, `email`"));
		assert!(sql.contains("SELECT `name`, `email` FROM `temp_users`"));
		assert!(!sql.contains("VALUES"));
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_insert_from_subquery_with_where() {
		let builder = MySqlQueryBuilder::new();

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
		assert!(sql.contains("INSERT INTO `users`"));
		assert!(sql.contains("SELECT"));
		assert!(sql.contains("FROM `temp_users`"));
		assert!(sql.contains("WHERE"));
		assert_eq!(values.len(), 1); // true value from WHERE clause
	}

	#[test]
	fn test_update_basic() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::update();
		stmt.table("users")
			.value("name", "Alice")
			.value("email", "alice@example.com");

		let (sql, values) = builder.build_update(&stmt);
		assert_eq!(sql, "UPDATE `users` SET `name` = ?, `email` = ?");
		assert_eq!(values.len(), 2);
	}

	#[test]
	fn test_update_with_where() {
		let builder = MySqlQueryBuilder::new();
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
	#[should_panic(expected = "MySQL does not support RETURNING clause")]
	fn test_update_with_returning_panics() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::update();
		stmt.table("users")
			.value("active", false)
			.and_where(Expr::col("id").eq(1))
			.returning(["id", "updated_at"]);

		let _ = builder.build_update(&stmt);
	}

	#[test]
	#[should_panic(expected = "MySQL does not support RETURNING clause")]
	fn test_update_with_returning_expressions_panics() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::update();
		stmt.table("users")
			.value("active", false)
			.returning_exprs([Expr::col("id").expr_as("user_id")]);

		let _ = builder.build_update(&stmt);
	}

	#[test]
	fn test_delete_basic() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::delete();
		stmt.from_table("users")
			.and_where(Expr::col("active").eq(false));

		let (sql, values) = builder.build_delete(&stmt);
		assert!(sql.contains("DELETE FROM"));
		assert!(sql.contains("`users`"));
		assert!(sql.contains("WHERE"));
		assert_eq!(values.len(), 1); // false
	}

	#[test]
	fn test_delete_no_where() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::delete();
		stmt.from_table("users");

		let (sql, values) = builder.build_delete(&stmt);
		assert_eq!(sql, "DELETE FROM `users`");
		assert_eq!(values.len(), 0);
	}

	#[test]
	#[should_panic(expected = "MySQL does not support RETURNING clause")]
	fn test_delete_with_returning_panics() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::delete();
		stmt.from_table("users")
			.and_where(Expr::col("id").eq(1))
			.returning(["id", "name"]);

		let _ = builder.build_delete(&stmt);
	}

	#[test]
	#[should_panic(expected = "MySQL does not support RETURNING clause")]
	fn test_delete_with_returning_expressions_panics() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::delete();
		stmt.from_table("users")
			.returning_exprs([Expr::col("id").expr_as("user_id")]);

		let _ = builder.build_delete(&stmt);
	}

	// JOIN tests

	#[test]
	fn test_inner_join_simple() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("users.name")
			.column("orders.amount")
			.from("users")
			.inner_join(
				"orders",
				Expr::col(("users", "id")).eq(Expr::col(("orders", "user_id"))),
			);

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.contains("FROM `users`"));
		assert!(sql.contains("INNER JOIN `orders`"));
		assert!(sql.contains("ON `users`.`id` = `orders`.`user_id`"));
	}

	#[test]
	fn test_left_join() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("users.name")
			.column("profiles.bio")
			.from("users")
			.left_join(
				"profiles",
				Expr::col(("users", "id")).eq(Expr::col(("profiles", "user_id"))),
			);

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.contains("LEFT JOIN `profiles`"));
		assert!(sql.contains("ON `users`.`id` = `profiles`.`user_id`"));
	}

	#[test]
	fn test_right_join() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("users.name")
			.column("orders.amount")
			.from("users")
			.right_join(
				"orders",
				Expr::col(("users", "id")).eq(Expr::col(("orders", "user_id"))),
			);

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.contains("RIGHT JOIN `orders`"));
		assert!(sql.contains("ON `users`.`id` = `orders`.`user_id`"));
	}

	#[test]
	#[should_panic(expected = "MySQL does not support FULL OUTER JOIN")]
	fn test_full_outer_join_panics() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("users.name")
			.column("orders.amount")
			.from("users")
			.full_outer_join(
				"orders",
				Expr::col(("users", "id")).eq(Expr::col(("orders", "user_id"))),
			);

		let _ = builder.build_select(&stmt);
	}

	#[test]
	fn test_cross_join() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("users.name")
			.column("roles.title")
			.from("users")
			.cross_join("roles");

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.contains("CROSS JOIN `roles`"));
		assert!(!sql.contains("ON"));
	}

	#[test]
	fn test_multiple_joins() {
		let builder = MySqlQueryBuilder::new();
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
		assert!(sql.contains("INNER JOIN `orders`"));
		assert!(sql.contains("INNER JOIN `products`"));
		assert!(sql.contains("`users`.`id` = `orders`.`user_id`"));
		assert!(sql.contains("`orders`.`product_id` = `products`.`id`"));
	}

	#[test]
	fn test_join_with_complex_condition() {
		let builder = MySqlQueryBuilder::new();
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
		assert!(sql.contains("INNER JOIN `orders`"));
		assert!(sql.contains("ON"));
		assert!(sql.contains("`users`.`id` = `orders`.`user_id`"));
		assert!(sql.contains("AND"));
		assert!(sql.contains("`orders`.`status` = ?"));
		assert_eq!(values.len(), 1);
	}

	// GROUP BY / HAVING tests

	#[test]
	fn test_group_by_single_column() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("category")
			.from("products")
			.group_by("category");

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.contains("GROUP BY `category`"));
	}

	#[test]
	fn test_group_by_multiple_columns() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("category")
			.column("brand")
			.from("products")
			.group_by("category")
			.group_by("brand");

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.contains("GROUP BY `category`, `brand`"));
	}

	#[test]
	fn test_group_by_with_count() {
		use crate::expr::SimpleExpr;
		use crate::types::{ColumnRef, IntoIden};

		let builder = MySqlQueryBuilder::new();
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
		assert!(sql.contains("GROUP BY `category`"));
	}

	#[test]
	fn test_having_simple() {
		use crate::expr::SimpleExpr;
		use crate::types::{BinOper, IntoIden};

		let builder = MySqlQueryBuilder::new();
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
		assert!(sql.contains("GROUP BY `category`"));
		assert!(sql.contains("HAVING"));
		assert!(sql.contains("COUNT(*)"));
		assert!(sql.contains(">"));
		assert_eq!(values.len(), 1);
	}

	#[test]
	fn test_group_by_having_with_sum() {
		use crate::expr::SimpleExpr;
		use crate::types::{BinOper, ColumnRef, IntoIden};

		let builder = MySqlQueryBuilder::new();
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
		assert!(sql.contains("SUM(`amount`)"));
		assert!(sql.contains("GROUP BY `user_id`"));
		assert!(sql.contains("HAVING"));
		assert_eq!(values.len(), 1);
	}

	#[test]
	fn test_select_distinct() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("category").from("products").distinct();

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.starts_with("SELECT DISTINCT"));
		assert!(sql.contains("`category`"));
		assert!(sql.contains("FROM `products`"));
	}

	#[test]
	fn test_select_distinctrow() {
		use crate::query::SelectDistinct;

		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("id").column("name").from("users");
		stmt.distinct = Some(SelectDistinct::DistinctRow);

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.contains("SELECT DISTINCTROW"));
		assert!(sql.contains("`id`"));
		assert!(sql.contains("`name`"));
	}

	#[test]
	#[should_panic(expected = "MySQL does not support DISTINCT ON")]
	fn test_select_distinct_on_panics() {
		use crate::query::SelectDistinct;
		use crate::types::ColumnRef;

		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("name").from("products");
		stmt.distinct = Some(SelectDistinct::DistinctOn(vec![ColumnRef::column(
			"category",
		)]));

		let _ = builder.build_select(&stmt);
	}

	#[test]
	fn test_select_union() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt1 = Query::select();
		stmt1.column("id").from("users");

		let mut stmt2 = Query::select();
		stmt2.column("id").from("customers");

		stmt1.union(stmt2);

		let (sql, _values) = builder.build_select(&stmt1);
		assert!(sql.contains("SELECT `id` FROM `users`"));
		assert!(sql.contains("UNION SELECT `id` FROM `customers`"));
	}

	#[test]
	fn test_select_union_all() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt1 = Query::select();
		stmt1.column("name").from("products");

		let mut stmt2 = Query::select();
		stmt2.column("name").from("archived_products");

		stmt1.union_all(stmt2);

		let (sql, _values) = builder.build_select(&stmt1);
		assert!(sql.contains("SELECT `name` FROM `products`"));
		assert!(sql.contains("UNION ALL SELECT `name` FROM `archived_products`"));
	}

	#[test]
	#[should_panic(expected = "MySQL does not support INTERSECT")]
	fn test_select_intersect_panics() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt1 = Query::select();
		stmt1.column("email").from("subscribers");

		let mut stmt2 = Query::select();
		stmt2.column("email").from("customers");

		stmt1.intersect(stmt2);

		let _ = builder.build_select(&stmt1);
	}

	#[test]
	#[should_panic(expected = "MySQL does not support EXCEPT")]
	fn test_select_except_panics() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt1 = Query::select();
		stmt1.column("id").from("all_users");

		let mut stmt2 = Query::select();
		stmt2.column("id").from("banned_users");

		stmt1.except(stmt2);

		let _ = builder.build_select(&stmt1);
	}

	// --- Phase 5: Subquery Edge Case Tests ---

	#[test]
	fn test_not_in_subquery() {
		let builder = MySqlQueryBuilder::new();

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
		assert!(sql.contains("SELECT `user_id` FROM `blocked_users`"));
		assert!(sql.contains("`reason` = ?"));
		assert_eq!(values.len(), 1);
	}

	#[test]
	fn test_subquery_in_select_list() {
		let builder = MySqlQueryBuilder::new();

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
		assert!(sql.contains("`name`"));
		assert!(sql.contains("(SELECT `count` FROM `order_counts`"));
		assert!(sql.contains("`order_counts`.`user_id` = `users`.`id`"));
	}

	#[test]
	fn test_multiple_exists_conditions() {
		let builder = MySqlQueryBuilder::new();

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
		assert!(sql.contains("EXISTS (SELECT `id` FROM `orders`"));
		assert!(sql.contains("EXISTS (SELECT `id` FROM `reviews`"));
	}

	#[test]
	fn test_nested_subquery() {
		let builder = MySqlQueryBuilder::new();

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
		assert!(sql.contains("IN (SELECT `id` FROM `employees`"));
		assert!(sql.contains("IN (SELECT `department_id` FROM `top_departments`"));
		assert!(sql.contains("`revenue` > ?"));
		assert_eq!(values.len(), 1);
	}

	#[test]
	fn test_subquery_with_complex_where() {
		let builder = MySqlQueryBuilder::new();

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
		assert!(sql.contains("IN (SELECT `product_id` FROM `inventory`"));
		assert!(sql.contains("`quantity` > ?"));
		assert!(sql.contains("`warehouse` = ?"));
		assert!(sql.contains("`status` = ?"));
		assert!(sql.contains("`active` = ?"));
		assert_eq!(values.len(), 4); // 0, "main", "available", true
	}

	#[test]
	fn test_from_subquery_preserves_parameter_values() {
		let builder = MySqlQueryBuilder::new();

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
		assert!(sql.contains(") AS `active_admins`"));
		// Subquery params (true, "admin") + outer param ("A%") = 3 values
		assert_eq!(values.len(), 3);
	}

	// --- Phase 5: NULL Handling Tests ---

	#[test]
	fn test_where_is_null() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("name")
			.from("users")
			.and_where(Expr::col("deleted_at").is_null());

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("`deleted_at` IS"));
		assert!(sql.to_uppercase().contains("NULL"));
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_where_is_not_null() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("name")
			.from("users")
			.and_where(Expr::col("email").is_not_null());

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("`email` IS NOT"));
		assert!(sql.to_uppercase().contains("NULL"));
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_is_null_combined_with_other_conditions() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("name")
			.from("users")
			.and_where(Expr::col("active").eq(true))
			.and_where(Expr::col("deleted_at").is_null())
			.and_where(Expr::col("email").is_not_null());

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("`active` = ?"));
		assert!(sql.contains("`deleted_at` IS"));
		assert!(sql.contains("`email` IS NOT"));
		assert_eq!(values.len(), 1);
	}

	#[test]
	fn test_is_null_with_join() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column(("users", "name"))
			.from("users")
			.left_join(
				"profiles",
				Expr::col(("users", "id")).eq(Expr::col(("profiles", "user_id"))),
			)
			.and_where(Expr::col(("profiles", "id")).is_null());

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("LEFT JOIN `profiles`"));
		assert!(sql.contains("`profiles`.`id` IS"));
		assert_eq!(values.len(), 0);
	}

	// --- Phase 5: Complex WHERE Clause Tests ---
	#[test]
	fn test_where_or_condition() {
		use crate::expr::Condition;

		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("name").from("users").cond_where(
			Condition::any()
				.add(Expr::col("status").eq("active"))
				.add(Expr::col("status").eq("pending")),
		);

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("`status` = ?"));
		assert!(sql.contains(" OR "));
		assert_eq!(values.len(), 2);
	}

	#[test]
	fn test_where_between() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("name")
			.from("products")
			.and_where(Expr::col("price").between(100, 500));

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("`price` BETWEEN ?"));
		assert!(sql.contains("AND ?"));
		assert_eq!(values.len(), 2);
	}

	#[test]
	fn test_where_not_between() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("name")
			.from("products")
			.and_where(Expr::col("price").not_between(0, 10));

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("`price` NOT BETWEEN ?"));
		assert!(sql.contains("AND ?"));
		assert_eq!(values.len(), 2);
	}

	#[test]
	fn test_where_like() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("name")
			.from("users")
			.and_where(Expr::col("email").like("%@gmail.com"));

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("`email` LIKE ?"));
		assert_eq!(values.len(), 1);
	}

	#[rstest]
	fn test_where_contains_uses_mysql_escape_literal() {
		// Arrange
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("name")
			.from("users")
			.and_where(Expr::col("name").contains(r"50%_off\sale"));

		// Act
		let (sql, values) = builder.build_select(&stmt);

		// Assert
		assert_eq!(
			sql,
			"SELECT `name` FROM `users` WHERE `name` LIKE ? ESCAPE 0x5C"
		);
		assert_eq!(
			values.into_inner(),
			vec![Value::from("%50\\%\\_off\\\\sale%")]
		);
	}

	#[rstest]
	fn test_custom_expression_template_is_preserved() {
		// Arrange
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.expr(Expr::cust_with_values("CONCAT(?, '\\')", ["value"]));

		// Act
		let (sql, values) = builder.build_select(&stmt);

		// Assert
		assert_eq!(sql, "SELECT CONCAT(?, '\\')");
		assert_eq!(values.into_inner(), vec![Value::from("value")]);
	}

	#[test]
	fn test_where_in_values() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("name")
			.from("users")
			.and_where(Expr::col("role").is_in(vec!["admin", "moderator", "editor"]));

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("`role` IN"));
		assert_eq!(values.len(), 3);
	}

	#[test]
	fn test_insert_with_null_value() {
		use crate::value::Value;

		let builder = MySqlQueryBuilder::new();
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
		assert!(sql.contains("INSERT INTO `users`"));
		assert!(sql.contains("`name`"));
		assert!(sql.contains("`email`"));
		assert!(sql.contains("`phone`"));
		// NULL values are inlined directly, not parameterized
		assert!(sql.contains("NULL"));
		assert_eq!(values.len(), 2);
	}

	#[test]
	fn test_select_with_single_cte() {
		// Note: CTE (WITH clause) is supported in MySQL 8.0+
		let builder = MySqlQueryBuilder::new();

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
		assert!(sql.contains("`eng_employees`"));
		assert!(sql.contains("AS"));
		assert!(sql.contains("SELECT `id`, `name` FROM `employees`"));
		assert!(sql.contains("SELECT `name` FROM `eng_employees`"));
	}

	#[test]
	fn test_select_with_multiple_ctes() {
		// Note: CTE (WITH clause) is supported in MySQL 8.0+
		let builder = MySqlQueryBuilder::new();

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
		assert!(sql.contains("`eng_emp`"));
		assert!(sql.contains("`sales_emp`"));
		assert!(sql.contains("AS"));
		// Both CTEs should be present
		assert!(sql.contains("`eng_emp` AS"));
		assert!(sql.contains("`sales_emp` AS"));
	}

	#[test]
	fn test_select_with_recursive_cte() {
		// Note: Recursive CTE is supported in MySQL 8.0+
		let builder = MySqlQueryBuilder::new();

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
		assert!(sql.contains("`employee_hierarchy`"));
		assert!(sql.contains("AS"));
		assert!(sql.contains("SELECT `id`, `name`, `manager_id` FROM `employees`"));
		assert!(sql.contains("SELECT `name` FROM `employee_hierarchy`"));
	}

	// Window function tests

	#[test]
	fn test_window_row_number_with_partition_and_order() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = MySqlQueryBuilder::new();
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
			r#"SELECT ROW_NUMBER() OVER ( PARTITION BY `department` ORDER BY `salary` DESC ), `name` FROM `employees`"#
		);
	}

	#[test]
	fn test_window_rank_basic() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = MySqlQueryBuilder::new();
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
			r#"SELECT RANK() OVER ( ORDER BY `score` DESC ), `name` FROM `students`"#
		);
	}

	#[test]
	fn test_window_dense_rank_with_partition() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = MySqlQueryBuilder::new();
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
			r#"SELECT DENSE_RANK() OVER ( PARTITION BY `league` ORDER BY `points` DESC ), `player` FROM `scores`"#
		);
	}

	#[test]
	fn test_window_ntile_four_buckets() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = MySqlQueryBuilder::new();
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
			r#"SELECT NTILE(?) OVER ( ORDER BY `salary` ASC ), `name` FROM `employees`"#
		);
	}

	#[test]
	fn test_window_lead_basic() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = MySqlQueryBuilder::new();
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
			r#"SELECT LEAD(`price`) OVER ( ORDER BY `date` ASC ), `date` FROM `stocks`"#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_window_lag_with_offset_and_default() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = MySqlQueryBuilder::new();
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
				Some(2),
				Some(0.0.into()),
			)
			.over(window),
		)
		.column("month")
		.from("sales");

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("LAG"));
		assert!(sql.contains("OVER"));
		assert!(sql.contains("PARTITION BY `product`"));
		assert!(sql.contains("ORDER BY `month` ASC"));
		assert_eq!(values.len(), 2);
	}

	#[test]
	fn test_window_first_value() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = MySqlQueryBuilder::new();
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
			r#"SELECT FIRST_VALUE(`name`) OVER ( PARTITION BY `category` ORDER BY `price` ASC ), `name` FROM `products`"#
		);
	}

	#[test]
	fn test_window_last_value() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = MySqlQueryBuilder::new();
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
			r#"SELECT LAST_VALUE(`name`) OVER ( PARTITION BY `category` ORDER BY `price` DESC ), `name` FROM `products`"#
		);
	}

	#[test]
	fn test_window_nth_value() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = MySqlQueryBuilder::new();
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
		assert!(sql.contains("PARTITION BY `department`"));
		assert!(sql.contains("ORDER BY `salary` DESC"));
		assert_eq!(values.len(), 1);
	}

	#[test]
	fn test_window_row_number_order_only() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = MySqlQueryBuilder::new();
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
			"SELECT ROW_NUMBER() OVER ( ORDER BY `id` ASC ) FROM `users`"
		);
	}

	#[test]
	fn test_window_rank_order_only() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = MySqlQueryBuilder::new();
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
			"SELECT RANK() OVER ( ORDER BY `score` DESC ), `name` FROM `students`"
		);
	}

	#[test]
	fn test_window_rank_with_partition() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = MySqlQueryBuilder::new();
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
			"SELECT RANK() OVER ( PARTITION BY `class` ORDER BY `score` DESC ), `name` FROM `students`"
		);
	}

	#[test]
	fn test_window_dense_rank_basic() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = MySqlQueryBuilder::new();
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
			"SELECT DENSE_RANK() OVER ( ORDER BY `points` DESC ), `player` FROM `scores`"
		);
	}

	#[test]
	fn test_window_ntile_custom_buckets() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = MySqlQueryBuilder::new();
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
			"SELECT NTILE(?) OVER ( PARTITION BY `department` ORDER BY `salary` DESC ), `name` FROM `employees`"
		);
	}

	#[test]
	fn test_window_lead_with_offset_and_default() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = MySqlQueryBuilder::new();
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
		assert!(sql.contains("PARTITION BY `ticker`"));
		assert!(sql.contains("ORDER BY `date` ASC"));
		assert_eq!(values.len(), 2);
	}

	#[test]
	fn test_window_lag_basic() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = MySqlQueryBuilder::new();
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
			"SELECT LAG(`revenue`) OVER ( ORDER BY `month` ASC ), `month` FROM `sales`"
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_window_lag_with_different_offset() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = MySqlQueryBuilder::new();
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
		assert!(sql.contains("PARTITION BY `product`"));
		assert!(sql.contains("ORDER BY `month` ASC"));
		assert_eq!(values.len(), 2);
	}

	#[test]
	fn test_window_first_value_with_partition() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = MySqlQueryBuilder::new();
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
			"SELECT FIRST_VALUE(`name`) OVER ( PARTITION BY `category` ORDER BY `price` ASC ), `name` FROM `products`"
		);
	}

	#[test]
	fn test_window_last_value_with_partition() {
		use crate::types::{Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = MySqlQueryBuilder::new();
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
			"SELECT LAST_VALUE(`name`) OVER ( PARTITION BY `category` ORDER BY `price` DESC ), `name` FROM `products`"
		);
	}

	// --- Phase 5: JOIN Enhancement Tests ---

	#[test]
	fn test_join_three_tables() {
		let builder = MySqlQueryBuilder::new();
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
			"SELECT `users`.`name`, `orders`.`order_date`, `products`.`product_name` FROM `users` INNER JOIN `orders` ON `users`.`id` = `orders`.`user_id` INNER JOIN `products` ON `orders`.`product_id` = `products`.`id`"
		);
	}

	#[test]
	fn test_self_join() {
		use crate::types::TableRef;

		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column(("e1", "name"))
			.column(("e2", "name"))
			.from(TableRef::table_alias("employees", "e1"))
			.inner_join(
				TableRef::table_alias("employees", "e2"),
				Expr::col(("e1", "manager_id")).eq(Expr::col(("e2", "id"))),
			);

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.contains("FROM `employees` AS `e1`"));
		assert!(sql.contains("INNER JOIN `employees` AS `e2`"));
		assert!(sql.contains("ON `e1`.`manager_id` = `e2`.`id`"));
	}

	#[test]
	fn test_join_complex_conditions() {
		let builder = MySqlQueryBuilder::new();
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
		assert!(sql.contains("LEFT JOIN `customers`"));
		assert!(sql.contains("`orders`.`customer_id` = `customers`.`id`"));
		assert!(sql.contains("AND `customers`.`active` = ?"));
		assert!(sql.contains("AND `orders`.`created_at` > `customers`.`registered_at`"));
		assert_eq!(values.len(), 1);
	}

	#[test]
	fn test_join_with_subquery_in_condition() {
		let builder = MySqlQueryBuilder::new();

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
		assert!(sql.contains("INNER JOIN `profiles`"));
		assert!(sql.contains("`users`.`id` = `profiles`.`user_id`"));
		assert!(sql.contains("IN"));
		assert!(sql.contains("SELECT `max_id` FROM `user_stats`"));
	}

	#[test]
	fn test_multiple_left_joins() {
		let builder = MySqlQueryBuilder::new();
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
		assert!(sql.contains("LEFT JOIN `profiles`"));
		assert!(sql.contains("LEFT JOIN `addresses`"));
		assert!(sql.contains("LEFT JOIN `phone_numbers`"));
	}

	#[test]
	fn test_mixed_join_types() {
		let builder = MySqlQueryBuilder::new();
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
		assert!(sql.contains("INNER JOIN `orders`"));
		assert!(sql.contains("LEFT JOIN `reviews`"));
		assert!(sql.contains("RIGHT JOIN `refunds`"));
	}

	#[test]
	fn test_join_with_group_by() {
		use crate::expr::SimpleExpr;
		use crate::types::{BinOper, ColumnRef, IntoIden};

		let builder = MySqlQueryBuilder::new();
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
		assert!(sql.contains("INNER JOIN `orders`"));
		assert!(sql.contains("GROUP BY `users`.`name`"));
		assert!(sql.contains("HAVING"));
		assert!(sql.contains("COUNT(*) > ?"));
		assert_eq!(values.len(), 1);
	}

	#[test]
	fn test_join_with_window_function() {
		use crate::types::{IntoIden, Order, OrderExpr, OrderExprKind, WindowStatement};

		let builder = MySqlQueryBuilder::new();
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
		assert!(sql.contains("INNER JOIN `departments`"));
		assert!(sql.contains("ROW_NUMBER() OVER"));
		assert!(sql.contains("PARTITION BY `departments`.`name`"));
	}

	#[test]
	fn test_four_table_join() {
		let builder = MySqlQueryBuilder::new();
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
		assert!(sql.contains("FROM `users`"));
		assert!(sql.contains("INNER JOIN `orders`"));
		assert!(sql.contains("INNER JOIN `products`"));
		assert!(sql.contains("INNER JOIN `categories`"));
	}

	#[test]
	fn test_join_with_cte() {
		use crate::types::TableRef;

		let builder = MySqlQueryBuilder::new();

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
		assert!(sql.contains("WITH `high_value_customers` AS"));
		assert!(sql.contains("INNER JOIN `high_value_customers` AS `hvc`"));
		assert_eq!(values.len(), 1);
	}

	#[test]
	fn test_cte_with_where_and_params() {
		let builder = MySqlQueryBuilder::new();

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
		assert!(sql.contains("`large_orders` AS"));
		assert!(sql.contains("`status` = ?"));
		assert!(sql.contains("`amount` > ?"));
		assert_eq!(values.len(), 2);
	}

	#[test]
	fn test_cte_used_in_join() {
		use crate::types::TableRef;

		let builder = MySqlQueryBuilder::new();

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
		assert!(sql.contains("`user_orders` AS"));
		assert!(sql.contains("INNER JOIN `user_orders` AS `uo`"));
		assert!(sql.contains("`users`.`id` = `uo`.`user_id`"));
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_cte_with_aggregation() {
		use crate::expr::SimpleExpr;
		use crate::types::{ColumnRef, IntoIden};

		let builder = MySqlQueryBuilder::new();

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
		assert!(sql.contains("`category_stats` AS"));
		assert!(sql.contains("COUNT(*)"));
		assert!(sql.contains("SUM(`price`)"));
		assert!(sql.contains("GROUP BY `category`"));
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_cte_with_subquery() {
		let builder = MySqlQueryBuilder::new();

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
		assert!(sql.contains("`vip_orders` AS"));
		assert!(sql.contains("IN"));
		assert!(sql.contains("SELECT `user_id` FROM `vip_users`"));
		assert!(sql.contains("`status` = ?"));
		assert_eq!(values.len(), 1);
	}

	#[test]
	fn test_multiple_recursive_and_regular_ctes() {
		let builder = MySqlQueryBuilder::new();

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
		assert!(sql.contains("`active_depts` AS"));
		assert!(sql.contains("`category_tree` AS"));
		assert!(sql.contains("`active` = ?"));
		assert!(sql.contains("FROM `category_tree`"));
		assert_eq!(values.len(), 1);
	}

	// CASE expression tests

	#[test]
	fn test_case_simple_when_else() {
		let builder = MySqlQueryBuilder::new();

		let case_expr = Expr::case()
			.when(Expr::col("status").eq("active"), "Active")
			.else_result("Inactive");

		let mut stmt = Query::select();
		stmt.expr_as(case_expr, "status_label").from("users");

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("CASE"));
		assert!(sql.contains("WHEN"));
		assert!(sql.contains("`status` = ?"));
		assert!(sql.contains("THEN"));
		assert!(sql.contains("ELSE"));
		assert!(sql.contains("END"));
		assert!(sql.contains("AS `status_label`"));
		assert_eq!(values.len(), 3);
	}

	#[test]
	fn test_case_multiple_when_clauses() {
		let builder = MySqlQueryBuilder::new();

		let case_expr = Expr::case()
			.when(Expr::col("score").gte(90), "A")
			.when(Expr::col("score").gte(80), "B")
			.when(Expr::col("score").gte(70), "C")
			.else_result("F");

		let mut stmt = Query::select();
		stmt.expr_as(case_expr, "grade").from("students");

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("CASE"));
		let when_count = sql.matches("WHEN").count();
		assert_eq!(when_count, 3);
		let then_count = sql.matches("THEN").count();
		assert_eq!(then_count, 3);
		assert!(sql.contains("ELSE"));
		assert!(sql.contains("END"));
		assert_eq!(values.len(), 7);
	}

	#[test]
	fn test_case_without_else() {
		let builder = MySqlQueryBuilder::new();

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
		let builder = MySqlQueryBuilder::new();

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
		let builder = MySqlQueryBuilder::new();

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
	fn test_order_by_desc_multiple() {
		let builder = MySqlQueryBuilder::new();

		let mut stmt = Query::select();
		stmt.column("name")
			.column("created_at")
			.from("posts")
			.order_by("created_at", crate::types::Order::Desc)
			.order_by("name", crate::types::Order::Asc);

		let (sql, _values) = builder.build_select(&stmt);
		assert!(sql.contains("ORDER BY"));
		assert!(sql.contains("`created_at` DESC"));
		assert!(sql.contains("`name` ASC"));
	}

	#[test]
	fn test_limit_zero() {
		let builder = MySqlQueryBuilder::new();

		let mut stmt = Query::select();
		stmt.column("id").from("items").limit(0);

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("LIMIT"));
		assert_eq!(values.len(), 1);
	}

	#[test]
	fn test_combined_where_order_limit_offset() {
		let builder = MySqlQueryBuilder::new();

		let mut stmt = Query::select();
		stmt.column("id")
			.column("name")
			.from("users")
			.and_where(Expr::col("active").eq(true))
			.order_by("name", crate::types::Order::Asc)
			.limit(10)
			.offset(20);

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("WHERE"));
		assert!(sql.contains("`active` = ?"));
		assert!(sql.contains("ORDER BY"));
		assert!(sql.contains("`name` ASC"));
		assert!(sql.contains("LIMIT"));
		assert!(sql.contains("OFFSET"));
		assert_eq!(values.len(), 3);
	}

	// Arithmetic / string operation tests

	#[test]
	fn test_arithmetic_in_where() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("name").from("products");
		stmt.and_where(Expr::col("price").sub(Expr::col("discount")).gt(50i32));

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("`price` - `discount`"));
		assert!(sql.contains("> ?"));
		assert_eq!(values.len(), 1);
	}

	#[test]
	fn test_like_not_like() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("name").from("users");
		stmt.and_where(Expr::col("name").like("John%"));
		stmt.and_where(Expr::col("email").not_like("%spam%"));

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("`name` LIKE ?"));
		assert!(sql.contains("`email` NOT LIKE ?"));
		assert_eq!(values.len(), 2);
	}

	#[test]
	fn test_between_values() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("name").from("products");
		stmt.and_where(Expr::col("price").between(10i32, 100i32));

		let (sql, values) = builder.build_select(&stmt);
		assert!(sql.contains("`price` BETWEEN ? AND ?"));
		assert_eq!(values.len(), 2);
	}

	// DDL Tests

	#[test]
	fn test_drop_table_basic() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::drop_table();
		stmt.table("users");

		let (sql, values) = builder.build_drop_table(&stmt);
		assert_eq!(sql, "DROP TABLE `users`");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_drop_table_if_exists() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::drop_table();
		stmt.table("users").if_exists();

		let (sql, values) = builder.build_drop_table(&stmt);
		assert_eq!(sql, "DROP TABLE IF EXISTS `users`");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_drop_table_multiple() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::drop_table();
		stmt.table("users").table("posts");

		let (sql, values) = builder.build_drop_table(&stmt);
		assert_eq!(sql, "DROP TABLE `users`, `posts`");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_drop_index_basic() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::drop_index();
		stmt.name("idx_email").table("users");

		let (sql, values) = builder.build_drop_index(&stmt);
		assert_eq!(sql, "DROP INDEX `idx_email` ON `users`");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_drop_index_if_exists_not_supported() {
		// Note: MySQL supports IF EXISTS for DROP INDEX, but showing it works
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::drop_index();
		stmt.name("idx_email").table("users").if_exists();

		let (sql, values) = builder.build_drop_index(&stmt);
		// Note: Our implementation doesn't add IF EXISTS for MySQL (not standard)
		assert_eq!(sql, "DROP INDEX `idx_email` ON `users`");
		assert_eq!(values.len(), 0);
	}

	// CREATE TABLE tests

	#[test]
	fn test_create_table_basic() {
		use crate::types::{ColumnDef, ColumnType};

		let builder = MySqlQueryBuilder::new();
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
		assert!(sql.contains("CREATE TABLE `users`"));
		assert!(sql.contains("`id` INT"));
		assert!(sql.contains("`name` VARCHAR(255)"));
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_table_with_auto_increment() {
		use crate::types::{ColumnDef, ColumnType};

		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::create_table();
		stmt.table("users");
		stmt.columns.push(ColumnDef {
			name: "id".into_iden(),
			column_type: Some(ColumnType::Integer),
			not_null: None,
			unique: false,
			primary_key: true,
			auto_increment: true,
			default: None,
			check: None,
			generated: None,
			identity: None,
			comment: None,
		});

		let (sql, values) = builder.build_create_table(&stmt);
		assert!(sql.contains("`id` INT AUTO_INCREMENT PRIMARY KEY"));
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_table_with_stored_generated_column() {
		use crate::types::{ColumnDef, SchemaExpr};

		let builder = MySqlQueryBuilder::new();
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
			"`full_name` VARCHAR(201) GENERATED ALWAYS AS (CONCAT(`first_name`, ' ', `last_name`)) STORED"
		));
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_table_with_mysql_cast_targets_in_generated_column() {
		use crate::types::{ColumnDef, ColumnType, SchemaExpr};

		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::create_table();
		stmt.table("users");
		stmt.col(
			ColumnDef::new("age_text")
				.string_len(64)
				.generated_stored(SchemaExpr::col("age").cast(ColumnType::String(Some(64)))),
		);
		stmt.col(
			ColumnDef::new("age_int")
				.integer()
				.generated_stored(SchemaExpr::col("age").cast(ColumnType::Integer)),
		);

		let (sql, values) = builder.build_create_table(&stmt);

		assert!(sql.contains(
			"`age_text` VARCHAR(64) GENERATED ALWAYS AS (CAST(`age` AS CHAR(64))) STORED"
		));
		assert!(sql.contains("`age_int` INT GENERATED ALWAYS AS (CAST(`age` AS SIGNED)) STORED"));
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_table_with_empty_concat_generated_column() {
		use crate::types::{ColumnDef, SchemaExpr};

		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::create_table();
		stmt.table("users");
		stmt.col(
			ColumnDef::new("empty_name")
				.string_len(1)
				.generated_stored(SchemaExpr::concat([])),
		);

		let (sql, values) = builder.build_create_table(&stmt);
		assert!(sql.contains("`empty_name` VARCHAR(1) GENERATED ALWAYS AS ('') STORED"));
		assert!(!sql.contains("CONCAT()"));
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_table_with_foreign_key() {
		use crate::types::{
			ColumnDef, ColumnType, ForeignKeyAction, IntoTableRef, TableConstraint,
		};

		let builder = MySqlQueryBuilder::new();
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
		assert!(sql.contains("CONSTRAINT `fk_user` FOREIGN KEY (`user_id`)"));
		assert!(sql.contains("REFERENCES `users` (`id`)"));
		assert!(sql.contains("ON DELETE CASCADE"));
		assert!(sql.contains("ON UPDATE RESTRICT"));
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_index_basic() {
		use crate::query::IndexColumn;

		let builder = MySqlQueryBuilder::new();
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
		assert_eq!(sql, "CREATE INDEX `idx_users_email` ON `users` (`email`)");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_index_unique() {
		use crate::query::IndexColumn;

		let builder = MySqlQueryBuilder::new();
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
			"CREATE UNIQUE INDEX `idx_users_username` ON `users` (`username`)"
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_index_if_not_exists() {
		use crate::query::IndexColumn;

		let builder = MySqlQueryBuilder::new();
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
		// MySQL does NOT support IF NOT EXISTS for CREATE INDEX, so it's omitted
		assert_eq!(sql, "CREATE INDEX `idx_users_email` ON `users` (`email`)");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_index_with_order() {
		use crate::query::IndexColumn;
		use crate::types::Order;

		let builder = MySqlQueryBuilder::new();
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
			"CREATE INDEX `idx_users_created` ON `users` (`created_at` DESC)"
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_index_multiple_columns() {
		use crate::query::IndexColumn;
		use crate::types::Order;

		let builder = MySqlQueryBuilder::new();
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
			"CREATE INDEX `idx_users_name` ON `users` (`last_name` ASC, `first_name` ASC)"
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_index_with_using_btree() {
		use crate::query::{IndexColumn, IndexMethod};

		let builder = MySqlQueryBuilder::new();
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
			"CREATE INDEX `idx_users_id` ON `users` (`id`) USING BTREE"
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_index_with_using_fulltext() {
		use crate::query::{IndexColumn, IndexMethod};

		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::create_index();
		stmt.name("idx_posts_content");
		stmt.table("posts");
		stmt.using = Some(IndexMethod::FullText);
		stmt.columns.push(IndexColumn {
			name: "content".into_iden(),
			expression: None,
			order: None,
			operator_class: None,
			prefix_length: None,
		});

		let (sql, values) = builder.build_create_index(&stmt);
		assert_eq!(
			sql,
			"CREATE INDEX `idx_posts_content` ON `posts` (`content`) USING FULLTEXT"
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_table_add_column() {
		use crate::query::AlterTableOperation;
		use crate::types::{ColumnDef, ColumnType};

		let builder = MySqlQueryBuilder::new();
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
		assert_eq!(sql, "ALTER TABLE `users` ADD COLUMN `age` INT");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_table_add_stored_generated_column() {
		use crate::types::{ColumnDef, SchemaExpr};

		let builder = MySqlQueryBuilder::new();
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
			"ALTER TABLE `users` ADD COLUMN `full_name` VARCHAR(201) GENERATED ALWAYS AS (CONCAT(`first_name`, ' ', `last_name`)) STORED"
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_table_drop_column() {
		use crate::query::AlterTableOperation;

		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::alter_table();
		stmt.table("users");
		stmt.operations.push(AlterTableOperation::DropColumn {
			name: "age".into_iden(),
			if_exists: false,
		});

		let (sql, values) = builder.build_alter_table(&stmt);
		assert_eq!(sql, "ALTER TABLE `users` DROP COLUMN `age`");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_table_rename_column() {
		use crate::query::AlterTableOperation;

		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::alter_table();
		stmt.table("users");
		stmt.operations.push(AlterTableOperation::RenameColumn {
			old: "email".into_iden(),
			new: "email_address".into_iden(),
		});

		let (sql, values) = builder.build_alter_table(&stmt);
		assert_eq!(
			sql,
			"ALTER TABLE `users` RENAME COLUMN `email` TO `email_address`"
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_table_modify_column_type() {
		use crate::query::AlterTableOperation;
		use crate::types::{ColumnDef, ColumnType};

		let builder = MySqlQueryBuilder::new();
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
		assert_eq!(sql, "ALTER TABLE `users` MODIFY COLUMN `age` BIGINT");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_table_add_constraint() {
		use crate::query::AlterTableOperation;
		use crate::types::TableConstraint;

		let builder = MySqlQueryBuilder::new();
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
			"ALTER TABLE `users` ADD CONSTRAINT `unique_email` UNIQUE (`email`)"
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_table_drop_constraint() {
		use crate::query::AlterTableOperation;

		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::alter_table();
		stmt.table("users");
		stmt.operations.push(AlterTableOperation::DropConstraint {
			name: "unique_email".into_iden(),
			if_exists: false,
		});

		let (sql, values) = builder.build_alter_table(&stmt);
		assert_eq!(sql, "ALTER TABLE `users` DROP CONSTRAINT `unique_email`");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_table_rename_table() {
		use crate::query::AlterTableOperation;

		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::alter_table();
		stmt.table("users");
		stmt.operations
			.push(AlterTableOperation::RenameTable("accounts".into_iden()));

		let (sql, values) = builder.build_alter_table(&stmt);
		assert_eq!(sql, "ALTER TABLE `users` RENAME TO `accounts`");
		assert_eq!(values.len(), 0);
	}

	// VIEW tests

	#[test]
	fn test_create_view_basic() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::create_view();
		stmt.name("user_view".into_iden());
		let mut select = Query::select();
		select.column("id").column("name").from("users");
		stmt.as_select(select);

		let (sql, _values) = builder.build_create_view(&stmt);
		assert!(sql.contains("CREATE VIEW"));
		assert!(sql.contains("`user_view`"));
		assert!(sql.contains("AS"));
		assert!(sql.contains("SELECT `id`, `name` FROM `users`"));
	}

	#[test]
	fn test_create_view_or_replace() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::create_view();
		stmt.name("user_view".into_iden()).or_replace();
		let mut select = Query::select();
		select.column("id").from("users");
		stmt.as_select(select);

		let (sql, _values) = builder.build_create_view(&stmt);
		assert!(sql.contains("CREATE OR REPLACE VIEW"));
		assert!(sql.contains("`user_view`"));
	}

	#[test]
	fn test_create_view_if_not_exists() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::create_view();
		stmt.name("user_view".into_iden()).if_not_exists();
		let mut select = Query::select();
		select.column("id").from("users");
		stmt.as_select(select);

		let (sql, _values) = builder.build_create_view(&stmt);
		assert!(sql.contains("CREATE VIEW IF NOT EXISTS"));
		assert!(sql.contains("`user_view`"));
	}

	#[test]
	#[should_panic(expected = "MySQL does not support MATERIALIZED views")]
	fn test_create_view_materialized_panics() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::create_view();
		stmt.name("user_view".into_iden()).materialized(true);
		let mut select = Query::select();
		select.column("id").from("users");
		stmt.as_select(select);

		let _ = builder.build_create_view(&stmt);
	}

	#[test]
	fn test_create_view_with_columns() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::create_view();
		stmt.name("user_view".into_iden())
			.columns(vec!["user_id".into_iden(), "user_name".into_iden()]);
		let mut select = Query::select();
		select.column("id").column("name").from("users");
		stmt.as_select(select);

		let (sql, _values) = builder.build_create_view(&stmt);
		assert!(sql.contains("`user_view` (`user_id`, `user_name`)"));
	}

	#[test]
	fn test_drop_view_basic() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::drop_view();
		stmt.names(vec!["user_view".into_iden()]);

		let (sql, values) = builder.build_drop_view(&stmt);
		assert_eq!(sql, "DROP VIEW `user_view`");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_drop_view_if_exists() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::drop_view();
		stmt.names(vec!["user_view".into_iden()]).if_exists();

		let (sql, values) = builder.build_drop_view(&stmt);
		assert_eq!(sql, "DROP VIEW IF EXISTS `user_view`");
		assert_eq!(values.len(), 0);
	}

	#[test]
	#[should_panic(expected = "MySQL does not support CASCADE/RESTRICT for DROP VIEW")]
	fn test_drop_view_cascade_panics() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::drop_view();
		stmt.names(vec!["user_view".into_iden()]).cascade();

		let _ = builder.build_drop_view(&stmt);
	}

	#[test]
	#[should_panic(expected = "MySQL does not support MATERIALIZED views")]
	fn test_drop_view_materialized_panics() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::drop_view();
		stmt.names(vec!["user_view".into_iden()]).materialized(true);

		let _ = builder.build_drop_view(&stmt);
	}

	#[test]
	fn test_drop_view_multiple() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::drop_view();
		stmt.names(vec![
			"view1".into_iden(),
			"view2".into_iden(),
			"view3".into_iden(),
		]);

		let (sql, values) = builder.build_drop_view(&stmt);
		assert_eq!(sql, "DROP VIEW `view1`, `view2`, `view3`");
		assert_eq!(values.len(), 0);
	}

	// TRUNCATE TABLE tests

	#[test]
	fn test_truncate_table_basic() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::truncate_table();
		stmt.table("users");

		let (sql, values) = builder.build_truncate_table(&stmt);
		assert_eq!(sql, "TRUNCATE TABLE `users`");
		assert_eq!(values.len(), 0);
	}

	#[test]
	#[should_panic(
		expected = "MySQL does not support truncating multiple tables in a single TRUNCATE statement"
	)]
	fn test_truncate_table_multiple_panics() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::truncate_table();
		stmt.table("users").table("posts");

		let _ = builder.build_truncate_table(&stmt);
	}

	#[test]
	#[should_panic(expected = "MySQL does not support RESTART IDENTITY for TRUNCATE TABLE")]
	fn test_truncate_table_restart_identity_panics() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::truncate_table();
		stmt.table("users").restart_identity();

		let _ = builder.build_truncate_table(&stmt);
	}

	#[test]
	#[should_panic(expected = "MySQL does not support CASCADE for TRUNCATE TABLE")]
	fn test_truncate_table_cascade_panics() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::truncate_table();
		stmt.table("users").cascade();

		let _ = builder.build_truncate_table(&stmt);
	}

	#[test]
	fn test_create_trigger_basic() {
		use crate::types::{TriggerBody, TriggerEvent, TriggerScope, TriggerTiming};

		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::create_trigger();
		stmt.name("update_timestamp")
			.timing(TriggerTiming::Before)
			.event(TriggerEvent::Update { columns: None })
			.on_table("users")
			.for_each(TriggerScope::Row)
			.body(TriggerBody::single("SET NEW.updated_at = NOW()"));

		let (sql, values) = builder.build_create_trigger(&stmt);
		assert_eq!(
			sql,
			r#"CREATE TRIGGER `update_timestamp` BEFORE UPDATE ON `users` FOR EACH ROW BEGIN SET NEW.updated_at = NOW(); END"#
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	#[should_panic(expected = "MySQL does not support multiple events in a single trigger")]
	fn test_create_trigger_multiple_events_panics() {
		use crate::types::{TriggerEvent, TriggerScope, TriggerTiming};

		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::create_trigger();
		stmt.name("audit")
			.timing(TriggerTiming::After)
			.event(TriggerEvent::Insert)
			.event(TriggerEvent::Update { columns: None })
			.on_table("users")
			.for_each(TriggerScope::Row)
			.execute_function("audit_log");

		let _ = builder.build_create_trigger(&stmt);
	}

	#[test]
	#[should_panic(expected = "MySQL does not support INSTEAD OF triggers")]
	fn test_create_trigger_instead_of_panics() {
		use crate::types::{TriggerBody, TriggerEvent, TriggerScope, TriggerTiming};

		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::create_trigger();
		stmt.name("view_insert")
			.timing(TriggerTiming::InsteadOf)
			.event(TriggerEvent::Insert)
			.on_table("view_name")
			.for_each(TriggerScope::Row)
			.body(TriggerBody::single(
				"INSERT INTO base_table VALUES (NEW.id)",
			));

		let _ = builder.build_create_trigger(&stmt);
	}

	#[test]
	#[should_panic(expected = "MySQL only supports FOR EACH ROW triggers")]
	fn test_create_trigger_for_statement_panics() {
		use crate::types::{TriggerBody, TriggerEvent, TriggerScope, TriggerTiming};

		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::create_trigger();
		stmt.name("audit")
			.timing(TriggerTiming::After)
			.event(TriggerEvent::Insert)
			.on_table("users")
			.for_each(TriggerScope::Statement)
			.body(TriggerBody::single("INSERT INTO audit_log VALUES (NOW())"));

		let _ = builder.build_create_trigger(&stmt);
	}

	#[test]
	fn test_drop_trigger_basic() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::drop_trigger();
		stmt.name("update_timestamp").on_table("users");

		let (sql, values) = builder.build_drop_trigger(&stmt);
		assert_eq!(sql, r#"DROP TRIGGER `users`.`update_timestamp`"#);
		assert_eq!(values.len(), 0);
	}

	#[test]
	#[should_panic(expected = "MySQL requires table name (ON table) for DROP TRIGGER")]
	fn test_drop_trigger_no_table_panics() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::drop_trigger();
		stmt.name("update_timestamp");

		let _ = builder.build_drop_trigger(&stmt);
	}

	#[test]
	#[should_panic(expected = "MySQL does not support CASCADE/RESTRICT for DROP TRIGGER")]
	fn test_drop_trigger_cascade_panics() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::drop_trigger();
		stmt.name("update_timestamp").on_table("users").cascade();

		let _ = builder.build_drop_trigger(&stmt);
	}

	// CREATE FUNCTION tests
	#[test]
	fn test_create_function_basic() {
		use crate::types::function::FunctionLanguage;

		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::create_function();
		stmt.name("my_func")
			.returns("INT")
			.language(FunctionLanguage::Sql)
			.body("RETURN 1;");

		let (sql, values) = builder.build_create_function(&stmt);
		assert_eq!(
			sql,
			"CREATE FUNCTION `my_func`() RETURNS INT BEGIN RETURN 1; END"
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_function_with_parameters() {
		use crate::types::function::FunctionLanguage;

		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::create_function();
		stmt.name("add_numbers")
			.add_parameter("a", "INT")
			.add_parameter("b", "INT")
			.returns("INT")
			.language(FunctionLanguage::Sql)
			.body("RETURN a + b;");

		let (sql, values) = builder.build_create_function(&stmt);
		assert_eq!(
			sql,
			"CREATE FUNCTION `add_numbers`(`a` INT, `b` INT) RETURNS INT BEGIN RETURN a + b; END"
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_function_deterministic() {
		use crate::types::function::{FunctionBehavior, FunctionLanguage};

		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::create_function();
		stmt.name("my_func")
			.returns("INT")
			.language(FunctionLanguage::Sql)
			.behavior(FunctionBehavior::Immutable)
			.body("RETURN 1;");

		let (sql, values) = builder.build_create_function(&stmt);
		assert_eq!(
			sql,
			"CREATE FUNCTION `my_func`() RETURNS INT DETERMINISTIC BEGIN RETURN 1; END"
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_function_not_deterministic() {
		use crate::types::function::{FunctionBehavior, FunctionLanguage};

		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::create_function();
		stmt.name("my_func")
			.returns("INT")
			.language(FunctionLanguage::Sql)
			.behavior(FunctionBehavior::Volatile)
			.body("RETURN RAND();");

		let (sql, values) = builder.build_create_function(&stmt);
		assert_eq!(
			sql,
			"CREATE FUNCTION `my_func`() RETURNS INT NOT DETERMINISTIC BEGIN RETURN RAND(); END"
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_function_sql_security_definer() {
		use crate::types::function::{FunctionLanguage, FunctionSecurity};

		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::create_function();
		stmt.name("my_func")
			.returns("INT")
			.language(FunctionLanguage::Sql)
			.security(FunctionSecurity::Definer)
			.body("RETURN 1;");

		let (sql, values) = builder.build_create_function(&stmt);
		assert_eq!(
			sql,
			"CREATE FUNCTION `my_func`() RETURNS INT SQL SECURITY DEFINER BEGIN RETURN 1; END"
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_function_all_options() {
		use crate::types::function::{FunctionBehavior, FunctionLanguage, FunctionSecurity};

		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::create_function();
		stmt.name("complex_func")
			.add_parameter("a", "INT")
			.add_parameter("b", "VARCHAR(255)")
			.returns("INT")
			.language(FunctionLanguage::Sql)
			.behavior(FunctionBehavior::Immutable)
			.security(FunctionSecurity::Definer)
			.body("RETURN a + LENGTH(b);");

		let (sql, values) = builder.build_create_function(&stmt);
		assert_eq!(
			sql,
			"CREATE FUNCTION `complex_func`(`a` INT, `b` VARCHAR(255)) RETURNS INT DETERMINISTIC SQL SECURITY DEFINER BEGIN RETURN a + LENGTH(b); END"
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	#[should_panic(expected = "MySQL only supports SQL language for user-defined functions")]
	fn test_create_function_plpgsql_panics() {
		use crate::types::function::FunctionLanguage;

		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::create_function();
		stmt.name("my_func")
			.returns("INT")
			.language(FunctionLanguage::PlPgSql)
			.body("BEGIN RETURN 1; END;");

		let _ = builder.build_create_function(&stmt);
	}

	// ALTER FUNCTION tests
	#[test]
	fn test_alter_function_set_behavior_deterministic() {
		use crate::types::function::FunctionBehavior;

		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::alter_function();
		stmt.name("my_func")
			.set_behavior(FunctionBehavior::Immutable);

		let (sql, values) = builder.build_alter_function(&stmt);
		assert_eq!(sql, "ALTER FUNCTION `my_func` DETERMINISTIC");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_function_set_security_definer() {
		use crate::types::function::FunctionSecurity;

		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::alter_function();
		stmt.name("my_func").set_security(FunctionSecurity::Definer);

		let (sql, values) = builder.build_alter_function(&stmt);
		assert_eq!(sql, "ALTER FUNCTION `my_func` SQL SECURITY DEFINER");
		assert_eq!(values.len(), 0);
	}

	#[test]
	#[should_panic(expected = "MySQL does not support RENAME TO for functions")]
	fn test_alter_function_rename_to_panics() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::alter_function();
		stmt.name("my_func").rename_to("new_func");

		let _ = builder.build_alter_function(&stmt);
	}

	#[test]
	#[should_panic(expected = "MySQL does not support OWNER TO for functions")]
	fn test_alter_function_owner_to_panics() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::alter_function();
		stmt.name("my_func").owner_to("new_owner");

		let _ = builder.build_alter_function(&stmt);
	}

	#[test]
	#[should_panic(expected = "MySQL does not support SET SCHEMA for functions")]
	fn test_alter_function_set_schema_panics() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::alter_function();
		stmt.name("my_func").set_schema("new_schema");

		let _ = builder.build_alter_function(&stmt);
	}

	// DROP FUNCTION tests
	#[test]
	fn test_drop_function_basic() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::drop_function();
		stmt.name("my_func");

		let (sql, values) = builder.build_drop_function(&stmt);
		assert_eq!(sql, "DROP FUNCTION `my_func`");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_drop_function_if_exists() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::drop_function();
		stmt.name("my_func").if_exists();

		let (sql, values) = builder.build_drop_function(&stmt);
		assert_eq!(sql, "DROP FUNCTION IF EXISTS `my_func`");
		assert_eq!(values.len(), 0);
	}

	#[test]
	#[should_panic(expected = "MySQL does not support CASCADE for DROP FUNCTION")]
	fn test_drop_function_cascade_panics() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::drop_function();
		stmt.name("my_func").cascade();

		let _ = builder.build_drop_function(&stmt);
	}

	#[test]
	#[should_panic(
		expected = "MySQL does not support function overloading or parameters in DROP FUNCTION"
	)]
	fn test_drop_function_with_parameters_panics() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::drop_function();
		stmt.name("my_func").add_parameter("", "INT");

		let _ = builder.build_drop_function(&stmt);
	}

	// Procedure tests
	#[test]
	fn test_create_procedure_basic() {
		use crate::types::function::FunctionLanguage;

		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::create_procedure();
		stmt.name("my_proc")
			.language(FunctionLanguage::Sql)
			.body("SELECT 1");

		let (sql, values) = builder.build_create_procedure(&stmt);
		assert_eq!(sql, "CREATE PROCEDURE `my_proc`() BEGIN SELECT 1 END");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_procedure_with_parameters() {
		use crate::types::function::FunctionLanguage;

		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::create_procedure();
		stmt.name("my_proc")
			.add_parameter("a", "INT")
			.add_parameter("b", "VARCHAR(255)")
			.language(FunctionLanguage::Sql)
			.body("INSERT INTO log VALUES (a, b);");

		let (sql, values) = builder.build_create_procedure(&stmt);
		assert_eq!(
			sql,
			"CREATE PROCEDURE `my_proc`(`a` INT, `b` VARCHAR(255)) BEGIN INSERT INTO log VALUES (a, b); END"
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_procedure_with_behavior() {
		use crate::types::function::{FunctionBehavior, FunctionLanguage};

		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::create_procedure();
		stmt.name("my_proc")
			.language(FunctionLanguage::Sql)
			.behavior(FunctionBehavior::Immutable)
			.body("SELECT 1");

		let (sql, values) = builder.build_create_procedure(&stmt);
		assert_eq!(
			sql,
			"CREATE PROCEDURE `my_proc`() DETERMINISTIC BEGIN SELECT 1 END"
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_procedure_with_security() {
		use crate::types::function::{FunctionLanguage, FunctionSecurity};

		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::create_procedure();
		stmt.name("my_proc")
			.language(FunctionLanguage::Sql)
			.security(FunctionSecurity::Definer)
			.body("SELECT 1");

		let (sql, values) = builder.build_create_procedure(&stmt);
		assert_eq!(
			sql,
			"CREATE PROCEDURE `my_proc`() SQL SECURITY DEFINER BEGIN SELECT 1 END"
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_create_procedure_all_options() {
		use crate::types::function::{FunctionBehavior, FunctionLanguage, FunctionSecurity};

		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::create_procedure();
		stmt.name("my_proc")
			.add_parameter("a", "INT")
			.add_parameter("b", "VARCHAR(255)")
			.language(FunctionLanguage::Sql)
			.behavior(FunctionBehavior::Immutable)
			.security(FunctionSecurity::Definer)
			.body("INSERT INTO log VALUES (a, b);");

		let (sql, values) = builder.build_create_procedure(&stmt);
		assert_eq!(
			sql,
			"CREATE PROCEDURE `my_proc`(`a` INT, `b` VARCHAR(255)) DETERMINISTIC SQL SECURITY DEFINER BEGIN INSERT INTO log VALUES (a, b); END"
		);
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_procedure_set_behavior() {
		use crate::types::function::FunctionBehavior;

		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::alter_procedure();
		stmt.name("my_proc")
			.set_behavior(FunctionBehavior::Immutable);

		let (sql, values) = builder.build_alter_procedure(&stmt);
		assert_eq!(sql, "ALTER PROCEDURE `my_proc` DETERMINISTIC");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_alter_procedure_set_security() {
		use crate::types::function::FunctionSecurity;

		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::alter_procedure();
		stmt.name("my_proc").set_security(FunctionSecurity::Invoker);

		let (sql, values) = builder.build_alter_procedure(&stmt);
		assert_eq!(sql, "ALTER PROCEDURE `my_proc` SQL SECURITY INVOKER");
		assert_eq!(values.len(), 0);
	}

	#[test]
	#[should_panic(
		expected = "MySQL does not support RENAME TO for procedures. Use DROP + CREATE instead."
	)]
	fn test_alter_procedure_rename_to_panics() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::alter_procedure();
		stmt.name("my_proc").rename_to("new_proc");

		let _ = builder.build_alter_procedure(&stmt);
	}

	#[test]
	fn test_drop_procedure_basic() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::drop_procedure();
		stmt.name("my_proc");

		let (sql, values) = builder.build_drop_procedure(&stmt);
		assert_eq!(sql, "DROP PROCEDURE `my_proc`");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_drop_procedure_if_exists() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::drop_procedure();
		stmt.name("my_proc").if_exists();

		let (sql, values) = builder.build_drop_procedure(&stmt);
		assert_eq!(sql, "DROP PROCEDURE IF EXISTS `my_proc`");
		assert_eq!(values.len(), 0);
	}

	#[test]
	#[should_panic(expected = "MySQL does not support CASCADE for DROP PROCEDURE")]
	fn test_drop_procedure_cascade_panics() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::drop_procedure();
		stmt.name("my_proc").cascade();

		let _ = builder.build_drop_procedure(&stmt);
	}

	#[test]
	#[should_panic(
		expected = "MySQL does not support procedure overloading or parameters in DROP PROCEDURE"
	)]
	fn test_drop_procedure_with_parameters_panics() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::drop_procedure();
		stmt.name("my_proc").add_parameter("", "INT");

		let _ = builder.build_drop_procedure(&stmt);
	}

	// TYPE tests - verify MySQL panics
	#[test]
	#[should_panic(expected = "CREATE TYPE not supported. Use ENUM column type.")]
	fn test_create_type_panics() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::create_type();
		stmt.name("mood")
			.as_enum(vec!["happy".to_string(), "sad".to_string()]);

		let _ = builder.build_create_type(&stmt);
	}

	#[test]
	#[should_panic(expected = "ALTER TYPE not supported. Use ENUM column type.")]
	fn test_alter_type_panics() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::alter_type();
		stmt.name("mood").rename_to("feeling");

		let _ = builder.build_alter_type(&stmt);
	}

	#[test]
	#[should_panic(expected = "DROP TYPE not supported. Use ENUM column type.")]
	fn test_drop_type_panics() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::drop_type();
		stmt.name("mood");

		let _ = builder.build_drop_type(&stmt);
	}

	// OPTIMIZE TABLE tests
	#[test]
	fn test_optimize_table_basic() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::optimize_table();
		stmt.table("users");

		let (sql, values) = builder.build_optimize_table(&stmt);
		assert_eq!(sql, "OPTIMIZE TABLE `users`");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_optimize_table_multiple_tables() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::optimize_table();
		stmt.table("users").table("posts");

		let (sql, values) = builder.build_optimize_table(&stmt);
		assert_eq!(sql, "OPTIMIZE TABLE `users`, `posts`");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_optimize_table_no_write_to_binlog() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::optimize_table();
		stmt.table("users").no_write_to_binlog();

		let (sql, values) = builder.build_optimize_table(&stmt);
		assert_eq!(sql, "OPTIMIZE NO_WRITE_TO_BINLOG TABLE `users`");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_optimize_table_local() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::optimize_table();
		stmt.table("users").local();

		let (sql, values) = builder.build_optimize_table(&stmt);
		assert_eq!(sql, "OPTIMIZE LOCAL TABLE `users`");
		assert_eq!(values.len(), 0);
	}

	// REPAIR TABLE tests
	#[test]
	fn test_repair_table_basic() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::repair_table();
		stmt.table("users");

		let (sql, values) = builder.build_repair_table(&stmt);
		assert_eq!(sql, "REPAIR TABLE `users`");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_repair_table_multiple_tables() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::repair_table();
		stmt.table("users").table("posts");

		let (sql, values) = builder.build_repair_table(&stmt);
		assert_eq!(sql, "REPAIR TABLE `users`, `posts`");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_repair_table_quick() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::repair_table();
		stmt.table("users").quick();

		let (sql, values) = builder.build_repair_table(&stmt);
		assert_eq!(sql, "REPAIR TABLE `users` QUICK");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_repair_table_extended() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::repair_table();
		stmt.table("users").extended();

		let (sql, values) = builder.build_repair_table(&stmt);
		assert_eq!(sql, "REPAIR TABLE `users` EXTENDED");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_repair_table_use_frm() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::repair_table();
		stmt.table("users").use_frm();

		let (sql, values) = builder.build_repair_table(&stmt);
		assert_eq!(sql, "REPAIR TABLE `users` USE_FRM");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_repair_table_no_write_to_binlog() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::repair_table();
		stmt.table("users").no_write_to_binlog();

		let (sql, values) = builder.build_repair_table(&stmt);
		assert_eq!(sql, "REPAIR NO_WRITE_TO_BINLOG TABLE `users`");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_repair_table_local() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::repair_table();
		stmt.table("users").local();

		let (sql, values) = builder.build_repair_table(&stmt);
		assert_eq!(sql, "REPAIR LOCAL TABLE `users`");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_repair_table_combined_options() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::repair_table();
		stmt.table("users").quick().use_frm();

		let (sql, values) = builder.build_repair_table(&stmt);
		assert_eq!(sql, "REPAIR TABLE `users` QUICK USE_FRM");
		assert_eq!(values.len(), 0);
	}

	// CHECK TABLE tests
	#[test]
	fn test_check_table_basic() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::check_table();
		stmt.table("users");

		let (sql, values) = builder.build_check_table(&stmt);
		assert_eq!(sql, "CHECK TABLE `users` MEDIUM");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_check_table_multiple_tables() {
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::check_table();
		stmt.table("users").table("posts");

		let (sql, values) = builder.build_check_table(&stmt);
		assert_eq!(sql, "CHECK TABLE `users`, `posts` MEDIUM");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_check_table_quick() {
		use crate::types::CheckTableOption;

		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::check_table();
		stmt.table("users").option(CheckTableOption::Quick);

		let (sql, values) = builder.build_check_table(&stmt);
		assert_eq!(sql, "CHECK TABLE `users` QUICK");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_check_table_fast() {
		use crate::types::CheckTableOption;

		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::check_table();
		stmt.table("users").option(CheckTableOption::Fast);

		let (sql, values) = builder.build_check_table(&stmt);
		assert_eq!(sql, "CHECK TABLE `users` FAST");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_check_table_extended() {
		use crate::types::CheckTableOption;

		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::check_table();
		stmt.table("users").option(CheckTableOption::Extended);

		let (sql, values) = builder.build_check_table(&stmt);
		assert_eq!(sql, "CHECK TABLE `users` EXTENDED");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_check_table_changed() {
		use crate::types::CheckTableOption;

		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::check_table();
		stmt.table("users").option(CheckTableOption::Changed);

		let (sql, values) = builder.build_check_table(&stmt);
		assert_eq!(sql, "CHECK TABLE `users` CHANGED");
		assert_eq!(values.len(), 0);
	}

	#[test]
	fn test_check_table_for_upgrade() {
		use crate::types::CheckTableOption;

		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::check_table();
		stmt.table("users").option(CheckTableOption::ForUpgrade);

		let (sql, values) = builder.build_check_table(&stmt);
		assert_eq!(sql, "CHECK TABLE `users` FOR UPGRADE");
		assert_eq!(values.len(), 0);
	}

	// DCL (Data Control Language) Tests

	#[test]
	fn test_grant_single_privilege() {
		use crate::dcl::{GrantStatement, Privilege};

		let builder = MySqlQueryBuilder::new();
		let stmt = GrantStatement::new()
			.privilege(Privilege::Select)
			.on_table("users")
			.to("app_user");

		let (sql, values) = builder.build_grant(&stmt);
		assert_eq!(sql, "GRANT SELECT ON TABLE `users` TO `app_user`");
		assert!(values.is_empty());
	}

	#[test]
	fn test_grant_to_user_with_host() {
		use crate::dcl::{GrantStatement, Grantee, Privilege};

		let builder = MySqlQueryBuilder::new();
		let stmt = GrantStatement::new()
			.privilege(Privilege::Select)
			.on_table("users")
			.grantee(Grantee::user("app_user", "localhost"));

		let (sql, values) = builder.build_grant(&stmt);
		assert_eq!(
			sql,
			"GRANT SELECT ON TABLE `users` TO 'app_user'@'localhost'"
		);
		assert!(values.is_empty());
	}

	#[test]
	fn test_grant_with_grant_option() {
		use crate::dcl::{GrantStatement, Privilege};

		let builder = MySqlQueryBuilder::new();
		let stmt = GrantStatement::new()
			.privilege(Privilege::Select)
			.on_table("users")
			.to("app_user")
			.with_grant_option(true);

		let (sql, values) = builder.build_grant(&stmt);
		assert_eq!(
			sql,
			"GRANT SELECT ON TABLE `users` TO `app_user` WITH GRANT OPTION"
		);
		assert!(values.is_empty());
	}

	#[test]
	fn test_grant_multiple_privileges() {
		use crate::dcl::{GrantStatement, Privilege};

		let builder = MySqlQueryBuilder::new();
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
			"GRANT SELECT, INSERT, UPDATE ON TABLE `users` TO `app_user`"
		);
		assert!(values.is_empty());
	}

	#[test]
	fn test_grant_on_database() {
		use crate::dcl::{GrantStatement, Privilege};

		let builder = MySqlQueryBuilder::new();
		let stmt = GrantStatement::new()
			.privilege(Privilege::Create)
			.on_database("mydb")
			.to("app_user");

		let (sql, values) = builder.build_grant(&stmt);
		assert_eq!(sql, "GRANT CREATE ON `mydb`.* TO `app_user`");
		assert!(values.is_empty());
	}

	#[test]
	fn test_revoke_single_privilege() {
		use crate::dcl::{Privilege, RevokeStatement};

		let builder = MySqlQueryBuilder::new();
		let stmt = RevokeStatement::new()
			.privilege(Privilege::Insert)
			.from_table("users")
			.from("app_user");

		let (sql, values) = builder.build_revoke(&stmt);
		assert_eq!(sql, "REVOKE INSERT ON TABLE `users` FROM `app_user`");
		assert!(values.is_empty());
	}

	#[test]
	fn test_revoke_from_user_with_host() {
		use crate::dcl::{Grantee, Privilege, RevokeStatement};

		let builder = MySqlQueryBuilder::new();
		let stmt = RevokeStatement::new()
			.privilege(Privilege::Select)
			.from_table("users")
			.grantee(Grantee::user("app_user", "localhost"));

		let (sql, values) = builder.build_revoke(&stmt);
		assert_eq!(
			sql,
			"REVOKE SELECT ON TABLE `users` FROM 'app_user'@'localhost'"
		);
		assert!(values.is_empty());
	}

	#[test]
	fn test_revoke_grant_option_for_rejected() {
		use crate::QueryBuildError;
		use crate::dcl::{Privilege, RevokeStatement};

		let builder = MySqlQueryBuilder::new();
		let stmt = RevokeStatement::new()
			.privilege(Privilege::Select)
			.from_table("users")
			.from("app_user")
			.grant_option_for(true);

		let result = builder.build_revoke_checked(&stmt);
		assert_eq!(
			result,
			Err(QueryBuildError::UnsupportedBackendFeature {
				feature: "REVOKE GRANT OPTION FOR",
				backend: "MySQL",
			})
		);
	}

	#[test]
	fn test_revoke_multiple_privileges() {
		use crate::dcl::{Privilege, RevokeStatement};

		let builder = MySqlQueryBuilder::new();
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
			"REVOKE SELECT, INSERT, UPDATE ON TABLE `users` FROM `app_user`"
		);
		assert!(values.is_empty());
	}

	#[test]
	fn test_create_role_simple() {
		use crate::dcl::CreateRoleStatement;

		let builder = MySqlQueryBuilder::new();
		let stmt = CreateRoleStatement::new().role("app_role");

		let (sql, values) = builder.build_create_role(&stmt);
		assert_eq!(sql, "CREATE ROLE `app_role`");
		assert!(values.is_empty());
	}

	#[test]
	fn test_create_role_if_not_exists() {
		use crate::dcl::CreateRoleStatement;

		let builder = MySqlQueryBuilder::new();
		let stmt = CreateRoleStatement::new()
			.role("app_role")
			.if_not_exists(true);

		let (sql, values) = builder.build_create_role(&stmt);
		assert_eq!(sql, "CREATE ROLE IF NOT EXISTS `app_role`");
		assert!(values.is_empty());
	}

	#[test]
	fn test_create_role_rejects_postgres_attributes() {
		use crate::QueryBuildError;
		use crate::dcl::{CreateRoleStatement, RoleAttribute};

		let builder = MySqlQueryBuilder::new();
		let stmt = CreateRoleStatement::new()
			.role("app_role")
			.attribute(RoleAttribute::Login);

		let result = builder.build_create_role_checked(&stmt);
		assert_eq!(
			result,
			Err(QueryBuildError::UnsupportedBackendFeature {
				feature: "PostgreSQL role attributes",
				backend: "MySQL",
			})
		);
	}

	#[test]
	fn test_drop_role_simple() {
		use crate::dcl::DropRoleStatement;

		let builder = MySqlQueryBuilder::new();
		let stmt = DropRoleStatement::new().role("old_role");

		let (sql, values) = builder.build_drop_role(&stmt);
		assert_eq!(sql, "DROP ROLE `old_role`");
		assert!(values.is_empty());
	}

	#[test]
	fn test_drop_role_if_exists() {
		use crate::dcl::DropRoleStatement;

		let builder = MySqlQueryBuilder::new();
		let stmt = DropRoleStatement::new().role("old_role").if_exists(true);

		let (sql, values) = builder.build_drop_role(&stmt);
		assert_eq!(sql, "DROP ROLE IF EXISTS `old_role`");
		assert!(values.is_empty());
	}

	#[test]
	fn test_drop_role_multiple() {
		use crate::dcl::DropRoleStatement;

		let builder = MySqlQueryBuilder::new();
		let stmt = DropRoleStatement::new()
			.role("role1")
			.role("role2")
			.role("role3");

		let (sql, values) = builder.build_drop_role(&stmt);
		assert_eq!(sql, "DROP ROLE `role1`, `role2`, `role3`");
		assert!(values.is_empty());
	}

	#[test]
	fn test_alter_role_rejected_checked() {
		use crate::QueryBuildError;
		use crate::dcl::{AlterRoleStatement, RoleAttribute};

		let builder = MySqlQueryBuilder::new();
		let stmt = AlterRoleStatement::new()
			.role("app_role")
			.attribute(RoleAttribute::Login);

		let result = builder.build_alter_role_checked(&stmt);
		assert_eq!(
			result,
			Err(QueryBuildError::UnsupportedBackendFeature {
				feature: "ALTER ROLE",
				backend: "MySQL",
			})
		);
	}

	// CREATE USER tests
	#[test]
	fn test_create_user_basic() {
		use crate::dcl::CreateUserStatement;

		let builder = MySqlQueryBuilder::new();
		let stmt = CreateUserStatement::new().user(("app_user", "localhost"));

		let (sql, values) = builder.build_create_user(&stmt);
		assert_eq!(sql, "CREATE USER 'app_user'@'localhost'");
		assert!(values.is_empty());
	}

	#[test]
	fn test_create_user_if_not_exists() {
		use crate::dcl::CreateUserStatement;

		let builder = MySqlQueryBuilder::new();
		let stmt = CreateUserStatement::new()
			.user("app_user")
			.if_not_exists(true);

		let (sql, values) = builder.build_create_user(&stmt);
		assert_eq!(sql, "CREATE USER IF NOT EXISTS 'app_user'@'%'");
		assert!(values.is_empty());
	}

	#[test]
	fn test_create_user_with_password() {
		use crate::dcl::{CreateUserStatement, UserOption};
		use crate::value::Value;

		let builder = MySqlQueryBuilder::new();
		let stmt = CreateUserStatement::new()
			.user("app_user")
			.option(UserOption::Password("secret".to_string()));

		let (sql, values) = builder.build_create_user(&stmt);
		assert_eq!(sql, "CREATE USER 'app_user'@'%' IDENTIFIED BY ?");
		assert_eq!(values.len(), 1);
		assert_eq!(
			values[0],
			Value::String(Some(Box::new("secret".to_string())))
		);
	}

	#[test]
	fn test_create_user_with_default_role() {
		use crate::dcl::CreateUserStatement;

		let builder = MySqlQueryBuilder::new();
		let stmt = CreateUserStatement::new()
			.user("app_user")
			.default_role(vec!["app_role".to_string()]);

		let (sql, values) = builder.build_create_user(&stmt);
		assert_eq!(sql, "CREATE USER 'app_user'@'%' DEFAULT ROLE `app_role`");
		assert!(values.is_empty());
	}

	// DROP USER tests
	#[test]
	fn test_drop_user_basic() {
		use crate::dcl::DropUserStatement;

		let builder = MySqlQueryBuilder::new();
		let stmt = DropUserStatement::new().user(("app_user", "localhost"));

		let (sql, values) = builder.build_drop_user(&stmt);
		assert_eq!(sql, "DROP USER 'app_user'@'localhost'");
		assert!(values.is_empty());
	}

	#[test]
	fn test_drop_user_if_exists() {
		use crate::dcl::DropUserStatement;

		let builder = MySqlQueryBuilder::new();
		let stmt = DropUserStatement::new().user("app_user").if_exists(true);

		let (sql, values) = builder.build_drop_user(&stmt);
		assert_eq!(sql, "DROP USER IF EXISTS 'app_user'@'%'");
		assert!(values.is_empty());
	}

	// ALTER USER tests
	#[test]
	fn test_alter_user_basic() {
		use crate::dcl::{AlterUserStatement, UserOption};

		let builder = MySqlQueryBuilder::new();
		let stmt = AlterUserStatement::new()
			.user("app_user")
			.option(UserOption::AccountUnlock);

		let (sql, values) = builder.build_alter_user(&stmt);
		assert_eq!(sql, "ALTER USER 'app_user'@'%' ACCOUNT UNLOCK");
		assert!(values.is_empty());
	}

	#[test]
	fn test_alter_user_with_default_role() {
		use crate::dcl::AlterUserStatement;

		let builder = MySqlQueryBuilder::new();
		let stmt = AlterUserStatement::new()
			.user("app_user")
			.default_role(vec!["app_role".to_string()]);

		let (sql, values) = builder.build_alter_user(&stmt);
		assert_eq!(sql, "ALTER USER 'app_user'@'%' DEFAULT ROLE `app_role`");
		assert!(values.is_empty());
	}

	// RENAME USER tests
	#[test]
	fn test_rename_user_basic() {
		use crate::dcl::RenameUserStatement;

		let builder = MySqlQueryBuilder::new();
		let stmt =
			RenameUserStatement::new().rename(("old_user", "localhost"), ("new_user", "localhost"));

		let (sql, values) = builder.build_rename_user(&stmt);
		assert_eq!(
			sql,
			"RENAME USER 'old_user'@'localhost' TO 'new_user'@'localhost'"
		);
		assert!(values.is_empty());
	}

	#[test]
	fn test_rename_user_multiple() {
		use crate::dcl::RenameUserStatement;

		let builder = MySqlQueryBuilder::new();
		let stmt = RenameUserStatement::new()
			.rename("user1", "renamed1")
			.rename("user2", "renamed2");

		let (sql, values) = builder.build_rename_user(&stmt);
		assert_eq!(
			sql,
			"RENAME USER 'user1'@'%' TO 'renamed1'@'%', 'user2'@'%' TO 'renamed2'@'%'"
		);
		assert!(values.is_empty());
	}

	// SET ROLE tests
	#[test]
	fn test_set_role_named() {
		use crate::dcl::{RoleTarget, SetRoleStatement};

		let builder = MySqlQueryBuilder::new();
		let stmt = SetRoleStatement::new().role(RoleTarget::Named("admin".to_string()));

		let (sql, values) = builder.build_set_role(&stmt);
		assert_eq!(sql, "SET ROLE `admin`");
		assert!(values.is_empty());
	}

	#[test]
	fn test_set_role_all() {
		use crate::dcl::{RoleTarget, SetRoleStatement};

		let builder = MySqlQueryBuilder::new();
		let stmt = SetRoleStatement::new().role(RoleTarget::All);

		let (sql, values) = builder.build_set_role(&stmt);
		assert_eq!(sql, "SET ROLE ALL");
		assert!(values.is_empty());
	}

	#[test]
	fn test_set_role_all_except() {
		use crate::dcl::{RoleTarget, SetRoleStatement};

		let builder = MySqlQueryBuilder::new();
		let stmt =
			SetRoleStatement::new().role(RoleTarget::AllExcept(vec!["restricted".to_string()]));

		let (sql, values) = builder.build_set_role(&stmt);
		assert_eq!(sql, "SET ROLE ALL EXCEPT `restricted`");
		assert!(values.is_empty());
	}

	#[test]
	fn test_set_role_default() {
		use crate::dcl::{RoleTarget, SetRoleStatement};

		let builder = MySqlQueryBuilder::new();
		let stmt = SetRoleStatement::new().role(RoleTarget::Default);

		let (sql, values) = builder.build_set_role(&stmt);
		assert_eq!(sql, "SET ROLE DEFAULT");
		assert!(values.is_empty());
	}

	// RESET ROLE panic test
	#[test]
	#[should_panic(expected = "RESET ROLE is not supported by the MySQL backend")]
	fn test_reset_role_panics() {
		use crate::dcl::ResetRoleStatement;

		let builder = MySqlQueryBuilder::new();
		let stmt = ResetRoleStatement::new();

		builder.build_reset_role(&stmt);
	}

	// SET DEFAULT ROLE tests
	#[test]
	fn test_set_default_role_all() {
		use crate::dcl::{DefaultRoleSpec, SetDefaultRoleStatement};

		let builder = MySqlQueryBuilder::new();
		let stmt = SetDefaultRoleStatement::new()
			.roles(DefaultRoleSpec::All)
			.user(("app_user", "localhost"));

		let (sql, values) = builder.build_set_default_role(&stmt);
		assert_eq!(sql, "SET DEFAULT ROLE ALL TO 'app_user'@'localhost'");
		assert!(values.is_empty());
	}

	#[test]
	fn test_set_default_role_none() {
		use crate::dcl::{DefaultRoleSpec, SetDefaultRoleStatement};

		let builder = MySqlQueryBuilder::new();
		let stmt = SetDefaultRoleStatement::new()
			.roles(DefaultRoleSpec::None)
			.user("app_user");

		let (sql, values) = builder.build_set_default_role(&stmt);
		assert_eq!(sql, "SET DEFAULT ROLE NONE TO 'app_user'@'%'");
		assert!(values.is_empty());
	}

	#[test]
	fn test_set_default_role_list() {
		use crate::dcl::{DefaultRoleSpec, SetDefaultRoleStatement};

		let builder = MySqlQueryBuilder::new();
		let stmt = SetDefaultRoleStatement::new()
			.roles(DefaultRoleSpec::RoleList(vec![
				"role1".to_string(),
				"role2".to_string(),
			]))
			.user("app_user");

		let (sql, values) = builder.build_set_default_role(&stmt);
		assert_eq!(sql, "SET DEFAULT ROLE `role1`, `role2` TO 'app_user'@'%'");
		assert!(values.is_empty());
	}

	// ==================== SimpleExpr variant handling tests ====================

	#[rstest]
	fn test_table_column_expr_renders_qualified_identifier() {
		// Arrange
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.expr(Expr::tbl("users", "name")).from("users");

		// Act
		let (sql, _) = builder.build_select(&stmt);

		// Assert
		assert_eq!(sql, "SELECT `users`.`name` FROM `users`");
	}

	#[rstest]
	fn test_table_column_expr_escapes_special_characters() {
		// Arrange
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.expr(Expr::tbl(Alias::new("my`table"), Alias::new("my`col")))
			.from("t");

		// Act
		let (sql, _) = builder.build_select(&stmt);

		// Assert
		assert!(sql.contains("`my``table`.`my``col`"));
	}

	#[rstest]
	fn test_as_enum_expr_renders_inner_expression_only() {
		// Arrange
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.expr(Expr::val("active").as_enum(Alias::new("status")))
			.from("users");

		// Act
		let (sql, values) = builder.build_select(&stmt);

		// Assert: MySQL does not support ::type casting, only inner expression is rendered
		assert_eq!(sql, "SELECT ? FROM `users`");
		assert_eq!(values.len(), 1);
	}

	#[rstest]
	fn test_cast_expr_renders_cast_syntax() {
		// Arrange
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.expr(Expr::col("age").cast_as(Alias::new("UNSIGNED")))
			.from("users");

		// Act
		let (sql, _) = builder.build_select(&stmt);

		// Assert
		assert_eq!(sql, "SELECT CAST(`age` AS `UNSIGNED`) FROM `users`");
	}

	#[rstest]
	fn test_cast_expr_escapes_type_name_with_special_characters() {
		// Arrange
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.expr(Expr::col("age").cast_as(Alias::new("my`type")))
			.from("users");

		// Act
		let (sql, _) = builder.build_select(&stmt);

		// Assert
		assert!(sql.contains("CAST(`age` AS `my``type`)"));
	}

	#[rstest]
	fn test_table_column_in_where_clause() {
		// Arrange
		let builder = MySqlQueryBuilder::new();
		let mut stmt = Query::select();
		stmt.column("id")
			.from("orders")
			.and_where(Expr::tbl("orders", "status").eq("shipped"));

		// Act
		let (sql, _) = builder.build_select(&stmt);

		// Assert
		assert!(sql.contains("`orders`.`status`"));
		assert!(sql.contains("WHERE"));
	}

	#[rstest]
	fn test_format_mysql_account_simple() {
		// Arrange & Act
		let result = format_mysql_account("admin", "localhost");

		// Assert
		assert_eq!(result, "'admin'@'localhost'");
	}

	#[rstest]
	fn test_format_mysql_account_escapes_single_quotes_in_user() {
		// Arrange & Act
		let result = format_mysql_account("admin'", "'localhost");

		// Assert - single quotes in both user and host parts must be escaped
		assert_eq!(result, "'admin'''@'''localhost'");
	}

	#[rstest]
	fn test_format_mysql_account_escapes_single_quotes_in_host() {
		// Arrange & Act
		let result = format_mysql_account("admin", "host'; DROP USER root; --");

		// Assert
		assert_eq!(result, "'admin'@'host''; DROP USER root; --'");
	}

	#[rstest]
	fn test_format_mysql_user_target_hostless_preserves_at_sign() {
		// Arrange
		let plain = crate::dcl::UserTarget::user("admin");
		let with_at = crate::dcl::UserTarget::user("admin@localhost");

		// Act
		let plain_sql = format_mysql_user_target(&plain);
		let with_at_sql = format_mysql_user_target(&with_at);

		// Assert - hostless targets default host to '%' and never split on '@'
		assert_eq!(plain_sql, "'admin'@'%'");
		assert_eq!(with_at_sql, "'admin@localhost'@'%'");
	}

	#[rstest]
	fn test_grant_role_escapes_backticks_in_role_grantee() {
		// Arrange
		let builder = MySqlQueryBuilder::new();
		let stmt = crate::dcl::GrantRoleStatement::new()
			.role("dev")
			.to("my`role");

		// Act
		let (sql, values) = builder.build_grant_role_checked(&stmt).unwrap();

		// Assert - backticks must be escaped by doubling
		assert_eq!(sql, "GRANT `dev` TO `my``role`");
		assert!(values.is_empty());
	}

	#[rstest]
	fn test_grant_role_current_user() {
		// Arrange
		let builder = MySqlQueryBuilder::new();
		let stmt = crate::dcl::GrantRoleStatement::new()
			.role("dev")
			.to(crate::dcl::RoleGrantee::current_user());

		// Act
		let (sql, values) = builder.build_grant_role_checked(&stmt).unwrap();

		// Assert
		assert_eq!(sql, "GRANT `dev` TO CURRENT_USER");
		assert!(values.is_empty());
	}

	#[rstest]
	fn test_grant_role_tuple_user_account_and_injection_escaping() {
		// Arrange
		let builder = MySqlQueryBuilder::new();
		let stmt = crate::dcl::GrantRoleStatement::new()
			.role("dev")
			.to(("alice", "localhost"))
			.to(("admin", "host'; DROP USER root; --"));

		// Act
		let (sql, values) = builder.build_grant_role_checked(&stmt).unwrap();

		// Assert - single quotes in host must be escaped by doubling
		assert_eq!(
			sql,
			"GRANT `dev` TO 'alice'@'localhost', 'admin'@'host''; DROP USER root; --'"
		);
		assert!(values.is_empty());
	}

	#[rstest]
	fn test_format_mysql_account_preserves_backslashes_and_backslash_quotes() {
		// Arrange
		let builder = MySqlQueryBuilder::new();
		let grant_stmt = Query::grant()
			.privilege(crate::dcl::Privilege::Select)
			.on_table("users")
			.grantee(crate::dcl::Grantee::user(r"al\ice", "localhost"))
			.grantee(crate::dcl::Grantee::user(
				r"al\'ice",
				r"host\'; DROP USER root; --",
			))
			.grantee(crate::dcl::Grantee::user("al\\`ice", "localhost"));
		let revoke_stmt = Query::revoke()
			.privilege(crate::dcl::Privilege::Select)
			.from_table("users")
			.grantee(crate::dcl::Grantee::user(r"al\ice", "localhost"));
		let grant_role_stmt = crate::dcl::GrantRoleStatement::new()
			.role("dev")
			.to((r"al\ice", "localhost"));
		let create_user_stmt = Query::create_user()
			.user((r"al\ice", "localhost"))
			.option(crate::dcl::UserOption::Comment(r"c:\dir\'q".to_string()))
			.option(crate::dcl::UserOption::Attribute(
				r#"{"p":"a\'b"}"#.to_string(),
			));

		// Act
		let (grant_sql, _) = builder.build_grant(&grant_stmt);
		let (revoke_sql, _) = builder.build_revoke(&revoke_stmt);
		let (grant_role_sql, _) = builder.build_grant_role(&grant_role_stmt);
		let (create_user_sql, _) = builder.build_create_user(&create_user_stmt);

		// Assert
		assert_eq!(
			grant_sql,
			"GRANT SELECT ON TABLE `users` TO `al\\ice`@'localhost', `al\\'ice`@`host\\'; DROP USER root; --`, `al\\``ice`@'localhost'"
		);
		assert_eq!(
			revoke_sql,
			"REVOKE SELECT ON TABLE `users` FROM `al\\ice`@'localhost'"
		);
		assert_eq!(grant_role_sql, "GRANT `dev` TO `al\\ice`@'localhost'");
		assert_eq!(
			create_user_sql,
			r#"CREATE USER `al\ice`@'localhost' COMMENT 'c:\\dir\\''q' ATTRIBUTE '{"p":"a\\''b"}'"#
		);
	}

	#[rstest]
	fn test_mysql_grant_and_revoke_all_privileges_on_function_and_procedure() {
		// Arrange
		let builder = MySqlQueryBuilder::new();
		let grant_fn = Query::grant()
			.privilege(crate::dcl::Privilege::All)
			.on_function("calc_tax")
			.to("app_role");
		let grant_proc = Query::grant()
			.privilege(crate::dcl::Privilege::All)
			.on_procedure("refresh_stats")
			.to("app_role");
		let revoke_fn = Query::revoke()
			.privilege(crate::dcl::Privilege::All)
			.from_function("calc_tax")
			.from("app_role");
		let revoke_proc = Query::revoke()
			.privilege(crate::dcl::Privilege::All)
			.from_procedure("refresh_stats")
			.from("app_role");

		// Act
		let (grant_fn_sql, _) = builder.build_grant(&grant_fn);
		let (grant_proc_sql, _) = builder.build_grant(&grant_proc);
		let (revoke_fn_sql, _) = builder.build_revoke(&revoke_fn);
		let (revoke_proc_sql, _) = builder.build_revoke(&revoke_proc);

		// Assert
		assert_eq!(
			grant_fn_sql,
			"GRANT ALL PRIVILEGES ON FUNCTION `calc_tax` TO `app_role`"
		);
		assert_eq!(
			grant_proc_sql,
			"GRANT ALL PRIVILEGES ON PROCEDURE `refresh_stats` TO `app_role`"
		);
		assert_eq!(
			revoke_fn_sql,
			"REVOKE ALL PRIVILEGES ON FUNCTION `calc_tax` FROM `app_role`"
		);
		assert_eq!(
			revoke_proc_sql,
			"REVOKE ALL PRIVILEGES ON PROCEDURE `refresh_stats` FROM `app_role`"
		);
	}

	#[rstest]
	fn test_mysql_anonymous_account_allowed_for_host_scoped_targets_only() {
		// Arrange
		let builder = MySqlQueryBuilder::new();
		let drop_anon = Query::drop_user().user(("", "localhost"));
		let rename_anon =
			Query::rename_user().rename(("", "localhost"), ("legacy_anon", "localhost"));
		let grant_anon = Query::grant()
			.privilege(crate::dcl::Privilege::Select)
			.on_database("app")
			.grantee(crate::dcl::Grantee::user("", "localhost"));
		let grant_role_anon = crate::dcl::GrantRoleStatement::new()
			.role("reader")
			.to(("", "localhost"));
		let drop_hostless_empty = Query::drop_user().user("");
		let drop_whitespace_account = Query::drop_user().user(("   ", "localhost"));
		let drop_empty_host = Query::drop_user().user(("", ""));

		// Act
		let (drop_sql, _) = builder.build_drop_user_checked(&drop_anon).unwrap();
		let (rename_sql, _) = builder.build_rename_user_checked(&rename_anon).unwrap();
		let (grant_sql, _) = builder.build_grant_checked(&grant_anon).unwrap();
		let (grant_role_sql, _) = builder.build_grant_role_checked(&grant_role_anon).unwrap();
		let hostless_err = builder.build_drop_user_checked(&drop_hostless_empty);
		let whitespace_err = builder.build_drop_user_checked(&drop_whitespace_account);
		let empty_host_err = builder.build_drop_user_checked(&drop_empty_host);

		// Assert
		assert_eq!(drop_sql, "DROP USER ''@'localhost'");
		assert_eq!(
			rename_sql,
			"RENAME USER ''@'localhost' TO 'legacy_anon'@'localhost'"
		);
		assert_eq!(grant_sql, "GRANT SELECT ON `app`.* TO ''@'localhost'");
		assert_eq!(grant_role_sql, "GRANT `reader` TO ''@'localhost'");
		assert!(hostless_err.is_err());
		assert!(whitespace_err.is_err());
		assert!(empty_host_err.is_err());
	}

	#[rstest]
	fn test_mysql_database_grant_escapes_literal_wildcards_by_default() {
		// Arrange
		let builder = MySqlQueryBuilder::new();
		let grant_literal = Query::grant()
			.privilege(crate::dcl::Privilege::Select)
			.on_database(r"tenant_1%a\b`c")
			.to("app_role");
		let revoke_literal = Query::revoke()
			.privilege(crate::dcl::Privilege::Select)
			.from_database("tenant_1")
			.from("app_role");

		// Act
		let (grant_sql, _) = builder.build_grant_checked(&grant_literal).unwrap();
		let (revoke_sql, _) = builder.build_revoke_checked(&revoke_literal).unwrap();

		// Assert
		assert_eq!(
			grant_sql,
			r"GRANT SELECT ON `tenant\_1\%a\\b``c`.* TO `app_role`"
		);
		assert_eq!(
			revoke_sql,
			r"REVOKE SELECT ON `tenant\_1`.* FROM `app_role`"
		);
	}

	#[rstest]
	fn test_mysql_database_pattern_and_partial_revokes_modes() {
		// Arrange
		let default_builder = MySqlQueryBuilder::new();
		let partial_builder = MySqlQueryBuilder::new().with_partial_revokes(true);
		let grant_literal = Query::grant()
			.privilege(crate::dcl::Privilege::Select)
			.on_database("tenant_1")
			.to("app_role");
		let grant_pattern = Query::grant()
			.privilege(crate::dcl::Privilege::Select)
			.on_database_pattern("tenant_%")
			.to("app_role");
		let revoke_pattern = Query::revoke()
			.privilege(crate::dcl::Privilege::Select)
			.from_database_pattern("tenant_%")
			.from("app_role");

		// Act
		let (default_pattern_grant, _) =
			default_builder.build_grant_checked(&grant_pattern).unwrap();
		let (default_pattern_revoke, _) = default_builder
			.build_revoke_checked(&revoke_pattern)
			.unwrap();
		let (partial_literal_grant, _) =
			partial_builder.build_grant_checked(&grant_literal).unwrap();
		let partial_pattern_err = partial_builder.build_grant_checked(&grant_pattern);
		let partial_revoke_pattern_err = partial_builder.build_revoke_checked(&revoke_pattern);

		// Assert
		assert_eq!(
			default_pattern_grant,
			"GRANT SELECT ON `tenant_%`.* TO `app_role`"
		);
		assert_eq!(
			default_pattern_revoke,
			"REVOKE SELECT ON `tenant_%`.* FROM `app_role`"
		);
		assert_eq!(
			partial_literal_grant,
			"GRANT SELECT ON `tenant_1`.* TO `app_role`"
		);
		assert_eq!(
			partial_pattern_err,
			Err(crate::QueryBuildError::UnsupportedBackendFeature {
				feature: "database wildcard patterns with partial_revokes enabled",
				backend: "MySQL",
			})
		);
		assert_eq!(
			partial_revoke_pattern_err,
			Err(crate::QueryBuildError::UnsupportedBackendFeature {
				feature: "database wildcard patterns with partial_revokes enabled",
				backend: "MySQL",
			})
		);
	}

	#[rstest]
	fn test_mysql_user_options_respect_no_backslash_escapes_mode() {
		// Arrange
		let default_builder = MySqlQueryBuilder::new();
		let no_bs_builder = MySqlQueryBuilder::new().with_no_backslash_escapes(true);
		let create_stmt = Query::create_user()
			.user(("alice", "localhost"))
			.option(crate::dcl::UserOption::AuthPlugin {
				plugin: r"plug\in'1".to_string(),
				by: None,
				as_: None,
			})
			.option(crate::dcl::UserOption::Comment(r"c:\dir\'q".to_string()))
			.option(crate::dcl::UserOption::Attribute(
				r#"{"note":"a\nb","path":"c:\\d","q":"'"}"#.to_string(),
			));
		let alter_stmt = Query::alter_user()
			.user(("alice", "localhost"))
			.option(crate::dcl::UserOption::Comment(r"one\slash".to_string()));

		// Act
		let (default_create, _) = default_builder
			.build_create_user_checked(&create_stmt)
			.unwrap();
		let (no_bs_create, _) = no_bs_builder
			.build_create_user_checked(&create_stmt)
			.unwrap();
		let (default_alter, _) = default_builder
			.build_alter_user_checked(&alter_stmt)
			.unwrap();
		let (no_bs_alter, _) = no_bs_builder.build_alter_user_checked(&alter_stmt).unwrap();

		// Assert
		assert_eq!(
			default_create,
			r#"CREATE USER 'alice'@'localhost' IDENTIFIED WITH 'plug\\in''1' COMMENT 'c:\\dir\\''q' ATTRIBUTE '{"note":"a\\nb","path":"c:\\\\d","q":"''"}'"#
		);
		assert_eq!(
			no_bs_create,
			r#"CREATE USER 'alice'@'localhost' IDENTIFIED WITH 'plug\in''1' COMMENT 'c:\dir\''q' ATTRIBUTE '{"note":"a\nb","path":"c:\\d","q":"''"}'"#
		);
		assert_eq!(
			default_alter,
			r"ALTER USER 'alice'@'localhost' COMMENT 'one\\slash'"
		);
		assert_eq!(
			no_bs_alter,
			r"ALTER USER 'alice'@'localhost' COMMENT 'one\slash'"
		);
	}

	#[cfg(feature = "pgvector")]
	#[test]
	fn checked_build_rejects_pgvector_distance_expressions() {
		// Rendering a pgvector operator on MySQL is invalid, so checked building must stop first.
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

		let result = MySqlQueryBuilder::new().build_select_checked(&statement);

		assert_eq!(
			result,
			Err(QueryBuildError::UnsupportedBackendFeature {
				feature: "pgvector distance operators",
				backend: "MySQL",
			})
		);
	}

	#[cfg(feature = "pgvector")]
	#[test]
	fn checked_build_rejects_pgvector_values() {
		let mut statement = Query::select();
		statement
			.expr(crate::expr::SimpleExpr::Value(vector_value()))
			.from("documents");

		assert_mysql_vector_value_rejection(
			MySqlQueryBuilder::new().build_select_checked(&statement),
		);
	}

	#[cfg(feature = "pgvector")]
	#[test]
	fn checked_dml_builds_reject_vector_subquery_tables() {
		let mut insert = Query::insert();
		insert
			.into_table(vector_subquery_table())
			.column("embedding")
			.values_panic([1_i32]);
		let mut update = Query::update();
		update
			.table(vector_subquery_table())
			.value("embedding", 1_i32);
		let mut delete = Query::delete();
		delete.from_table(vector_subquery_table());

		let builder = MySqlQueryBuilder::new();
		let results = [
			builder.build_insert_checked(&insert),
			builder.build_update_checked(&update),
			builder.build_delete_checked(&delete),
		];

		for result in results {
			assert_mysql_vector_value_rejection(result);
		}
	}

	#[cfg(feature = "pgvector")]
	#[test]
	fn checked_create_index_rejects_vector_subquery_table() {
		let mut statement = Query::create_index();
		statement
			.name("idx_embedding")
			.table(vector_subquery_table())
			.col("embedding");

		assert_mysql_vector_value_rejection(
			MySqlQueryBuilder::new().build_create_index_checked(&statement),
		);
	}

	#[cfg(feature = "pgvector")]
	#[test]
	fn checked_select_rejects_vector_values_in_ctes() {
		let mut cte = Query::select();
		cte.expr(crate::expr::SimpleExpr::Value(vector_value()))
			.from("vector_source");
		let mut statement = Query::select();
		statement
			.with_cte("vectors", cte)
			.column("id")
			.from("documents");

		assert_mysql_vector_value_rejection(
			MySqlQueryBuilder::new().build_select_checked(&statement),
		);
	}

	#[cfg(feature = "pgvector")]
	#[test]
	fn checked_select_rejects_vector_values_in_windows() {
		let window = WindowStatement {
			partition_by: vec![crate::expr::SimpleExpr::Value(vector_value())],
			order_by: Vec::new(),
			frame: None,
		};
		let mut statement = Query::select();
		statement
			.column("id")
			.from("documents")
			.window_as("vector_window", window);

		assert_mysql_vector_value_rejection(
			MySqlQueryBuilder::new().build_select_checked(&statement),
		);
	}

	#[cfg(feature = "pgvector")]
	#[test]
	fn checked_select_rejects_vector_values_nested_in_arrays() {
		let nested_vector_array =
			Value::Array(ArrayType::Float, Some(Box::new(vec![vector_value()])));
		let mut statement = Query::select();
		statement
			.expr(crate::expr::SimpleExpr::Value(nested_vector_array))
			.from("documents");

		assert_mysql_vector_value_rejection(
			MySqlQueryBuilder::new().build_select_checked(&statement),
		);
	}
}
