//! PostgreSQL privilege operations: `GRANT`, `REVOKE`, and default privileges.
//!
//! [`PrivilegeOperation`] moves grants out of hand-written `RunSQL`. Each
//! operation renders one framework-owned `DO` block that first proves the
//! database is in the state the operation expects and then runs the `GRANT`,
//! `REVOKE`, or `ALTER DEFAULT PRIVILEGES` statement. The proof is what makes
//! rollback exact: a rollback never revokes a privilege that existed before the
//! migration, and never grants one that did not.
//!
//! ```
//! use reinhardt_db::migrations::{
//!     ObjectPrivileges, PrivilegeEntry, PrivilegeGrantee, PrivilegeKind, PrivilegeOperation,
//!     PrivilegeTarget,
//! };
//! let grant: PrivilegeOperation = PrivilegeOperation::grant(ObjectPrivileges::new(
//!     PrivilegeTarget::table("agents"),
//!     vec![
//!         PrivilegeEntry::new(PrivilegeKind::Select),
//!         PrivilegeEntry::new(PrivilegeKind::Update).with_columns(vec!["label"]),
//!     ],
//!     vec![PrivilegeGrantee::role("app_server")],
//! ))
//! .into();
//! grant.validate()?;
//! assert!(grant.to_sql().contains(r#"GRANT SELECT, UPDATE ("label") ON TABLE "agents" TO "app_server";"#));
//! assert!(matches!(grant.reverse()?, PrivilegeOperation::Revoke { cascade: false, .. }));
//! # Ok::<(), reinhardt_db::migrations::MigrationError>(())
//! ```
//!
//! # Ownership check
//!
//! Only direct privileges count. A privilege held through `PUBLIC` or through
//! role membership is not removed by `REVOKE`, so the check ignores it. For
//! object privileges, the check reads the ACL entries granted by the object's
//! owner, including the owner's implicit privileges through `acldefault`,
//! because that is the grantor PostgreSQL records when the owner, a member of
//! the owner role, or a superuser runs the statement. The block therefore
//! refuses to run unless the current role is the owner, a member of the owner
//! role, or a superuser. Default privileges are checked against
//! `pg_default_acl` entries granted by each target role; the global scope
//! falls back to `acldefault`, and a schema scope sees only that schema's
//! entry.
//!
//! [`ObjectPrivileges`] and [`DefaultPrivileges`] describe the privilege set
//! that grantees gain or lose:
//!
//! | `grant_option` | `option_only` | Grant requires | Revoke requires |
//! |---|---|---|---|
//! | `false` | `false` | not held | held without grant option |
//! | `true` | `false` | not held | held with grant option |
//! | `true` | `true` | held without grant option | held with grant option |
//!
//! Both table-level grants and table-level revokes also require that the
//! grantee holds no owner-granted column privilege of the same kind, because
//! PostgreSQL removes column privileges together with the table privilege on
//! revoke and rollback could not restore them.
//!
//! # Reverse
//!
//! `Grant` and `Revoke` reverse into each other with the same definition, as do
//! `GrantDefault` and `RevokeDefault`. `Revoke` with `cascade` is irreversible
//! because it also removes privileges that grantees passed on.
//!
//! # Limitations
//!
//! - PostgreSQL only. Other dialects return
//!   [`MigrationError::UnsupportedBackendFeature`].
//! - Operations have no `ProjectState` effect. Rolling back a dropped column or
//!   table does not restore its privileges.
//! - Table and sequence names are unqualified and resolve through the search
//!   path, like every other table operation.
//! - `ALL PRIVILEGES` is not offered: its meaning grows with the server version
//!   (PostgreSQL 17 added `MAINTAIN`), so the check could not list what it
//!   changes. Name each privilege instead.
//! - Function targets and database targets are not supported.
use super::{MigrationError, Result, SqlDialect};
use pg_escape::{quote_identifier, quote_literal};
use reinhardt_query::Query;
use reinhardt_query::backend::{PostgresQueryBuilder, QueryBuilder};
use reinhardt_query::dcl::{DefaultPrivilegeObject, Grantee, Privilege};
use serde::{Deserialize, Serialize};

/// A privilege that a migration grants or revokes.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum PrivilegeKind {
	/// `SELECT` on tables, columns, and sequences.
	Select,
	/// `INSERT` on tables and columns.
	Insert,
	/// `UPDATE` on tables, columns, and sequences.
	Update,
	/// `DELETE` on tables.
	Delete,
	/// `TRUNCATE` on tables.
	Truncate,
	/// `REFERENCES` on tables and columns.
	References,
	/// `TRIGGER` on tables.
	Trigger,
	/// `USAGE` on sequences, schemas, and types.
	Usage,
	/// `CREATE` on schemas.
	Create,
	/// `EXECUTE` on functions; only valid for default privileges.
	Execute,
}

