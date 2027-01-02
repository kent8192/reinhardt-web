//! ALTER DEFAULT PRIVILEGES statement builder (PostgreSQL)

use super::{Grantee, ObjectType, Privilege, RoleSpecification};
use crate::types::{DynIden, IntoIden};

/// Kind of objects whose default privileges are altered
///
/// PostgreSQL treats `ROUTINES` as a synonym of `FUNCTIONS`, so there is no
/// separate variant for it.
///
/// # Examples
///
/// ```
/// use reinhardt_query::dcl::DefaultPrivilegeObject;
///
/// assert_eq!(DefaultPrivilegeObject::Tables.as_sql(), "TABLES");
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DefaultPrivilegeObject {
	/// Tables, including views and foreign tables
	Tables,
	/// Sequences
	Sequences,
	/// Functions, including procedures and aggregates
	Functions,
	/// Types, including domains
	Types,
	/// Schemas
	Schemas,
}

impl DefaultPrivilegeObject {
	/// Returns the SQL keyword for this object kind
	pub fn as_sql(&self) -> &'static str {
		match self {
			Self::Tables => "TABLES",
			Self::Sequences => "SEQUENCES",
			Self::Functions => "FUNCTIONS",
			Self::Types => "TYPES",
			Self::Schemas => "SCHEMAS",
		}
	}

	/// Returns the object type whose privileges this kind accepts
	pub fn object_type(&self) -> ObjectType {
		match self {
			Self::Tables => ObjectType::Table,
			Self::Sequences => ObjectType::Sequence,
			Self::Functions => ObjectType::Function,
			Self::Types => ObjectType::Type,
			Self::Schemas => ObjectType::Schema,
		}
	}
}

/// The abbreviated GRANT or REVOKE of an ALTER DEFAULT PRIVILEGES statement
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DefaultPrivilegeAction {
	/// `GRANT … TO …`
	Grant {
		/// Whether to add `WITH GRANT OPTION`
		with_grant_option: bool,
	},
	/// `REVOKE … FROM …`
	Revoke {
		/// Whether to revoke only the grant option (`GRANT OPTION FOR`)
		grant_option_for: bool,
		/// Whether to add `CASCADE`
		cascade: bool,
	},
}

/// ALTER DEFAULT PRIVILEGES statement builder
///
/// Default privileges are attached to objects when a target role creates
/// them; they never change objects that already exist. The target role is the
/// role that creates the objects, not their owner, and defaults set for a role
/// do not apply to objects created by its members. Without `for_role`, the
/// statement alters the defaults of the current role.
///
/// This statement is PostgreSQL-specific. CockroachDB accepts it except for
/// `FUNCTIONS`; MySQL and SQLite have no equivalent.
///
/// # Examples
///
/// ```
/// use reinhardt_query::backend::{PostgresQueryBuilder, QueryBuilder};
/// use reinhardt_query::dcl::{DefaultPrivilegeObject, Privilege};
/// use reinhardt_query::Query;
///
/// let stmt = Query::alter_default_privileges()
///     .for_role("app_owner")
///     .in_schema("public")
///     .grant([Privilege::Select, Privilege::Insert])
///     .on(DefaultPrivilegeObject::Tables)
///     .to("app_server");
///
/// let (sql, _) = PostgresQueryBuilder::new().build_alter_default_privileges(&stmt);
/// assert_eq!(
///     sql,
///     r#"ALTER DEFAULT PRIVILEGES FOR ROLE "app_owner" IN SCHEMA "public" GRANT SELECT, INSERT ON TABLES TO "app_server""#
/// );
/// ```
#[derive(Debug, Clone)]
pub struct AlterDefaultPrivilegesStatement {
	/// Roles whose newly created objects receive the defaults (`FOR ROLE`)
	pub target_roles: Vec<RoleSpecification>,
	/// Schemas the defaults are limited to (`IN SCHEMA`)
	pub schemas: Vec<DynIden>,
	/// The abbreviated GRANT or REVOKE
	pub action: DefaultPrivilegeAction,
	/// Privileges to grant or revoke
	pub privileges: Vec<Privilege>,
	/// Kind of objects the defaults apply to
	pub object: Option<DefaultPrivilegeObject>,
	/// Roles receiving or losing the privileges
	pub grantees: Vec<Grantee>,
	/// An option set for the other action, reported by `validate`
	misplaced_option: Option<&'static str>,
}

