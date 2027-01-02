//! PostgreSQL row security: policies and each table's row security setting.
//!
//! [`RowSecurityOperation`] moves `CREATE POLICY`, `ALTER POLICY`,
//! `DROP POLICY`, and `ALTER TABLE ... ROW LEVEL SECURITY` out of hand-written
//! `RunSQL`. A row security policy is identified by its table and its name, so
//! several tables may each carry a policy with the same name. Row security
//! itself is a table setting with two independent flags: enabled, which makes
//! the table's policies apply, and forced, which also applies them to the
//! table owner.
//!
//! ```
//! use reinhardt_db::migrations::{
//!     PolicyCommand, PolicyKind, PolicyRole, RowSecurityOperation, RowSecurityPolicy,
//! };
//! let create: RowSecurityOperation = RowSecurityOperation::create_policy(
//!     RowSecurityPolicy::new(
//!         "documents",
//!         "tenant_isolation",
//!         PolicyKind::Permissive,
//!         PolicyCommand::All,
//!         vec![PolicyRole::role("app_server")],
//!     )
//!     .with_using("tenant_id = current_setting('app.tenant_id')::int"),
//! )
//! .into();
//! create.validate()?;
//! assert_eq!(
//!     create.to_sql(),
//!     r#"CREATE POLICY "tenant_isolation" ON "documents" AS PERMISSIVE FOR ALL TO "app_server" USING (tenant_id = current_setting('app.tenant_id')::int)"#
//! );
//! assert!(matches!(create.reverse(), RowSecurityOperation::DropPolicy { .. }));
//! # Ok::<(), reinhardt_db::migrations::MigrationError>(())
//! ```
//!
//! # Definitions
//!
//! A [`RowSecurityPolicy`] always records its kind, command, and roles, so the
//! migration source states what the server would otherwise default. Using and
//! check expressions are SQL text, like CHECK constraints and partial-index
//! predicates. A migration source may write each as a string literal or as a
//! literal relative `include_str!`, which [`super::SqlAssetContext`] resolves.
//! A policy needs at least one expression; an `INSERT` policy takes no using
//! expression, and `SELECT` and `DELETE` policies take no check expression.
//!
//! # State and reverse
//!
//! [`super::ProjectState`] records policies keyed by table and name, and each
//! table's row security flags. `DropTable` forgets them; `RenameTable`, and
//! `MoveModel` with `rename_table`, re-key them. Because expressions are text,
//! renaming a column or table that a recorded policy expression names is
//! rejected; drop the policy, rename, and create the policy again.
//!
//! `CreatePolicy` and `DropPolicy` reverse into each other with the same
//! definition, and `AlterPolicy` reverses by swapping its old and new
//! definitions. When the state records the policy, those definitions must
//! equal the recorded one. `SetTableRowSecurity` must change every flag it
//! names, relative to the state, and reverses by flipping them back.
//!
//! # Limitations
//!
//! - PostgreSQL only. Other dialects, including CockroachDB, return
//!   [`MigrationError::UnsupportedBackendFeature`].
//! - `AlterPolicy` cannot rename a policy, change its command or kind, or add
//!   or remove an expression: PostgreSQL forbids the first two and keeps an
//!   omitted expression. Drop and recreate the policy instead.
//! - Rolling back a `DropTable` does not restore the table's policies or row
//!   security flags.
//! - The autodetector never emits or compares these operations.
//! - Table names are unqualified and resolve through the search path, like
//!   every other table operation.
use super::{MigrationError, ProjectState, Result, SqlDialect};
use reinhardt_query::prelude::{
	Alias, Expr, PostgresQueryBuilder, Query, QueryBuilder, QueryStatementBuilder,
};
use serde::{Deserialize, Serialize};

/// Whether a row security policy grants or narrows access.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PolicyKind {
	/// A row is admitted when at least one applicable permissive policy admits it.
	Permissive,
	/// A row must also satisfy every applicable restrictive policy.
	Restrictive,
}

impl PolicyKind {
	fn query(self) -> reinhardt_query::prelude::PolicyKind {
		match self {
			Self::Permissive => reinhardt_query::prelude::PolicyKind::Permissive,
			Self::Restrictive => reinhardt_query::prelude::PolicyKind::Restrictive,
		}
	}
}

/// The command a row security policy applies to.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PolicyCommand {
	/// Every command.
	All,
	/// `SELECT`; takes no check expression.
	Select,
	/// `INSERT`; takes no using expression.
	Insert,
	/// `UPDATE`.
	Update,
	/// `DELETE`; takes no check expression.
	Delete,
}

