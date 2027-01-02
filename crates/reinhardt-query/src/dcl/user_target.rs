//! Structured user account targets for user-management DCL statements.

use super::{validate_account_username, validate_name};

/// Target user account for `CREATE USER`, `ALTER USER`, `DROP USER`,
/// `RENAME USER`, and `SET DEFAULT ROLE` statements.
///
/// Single strings represent hostless user names (`UserTarget::User`) and are
/// never split on `@`. Use [`UserTarget::account`] or a `(user, host)` tuple to
/// target a host-scoped MySQL account (`'user'@'host'`).
///
/// # WASM/Native API Parity (`P2`)
///
/// Driver-free SQL AST construction and rendering behave identically on native
/// targets and `wasm32-unknown-unknown`.
///
/// # Examples
///
/// ```
/// use reinhardt_query::dcl::UserTarget;
///
/// let hostless = UserTarget::user("app_user");
/// let mysql_account = UserTarget::account("app_user", "localhost");
/// assert!(!hostless.is_host_scoped());
/// assert!(mysql_account.is_host_scoped());
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum UserTarget {
	/// Hostless user name (`"name"` on PostgreSQL/CockroachDB; `'name'@'%'` on MySQL).
	User(String),
	/// Host-scoped MySQL user account (`'user'@'host'` on MySQL; rejected on PostgreSQL/CockroachDB).
	Account {
		/// Username component.
		user: String,
		/// Hostname component.
		host: String,
	},
}

impl Default for UserTarget {
	fn default() -> Self {
		Self::User(String::new())
	}
}

impl UserTarget {
	/// Create a hostless user target.
	///
	/// Single strings are never split on `@`; use [`UserTarget::account`] or a
	/// `(user, host)` tuple for host-scoped MySQL accounts.
	pub fn user(name: impl Into<String>) -> Self {
		Self::User(name.into())
	}

	/// Create a host-scoped MySQL user account target (`'user'@'host'`).
	pub fn account(user: impl Into<String>, host: impl Into<String>) -> Self {
		Self::Account {
			user: user.into(),
			host: host.into(),
		}
	}

	/// Returns `true` when this target carries an explicit MySQL host part.
	pub fn is_host_scoped(&self) -> bool {
		matches!(self, Self::Account { .. })
	}

	/// Validate non-empty identifier components using `label` for diagnostics.
	pub(crate) fn validate(&self, label: &str) -> Result<(), String> {
		match self {
			Self::User(name) => validate_name(name, label),
			Self::Account { user, host } => {
				validate_account_username(user, &format!("{label} username"))?;
				validate_name(host, &format!("{label} hostname"))
			}
		}
	}
}

/// Conversion trait for types accepted as a [`UserTarget`].
///
/// Single string inputs (`&str`, `String`, `&String`) always convert to
/// [`UserTarget::User`] and are never split on `@`. Pass a `(user, host)` tuple
/// or [`UserTarget::account`] to construct a host-scoped MySQL account.
///
/// # WASM/Native API Parity (`P2`)
///
/// Driver-free SQL AST construction and rendering behave identically on native
/// targets and `wasm32-unknown-unknown`.
pub trait IntoUserTarget {
	/// Convert this value into a [`UserTarget`].
	fn into_user_target(self) -> UserTarget;
}

impl IntoUserTarget for UserTarget {
	fn into_user_target(self) -> UserTarget {
		self
	}
}

impl IntoUserTarget for &str {
	fn into_user_target(self) -> UserTarget {
		UserTarget::User(self.to_string())
	}
}

impl IntoUserTarget for String {
	fn into_user_target(self) -> UserTarget {
		UserTarget::User(self)
	}
}

impl IntoUserTarget for &String {
	fn into_user_target(self) -> UserTarget {
		UserTarget::User(self.clone())
	}
}

impl<U, H> IntoUserTarget for (U, H)
where
	U: Into<String>,
	H: Into<String>,
{
	fn into_user_target(self) -> UserTarget {
		UserTarget::Account {
			user: self.0.into(),
			host: self.1.into(),
		}
	}
}