impl PrivilegeKind {
	fn query(self) -> Privilege {
		match self {
			Self::Select => Privilege::Select,
			Self::Insert => Privilege::Insert,
			Self::Update => Privilege::Update,
			Self::Delete => Privilege::Delete,
			Self::Truncate => Privilege::Truncate,
			Self::References => Privilege::References,
			Self::Trigger => Privilege::Trigger,
			Self::Usage => Privilege::Usage,
			Self::Create => Privilege::Create,
			Self::Execute => Privilege::Execute,
		}
	}

	/// The `privilege_type` that `aclexplode` reports for this privilege.
	fn acl_name(self) -> &'static str {
		match self {
			Self::Select => "SELECT",
			Self::Insert => "INSERT",
			Self::Update => "UPDATE",
			Self::Delete => "DELETE",
			Self::Truncate => "TRUNCATE",
			Self::References => "REFERENCES",
			Self::Trigger => "TRIGGER",
			Self::Usage => "USAGE",
			Self::Create => "CREATE",
			Self::Execute => "EXECUTE",
		}
	}

	fn allows_columns(self) -> bool {
		matches!(
			self,
			Self::Select | Self::Insert | Self::Update | Self::References
		)
	}
}

/// The existing object whose privileges an operation changes.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum PrivilegeTarget {
	/// A table, view, materialized view, or foreign table.
	#[non_exhaustive]
	Table {
		/// Unqualified table name.
		name: String,
	},
	/// A sequence.
	#[non_exhaustive]
	Sequence {
		/// Unqualified sequence name.
		name: String,
	},
	/// A schema.
	#[non_exhaustive]
	Schema {
		/// Schema name.
		name: String,
	},
}

impl PrivilegeTarget {
	/// Targets a table, view, materialized view, or foreign table.
	pub fn table(name: impl Into<String>) -> Self {
		Self::Table { name: name.into() }
	}

	/// Targets a sequence.
	pub fn sequence(name: impl Into<String>) -> Self {
		Self::Sequence { name: name.into() }
	}

	/// Targets a schema.
	pub fn schema(name: impl Into<String>) -> Self {
		Self::Schema { name: name.into() }
	}

	/// The target's name.
	pub fn name(&self) -> &str {
		match self {
			Self::Table { name } | Self::Sequence { name } | Self::Schema { name } => name,
		}
	}

	fn noun(&self) -> &'static str {
		match self {
			Self::Table { .. } => "table",
			Self::Sequence { .. } => "sequence",
			Self::Schema { .. } => "schema",
		}
	}

	fn allows(&self, privilege: PrivilegeKind) -> bool {
		use PrivilegeKind::*;
		match self {
			Self::Table { .. } => matches!(
				privilege,
				Select | Insert | Update | Delete | Truncate | References | Trigger
			),
			Self::Sequence { .. } => matches!(privilege, Usage | Select | Update),
			Self::Schema { .. } => matches!(privilege, Usage | Create),
		}
	}

	fn describe(&self) -> String {
		format!("{} \"{}\"", self.noun(), self.name())
	}
}

/// A role that gains or loses privileges.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum PrivilegeGrantee {
	/// A named role.
	#[non_exhaustive]
	Role {
		/// Role name.
		name: String,
	},
	/// Every role, including roles created later.
	Public,
}

impl PrivilegeGrantee {
	/// A named role.
	pub fn role(name: impl Into<String>) -> Self {
		Self::Role { name: name.into() }
	}

	fn query(&self) -> Grantee {
		match self {
			Self::Role { name } => Grantee::role(name.clone()),
			Self::Public => Grantee::Public,
		}
	}

	fn describe(&self) -> String {
		match self {
			Self::Role { name } => format!("role \"{name}\""),
			Self::Public => "PUBLIC".to_string(),
		}
	}

	fn validate(&self) -> Result<()> {
		if let Self::Role { name } = self {
			validate_name(name, "grantee role name")?;
			if name == "public" {
				return invalid("use PrivilegeGrantee::Public instead of a role named \"public\"");
			}
		}
		Ok(())
	}
}

/// A privilege on an object, optionally limited to columns.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrivilegeEntry {
	/// The privilege.
	pub privilege: PrivilegeKind,
	/// Columns the privilege is limited to; `None` for a table privilege.
	#[serde(default)]
	pub columns: Option<Vec<String>>,
}

impl PrivilegeEntry {
	/// A privilege on the whole object.
	pub fn new(privilege: PrivilegeKind) -> Self {
		Self {
			privilege,
			columns: None,
		}
	}

	/// Limits the privilege to `columns` of a table.
	pub fn with_columns<I, S>(mut self, columns: I) -> Self
	where
		I: IntoIterator<Item = S>,
		S: Into<String>,
	{
		self.columns = Some(columns.into_iter().map(Into::into).collect());
		self
	}
}

impl From<PrivilegeKind> for PrivilegeEntry {
	fn from(privilege: PrivilegeKind) -> Self {
		Self::new(privilege)
	}
}

