//! Database object types and structured object names for DCL statements

use super::validate_name;
use crate::types::{Alias, DynIden, IntoIden};

/// Database object types for DCL statements
///
/// This enum represents the various types of database objects that can
/// be targets of GRANT and REVOKE statements.
///
/// # Examples
///
/// ```
/// use reinhardt_query::dcl::ObjectType;
///
/// let object_type = ObjectType::Table;
/// assert_eq!(object_type.as_sql(), "TABLE");
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ObjectType {
	/// Database tables
	Table,
	/// Entire databases
	Database,
	/// Database schemas (PostgreSQL-specific)
	Schema,
	/// Sequence objects (PostgreSQL-specific)
	Sequence,
	/// Functions (PostgreSQL-specific)
	Function,
	/// Procedures (PostgreSQL-specific)
	Procedure,
	/// Routines - functions or procedures (PostgreSQL-specific)
	Routine,
	/// User-defined types (PostgreSQL-specific)
	Type,
	/// Domain types (PostgreSQL-specific)
	Domain,
	/// Foreign data wrappers (PostgreSQL-specific)
	ForeignDataWrapper,
	/// Foreign servers (PostgreSQL-specific)
	ForeignServer,
	/// Procedural languages (PostgreSQL-specific)
	Language,
	/// Large objects (PostgreSQL-specific)
	LargeObject,
	/// Tablespaces (PostgreSQL-specific)
	Tablespace,
	/// Configuration parameters (PostgreSQL-specific)
	Parameter,
}

impl ObjectType {
	/// Returns the SQL keyword for this object type
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_query::dcl::ObjectType;
	///
	/// assert_eq!(ObjectType::Table.as_sql(), "TABLE");
	/// assert_eq!(ObjectType::Database.as_sql(), "DATABASE");
	/// ```
	pub fn as_sql(&self) -> &'static str {
		match self {
			ObjectType::Table => "TABLE",
			ObjectType::Database => "DATABASE",
			ObjectType::Schema => "SCHEMA",
			ObjectType::Sequence => "SEQUENCE",
			ObjectType::Function => "FUNCTION",
			ObjectType::Procedure => "PROCEDURE",
			ObjectType::Routine => "ROUTINE",
			ObjectType::Type => "TYPE",
			ObjectType::Domain => "DOMAIN",
			ObjectType::ForeignDataWrapper => "FOREIGN DATA WRAPPER",
			ObjectType::ForeignServer => "FOREIGN SERVER",
			ObjectType::Language => "LANGUAGE",
			ObjectType::LargeObject => "LARGE OBJECT",
			ObjectType::Tablespace => "TABLESPACE",
			ObjectType::Parameter => "PARAMETER",
		}
	}

	/// Checks if this object type is PostgreSQL-specific
	///
	/// Returns `true` for object types that are only available in PostgreSQL,
	/// `false` for object types that are common to both PostgreSQL and MySQL.
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_query::dcl::ObjectType;
	///
	/// assert!(!ObjectType::Table.is_postgres_only());   // Common
	/// assert!(ObjectType::Schema.is_postgres_only());    // PostgreSQL-specific
	/// ```
	pub fn is_postgres_only(&self) -> bool {
		matches!(
			self,
			ObjectType::Schema
				| ObjectType::Sequence
				| ObjectType::Function
				| ObjectType::Procedure
				| ObjectType::Routine
				| ObjectType::Type
				| ObjectType::Domain
				| ObjectType::ForeignDataWrapper
				| ObjectType::ForeignServer
				| ObjectType::Language
				| ObjectType::LargeObject
				| ObjectType::Tablespace
				| ObjectType::Parameter
		)
	}

	/// Returns `true` when objects of this type can be schema- or database-qualified.
	///
	/// Only the 7 schema-scoped object types (`Table`, `Sequence`, `Function`,
	/// `Procedure`, `Routine`, `Type`, and `Domain`) accept a two-part
	/// [`ObjectName::Qualified`] target. Non-schema-scoped types (`Database`,
	/// `Schema`, `ForeignDataWrapper`, `ForeignServer`, `Language`, `LargeObject`,
	/// `Tablespace`, and `Parameter`) must remain unqualified.
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_query::dcl::ObjectType;
	///
	/// assert!(ObjectType::Table.allows_qualification());
	/// assert!(ObjectType::Function.allows_qualification());
	/// assert!(!ObjectType::Database.allows_qualification());
	/// assert!(!ObjectType::Schema.allows_qualification());
	/// ```
	pub fn allows_qualification(&self) -> bool {
		matches!(
			self,
			ObjectType::Table
				| ObjectType::Sequence
				| ObjectType::Function
				| ObjectType::Procedure
				| ObjectType::Routine
				| ObjectType::Type
				| ObjectType::Domain
		)
	}
}