impl PolicyCommand {
	fn query(self) -> reinhardt_query::prelude::PolicyCommand {
		match self {
			Self::All => reinhardt_query::prelude::PolicyCommand::All,
			Self::Select => reinhardt_query::prelude::PolicyCommand::Select,
			Self::Insert => reinhardt_query::prelude::PolicyCommand::Insert,
			Self::Update => reinhardt_query::prelude::PolicyCommand::Update,
			Self::Delete => reinhardt_query::prelude::PolicyCommand::Delete,
		}
	}

	fn sql(self) -> &'static str {
		match self {
			Self::All => "ALL",
			Self::Select => "SELECT",
			Self::Insert => "INSERT",
			Self::Update => "UPDATE",
			Self::Delete => "DELETE",
		}
	}
}

/// A role a row security policy applies to.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum PolicyRole {
	/// A named role.
	#[non_exhaustive]
	Role {
		/// Role name.
		name: String,
	},
	/// `PUBLIC`, which every role belongs to.
	Public,
}

impl PolicyRole {
	/// A named role.
	pub fn role(name: impl Into<String>) -> Self {
		Self::Role { name: name.into() }
	}

	fn query(&self) -> reinhardt_query::prelude::PolicyRole {
		match self {
			Self::Role { name } => reinhardt_query::prelude::PolicyRole::role(Alias::new(name)),
			Self::Public => reinhardt_query::prelude::PolicyRole::Public,
		}
	}
}

/// The full definition of one row security policy.
///
/// Build it with [`RowSecurityPolicy::new`] and add expressions with
/// [`RowSecurityPolicy::with_using`] and [`RowSecurityPolicy::with_check`].
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowSecurityPolicy {
	/// Unqualified table the policy belongs to.
	pub table: String,
	/// Policy name, unique per table.
	pub name: String,
	/// Permissive or restrictive.
	pub kind: PolicyKind,
	/// Command the policy applies to.
	pub command: PolicyCommand,
	/// Roles the policy applies to; `PUBLIC` stands alone.
	pub roles: Vec<PolicyRole>,
	/// SQL condition selecting the existing rows the policy admits.
	#[serde(default)]
	pub using: Option<String>,
	/// SQL condition that new or changed rows must satisfy.
	#[serde(default)]
	pub check: Option<String>,
}

impl RowSecurityPolicy {
	/// A policy without expressions; add at least one before use.
	pub fn new(
		table: impl Into<String>,
		name: impl Into<String>,
		kind: PolicyKind,
		command: PolicyCommand,
		roles: impl IntoIterator<Item = PolicyRole>,
	) -> Self {
		Self {
			table: table.into(),
			name: name.into(),
			kind,
			command,
			roles: roles.into_iter().collect(),
			using: None,
			check: None,
		}
	}

	/// Set the using expression.
	pub fn with_using(mut self, sql: impl Into<String>) -> Self {
		self.using = Some(sql.into());
		self
	}

	/// Set the check expression.
	pub fn with_check(mut self, sql: impl Into<String>) -> Self {
		self.check = Some(sql.into());
		self
	}

	/// Validates the definition without reading migration state.
	pub fn validate(&self) -> Result<()> {
		validate_name(&self.table, "row security policy table")?;
		validate_name(&self.name, "row security policy name")?;
		let label = self.label();
		if self.roles.is_empty() {
			return invalid(format!(
				"{label} must list its roles; use PolicyRole::Public for every role"
			));
		}
		let mut names: Vec<&str> = Vec::new();
		for role in &self.roles {
			if let PolicyRole::Role { name } = role {
				validate_name(name, "row security policy role")?;
				if names.contains(&name.as_str()) {
					return invalid(format!("{label} lists role \"{name}\" more than once"));
				}
				names.push(name);
			}
		}
		let public = self
			.roles
			.iter()
			.filter(|role| matches!(role, PolicyRole::Public))
			.count();
		if public > 1 {
			return invalid(format!("{label} lists PUBLIC more than once"));
		}
		if public == 1 && self.roles.len() > 1 {
			// PostgreSQL keeps only PUBLIC, so the recorded roles would differ.
			return invalid(format!("{label} cannot combine PUBLIC with named roles"));
		}
		for (expression, clause) in [(&self.using, "using"), (&self.check, "check")] {
			if let Some(sql) = expression
				&& (sql.trim().is_empty() || sql.contains('\0'))
			{
				return invalid(format!(
					"{label} {clause} expression must be nonblank and contain no NUL"
				));
			}
		}
		if self.using.is_none() && self.check.is_none() {
			return invalid(format!("{label} needs a using or a check expression"));
		}
		if self.using.is_some() && self.command == PolicyCommand::Insert {
			return invalid(format!(
				"{label} is an INSERT policy and takes no using expression"
			));
		}
		if self.check.is_some()
			&& matches!(self.command, PolicyCommand::Select | PolicyCommand::Delete)
		{
			return invalid(format!(
				"{label} is a {} policy and takes no check expression",
				self.command.sql()
			));
		}
		Ok(())
	}