impl AlterDefaultPrivilegesStatement {
	/// Create a new empty statement that grants nothing yet
	pub fn new() -> Self {
		Self {
			target_roles: Vec::new(),
			schemas: Vec::new(),
			action: DefaultPrivilegeAction::Grant {
				with_grant_option: false,
			},
			privileges: Vec::new(),
			object: None,
			grantees: Vec::new(),
			misplaced_option: None,
		}
	}

	/// Add a named target role (`FOR ROLE name`)
	pub fn for_role<S: Into<String>>(mut self, role: S) -> Self {
		self.target_roles
			.push(RoleSpecification::RoleName(role.into()));
		self
	}

	/// Add a target role given as a role specification
	pub fn for_role_spec(mut self, role: RoleSpecification) -> Self {
		self.target_roles.push(role);
		self
	}

	/// Limit the defaults to a schema (`IN SCHEMA name`)
	pub fn in_schema<T: IntoIden>(mut self, schema: T) -> Self {
		self.schemas.push(schema.into_iden());
		self
	}

	/// Grant `privileges` by default
	pub fn grant<I>(mut self, privileges: I) -> Self
	where
		I: IntoIterator<Item = Privilege>,
	{
		self.action = match self.action {
			DefaultPrivilegeAction::Grant { .. } => self.action,
			DefaultPrivilegeAction::Revoke {
				grant_option_for,
				cascade,
			} => {
				if grant_option_for || cascade {
					self.misplaced_option =
						Some("GRANT OPTION FOR and CASCADE are only valid on REVOKE");
				}
				DefaultPrivilegeAction::Grant {
					with_grant_option: false,
				}
			}
		};
		self.privileges = privileges.into_iter().collect();
		self
	}

	/// Revoke `privileges` by default
	pub fn revoke<I>(mut self, privileges: I) -> Self
	where
		I: IntoIterator<Item = Privilege>,
	{
		self.action = match self.action {
			DefaultPrivilegeAction::Revoke { .. } => self.action,
			DefaultPrivilegeAction::Grant { with_grant_option } => {
				if with_grant_option {
					self.misplaced_option = Some("WITH GRANT OPTION is only valid on GRANT");
				}
				DefaultPrivilegeAction::Revoke {
					grant_option_for: false,
					cascade: false,
				}
			}
		};
		self.privileges = privileges.into_iter().collect();
		self
	}

	/// Set the kind of objects the defaults apply to
	pub fn on(mut self, object: DefaultPrivilegeObject) -> Self {
		self.object = Some(object);
		self
	}

	/// Add a grantee
	pub fn grantee(mut self, grantee: Grantee) -> Self {
		self.grantees.push(grantee);
		self
	}

	/// Add a role grantee (`TO role`)
	pub fn to<S: Into<String>>(self, role: S) -> Self {
		self.grantee(Grantee::role(role))
	}

	/// Add a role grantee (`FROM role`)
	pub fn from<S: Into<String>>(self, role: S) -> Self {
		self.grantee(Grantee::role(role))
	}

	/// Set `WITH GRANT OPTION` on a grant
	pub fn with_grant_option(mut self, flag: bool) -> Self {
		match &mut self.action {
			DefaultPrivilegeAction::Grant { with_grant_option } => *with_grant_option = flag,
			DefaultPrivilegeAction::Revoke { .. } if flag => {
				self.misplaced_option = Some("WITH GRANT OPTION is only valid on GRANT");
			}
			DefaultPrivilegeAction::Revoke { .. } => {}
		}
		self
	}