/// Structured target object identifier for DCL `GRANT` and `REVOKE` statements.
///
/// Single strings always produce [`ObjectName::Unqualified`] and are never split
/// on `.`; pass a `(namespace, name)` tuple or call [`ObjectName::qualified`] to
/// target a schema- or database-qualified object.
///
/// # WASM/Native API Parity (`P2`)
///
/// Driver-free SQL AST construction and rendering behave identically on native
/// targets and `wasm32-unknown-unknown`.
///
/// # Examples
///
/// ```
/// use reinhardt_query::dcl::ObjectName;
///
/// let simple = ObjectName::unqualified("users");
/// let qualified = ObjectName::qualified("public", "users");
/// assert!(!simple.is_qualified());
/// assert!(qualified.is_qualified());
/// ```
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum ObjectName {
	/// Unqualified literal object name (e.g., `"users"` or literal database `"tenant_1"`).
	Unqualified(DynIden),
	/// Schema- or database-qualified object name (e.g., `"public"."users"` or `` `mydb`.`users` ``).
	Qualified(DynIden, DynIden),
	/// MySQL database-level wildcard pattern (e.g., `"tenant_%"`), where `%` and `_`
	/// act as privilege wildcards when MySQL `partial_revokes` is disabled.
	DatabasePattern(String),
}

impl PartialEq for ObjectName {
	fn eq(&self, other: &Self) -> bool {
		match (self, other) {
			(Self::Unqualified(lhs), Self::Unqualified(rhs)) => lhs.to_string() == rhs.to_string(),
			(Self::Qualified(lhs_ns, lhs_name), Self::Qualified(rhs_ns, rhs_name)) => {
				lhs_ns.to_string() == rhs_ns.to_string()
					&& lhs_name.to_string() == rhs_name.to_string()
			}
			(Self::DatabasePattern(lhs), Self::DatabasePattern(rhs)) => lhs == rhs,
			_ => false,
		}
	}
}

impl Eq for ObjectName {}

impl ObjectName {
	/// Create an unqualified object name.
	pub fn unqualified<T: IntoIden>(name: T) -> Self {
		Self::Unqualified(name.into_iden())
	}

	/// Create a schema- or database-qualified object name.
	pub fn qualified<S: IntoIden, N: IntoIden>(namespace: S, name: N) -> Self {
		Self::Qualified(namespace.into_iden(), name.into_iden())
	}

	/// Create an explicit MySQL database-level wildcard pattern target (e.g., `"tenant_%"`).
	///
	/// Unlike [`ObjectName::unqualified`], `%` and `_` are left unescaped as
	/// MySQL database-level privilege wildcards. Supported only for
	/// [`ObjectType::Database`] on MySQL when `partial_revokes` is disabled.
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_query::dcl::ObjectName;
	///
	/// let pattern = ObjectName::database_pattern("tenant_%");
	/// assert!(pattern.is_database_pattern());
	/// assert!(!pattern.is_qualified());
	/// ```
	pub fn database_pattern<S: Into<String>>(pattern: S) -> Self {
		Self::DatabasePattern(pattern.into())
	}

	/// Returns `true` when this object name includes a namespace qualifier.
	pub fn is_qualified(&self) -> bool {
		matches!(self, Self::Qualified(_, _))
	}

	/// Returns `true` when this target is an explicit MySQL database wildcard pattern.
	pub fn is_database_pattern(&self) -> bool {
		matches!(self, Self::DatabasePattern(_))
	}