	fn key(&self) -> (String, String) {
		(self.table.clone(), self.name.clone())
	}

	fn label(&self) -> String {
		format!(
			"row security policy \"{}\" on table \"{}\"",
			self.name, self.table
		)
	}

	fn create_sql(&self) -> String {
		let mut statement = Query::create_policy();
		statement
			.name(Alias::new(&self.name))
			.on_table(Alias::new(&self.table))
			.kind(self.kind.query())
			.command(self.command.query())
			.roles(self.roles.iter().map(PolicyRole::query));
		if let Some(using) = &self.using {
			statement.using(Expr::cust(using.as_str()));
		}
		if let Some(check) = &self.check {
			statement.with_check(Expr::cust(check.as_str()));
		}
		PostgresQueryBuilder::new()
			.build_create_policy(&statement)
			.0
	}

	/// Renders `ALTER POLICY` that turns the recorded policy into `self`.
	fn alter_sql(&self) -> String {
		let mut statement = Query::alter_policy();
		statement
			.name(Alias::new(&self.name))
			.on_table(Alias::new(&self.table))
			.roles(self.roles.iter().map(PolicyRole::query));
		if let Some(using) = &self.using {
			statement.using(Expr::cust(using.as_str()));
		}
		if let Some(check) = &self.check {
			statement.with_check(Expr::cust(check.as_str()));
		}
		PostgresQueryBuilder::new().build_alter_policy(&statement).0
	}

	fn drop_sql(&self) -> String {
		let mut statement = Query::drop_policy();
		statement
			.name(Alias::new(&self.name))
			.on_table(Alias::new(&self.table));
		statement.to_string(PostgresQueryBuilder)
	}

	/// Whether an expression names `identifier`, compared conservatively.
	fn mentions(&self, identifier: &str) -> bool {
		[&self.using, &self.check]
			.into_iter()
			.flatten()
			.any(|sql| sql_mentions_identifier(sql, identifier))
	}
}

/// Whether SQL text names an identifier, erring toward yes.
///
/// Unquoted words match case-insensitively and a double-quoted identifier
/// matches exactly. String literals and comments are not skipped, so a match
/// there also counts.
fn sql_mentions_identifier(sql: &str, identifier: &str) -> bool {
	let quoted = format!("\"{}\"", identifier.replace('"', "\"\""));
	sql.contains(&quoted)
		|| sql
			.split(|character: char| {
				!(character.is_alphanumeric() || character == '_' || character == '$')
			})
			.any(|word| word.eq_ignore_ascii_case(identifier))
}

/// Rejects `Operation::RowSecurity` in `database_only` migrations, because
/// row security validation and exact rollback require `ProjectState` tracking.
pub(crate) fn reject_database_only(migration: &super::Migration) -> Result<()> {
	if migration.database_only
		&& migration
			.operations
			.iter()
			.any(|op| matches!(op, super::Operation::RowSecurity { .. }))
	{
		return Err(MigrationError::InvalidMigration(format!(
			"migration '{}' cannot use Operation::RowSecurity in a database_only migration because row security validation and exact rollback require ProjectState tracking",
			migration.id()
		)));
	}
	Ok(())
}

/// A table's row security flags.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TableRowSecurity {
	/// The table's policies apply.
	pub enabled: bool,
	/// The policies also apply to the table owner.
	pub forced: bool,
}

