//! Row security policy statement builders.
//!
//! This module provides [`CreatePolicyStatement`], [`AlterPolicyStatement`],
//! and [`DropPolicyStatement`] for PostgreSQL row security policies.
//!
//! A row security policy is identified by its table and its name, so several
//! tables may each carry a policy with the same name. Using and check
//! expressions are [`SimpleExpr`] values rendered inline, because PostgreSQL
//! does not accept bind parameters in DDL. Custom SQL can be supplied through
//! [`Expr::cust`](crate::expr::Expr::cust).
//!
//! # Backend support
//!
//! Only PostgreSQL is supported. The checked builders, such as
//! [`PostgresQueryBuilder::build_create_policy_checked`](crate::backend::PostgresQueryBuilder::build_create_policy_checked),
//! return [`QueryBuildError::UnsupportedBackendFeature`](crate::QueryBuildError::UnsupportedBackendFeature)
//! for CockroachDB, MySQL, and SQLite. Unchecked MySQL and SQLite builds panic.

use crate::{
	backend::QueryBuilder,
	expr::SimpleExpr,
	types::{DynIden, IntoIden, IntoTableRef, TableRef},
};

use super::traits::{QueryBuilderTrait, QueryStatementBuilder, QueryStatementWriter};

/// Whether a row security policy grants or narrows access.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PolicyKind {
	/// `AS PERMISSIVE`: a row is admitted when any applicable permissive policy admits it.
	Permissive,
	/// `AS RESTRICTIVE`: a row must also satisfy every applicable restrictive policy.
	Restrictive,
}

impl PolicyKind {
	pub(crate) fn as_sql(self) -> &'static str {
		match self {
			Self::Permissive => "PERMISSIVE",
			Self::Restrictive => "RESTRICTIVE",
		}
	}
}

/// The command a row security policy applies to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PolicyCommand {
	/// `FOR ALL`
	All,
	/// `FOR SELECT`
	Select,
	/// `FOR INSERT`
	Insert,
	/// `FOR UPDATE`
	Update,
	/// `FOR DELETE`
	Delete,
}

impl PolicyCommand {
	pub(crate) fn as_sql(self) -> &'static str {
		match self {
			Self::All => "ALL",
			Self::Select => "SELECT",
			Self::Insert => "INSERT",
			Self::Update => "UPDATE",
			Self::Delete => "DELETE",
		}
	}

	/// Whether PostgreSQL accepts a using expression for this command.
	pub(crate) fn accepts_using(self) -> bool {
		self != Self::Insert
	}

	/// Whether PostgreSQL accepts a check expression for this command.
	pub(crate) fn accepts_check(self) -> bool {
		!matches!(self, Self::Select | Self::Delete)
	}
}

/// A role a row security policy applies to.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum PolicyRole {
	/// A named role.
	Role(DynIden),
	/// `PUBLIC`, which every role belongs to.
	Public,
}

impl PolicyRole {
	/// Create a named role.
	pub fn role<R: IntoIden>(name: R) -> Self {
		Self::Role(name.into_iden())
	}
}

/// Shared checks for the role list of CREATE POLICY and ALTER POLICY.
///
/// PostgreSQL keeps only `PUBLIC` when it is listed with named roles, and it
/// records a repeated role twice, so both shapes are rejected.
fn validate_roles(roles: &[PolicyRole]) -> Result<(), String> {
	let mut names = Vec::new();
	let mut public = false;
	for role in roles {
		match role {
			PolicyRole::Public => {
				if public {
					return Err("PUBLIC is listed more than once".to_string());
				}
				public = true;
			}
			PolicyRole::Role(name) => {
				let name = name.to_string();
				if name.trim().is_empty() {
					return Err("role name cannot be empty or whitespace only".to_string());
				}
				if names.contains(&name) {
					return Err(format!("role {name:?} is listed more than once"));
				}
				names.push(name);
			}
		}
	}
	if public && !names.is_empty() {
		return Err("PUBLIC cannot be combined with named roles".to_string());
	}
	Ok(())
}

fn validate_table_target(table: &TableRef) -> Result<(), String> {
	let check_part = |part: &DynIden, label: &str| {
		if part.to_string().trim().is_empty() {
			Err(format!("{label} cannot be empty or whitespace only"))
		} else {
			Ok(())
		}
	};
	match table {
		TableRef::Table(table) => check_part(table, "policy table"),
		TableRef::SchemaTable(schema, table) => {
			check_part(schema, "policy table schema")?;
			check_part(table, "policy table")
		}
		TableRef::DatabaseSchemaTable(database, schema, table) => {
			check_part(database, "policy table database")?;
			check_part(schema, "policy table schema")?;
			check_part(table, "policy table")
		}
		TableRef::TableAlias(..) | TableRef::SchemaTableAlias(..) | TableRef::SubQuery(..) => {
			Err("policy table cannot be an alias or subquery".to_string())
		}
	}
}