/// Privileges on one existing object that grantees gain or lose.
///
/// The same definition describes a grant and the revoke that undoes it.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectPrivileges {
	/// The object.
	pub target: PrivilegeTarget,
	/// The privileges, each listed once.
	pub privileges: Vec<PrivilegeEntry>,
	/// The roles that gain or lose the privileges.
	pub grantees: Vec<PrivilegeGrantee>,
	/// Whether the set includes the grant option.
	#[serde(default)]
	pub grant_option: bool,
	/// Whether only the grant option changes, for grantees that keep the
	/// privileges themselves. Requires `grant_option`.
	#[serde(default)]
	pub option_only: bool,
}

impl ObjectPrivileges {
	/// Describes `privileges` on `target` for `grantees`, without the grant option.
	pub fn new<P, PE, G>(target: PrivilegeTarget, privileges: P, grantees: G) -> Self
	where
		P: IntoIterator<Item = PE>,
		PE: Into<PrivilegeEntry>,
		G: IntoIterator<Item = PrivilegeGrantee>,
	{
		Self {
			target,
			privileges: privileges.into_iter().map(Into::into).collect(),
			grantees: grantees.into_iter().collect(),
			grant_option: false,
			option_only: false,
		}
	}

	/// Includes the grant option (`WITH GRANT OPTION` / revoke with the option held).
	pub fn with_grant_option(mut self, grant_option: bool) -> Self {
		self.grant_option = grant_option;
		self
	}

	/// Changes only the grant option (`WITH GRANT OPTION` for current holders /
	/// `GRANT OPTION FOR`).
	pub fn with_option_only(mut self, option_only: bool) -> Self {
		self.option_only = option_only;
		self
	}

	/// Validates the definition before SQL planning.
	pub fn validate(&self) -> Result<()> {
		validate_name(self.target.name(), "privilege target name")?;
		if self.privileges.is_empty() {
			return invalid("a privilege operation must list at least one privilege");
		}
		let mut seen = Vec::with_capacity(self.privileges.len());
		for entry in &self.privileges {
			if seen.contains(&entry.privilege) {
				return invalid(format!(
					"privilege {} is listed more than once",
					entry.privilege.acl_name()
				));
			}
			seen.push(entry.privilege);
			if !self.target.allows(entry.privilege) {
				return invalid(format!(
					"privilege {} is not valid on a {}",
					entry.privilege.acl_name(),
					self.target.noun()
				));
			}
			let Some(columns) = &entry.columns else {
				continue;
			};
			if !matches!(self.target, PrivilegeTarget::Table { .. }) {
				return invalid("column privileges are only valid on tables");
			}
			if !entry.privilege.allows_columns() {
				return invalid(format!(
					"privilege {} cannot be limited to columns; only SELECT, INSERT, UPDATE and REFERENCES can",
					entry.privilege.acl_name()
				));
			}
			if columns.is_empty() {
				return invalid(format!(
					"column privilege {} must list at least one column",
					entry.privilege.acl_name()
				));
			}
			for (index, column) in columns.iter().enumerate() {
				validate_name(column, "column name")?;
				if columns[..index].contains(column) {
					return invalid(format!("column \"{column}\" is listed more than once"));
				}
			}
		}
		validate_grantees(&self.grantees, self.grant_option)?;
		validate_option_only(self.grant_option, self.option_only)
	}
}

/// The kind of objects whose default privileges change.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DefaultPrivilegeTarget {
	/// Tables, views, and foreign tables.
	Tables,
	/// Sequences.
	Sequences,
	/// Functions and procedures.
	Functions,
	/// Types and domains.
	Types,
	/// Schemas.
	Schemas,
}

impl DefaultPrivilegeTarget {
	fn query(self) -> DefaultPrivilegeObject {
		match self {
			Self::Tables => DefaultPrivilegeObject::Tables,
			Self::Sequences => DefaultPrivilegeObject::Sequences,
			Self::Functions => DefaultPrivilegeObject::Functions,
			Self::Types => DefaultPrivilegeObject::Types,
			Self::Schemas => DefaultPrivilegeObject::Schemas,
		}
	}

	/// `pg_default_acl.defaclobjtype` and the matching `acldefault` code.
	fn catalog_codes(self) -> (&'static str, &'static str) {
		match self {
			Self::Tables => ("r", "r"),
			Self::Sequences => ("S", "s"),
			Self::Functions => ("f", "f"),
			Self::Types => ("T", "T"),
			Self::Schemas => ("n", "n"),
		}
	}

	fn noun(self) -> &'static str {
		match self {
			Self::Tables => "tables",
			Self::Sequences => "sequences",
			Self::Functions => "functions",
			Self::Types => "types",
			Self::Schemas => "schemas",
		}
	}

	fn allows(self, privilege: PrivilegeKind) -> bool {
		use PrivilegeKind::*;
		match self {
			Self::Tables => matches!(
				privilege,
				Select | Insert | Update | Delete | Truncate | References | Trigger
			),
			Self::Sequences => matches!(privilege, Usage | Select | Update),
			Self::Functions => privilege == Execute,
			Self::Types => privilege == Usage,
			Self::Schemas => matches!(privilege, Usage | Create),
		}
	}
}