/// A PostgreSQL row security migration operation.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum RowSecurityOperation {
	/// `CREATE POLICY`.
	#[non_exhaustive]
	CreatePolicy {
		/// Policy to create.
		definition: RowSecurityPolicy,
	},
	/// `ALTER POLICY` replacing the roles and expressions.
	#[non_exhaustive]
	AlterPolicy {
		/// Definition before the change.
		old: RowSecurityPolicy,
		/// Definition after the change.
		new: RowSecurityPolicy,
	},
	/// `DROP POLICY`, carrying the full definition so it can be recreated.
	#[non_exhaustive]
	DropPolicy {
		/// Policy to drop.
		definition: RowSecurityPolicy,
	},
	/// `ALTER TABLE` changing only the row security flags it names.
	#[non_exhaustive]
	SetTableRowSecurity {
		/// Unqualified table.
		table: String,
		/// New enabled flag, if it changes.
		#[serde(default)]
		enabled: Option<bool>,
		/// New forced flag, if it changes.
		#[serde(default)]
		forced: Option<bool>,
	},
}

/// Builder for [`RowSecurityOperation::CreatePolicy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatePolicyBuilder {
	definition: RowSecurityPolicy,
}

impl From<CreatePolicyBuilder> for RowSecurityOperation {
	fn from(builder: CreatePolicyBuilder) -> Self {
		Self::CreatePolicy {
			definition: builder.definition,
		}
	}
}

/// Builder for [`RowSecurityOperation::AlterPolicy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlterPolicyBuilder {
	old: RowSecurityPolicy,
	new: RowSecurityPolicy,
}

impl From<AlterPolicyBuilder> for RowSecurityOperation {
	fn from(builder: AlterPolicyBuilder) -> Self {
		Self::AlterPolicy {
			old: builder.old,
			new: builder.new,
		}
	}
}

/// Builder for [`RowSecurityOperation::DropPolicy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DropPolicyBuilder {
	definition: RowSecurityPolicy,
}

impl From<DropPolicyBuilder> for RowSecurityOperation {
	fn from(builder: DropPolicyBuilder) -> Self {
		Self::DropPolicy {
			definition: builder.definition,
		}
	}
}

/// Builder for [`RowSecurityOperation::SetTableRowSecurity`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetTableRowSecurityBuilder {
	table: String,
	enabled: Option<bool>,
	forced: Option<bool>,
}

impl SetTableRowSecurityBuilder {
	/// Sets whether row security is enabled on the table.
	#[must_use]
	pub fn with_enabled(mut self, enabled: bool) -> Self {
		self.enabled = Some(enabled);
		self
	}

	/// Sets whether row security is forced for the table owner.
	#[must_use]
	pub fn with_forced(mut self, forced: bool) -> Self {
		self.forced = Some(forced);
		self
	}
}

impl From<SetTableRowSecurityBuilder> for RowSecurityOperation {
	fn from(builder: SetTableRowSecurityBuilder) -> Self {
		Self::SetTableRowSecurity {
			table: builder.table,
			enabled: builder.enabled,
			forced: builder.forced,
		}
	}
}

impl RowSecurityOperation {
	/// Starts building a [`RowSecurityOperation::CreatePolicy`] operation.
	#[must_use]
	pub fn create_policy(definition: RowSecurityPolicy) -> CreatePolicyBuilder {
		CreatePolicyBuilder { definition }
	}

	/// Starts building a [`RowSecurityOperation::AlterPolicy`] operation.
	#[must_use]
	pub fn alter_policy(old: RowSecurityPolicy, new: RowSecurityPolicy) -> AlterPolicyBuilder {
		AlterPolicyBuilder { old, new }
	}

	/// Starts building a [`RowSecurityOperation::DropPolicy`] operation.
	#[must_use]
	pub fn drop_policy(definition: RowSecurityPolicy) -> DropPolicyBuilder {
		DropPolicyBuilder { definition }
	}

	/// Starts building a [`RowSecurityOperation::SetTableRowSecurity`] operation.
	#[must_use]
	pub fn set_table_row_security(table: impl Into<String>) -> SetTableRowSecurityBuilder {
		SetTableRowSecurityBuilder {
			table: table.into(),
			enabled: None,
			forced: None,
		}
	}

	/// The table the operation changes.
	pub fn table(&self) -> &str {
		match self {
			Self::CreatePolicy { definition } | Self::DropPolicy { definition } => {
				&definition.table
			}
			Self::AlterPolicy { new, .. } => &new.table,
			Self::SetTableRowSecurity { table, .. } => table,
		}
	}