fn validate_identity(name: &Option<DynIden>, table: &Option<TableRef>) -> Result<(), String> {
	match name {
		None => return Err("policy name is required".to_string()),
		Some(name) if name.to_string().trim().is_empty() => {
			return Err("policy name cannot be empty or whitespace only".to_string());
		}
		Some(_) => {}
	}
	match table {
		None => return Err("policy table is required".to_string()),
		Some(table) => validate_table_target(table)?,
	}
	Ok(())
}

/// CREATE POLICY statement builder.
///
/// # Examples
///
/// ```rust
/// use reinhardt_query::prelude::*;
///
/// let mut stmt = Query::create_policy();
/// stmt.name("tenant_isolation")
///     .on_table("documents")
///     .kind(PolicyKind::Permissive)
///     .command(PolicyCommand::All)
///     .role(PolicyRole::role("app_user"))
///     .using(Expr::cust("tenant_id = current_setting('app.tenant_id')::uuid"));
///
/// let (sql, values) = PostgresQueryBuilder::new()
///     .build_create_policy_checked(&stmt)
///     .unwrap();
/// assert_eq!(
///     sql,
///     r#"CREATE POLICY "tenant_isolation" ON "documents" AS PERMISSIVE FOR ALL TO "app_user" USING (tenant_id = current_setting('app.tenant_id')::uuid)"#
/// );
/// assert!(values.is_empty());
/// ```
#[derive(Debug, Clone, Default)]
pub struct CreatePolicyStatement {
	pub(crate) name: Option<DynIden>,
	pub(crate) table: Option<TableRef>,
	pub(crate) kind: Option<PolicyKind>,
	pub(crate) command: Option<PolicyCommand>,
	pub(crate) roles: Vec<PolicyRole>,
	pub(crate) using: Option<SimpleExpr>,
	pub(crate) with_check: Option<SimpleExpr>,
}

impl CreatePolicyStatement {
	/// Create a new CREATE POLICY statement.
	pub fn new() -> Self {
		Self::default()
	}

	/// Take the ownership of data in the current statement.
	pub fn take(&mut self) -> Self {
		std::mem::take(self)
	}

	/// Set the policy name.
	pub fn name<N: IntoIden>(&mut self, name: N) -> &mut Self {
		self.name = Some(name.into_iden());
		self
	}

	/// Set the table the policy belongs to.
	pub fn on_table<T: IntoTableRef>(&mut self, table: T) -> &mut Self {
		self.table = Some(table.into_table_ref());
		self
	}

	/// Render `AS PERMISSIVE` or `AS RESTRICTIVE`. PostgreSQL defaults to permissive.
	pub fn kind(&mut self, kind: PolicyKind) -> &mut Self {
		self.kind = Some(kind);
		self
	}

	/// Render `FOR <command>`. PostgreSQL defaults to `ALL`.
	pub fn command(&mut self, command: PolicyCommand) -> &mut Self {
		self.command = Some(command);
		self
	}

	/// Add a role to the `TO` list. PostgreSQL defaults to `PUBLIC`.
	pub fn role(&mut self, role: PolicyRole) -> &mut Self {
		self.roles.push(role);
		self
	}

	/// Add several roles to the `TO` list.
	pub fn roles<I: IntoIterator<Item = PolicyRole>>(&mut self, roles: I) -> &mut Self {
		self.roles.extend(roles);
		self
	}

	/// Set the using expression, which selects the existing rows the policy admits.
	pub fn using<E: Into<SimpleExpr>>(&mut self, expr: E) -> &mut Self {
		self.using = Some(expr.into());
		self
	}

	/// Set the check expression, which new or changed rows must satisfy.
	pub fn with_check<E: Into<SimpleExpr>>(&mut self, expr: E) -> &mut Self {
		self.with_check = Some(expr.into());
		self
	}

	/// Validate the statement against the CREATE POLICY grammar.
	pub(crate) fn validate(&self) -> Result<(), String> {
		validate_identity(&self.name, &self.table)?;
		validate_roles(&self.roles)?;
		let command = self.command.unwrap_or(PolicyCommand::All);
		if self.using.is_some() && !command.accepts_using() {
			return Err("only a check expression is allowed for INSERT".to_string());
		}
		if self.with_check.is_some() && !command.accepts_check() {
			return Err("a check expression cannot be applied to SELECT or DELETE".to_string());
		}
		Ok(())
	}
}