/// Default privileges that grantees gain or lose on objects that target roles
/// create later.
///
/// The same definition describes a grant and the revoke that undoes it.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefaultPrivileges {
	/// Roles whose new objects receive the defaults; at least one is required,
	/// because defaults bound to the migrating role would replay differently
	/// under another login.
	pub target_roles: Vec<String>,
	/// Schemas the defaults are limited to; empty for the global defaults.
	#[serde(default)]
	pub schemas: Vec<String>,
	/// The kind of objects.
	pub object: DefaultPrivilegeTarget,
	/// The privileges, each listed once.
	pub privileges: Vec<PrivilegeKind>,
	/// The roles that gain or lose the privileges.
	pub grantees: Vec<PrivilegeGrantee>,
	/// Whether the set includes the grant option.
	#[serde(default)]
	pub grant_option: bool,
	/// Whether only the grant option changes. Requires `grant_option`.
	#[serde(default)]
	pub option_only: bool,
}

impl DefaultPrivileges {
	/// Describes global default `privileges` on `object` for `grantees`.
	pub fn new<R, S, P, G>(
		target_roles: R,
		object: DefaultPrivilegeTarget,
		privileges: P,
		grantees: G,
	) -> Self
	where
		R: IntoIterator<Item = S>,
		S: Into<String>,
		P: IntoIterator<Item = PrivilegeKind>,
		G: IntoIterator<Item = PrivilegeGrantee>,
	{
		Self {
			target_roles: target_roles.into_iter().map(Into::into).collect(),
			schemas: Vec::new(),
			object,
			privileges: privileges.into_iter().collect(),
			grantees: grantees.into_iter().collect(),
			grant_option: false,
			option_only: false,
		}
	}

	/// Limits the defaults to `schemas`.
	pub fn with_schemas<I, S>(mut self, schemas: I) -> Self
	where
		I: IntoIterator<Item = S>,
		S: Into<String>,
	{
		self.schemas = schemas.into_iter().map(Into::into).collect();
		self
	}

	/// Includes the grant option.
	pub fn with_grant_option(mut self, grant_option: bool) -> Self {
		self.grant_option = grant_option;
		self
	}

	/// Changes only the grant option.
	pub fn with_option_only(mut self, option_only: bool) -> Self {
		self.option_only = option_only;
		self
	}

	/// Validates the definition before SQL planning.
	pub fn validate(&self) -> Result<()> {
		if self.target_roles.is_empty() {
			return invalid("default privileges must name at least one target role");
		}
		validate_unique_names(&self.target_roles, "target role name")?;
		validate_unique_names(&self.schemas, "schema name")?;
		if self.object == DefaultPrivilegeTarget::Schemas && !self.schemas.is_empty() {
			return invalid("default privileges on schemas cannot be limited to schemas");
		}
		if self.privileges.is_empty() {
			return invalid("a privilege operation must list at least one privilege");
		}
		for (index, privilege) in self.privileges.iter().enumerate() {
			if self.privileges[..index].contains(privilege) {
				return invalid(format!(
					"privilege {} is listed more than once",
					privilege.acl_name()
				));
			}
			if !self.object.allows(*privilege) {
				return invalid(format!(
					"privilege {} is not valid for default privileges on {}",
					privilege.acl_name(),
					self.object.noun()
				));
			}
		}
		validate_grantees(&self.grantees, self.grant_option)?;
		validate_option_only(self.grant_option, self.option_only)
	}
}

/// A privilege change on PostgreSQL.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum PrivilegeOperation {
	/// Grants privileges on an existing object.
	#[non_exhaustive]
	Grant {
		/// The privileges that grantees gain.
		definition: ObjectPrivileges,
	},
	/// Revokes privileges on an existing object.
	#[non_exhaustive]
	Revoke {
		/// The privileges that grantees lose.
		definition: ObjectPrivileges,
		/// Whether privileges that grantees passed on are revoked too; irreversible.
		#[serde(default)]
		cascade: bool,
	},
	/// Grants default privileges.
	#[non_exhaustive]
	GrantDefault {
		/// The default privileges that grantees gain.
		definition: DefaultPrivileges,
	},
	/// Revokes default privileges.
	#[non_exhaustive]
	RevokeDefault {
		/// The default privileges that grantees lose.
		definition: DefaultPrivileges,
	},
}

/// Builder for [`PrivilegeOperation::Grant`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrantPrivilegeBuilder {
	definition: ObjectPrivileges,
}

impl From<GrantPrivilegeBuilder> for PrivilegeOperation {
	fn from(builder: GrantPrivilegeBuilder) -> Self {
		Self::Grant {
			definition: builder.definition,
		}
	}
}

/// Builder for [`PrivilegeOperation::Revoke`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevokePrivilegeBuilder {
	definition: ObjectPrivileges,
	cascade: bool,
}

