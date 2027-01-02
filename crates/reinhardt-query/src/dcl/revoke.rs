//! REVOKE statement builder

use super::{Grantee, IntoObjectName, ObjectName, ObjectType, Privilege, PrivilegeSpec};
use crate::types::IntoIden;

/// REVOKE statement builder
///
/// This struct provides a fluent API for building REVOKE statements.
///
/// # Examples
///
/// ```
/// use reinhardt_query::dcl::{RevokeStatement, Privilege, Grantee};
///
/// let stmt = RevokeStatement::new()
///     .privilege(Privilege::Insert)
///     .from_table("users")
///     .from("app_user")
///     .cascade(true);
/// ```
#[derive(Debug, Clone)]
pub struct RevokeStatement {
	/// List of privileges to revoke, each optionally limited to columns
	pub privileges: Vec<PrivilegeSpec>,
	/// Type of object (TABLE, DATABASE, etc.)
	pub object_type: ObjectType,
	/// List of object names
	pub objects: Vec<ObjectName>,
	/// List of grantees (users/roles)
	pub grantees: Vec<Grantee>,
	/// CASCADE flag (PostgreSQL-specific)
	pub cascade: bool,
	/// GRANT OPTION FOR flag (PostgreSQL-specific)
	pub grant_option_for: bool,
}

impl RevokeStatement {
	/// Create a new empty REVOKE statement
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_query::dcl::RevokeStatement;
	///
	/// let stmt = RevokeStatement::new();
	/// ```
	pub fn new() -> Self {
		Self {
			privileges: Vec::new(),
			object_type: ObjectType::Table, // Default to TABLE
			objects: Vec::new(),
			grantees: Vec::new(),
			cascade: false,
			grant_option_for: false,
		}
	}

	/// Add a single privilege to revoke
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_query::dcl::{RevokeStatement, Privilege};
	///
	/// let stmt = RevokeStatement::new()
	///     .privilege(Privilege::Insert)
	///     .privilege(Privilege::Update);
	/// ```
	pub fn privilege(mut self, privilege: Privilege) -> Self {
		self.privileges.push(PrivilegeSpec::table(privilege));
		self
	}

	/// Add a column privilege limited to `columns`
	///
	/// Only `SELECT`, `INSERT`, `UPDATE` and `REFERENCES` can be limited to
	/// columns, and the statement must target exactly one table.
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_query::dcl::{RevokeStatement, Privilege};
	///
	/// let stmt = RevokeStatement::new()
	///     .privilege(Privilege::Select)
	///     .privilege_on_columns(Privilege::Update, ["label", "heartbeat_at"])
	///     .from_table("runs")
	///     .from("app_server");
	///
	/// assert!(stmt.validate().is_ok());
	/// ```
	pub fn privilege_on_columns<I, C>(mut self, privilege: Privilege, columns: I) -> Self
	where
		I: IntoIterator<Item = C>,
		C: IntoIden,
	{
		self.privileges
			.push(PrivilegeSpec::on_columns(privilege, columns));
		self
	}

	/// Set all privileges at once
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_query::dcl::{RevokeStatement, Privilege};
	///
	/// let stmt = RevokeStatement::new()
	///     .privileges(vec![Privilege::Insert, Privilege::Update, Privilege::Delete]);
	/// ```
	pub fn privileges<I, P>(mut self, privileges: I) -> Self
	where
		I: IntoIterator<Item = P>,
		P: Into<PrivilegeSpec>,
	{
		self.privileges = privileges.into_iter().map(Into::into).collect();
		self
	}

	/// Set the object type
	pub fn object_type(mut self, object_type: ObjectType) -> Self {
		self.object_type = object_type;
		self
	}

	/// Add a single object
	pub fn object<T: IntoObjectName>(mut self, object: T) -> Self {
		self.objects.push(object.into_object_name());
		self
	}

	/// Set all objects at once
	pub fn objects<I, T>(mut self, objects: I) -> Self
	where
		I: IntoIterator<Item = T>,
		T: IntoObjectName,
	{
		self.objects = objects
			.into_iter()
			.map(IntoObjectName::into_object_name)
			.collect();
		self
	}

	/// Convenience method: Revoke from TABLE objects
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_query::dcl::{RevokeStatement, Privilege};
	///
	/// let stmt = RevokeStatement::new()
	///     .privilege(Privilege::Insert)
	///     .from_table("users");
	/// ```
	pub fn from_table<T: IntoObjectName>(mut self, table: T) -> Self {
		self.object_type = ObjectType::Table;
		self.objects.push(table.into_object_name());
		self
	}