	/// Validates the operation without reading migration state.
	pub fn validate(&self) -> Result<()> {
		match self {
			Self::CreatePolicy { definition } | Self::DropPolicy { definition } => {
				definition.validate()
			}
			Self::AlterPolicy { old, new } => {
				old.validate()?;
				new.validate()?;
				let label = old.label();
				if old.table != new.table || old.name != new.name {
					return invalid(format!(
						"AlterPolicy cannot rename {label} or move it to another table"
					));
				}
				if old.kind != new.kind || old.command != new.command {
					return invalid(format!(
						"AlterPolicy cannot change the kind or command of {label}; drop and recreate the policy"
					));
				}
				if old.using.is_some() != new.using.is_some()
					|| old.check.is_some() != new.check.is_some()
				{
					// PostgreSQL keeps an omitted expression, so neither direction
					// of this change could be rendered as ALTER POLICY.
					return invalid(format!(
						"AlterPolicy cannot add or remove an expression of {label}; drop and recreate the policy"
					));
				}
				if old == new {
					return invalid(format!("AlterPolicy does not change {label}"));
				}
				Ok(())
			}
			Self::SetTableRowSecurity {
				table,
				enabled,
				forced,
			} => {
				validate_name(table, "row security table")?;
				if enabled.is_none() && forced.is_none() {
					return invalid(format!(
						"SetTableRowSecurity on table \"{table}\" must set enabled, forced, or both"
					));
				}
				Ok(())
			}
		}
	}

	/// Renders the PostgreSQL statement through the structured query builders.
	pub fn to_sql(&self) -> String {
		match self {
			Self::CreatePolicy { definition } => definition.create_sql(),
			Self::AlterPolicy { new, .. } => new.alter_sql(),
			Self::DropPolicy { definition } => definition.drop_sql(),
			Self::SetTableRowSecurity {
				table,
				enabled,
				forced,
			} => {
				let mut statement = Query::alter_table();
				statement.table(Alias::new(table));
				match enabled {
					Some(true) => {
						statement.enable_row_level_security();
					}
					Some(false) => {
						statement.disable_row_level_security();
					}
					None => {}
				}
				match forced {
					Some(true) => {
						statement.force_row_level_security();
					}
					Some(false) => {
						statement.no_force_row_level_security();
					}
					None => {}
				}
				PostgresQueryBuilder::new().build_alter_table(&statement).0
			}
		}
	}

	/// The operation that undoes this one.
	pub fn reverse(&self) -> Self {
		match self {
			Self::CreatePolicy { definition } => Self::DropPolicy {
				definition: definition.clone(),
			},
			Self::DropPolicy { definition } => Self::CreatePolicy {
				definition: definition.clone(),
			},
			Self::AlterPolicy { old, new } => Self::AlterPolicy {
				old: new.clone(),
				new: old.clone(),
			},
			Self::SetTableRowSecurity {
				table,
				enabled,
				forced,
			} => Self::SetTableRowSecurity {
				table: table.clone(),
				enabled: enabled.map(|enabled| !enabled),
				forced: forced.map(|forced| !forced),
			},
		}
	}

	/// Records the operation's effect in the migration state.
	pub(crate) fn state_forwards(&self, state: &mut ProjectState) {
		match self {
			Self::CreatePolicy { definition } => {
				state
					.row_security_policies
					.insert(definition.key(), definition.clone());
			}
			Self::AlterPolicy { new, .. } => {
				state.row_security_policies.insert(new.key(), new.clone());
			}
			Self::DropPolicy { definition } => {
				state.row_security_policies.remove(&definition.key());
			}
			Self::SetTableRowSecurity {
				table,
				enabled,
				forced,
			} => {
				let mut flags = state
					.table_row_security
					.get(table)
					.copied()
					.unwrap_or_default();
				if let Some(enabled) = enabled {
					flags.enabled = *enabled;
				}
				if let Some(forced) = forced {
					flags.forced = *forced;
				}
				if flags == TableRowSecurity::default() {
					state.table_row_security.remove(table);
				} else {
					state.table_row_security.insert(table.clone(), flags);
				}
			}
		}
	}