impl RevokePrivilegeBuilder {
	/// Sets whether dependent privileges are revoked with `CASCADE`.
	#[must_use]
	pub fn with_cascade(mut self, cascade: bool) -> Self {
		self.cascade = cascade;
		self
	}
}

impl From<RevokePrivilegeBuilder> for PrivilegeOperation {
	fn from(builder: RevokePrivilegeBuilder) -> Self {
		Self::Revoke {
			definition: builder.definition,
			cascade: builder.cascade,
		}
	}
}

/// Builder for [`PrivilegeOperation::GrantDefault`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrantDefaultPrivilegeBuilder {
	definition: DefaultPrivileges,
}

impl From<GrantDefaultPrivilegeBuilder> for PrivilegeOperation {
	fn from(builder: GrantDefaultPrivilegeBuilder) -> Self {
		Self::GrantDefault {
			definition: builder.definition,
		}
	}
}

/// Builder for [`PrivilegeOperation::RevokeDefault`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevokeDefaultPrivilegeBuilder {
	definition: DefaultPrivileges,
}

impl From<RevokeDefaultPrivilegeBuilder> for PrivilegeOperation {
	fn from(builder: RevokeDefaultPrivilegeBuilder) -> Self {
		Self::RevokeDefault {
			definition: builder.definition,
		}
	}
}

impl PrivilegeOperation {
	/// Starts building a [`PrivilegeOperation::Grant`] operation.
	#[must_use]
	pub fn grant(definition: ObjectPrivileges) -> GrantPrivilegeBuilder {
		GrantPrivilegeBuilder { definition }
	}

	/// Starts building a [`PrivilegeOperation::Revoke`] operation.
	#[must_use]
	pub fn revoke(definition: ObjectPrivileges) -> RevokePrivilegeBuilder {
		RevokePrivilegeBuilder {
			definition,
			cascade: false,
		}
	}

	/// Starts building a [`PrivilegeOperation::GrantDefault`] operation.
	#[must_use]
	pub fn grant_default(definition: DefaultPrivileges) -> GrantDefaultPrivilegeBuilder {
		GrantDefaultPrivilegeBuilder { definition }
	}

	/// Starts building a [`PrivilegeOperation::RevokeDefault`] operation.
	#[must_use]
	pub fn revoke_default(definition: DefaultPrivileges) -> RevokeDefaultPrivilegeBuilder {
		RevokeDefaultPrivilegeBuilder { definition }
	}

	/// Validates the operation before SQL planning.
	pub fn validate(&self) -> Result<()> {
		match self {
			Self::Grant { definition } | Self::Revoke { definition, .. } => definition.validate(),
			Self::GrantDefault { definition } | Self::RevokeDefault { definition } => {
				definition.validate()
			}
		}
	}

	/// Produces the inverse operation, or rejects a cascading revoke.
	pub fn reverse(&self) -> Result<Self> {
		Ok(match self {
			Self::Grant { definition } => Self::Revoke {
				definition: definition.clone(),
				cascade: false,
			},
			Self::Revoke {
				definition,
				cascade: false,
			} => Self::Grant {
				definition: definition.clone(),
			},
			Self::Revoke { definition, .. } => {
				return Err(MigrationError::IrreversibleError(format!(
					"REVOKE ... CASCADE on {} also removes privileges that grantees passed on, which cannot be restored",
					definition.target.describe()
				)));
			}
			Self::GrantDefault { definition } => Self::RevokeDefault {
				definition: definition.clone(),
			},
			Self::RevokeDefault { definition } => Self::GrantDefault {
				definition: definition.clone(),
			},
		})
	}

	/// Renders the checked `DO` block for PostgreSQL.
	///
	/// Call [`Self::validate`] first; an invalid operation renders SQL that
	/// PostgreSQL rejects.
	pub fn to_sql(&self) -> String {
		let mut block = CheckBlock::default();
		match self {
			Self::Grant { definition } => {
				block.object_checks(definition, Change::Grant);
				block.as_owner(&definition.target, grant_sql(definition));
			}
			Self::Revoke {
				definition,
				cascade,
			} => {
				block.object_checks(definition, Change::Revoke);
				block.as_owner(&definition.target, revoke_sql(definition, *cascade));
			}
			Self::GrantDefault { definition } => {
				block.default_checks(definition, Change::Grant);
				block.statement(default_sql(definition, Change::Grant));
			}
			Self::RevokeDefault { definition } => {
				block.default_checks(definition, Change::Revoke);
				block.statement(default_sql(definition, Change::Revoke));
			}
		}
		block.render()
	}
}

/// Rejects privilege operations on every backend except PostgreSQL.
pub(crate) fn validate_backend(dialect: &SqlDialect) -> Result<()> {
	let backend = match dialect {
		SqlDialect::Postgres => return Ok(()),
		SqlDialect::Mysql => "mysql",
		SqlDialect::Sqlite => "sqlite",
		SqlDialect::Cockroachdb => "cockroachdb",
	};
	Err(MigrationError::UnsupportedBackendFeature {
		feature: "PostgreSQL privilege operations",
		backend,
	})
}