	/// Set `GRANT OPTION FOR` on a revoke
	pub fn grant_option_for(mut self, flag: bool) -> Self {
		match &mut self.action {
			DefaultPrivilegeAction::Revoke {
				grant_option_for, ..
			} => *grant_option_for = flag,
			DefaultPrivilegeAction::Grant { .. } if flag => {
				self.misplaced_option = Some("GRANT OPTION FOR is only valid on REVOKE");
			}
			DefaultPrivilegeAction::Grant { .. } => {}
		}
		self
	}

	/// Set `CASCADE` on a revoke
	pub fn cascade(mut self, flag: bool) -> Self {
		match &mut self.action {
			DefaultPrivilegeAction::Revoke { cascade, .. } => *cascade = flag,
			DefaultPrivilegeAction::Grant { .. } if flag => {
				self.misplaced_option = Some("CASCADE is only valid on REVOKE");
			}
			DefaultPrivilegeAction::Grant { .. } => {}
		}
		self
	}

	/// Validate the statement
	///
	/// # Validation Rules
	///
	/// 1. Grant-only and revoke-only options match the action
	/// 2. At least one privilege, an object kind, and at least one grantee
	/// 3. Each privilege is valid for the object kind
	/// 4. `IN SCHEMA` is not combined with `ON SCHEMAS`
	/// 5. Grantees are roles, `PUBLIC`, or role keywords, never `user@host`
	/// 6. Role and schema names are not empty
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_query::dcl::{AlterDefaultPrivilegesStatement, DefaultPrivilegeObject, Privilege};
	///
	/// let stmt = AlterDefaultPrivilegesStatement::new()
	///     .in_schema("public")
	///     .grant([Privilege::Usage])
	///     .on(DefaultPrivilegeObject::Schemas)
	///     .to("app_server");
	///
	/// assert!(stmt.validate().is_err());
	/// ```
	pub fn validate(&self) -> Result<(), String> {
		if let Some(reason) = self.misplaced_option {
			return Err(reason.to_string());
		}
		if self.privileges.is_empty() {
			return Err("At least one privilege must be specified".to_string());
		}
		let Some(object) = self.object else {
			return Err("The object kind must be specified with `on`".to_string());
		};
		if self.grantees.is_empty() {
			return Err("At least one grantee must be specified".to_string());
		}
		for privilege in &self.privileges {
			if !privilege.is_valid_for_object(object.object_type())
				|| (object == DefaultPrivilegeObject::Tables && *privilege == Privilege::Create)
			{
				return Err(format!(
					"Privilege {:?} is not valid for default privileges on {}",
					privilege,
					object.as_sql()
				));
			}
		}
		if object == DefaultPrivilegeObject::Schemas && !self.schemas.is_empty() {
			return Err("IN SCHEMA cannot be combined with ON SCHEMAS".to_string());
		}
		for role in &self.target_roles {
			if let RoleSpecification::RoleName(name) = role {
				super::validate_name(name, "Target role name")?;
			}
		}
		for schema in &self.schemas {
			super::validate_name(&schema.to_string(), "Schema name")?;
		}
		for grantee in &self.grantees {
			match grantee {
				Grantee::Role(name) => super::validate_name(name, "Grantee name")?,
				Grantee::User(_, _) => {
					return Err(
						"Default privileges cannot be granted to a MySQL user@host grantee"
							.to_string(),
					);
				}
				Grantee::Public
				| Grantee::CurrentRole
				| Grantee::CurrentUser
				| Grantee::SessionUser => {}
			}
		}
		if matches!(
			self.action,
			DefaultPrivilegeAction::Grant {
				with_grant_option: true
			}
		) && self.grantees.contains(&Grantee::Public)
		{
			return Err("Grant options can only be granted to roles, not PUBLIC".to_string());
		}
		Ok(())
	}
}

impl Default for AlterDefaultPrivilegesStatement {
	fn default() -> Self {
		Self::new()
	}
}