/// ALTER POLICY statement builder.
///
/// PostgreSQL cannot change a policy's command or kind, and an omitted using or
/// check expression keeps its current value, so this statement only replaces
/// the role list and the expressions it names.
///
/// # Examples
///
/// ```rust
/// use reinhardt_query::prelude::*;
///
/// let mut stmt = Query::alter_policy();
/// stmt.name("tenant_isolation")
///     .on_table("documents")
///     .role(PolicyRole::Public)
///     .using(Expr::cust("tenant_id IS NOT NULL"));
///
/// let (sql, _) = PostgresQueryBuilder::new()
///     .build_alter_policy_checked(&stmt)
///     .unwrap();
/// assert_eq!(
///     sql,
///     r#"ALTER POLICY "tenant_isolation" ON "documents" TO PUBLIC USING (tenant_id IS NOT NULL)"#
/// );
/// ```
#[derive(Debug, Clone, Default)]
pub struct AlterPolicyStatement {
	pub(crate) name: Option<DynIden>,
	pub(crate) table: Option<TableRef>,
	pub(crate) roles: Vec<PolicyRole>,
	pub(crate) using: Option<SimpleExpr>,
	pub(crate) with_check: Option<SimpleExpr>,
}

impl AlterPolicyStatement {
	/// Create a new ALTER POLICY statement.
	pub fn new() -> Self {
		Self::default()
	}

	/// Take the ownership of data in the current statement.
	pub fn take(&mut self) -> Self {
		std::mem::take(self)
	}

	/// Set the policy name.
	pub fn name<N: IntoIden>(&mut self, name: N) -> &mut Self {
		self.name = Some(name.into_iden());
		self
	}

	/// Set the table the policy belongs to.
	pub fn on_table<T: IntoTableRef>(&mut self, table: T) -> &mut Self {
		self.table = Some(table.into_table_ref());
		self
	}

	/// Add a role to the replacement `TO` list.
	pub fn role(&mut self, role: PolicyRole) -> &mut Self {
		self.roles.push(role);
		self
	}

	/// Add several roles to the replacement `TO` list.
	pub fn roles<I: IntoIterator<Item = PolicyRole>>(&mut self, roles: I) -> &mut Self {
		self.roles.extend(roles);
		self
	}

	/// Replace the using expression.
	pub fn using<E: Into<SimpleExpr>>(&mut self, expr: E) -> &mut Self {
		self.using = Some(expr.into());
		self
	}

	/// Replace the check expression.
	pub fn with_check<E: Into<SimpleExpr>>(&mut self, expr: E) -> &mut Self {
		self.with_check = Some(expr.into());
		self
	}

	/// Validate the statement against the ALTER POLICY grammar.
	pub(crate) fn validate(&self) -> Result<(), String> {
		validate_identity(&self.name, &self.table)?;
		validate_roles(&self.roles)?;
		if self.roles.is_empty() && self.using.is_none() && self.with_check.is_none() {
			return Err(
				"ALTER POLICY needs roles, a using expression, or a check expression".to_string(),
			);
		}
		Ok(())
	}
}

/// DROP POLICY statement builder.
///
/// # Examples
///
/// ```rust
/// use reinhardt_query::prelude::*;
///
/// let mut stmt = Query::drop_policy();
/// stmt.name("tenant_isolation").on_table("documents").if_exists();
///
/// let (sql, _) = PostgresQueryBuilder::new()
///     .build_drop_policy_checked(&stmt)
///     .unwrap();
/// assert_eq!(sql, r#"DROP POLICY IF EXISTS "tenant_isolation" ON "documents""#);
/// ```
#[derive(Debug, Clone, Default)]
pub struct DropPolicyStatement {
	pub(crate) name: Option<DynIden>,
	pub(crate) table: Option<TableRef>,
	pub(crate) if_exists: bool,
	pub(crate) cascade: bool,
	pub(crate) restrict: bool,
}

impl DropPolicyStatement {
	/// Create a new DROP POLICY statement.
	pub fn new() -> Self {
		Self::default()
	}

	/// Take the ownership of data in the current statement.
	pub fn take(&mut self) -> Self {
		std::mem::take(self)
	}

	/// Set the policy name.
	pub fn name<N: IntoIden>(&mut self, name: N) -> &mut Self {
		self.name = Some(name.into_iden());
		self
	}

	/// Set the table the policy belongs to.
	pub fn on_table<T: IntoTableRef>(&mut self, table: T) -> &mut Self {
		self.table = Some(table.into_table_ref());
		self
	}

	/// Add `IF EXISTS`.
	pub fn if_exists(&mut self) -> &mut Self {
		self.if_exists = true;
		self
	}

	/// Add `CASCADE`.
	pub fn cascade(&mut self) -> &mut Self {
		self.cascade = true;
		self.restrict = false;
		self
	}

	/// Add `RESTRICT`.
	pub fn restrict(&mut self) -> &mut Self {
		self.restrict = true;
		self.cascade = false;
		self
	}

	/// Validate the statement against the DROP POLICY grammar.
	pub(crate) fn validate(&self) -> Result<(), String> {
		validate_identity(&self.name, &self.table)
	}
}