	/// Validates the operation against the state before it is applied.
	///
	/// A table that the state does not track is accepted only when
	/// `allow_unknown_table` is set, as for partially known history.
	pub(crate) fn validate_for_state(
		&self,
		state: &ProjectState,
		allow_unknown_table: bool,
	) -> Result<()> {
		let table = self.table();
		if !tracks_table(state, table) {
			if allow_unknown_table {
				return Ok(());
			}
			return invalid(format!(
				"row security operation targets unknown table \"{table}\""
			));
		}
		match self {
			Self::CreatePolicy { definition } => {
				if state.row_security_policies.contains_key(&definition.key()) {
					return invalid(format!("{} already exists", definition.label()));
				}
			}
			Self::AlterPolicy {
				old: definition, ..
			}
			| Self::DropPolicy { definition } => {
				if let Some(recorded) = state.row_security_policies.get(&definition.key())
					&& recorded != definition
				{
					return invalid(format!(
						"{} differs from the recorded definition {recorded:?}",
						definition.label()
					));
				}
			}
			Self::SetTableRowSecurity {
				table,
				enabled,
				forced,
			} => {
				let current = state
					.table_row_security
					.get(table)
					.copied()
					.unwrap_or_default();
				for (flag, requested, recorded) in [
					("enabled", enabled, current.enabled),
					("forced", forced, current.forced),
				] {
					if *requested == Some(recorded) {
						return invalid(format!(
							"SetTableRowSecurity on table \"{table}\" sets {flag} to {recorded}, which it already is"
						));
					}
				}
			}
		}
		Ok(())
	}
}

fn tracks_table(state: &ProjectState, table: &str) -> bool {
	state.find_model_by_table(table).is_some()
		|| state.table_row_security.contains_key(table)
		|| state
			.row_security_policies
			.keys()
			.any(|(policy_table, _)| policy_table == table)
}

/// Rejects a column rename that would leave a recorded policy expression stale.
///
/// A policy on another table counts when its expressions name both the table
/// and the column, as a subquery would.
pub(crate) fn validate_column_rename(
	state: &ProjectState,
	table: &str,
	column: &str,
) -> Result<()> {
	let stale = state.row_security_policies.values().find(|policy| {
		policy.mentions(column) && (policy.table == table || policy.mentions(table))
	});
	match stale {
		Some(policy) => invalid(format!(
			"cannot rename column \"{column}\" of table \"{table}\": the expressions of {} name it; drop the policy, rename the column, and create the policy again",
			policy.label()
		)),
		None => Ok(()),
	}
}

/// Rejects a table rename that would leave a recorded policy expression stale.
pub(crate) fn validate_table_rename(state: &ProjectState, table: &str) -> Result<()> {
	match state
		.row_security_policies
		.values()
		.find(|policy| policy.mentions(table))
	{
		Some(policy) => invalid(format!(
			"cannot rename table \"{table}\": the expressions of {} name it; drop the policy, rename the table, and create the policy again",
			policy.label()
		)),
		None => Ok(()),
	}
}

/// Mirrors PostgreSQL dropping a table's policies and row security setting with it.
pub(crate) fn forget_table(state: &mut ProjectState, table: &str) {
	state
		.row_security_policies
		.retain(|(policy_table, _), _| policy_table != table);
	state.table_row_security.remove(table);
}

/// Re-keys a renamed table's policies and row security setting.
pub(crate) fn rename_table(state: &mut ProjectState, old: &str, new: &str) {
	if old == new {
		return;
	}
	let keys: Vec<_> = state
		.row_security_policies
		.keys()
		.filter(|(table, _)| table == old)
		.cloned()
		.collect();
	for key in keys {
		if let Some(mut policy) = state.row_security_policies.remove(&key) {
			policy.table = new.to_string();
			state.row_security_policies.insert(policy.key(), policy);
		}
	}
	if let Some(flags) = state.table_row_security.remove(old) {
		state.table_row_security.insert(new.to_string(), flags);
	}
}

pub(crate) fn validate_backend(dialect: &SqlDialect) -> Result<()> {
	let backend = match dialect {
		SqlDialect::Postgres => return Ok(()),
		SqlDialect::Mysql => "mysql",
		SqlDialect::Sqlite => "sqlite",
		SqlDialect::Cockroachdb => "cockroachdb",
	};
	Err(MigrationError::UnsupportedBackendFeature {
		feature: "PostgreSQL row security",
		backend,
	})
}

fn invalid<T>(message: impl AsRef<str>) -> Result<T> {
	Err(MigrationError::InvalidMigration(message.as_ref().into()))
}

fn validate_name(name: &str, description: &str) -> Result<()> {
	if name.trim().is_empty() || name.contains('\0') {
		return invalid(format!("{description} must be nonblank and contain no NUL"));
	}
	Ok(())
}

mod to_tokens;
pub(crate) use to_tokens::row_security_operation_to_tokens;

#[cfg(test)]
mod tests;