fn invalid<T>(message: impl AsRef<str>) -> Result<T> {
	Err(MigrationError::InvalidMigration(message.as_ref().into()))
}

fn validate_name(name: &str, description: &str) -> Result<()> {
	if name.is_empty() || name.contains('\0') {
		return invalid(format!("{description} must be nonempty and contain no NUL"));
	}
	Ok(())
}

fn validate_unique_names(names: &[String], description: &str) -> Result<()> {
	for (index, name) in names.iter().enumerate() {
		validate_name(name, description)?;
		if names[..index].contains(name) {
			return invalid(format!("{description} \"{name}\" is listed more than once"));
		}
	}
	Ok(())
}

fn validate_grantees(grantees: &[PrivilegeGrantee], grant_option: bool) -> Result<()> {
	if grantees.is_empty() {
		return invalid("a privilege operation must list at least one grantee");
	}
	for (index, grantee) in grantees.iter().enumerate() {
		grantee.validate()?;
		if grantees[..index].contains(grantee) {
			return invalid(format!("{} is listed more than once", grantee.describe()));
		}
	}
	if grant_option && grantees.contains(&PrivilegeGrantee::Public) {
		return invalid("the grant option can only be granted to roles, not PUBLIC");
	}
	Ok(())
}

fn validate_option_only(grant_option: bool, option_only: bool) -> Result<()> {
	if option_only && !grant_option {
		return invalid("option_only requires grant_option");
	}
	Ok(())
}

fn grant_sql(definition: &ObjectPrivileges) -> String {
	let mut statement = Query::grant();
	for entry in &definition.privileges {
		statement = match &entry.columns {
			Some(columns) => {
				statement.privilege_on_columns(entry.privilege.query(), columns.iter().cloned())
			}
			None => statement.privilege(entry.privilege.query()),
		};
	}
	statement = match &definition.target {
		PrivilegeTarget::Table { name } => statement.on_table(name.clone()),
		PrivilegeTarget::Sequence { name } => statement.on_sequence(name.clone()),
		PrivilegeTarget::Schema { name } => statement.on_schema(name.clone()),
	};
	for grantee in &definition.grantees {
		statement = statement.grantee(grantee.query());
	}
	let statement = statement.with_grant_option(definition.grant_option);
	PostgresQueryBuilder::new().build_grant(&statement).0
}

fn revoke_sql(definition: &ObjectPrivileges, cascade: bool) -> String {
	let mut statement = Query::revoke();
	for entry in &definition.privileges {
		statement = match &entry.columns {
			Some(columns) => {
				statement.privilege_on_columns(entry.privilege.query(), columns.iter().cloned())
			}
			None => statement.privilege(entry.privilege.query()),
		};
	}
	statement = match &definition.target {
		PrivilegeTarget::Table { name } => statement.from_table(name.clone()),
		PrivilegeTarget::Sequence { name } => statement.from_sequence(name.clone()),
		PrivilegeTarget::Schema { name } => statement.from_schema(name.clone()),
	};
	for grantee in &definition.grantees {
		statement = statement.grantee(grantee.query());
	}
	let statement = statement
		.grant_option_for(definition.option_only)
		.cascade(cascade);
	PostgresQueryBuilder::new().build_revoke(&statement).0
}

fn default_sql(definition: &DefaultPrivileges, change: Change) -> String {
	let mut statement = Query::alter_default_privileges();
	for role in &definition.target_roles {
		statement = statement.for_role(role.clone());
	}
	for schema in &definition.schemas {
		statement = statement.in_schema(schema.clone());
	}
	let privileges = definition
		.privileges
		.iter()
		.map(|privilege| privilege.query());
	statement = match change {
		Change::Grant => statement
			.grant(privileges)
			.with_grant_option(definition.grant_option),
		Change::Revoke => statement
			.revoke(privileges)
			.grant_option_for(definition.option_only),
	};
	statement = statement.on(definition.object.query());
	for grantee in &definition.grantees {
		statement = statement.grantee(grantee.query());
	}
	PostgresQueryBuilder::new()
		.build_alter_default_privileges(&statement)
		.0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
	Grant,
	Revoke,
}

/// The state a grantee must be in before the operation runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Expected {
	/// The grantee holds none of the privileges.
	NotHeld,
	/// The grantee holds every privilege, with the given grant-option flag.
	Held { grantable: bool },
}

impl Expected {
	fn for_change(change: Change, grant_option: bool, option_only: bool) -> Self {
		match (change, option_only) {
			(Change::Grant, false) => Self::NotHeld,
			(Change::Grant, true) => Self::Held { grantable: false },
			(Change::Revoke, _) => Self::Held {
				grantable: grant_option,
			},
		}
	}
}

/// A `DO` block that checks the expected privilege state, then runs one statement.
#[derive(Default)]
struct CheckBlock {
	body: Vec<String>,
}

impl CheckBlock {
	fn line(&mut self, line: String) {
		self.body.push(line);
	}