macro_rules! impl_policy_statement {
	($statement:ty, $build:ident, $with_writer:ident) => {
		impl QueryStatementBuilder for $statement {
			fn to_string<T: QueryBuilderTrait>(&self, query_builder: T) -> String {
				crate::query::traits::postgres_to_string(
					self,
					query_builder,
					crate::backend::PostgresQueryBuilder::$with_writer,
				)
			}

			fn build_any(
				&self,
				query_builder: &dyn QueryBuilderTrait,
			) -> (String, crate::value::Values) {
				use std::any::Any;
				let builder = query_builder as &dyn Any;
				if let Some(builder) =
					builder.downcast_ref::<crate::backend::PostgresQueryBuilder>()
				{
					return builder.$build(self);
				}
				if let Some(builder) =
					builder.downcast_ref::<crate::backend::CockroachDBQueryBuilder>()
				{
					return builder.$build(self);
				}
				if let Some(builder) = builder.downcast_ref::<crate::backend::MySqlQueryBuilder>() {
					return builder.$build(self);
				}
				if let Some(builder) = builder.downcast_ref::<crate::backend::SqliteQueryBuilder>()
				{
					return builder.$build(self);
				}
				panic!("Unsupported query builder type");
			}
		}

		impl QueryStatementWriter for $statement {}
	};
}

impl_policy_statement!(
	CreatePolicyStatement,
	build_create_policy,
	build_create_policy_with_writer
);
impl_policy_statement!(
	AlterPolicyStatement,
	build_alter_policy,
	build_alter_policy_with_writer
);
impl_policy_statement!(
	DropPolicyStatement,
	build_drop_policy,
	build_drop_policy_with_writer
);

#[cfg(test)]
mod tests {
	use super::*;
	use rstest::rstest;

	#[rstest]
	#[case::public_twice(vec![PolicyRole::Public, PolicyRole::Public], "PUBLIC is listed more than once")]
	#[case::public_and_named(vec![PolicyRole::Public, PolicyRole::role("app")], "PUBLIC cannot be combined with named roles")]
	#[case::duplicate(vec![PolicyRole::role("app"), PolicyRole::role("app")], "role \"app\" is listed more than once")]
	#[case::blank(vec![PolicyRole::role(" ")], "role name cannot be empty or whitespace only")]
	fn validate_roles_rejects_shapes_postgres_rewrites(
		#[case] roles: Vec<PolicyRole>,
		#[case] expected: &str,
	) {
		// Act
		let result = validate_roles(&roles);

		// Assert
		assert_eq!(result, Err(expected.to_string()));
	}

	#[rstest]
	fn create_policy_rejects_using_for_insert() {
		// Arrange
		let mut stmt = CreatePolicyStatement::new();
		stmt.name("p")
			.on_table("t")
			.command(PolicyCommand::Insert)
			.using(crate::expr::Expr::cust("true"));

		// Act
		let result = stmt.validate();

		// Assert
		assert_eq!(
			result,
			Err("only a check expression is allowed for INSERT".to_string())
		);
	}

	#[rstest]
	#[case::select(PolicyCommand::Select)]
	#[case::delete(PolicyCommand::Delete)]
	fn create_policy_rejects_check_for_select_and_delete(#[case] command: PolicyCommand) {
		// Arrange
		let mut stmt = CreatePolicyStatement::new();
		stmt.name("p")
			.on_table("t")
			.command(command)
			.with_check(crate::expr::Expr::cust("true"));

		// Act
		let result = stmt.validate();

		// Assert
		assert_eq!(
			result,
			Err("a check expression cannot be applied to SELECT or DELETE".to_string())
		);
	}

	#[rstest]
	fn alter_policy_requires_a_change() {
		// Arrange
		let mut stmt = AlterPolicyStatement::new();
		stmt.name("p").on_table("t");

		// Act
		let result = stmt.validate();

		// Assert
		assert_eq!(
			result,
			Err("ALTER POLICY needs roles, a using expression, or a check expression".to_string())
		);
	}

	#[rstest]
	#[case::missing_name(None, Some("t"), "policy name is required")]
	#[case::blank_name(Some(" "), Some("t"), "policy name cannot be empty or whitespace only")]
	#[case::missing_table(Some("p"), None, "policy table is required")]
	fn drop_policy_requires_name_and_table(
		#[case] name: Option<&'static str>,
		#[case] table: Option<&'static str>,
		#[case] expected: &str,
	) {
		// Arrange
		let mut stmt = DropPolicyStatement::new();
		if let Some(name) = name {
			stmt.name(name);
		}
		if let Some(table) = table {
			stmt.on_table(table);
		}

		// Act
		let result = stmt.validate();

		// Assert
		assert_eq!(result, Err(expected.to_string()));
	}
}