	/// Validate non-empty identifier components and qualification rules against `object_type`.
	pub(crate) fn validate_for(&self, object_type: ObjectType) -> Result<(), String> {
		match self {
			Self::Unqualified(name) => validate_name(&name.to_string(), "Object name"),
			Self::Qualified(namespace, name) => {
				if !object_type.allows_qualification() {
					return Err(format!(
						"Object type {:?} cannot be schema-qualified",
						object_type
					));
				}
				validate_name(&namespace.to_string(), "Object schema name")?;
				validate_name(&name.to_string(), "Object name")
			}
			Self::DatabasePattern(pattern) => {
				if object_type != ObjectType::Database {
					return Err(format!(
						"Object type {:?} does not support database wildcard patterns",
						object_type
					));
				}
				validate_name(pattern, "Database pattern")
			}
		}
	}
}

/// Helper conversion trait for one identifier component of a qualified [`ObjectName`].
///
/// Allows `(schema, name)` tuples to accept `&str` (of any lifetime), `String`,
/// `&String`, [`Alias`], and [`DynIden`] without requiring `'static` borrows.
///
/// # WASM/Native API Parity (`P2`)
///
/// Driver-free SQL AST construction and rendering behave identically on native
/// targets and `wasm32-unknown-unknown`.
pub trait IntoObjectNamePart {
	/// Convert this value into a [`DynIden`] component.
	fn into_object_name_part(self) -> DynIden;
}

impl IntoObjectNamePart for DynIden {
	fn into_object_name_part(self) -> DynIden {
		self
	}
}

impl IntoObjectNamePart for Alias {
	fn into_object_name_part(self) -> DynIden {
		self.into_iden()
	}
}

impl IntoObjectNamePart for &str {
	fn into_object_name_part(self) -> DynIden {
		Alias::new(self).into_iden()
	}
}

impl IntoObjectNamePart for String {
	fn into_object_name_part(self) -> DynIden {
		self.into_iden()
	}
}

impl IntoObjectNamePart for &String {
	fn into_object_name_part(self) -> DynIden {
		Alias::new(self).into_iden()
	}
}

/// Conversion trait for types accepted as a DCL target [`ObjectName`].
///
/// Single string inputs (`&str`, `String`, `&String`), [`Alias`], and [`DynIden`]
/// always convert to [`ObjectName::Unqualified`] and are never split on `.`.
/// Pass a `(namespace, name)` tuple or [`ObjectName::qualified`] to target a
/// schema- or database-qualified object.
///
/// # WASM/Native API Parity (`P2`)
///
/// Driver-free SQL AST construction and rendering behave identically on native
/// targets and `wasm32-unknown-unknown`.
pub trait IntoObjectName {
	/// Convert this value into an [`ObjectName`].
	fn into_object_name(self) -> ObjectName;
}

impl IntoObjectName for ObjectName {
	fn into_object_name(self) -> ObjectName {
		self
	}
}

impl IntoObjectName for DynIden {
	fn into_object_name(self) -> ObjectName {
		ObjectName::Unqualified(self)
	}
}

impl IntoObjectName for Alias {
	fn into_object_name(self) -> ObjectName {
		ObjectName::Unqualified(self.into_iden())
	}
}

impl IntoObjectName for &str {
	fn into_object_name(self) -> ObjectName {
		ObjectName::Unqualified(Alias::new(self).into_iden())
	}
}

impl IntoObjectName for String {
	fn into_object_name(self) -> ObjectName {
		ObjectName::Unqualified(self.into_iden())
	}
}

impl IntoObjectName for &String {
	fn into_object_name(self) -> ObjectName {
		ObjectName::Unqualified(Alias::new(self).into_iden())
	}
}

impl<S, N> IntoObjectName for (S, N)
where
	S: IntoObjectNamePart,
	N: IntoObjectNamePart,
{
	fn into_object_name(self) -> ObjectName {
		ObjectName::Qualified(
			self.0.into_object_name_part(),
			self.1.into_object_name_part(),
		)
	}
}