	fn fail_if(&mut self, condition: &str, message: &str) {
		self.line(format!(
			"IF {condition} THEN RAISE EXCEPTION USING MESSAGE = {}; END IF;",
			quote_literal(message)
		));
	}

	fn statement(&mut self, sql: String) {
		self.line(format!("{sql};"));
	}

	/// Loads `reinhardt_grantee` with the grantee's role OID (0 for PUBLIC).
	fn load_grantee(&mut self, grantee: &PrivilegeGrantee) {
		match grantee {
			PrivilegeGrantee::Role { name } => {
				self.line(format!(
					"reinhardt_grantee := (SELECT oid FROM pg_roles WHERE rolname = {});",
					quote_literal(name)
				));
				self.fail_if(
					"reinhardt_grantee IS NULL",
					&format!("role \"{name}\" does not exist"),
				);
			}
			PrivilegeGrantee::Public => self.line("reinhardt_grantee := 0;".to_string()),
		}
	}

	/// Fails unless the grantee is in `expected` for `privilege` in `acl`,
	/// counting only entries granted by `grantor`.
	fn expect_state(
		&mut self,
		acl: &str,
		grantor: &str,
		privilege: PrivilegeKind,
		expected: Expected,
		subject: &str,
		grantee: &PrivilegeGrantee,
	) {
		let entries = format!(
			"SELECT 1 FROM aclexplode({acl}) a WHERE a.grantor = {grantor} AND a.grantee = reinhardt_grantee AND a.privilege_type = {}",
			quote_literal(privilege.acl_name())
		);
		let privilege_name = privilege.acl_name();
		let grantee = grantee.describe();
		match expected {
			Expected::NotHeld => self.fail_if(
				&format!("EXISTS ({entries})"),
				&format!("{grantee} already holds {privilege_name} on {subject}"),
			),
			Expected::Held { grantable } => {
				let (flag, option) = if grantable {
					("a.is_grantable", "with")
				} else {
					("NOT a.is_grantable", "without")
				};
				self.fail_if(
					&format!("NOT EXISTS ({entries} AND {flag})"),
					&format!(
						"{grantee} does not hold {privilege_name} on {subject} {option} grant option"
					),
				);
			}
		}
	}

	// PostgreSQL requires GRANTED BY to name the current role. Without a
	// role switch a member with a direct grant option can become the grantor
	// instead of the owner whose ACL we checked. SET LOCAL is rolled back on
	// error. Restore even an existing SET ROLE on the successful path.
	fn as_owner(&mut self, target: &PrivilegeTarget, sql: String) {
		self.line("DECLARE reinhardt_previous_role text := current_setting('role');".into());
		self.line("BEGIN".into());
		self.line("PERFORM set_config('role', (SELECT rolname FROM pg_roles WHERE oid = reinhardt_owner), true);".into());
		// Switching roles can change the effective search path (including $user).
		if !matches!(target, PrivilegeTarget::Schema { .. }) {
			self.fail_if(
				"pg_table_is_visible(reinhardt_target) IS NOT TRUE",
				"privilege target is not visible as its owner",
			);
		}
		self.statement(sql);
		self.line("PERFORM set_config('role', reinhardt_previous_role, true);".into());
		self.line("END;".into());
	}

	fn object_checks(&mut self, definition: &ObjectPrivileges, change: Change) {
		let target = &definition.target;
		let subject = target.describe();
		match target {
			PrivilegeTarget::Table { name } | PrivilegeTarget::Sequence { name } => {
				let (relkinds, acl_code) = match target {
					PrivilegeTarget::Table { .. } => ("('r', 'p', 'v', 'm', 'f')", "r"),
					_ => ("('S')", "s"),
				};
				self.line(format!(
					"SELECT c.oid, c.relowner, coalesce(c.relacl, acldefault('{acl_code}', c.relowner)) INTO reinhardt_target, reinhardt_owner, reinhardt_acl FROM pg_class c WHERE c.oid = to_regclass({}) AND c.relkind IN {relkinds};",
					quote_literal(&quote_identifier(name))
				));
			}
			PrivilegeTarget::Schema { name } => {
				self.line(format!(
					"SELECT n.oid, n.nspowner, coalesce(n.nspacl, acldefault('n', n.nspowner)) INTO reinhardt_target, reinhardt_owner, reinhardt_acl FROM pg_namespace n WHERE n.nspname = {};",
					quote_literal(name)
				));
			}
		}
		self.fail_if(
			"reinhardt_target IS NULL",
			&format!("{subject} does not exist"),
		);
		self.fail_if(
			"NOT pg_has_role(current_user, reinhardt_owner, 'USAGE')",
			&format!(
				"privilege operations on {subject} must run as its owner, a member of the owner role, or a superuser"
			),
		);
		for entry in &definition.privileges {
			let Some(columns) = &entry.columns else {
				continue;
			};
			for column in columns {
				self.fail_if(
					&format!(
						"NOT EXISTS (SELECT 1 FROM pg_attribute t WHERE {})",
						column_filter(column)
					),
					&format!("column \"{column}\" of {subject} does not exist"),
				);
			}
		}
		let expected =
			Expected::for_change(change, definition.grant_option, definition.option_only);
		for grantee in &definition.grantees {
			self.load_grantee(grantee);
			for entry in &definition.privileges {
				match &entry.columns {
					None => {
						self.expect_state(
							"reinhardt_acl",
							"reinhardt_owner",
							entry.privilege,
							expected,
							&subject,
							grantee,
						);
						if matches!(target, PrivilegeTarget::Table { .. })
							&& entry.privilege.allows_columns()
						{
							let reason = match change {
								Change::Grant => {
									"which rolling back the table grant would also remove"
								}
								Change::Revoke => {
									"which revoking the table privilege would also remove"
								}
							};
							self.fail_if(
								&format!(
									"EXISTS (SELECT 1 FROM pg_attribute t, aclexplode(t.attacl) a WHERE t.attrelid = reinhardt_target AND t.attnum > 0 AND NOT t.attisdropped AND a.grantor = reinhardt_owner AND a.grantee = reinhardt_grantee AND a.privilege_type = {})",
									quote_literal(entry.privilege.acl_name())
								),
								&format!(
									"{} holds column {} privileges on {subject}, {reason}",
									grantee.describe(),
									entry.privilege.acl_name()
								),
							);
						}
					}
					Some(columns) => {
						for column in columns {
							self.expect_state(
								&format!(
									"(SELECT t.attacl FROM pg_attribute t WHERE {})",
									column_filter(column)
								),
								"reinhardt_owner",
								entry.privilege,
								expected,
								&format!("column \"{column}\" of {subject}"),
								grantee,
							);
						}
					}
				}
			}
		}
	}