	/// Convenience method: Revoke from literal DATABASE objects
	///
	/// On MySQL with `partial_revokes` disabled (the default), `%`, `_`, and `\`
	/// in `database` are escaped so the revoke targets only that literal database.
	/// Use [`RevokeStatement::from_database_pattern`] for intentional MySQL
	/// wildcard revokes.
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_query::dcl::{RevokeStatement, Privilege};
	///
	/// let stmt = RevokeStatement::new()
	///     .privilege(Privilege::Create)
	///     .from_database("mydb");
	/// ```
	pub fn from_database<T: IntoObjectName>(mut self, database: T) -> Self {
		self.object_type = ObjectType::Database;
		self.objects.push(database.into_object_name());
		self
	}

	/// Convenience method: Revoke from a MySQL DATABASE wildcard pattern (e.g., `"tenant_%"`)
	///
	/// Preserves unescaped `%` and `_` wildcards in MySQL database-level revokes.
	/// Rejected on non-MySQL backends and on MySQL builders configured with
	/// `with_partial_revokes(true)`.
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_query::dcl::{RevokeStatement, Privilege};
	///
	/// let stmt = RevokeStatement::new()
	///     .privilege(Privilege::Select)
	///     .from_database_pattern("tenant_%")
	///     .from("app_role");
	/// assert!(stmt.validate().is_ok());
	/// ```
	pub fn from_database_pattern<S: Into<String>>(mut self, pattern: S) -> Self {
		self.object_type = ObjectType::Database;
		self.objects.push(ObjectName::database_pattern(pattern));
		self
	}

	/// Convenience method: Revoke from SCHEMA objects (PostgreSQL)
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_query::dcl::{RevokeStatement, Privilege};
	///
	/// let stmt = RevokeStatement::new()
	///     .privilege(Privilege::Usage)
	///     .from_schema("public");
	/// ```
	pub fn from_schema<T: IntoObjectName>(mut self, schema: T) -> Self {
		self.object_type = ObjectType::Schema;
		self.objects.push(schema.into_object_name());
		self
	}

	/// Convenience method: Revoke from SEQUENCE objects (PostgreSQL)
	pub fn from_sequence<T: IntoObjectName>(mut self, sequence: T) -> Self {
		self.object_type = ObjectType::Sequence;
		self.objects.push(sequence.into_object_name());
		self
	}

	/// Convenience method: Revoke from FUNCTION objects (PostgreSQL)
	pub fn from_function<T: IntoObjectName>(mut self, function: T) -> Self {
		self.object_type = ObjectType::Function;
		self.objects.push(function.into_object_name());
		self
	}

	/// Convenience method: Revoke from PROCEDURE objects (PostgreSQL)
	pub fn from_procedure<T: IntoObjectName>(mut self, procedure: T) -> Self {
		self.object_type = ObjectType::Procedure;
		self.objects.push(procedure.into_object_name());
		self
	}

	/// Convenience method: Revoke from ROUTINE objects (PostgreSQL)
	pub fn from_routine<T: IntoObjectName>(mut self, routine: T) -> Self {
		self.object_type = ObjectType::Routine;
		self.objects.push(routine.into_object_name());
		self
	}

	/// Convenience method: Revoke from TYPE objects (PostgreSQL)
	pub fn from_type<T: IntoObjectName>(mut self, type_name: T) -> Self {
		self.object_type = ObjectType::Type;
		self.objects.push(type_name.into_object_name());
		self
	}

	/// Convenience method: Revoke from DOMAIN objects (PostgreSQL)
	pub fn from_domain<T: IntoObjectName>(mut self, domain: T) -> Self {
		self.object_type = ObjectType::Domain;
		self.objects.push(domain.into_object_name());
		self
	}

	/// Convenience method: Revoke from FOREIGN DATA WRAPPER objects (PostgreSQL)
	pub fn from_foreign_data_wrapper<T: IntoObjectName>(mut self, fdw: T) -> Self {
		self.object_type = ObjectType::ForeignDataWrapper;
		self.objects.push(fdw.into_object_name());
		self
	}

	/// Convenience method: Revoke from FOREIGN SERVER objects (PostgreSQL)
	pub fn from_foreign_server<T: IntoObjectName>(mut self, server: T) -> Self {
		self.object_type = ObjectType::ForeignServer;
		self.objects.push(server.into_object_name());
		self
	}

