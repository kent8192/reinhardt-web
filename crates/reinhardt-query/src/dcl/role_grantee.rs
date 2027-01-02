//! Structured grantee types for role membership (`GRANT role` / `REVOKE role`) statements.

use super::{RoleSpecification, validate_account_username, validate_name};

/// Target recipient of a `GRANT role` or `REVOKE role` statement.
///
/// Unlike [`super::Grantee`], role membership cannot be granted to `PUBLIC`.
/// Host-scoped MySQL user accounts are represented explicitly by
/// [`RoleGrantee::User`] instead of splitting single strings on `@`.
///
/// # WASM/Native API Parity (`P2`)
///
/// Driver-free SQL AST construction and rendering behave identically on native
/// targets and `wasm32-unknown-unknown`.
///
/// # Examples
///
/// ```
/// use reinhardt_query::dcl::RoleGrantee;
///
/// let role = RoleGrantee::role("alice");
/// let mysql_account = RoleGrantee::user("alice", "localhost");
/// let current = RoleGrantee::current_user();
/// assert_eq!(role, RoleGrantee::Role("alice".to_string()));
/// assert_eq!(
///     mysql_account,
///     RoleGrantee::User("alice".to_string(), "localhost".to_string())
/// );
/// assert_eq!(current, RoleGrantee::CurrentUser);
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RoleGrantee {
	/// Named database role (quoted identifier on all supporting backends).
	Role(String),
	/// Host-scoped MySQL user account (`'user'@'host'`). Rejected on PostgreSQL and CockroachDB.
	User(String, String),
	/// `CURRENT_ROLE` (PostgreSQL and CockroachDB only).
	CurrentRole,
	/// `CURRENT_USER` (PostgreSQL, CockroachDB, and MySQL).
	CurrentUser,
	/// `SESSION_USER` (PostgreSQL and CockroachDB only).
	SessionUser,
}

impl RoleGrantee {
	/// Create a named role grantee.
	///
	/// Single strings are never split on `@`; use [`RoleGrantee::user`] or a
	/// `(user, host)` tuple for host-scoped MySQL accounts.
	pub fn role(name: impl Into<String>) -> Self {
		Self::Role(name.into())
	}

	/// Create a host-scoped MySQL user account grantee (`'user'@'host'`).
	pub fn user(username: impl Into<String>, hostname: impl Into<String>) -> Self {
		Self::User(username.into(), hostname.into())
	}

	/// Create a `CURRENT_ROLE` grantee (PostgreSQL and CockroachDB only).
	pub fn current_role() -> Self {
		Self::CurrentRole
	}

	/// Create a `CURRENT_USER` grantee (PostgreSQL, CockroachDB, and MySQL).
	pub fn current_user() -> Self {
		Self::CurrentUser
	}

	/// Create a `SESSION_USER` grantee (PostgreSQL and CockroachDB only).
	pub fn session_user() -> Self {
		Self::SessionUser
	}

	/// Validate non-empty identifier components.
	pub(crate) fn validate(&self) -> Result<(), String> {
		match self {
			Self::Role(name) => validate_name(name, "Grantee role name"),
			Self::User(username, hostname) => {
				validate_account_username(username, "Grantee username")?;
				validate_name(hostname, "Grantee hostname")
			}
			Self::CurrentRole | Self::CurrentUser | Self::SessionUser => Ok(()),
		}
	}
}

impl From<RoleSpecification> for RoleGrantee {
	fn from(spec: RoleSpecification) -> Self {
		match spec {
			RoleSpecification::RoleName(name) => Self::Role(name),
			RoleSpecification::CurrentRole => Self::CurrentRole,
			RoleSpecification::CurrentUser => Self::CurrentUser,
			RoleSpecification::SessionUser => Self::SessionUser,
		}
	}
}

/// Conversion trait for types accepted as a [`RoleGrantee`].
///
/// Single string inputs (`&str`, `String`, `&String`) always convert to
/// [`RoleGrantee::Role`] and are never split on `@`. Pass a `(user, host)`
/// tuple or [`RoleGrantee::user`] to construct a host-scoped MySQL account.
///
/// # WASM/Native API Parity (`P2`)
///
/// Driver-free SQL AST construction and rendering behave identically on native
/// targets and `wasm32-unknown-unknown`.
pub trait IntoRoleGrantee {
	/// Convert this value into a [`RoleGrantee`].
	fn into_role_grantee(self) -> RoleGrantee;
}

impl IntoRoleGrantee for RoleGrantee {
	fn into_role_grantee(self) -> RoleGrantee {
		self
	}
}

impl IntoRoleGrantee for RoleSpecification {
	fn into_role_grantee(self) -> RoleGrantee {
		RoleGrantee::from(self)
	}
}

impl IntoRoleGrantee for &str {
	fn into_role_grantee(self) -> RoleGrantee {
		RoleGrantee::Role(self.to_string())
	}
}

impl IntoRoleGrantee for String {
	fn into_role_grantee(self) -> RoleGrantee {
		RoleGrantee::Role(self)
	}
}

impl IntoRoleGrantee for &String {
	fn into_role_grantee(self) -> RoleGrantee {
		RoleGrantee::Role(self.clone())
	}
}

impl<U, H> IntoRoleGrantee for (U, H)
where
	U: Into<String>,
	H: Into<String>,
{
	fn into_role_grantee(self) -> RoleGrantee {
		RoleGrantee::User(self.0.into(), self.1.into())
	}
}