	fn default_checks(&mut self, definition: &DefaultPrivileges, change: Change) {
		let (object_type, acl_code) = definition.object.catalog_codes();
		let expected =
			Expected::for_change(change, definition.grant_option, definition.option_only);
		for role in &definition.target_roles {
			self.line(format!(
				"reinhardt_owner := (SELECT oid FROM pg_roles WHERE rolname = {});",
				quote_literal(role)
			));
			self.fail_if(
				"reinhardt_owner IS NULL",
				&format!("role \"{role}\" does not exist"),
			);
			let scopes: Vec<Option<&String>> = if definition.schemas.is_empty() {
				vec![None]
			} else {
				definition.schemas.iter().map(Some).collect()
			};
			for scope in scopes {
				let subject = match scope {
					Some(schema) => format!(
						"default privileges of role \"{role}\" on {} in schema \"{schema}\"",
						definition.object.noun()
					),
					None => format!(
						"default privileges of role \"{role}\" on {}",
						definition.object.noun()
					),
				};
				match scope {
					Some(schema) => {
						self.line(format!(
							"reinhardt_target := (SELECT oid FROM pg_namespace WHERE nspname = {});",
							quote_literal(schema)
						));
						self.fail_if(
							"reinhardt_target IS NULL",
							&format!("schema \"{schema}\" does not exist"),
						);
						// No entry means no schema defaults. aclexplode is strict, so
						// NULL yields no rows; an empty array literal would be rejected
						// as zero-dimensional.
						self.line(format!(
							"reinhardt_acl := (SELECT defaclacl FROM pg_default_acl WHERE defaclrole = reinhardt_owner AND defaclnamespace = reinhardt_target AND defaclobjtype = '{object_type}');"
						));
					}
					None => self.line(format!(
						"reinhardt_acl := coalesce((SELECT defaclacl FROM pg_default_acl WHERE defaclrole = reinhardt_owner AND defaclnamespace = 0 AND defaclobjtype = '{object_type}'), acldefault('{acl_code}', reinhardt_owner));"
					)),
				}
				for grantee in &definition.grantees {
					self.load_grantee(grantee);
					for privilege in &definition.privileges {
						self.expect_state(
							"reinhardt_acl",
							"reinhardt_owner",
							*privilege,
							expected,
							&subject,
							grantee,
						);
					}
				}
			}
		}
	}

	fn render(&self) -> String {
		let body = self
			.body
			.iter()
			.map(|line| format!("\t{line}\n"))
			.collect::<String>();
		let mut tag = "reinhardt_privileges".to_string();
		while body.contains(&format!("${tag}$")) {
			tag.push('_');
		}
		format!(
			"DO ${tag}$\nDECLARE\n\treinhardt_target oid;\n\treinhardt_owner oid;\n\treinhardt_acl aclitem[];\n\treinhardt_grantee oid;\nBEGIN\n{body}END\n${tag}$;"
		)
	}
}

/// A `pg_attribute t` filter selecting the live column of the target table.
fn column_filter(column: &str) -> String {
	format!(
		"t.attrelid = reinhardt_target AND t.attname = {} AND t.attnum > 0 AND NOT t.attisdropped",
		quote_literal(column)
	)
}

mod to_tokens;

#[cfg(test)]
mod tests;