	/// Convenience method: Revoke from LANGUAGE objects (PostgreSQL)
	pub fn from_language<T: IntoObjectName>(mut self, language: T) -> Self {
		self.object_type = ObjectType::Language;
		self.objects.push(language.into_object_name());
		self
	}

	/// Convenience method: Revoke from LARGE OBJECT objects (PostgreSQL)
	pub fn from_large_object<T: IntoObjectName>(mut self, lobj: T) -> Self {
		self.object_type = ObjectType::LargeObject;
		self.objects.push(lobj.into_object_name());
		self
	}

	/// Convenience method: Revoke from TABLESPACE objects (PostgreSQL)
	pub fn from_tablespace<T: IntoObjectName>(mut self, tablespace: T) -> Self {
		self.object_type = ObjectType::Tablespace;
		self.objects.push(tablespace.into_object_name());
		self
	}

	/// Convenience method: Revoke from PARAMETER objects (PostgreSQL)
	pub fn from_parameter<T: IntoObjectName>(mut self, parameter: T) -> Self {
		self.object_type = ObjectType::Parameter;
		self.objects.push(parameter.into_object_name());
		self
	}

	/// Add a single grantee
	pub fn grantee(mut self, grantee: Grantee) -> Self {
		self.grantees.push(grantee);
		self
	}

	/// Set all grantees at once
	pub fn grantees(mut self, grantees: Vec<Grantee>) -> Self {
		self.grantees = grantees;
		self
	}

	/// Convenience method: Revoke from a role
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_query::dcl::{RevokeStatement, Privilege};
	///
	/// let stmt = RevokeStatement::new()
	///     .privilege(Privilege::Insert)
	///     .from_table("users")
	///     .from("app_user");
	/// ```
	pub fn from<S: Into<String>>(mut self, role: S) -> Self {
		self.grantees.push(Grantee::role(role));
		self
	}

	/// Set CASCADE flag (PostgreSQL-specific)
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_query::dcl::{RevokeStatement, Privilege};
	///
	/// let stmt = RevokeStatement::new()
	///     .privilege(Privilege::All)
	///     .from_table("users")
	///     .from("app_user")
	///     .cascade(true);
	/// ```
	pub fn cascade(mut self, flag: bool) -> Self {
		self.cascade = flag;
		self
	}

	/// Set GRANT OPTION FOR flag (PostgreSQL-specific)
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_query::dcl::{RevokeStatement, Privilege};
	///
	/// let stmt = RevokeStatement::new()
	///     .privilege(Privilege::Select)
	///     .from_table("users")
	///     .from("app_user")
	///     .grant_option_for(true);
	/// ```
	pub fn grant_option_for(mut self, flag: bool) -> Self {
		self.grant_option_for = flag;
		self
	}

	/// Validate the REVOKE statement
	///
	/// # Validation Rules
	///
	/// 1. At least one privilege must be specified
	/// 2. At least one object must be specified
	/// 3. At least one grantee must be specified
	/// 4. Privilege must be valid for the object type
	/// 5. Column privileges use SELECT, INSERT, UPDATE or REFERENCES, list at
	///    least one column, and target exactly one table
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_query::dcl::{RevokeStatement, Privilege};
	///
	/// let stmt = RevokeStatement::new()
	///     .privilege(Privilege::Insert)
	///     .from_table("users")
	///     .from("app_user");
	///
	/// assert!(stmt.validate().is_ok());
	/// ```
	pub fn validate(&self) -> Result<(), String> {
		// Check at least one privilege
		if self.privileges.is_empty() {
			return Err("At least one privilege must be specified".to_string());
		}

		// Check at least one object
		if self.objects.is_empty() {
			return Err("At least one object must be specified".to_string());
		}

		// Check at least one grantee
		if self.grantees.is_empty() {
			return Err("At least one grantee must be specified".to_string());
		}

		// Check privilege-object combinations and column lists
		super::privilege_spec::validate_privilege_list(
			&self.privileges,
			self.object_type,
			self.objects.len(),
		)?;

		super::privilege_spec::validate_objects_and_grantees(
			self.object_type,
			&self.objects,
			&self.grantees,
			None,
		)
	}
}

impl Default for RevokeStatement {
	fn default() -> Self {
		Self::new()
	}
}
