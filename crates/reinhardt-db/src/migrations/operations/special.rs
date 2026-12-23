//! Special operations for migrations
//!
//! This module provides special operations like RunSQL, inspired by Django's
//! `django/db/migrations/operations/special.py`.
//!
//! # Example
//!
//! ```rust
//! use reinhardt_db::migrations::operations::special::RunSQL;
//!
//! // Create a RunSQL operation
//! let run_sql = RunSQL::new(
//!     "INSERT INTO users (name, email) VALUES ('admin', 'admin@example.com')",
//! ).with_reverse_sql("DELETE FROM users WHERE email = 'admin@example.com'");
//!
//! // Get forward SQL
//! assert_eq!(run_sql.sql, "INSERT INTO users (name, email) VALUES ('admin', 'admin@example.com')");
//! ```

use crate::backends::connection::DatabaseConnection;
use crate::migrations::ProjectState;
use serde::{Deserialize, Serialize};

/// Execute raw SQL
///
/// This operation allows you to execute arbitrary SQL statements during migration.
/// It's useful for data migrations, custom schema modifications, or database-specific operations.
///
/// # Example
///
/// ```rust
/// use reinhardt_db::migrations::operations::special::RunSQL;
///
/// // Simple SQL execution
/// let sql = RunSQL::new("CREATE INDEX idx_email ON users(email)");
///
/// // With reverse SQL for rollback
/// let sql_reversible = RunSQL::new("CREATE INDEX idx_email ON users(email)")
///     .with_reverse_sql("DROP INDEX idx_email");
///
/// // Multiple statements
/// let multi_sql = RunSQL::new_multi(vec![
///     "INSERT INTO roles (name) VALUES ('admin')".to_string(),
///     "INSERT INTO roles (name) VALUES ('user')".to_string(),
/// ]);
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunSQL {
	/// The sql.
	pub sql: String,
	/// The reverse sql.
	pub reverse_sql: Option<String>,
}

impl RunSQL {
	/// Create a new RunSQL operation
	///
	/// # Example
	///
	/// ```rust
	/// use reinhardt_db::migrations::operations::special::RunSQL;
	///
	/// let sql = RunSQL::new("INSERT INTO config (key, value) VALUES ('version', '1.0')");
	/// assert!(sql.reverse_sql.is_none());
	/// ```
	pub fn new(sql: impl Into<String>) -> Self {
		Self {
			sql: sql.into(),
			reverse_sql: None,
		}
	}

	/// Create a RunSQL operation with multiple statements
	///
	/// # Example
	///
	/// ```rust
	/// use reinhardt_db::migrations::operations::special::RunSQL;
	///
	/// let sql = RunSQL::new_multi(vec![
	///     "UPDATE users SET active = true WHERE id = 1".to_string(),
	///     "UPDATE users SET active = false WHERE id = 2".to_string(),
	/// ]);
	///
	/// assert!(sql.sql.contains("UPDATE users SET active = true"));
	/// assert!(sql.sql.contains("UPDATE users SET active = false"));
	/// ```
	pub fn new_multi(statements: Vec<String>) -> Self {
		Self {
			sql: statements.join(";\n"),
			reverse_sql: None,
		}
	}

	/// Set reverse SQL for rollback
	///
	/// # Example
	///
	/// ```rust
	/// use reinhardt_db::migrations::operations::special::RunSQL;
	///
	/// let sql = RunSQL::new("CREATE INDEX idx_email ON users(email)")
	///     .with_reverse_sql("DROP INDEX idx_email");
	///
	/// assert!(sql.reverse_sql.is_some());
	/// assert_eq!(sql.reverse_sql.unwrap(), "DROP INDEX idx_email");
	/// ```
	pub fn with_reverse_sql(mut self, reverse_sql: impl Into<String>) -> Self {
		self.reverse_sql = Some(reverse_sql.into());
		self
	}

	/// Get reverse SQL for rollback
	///
	/// # Example
	///
	/// ```rust
	/// use reinhardt_db::migrations::operations::special::RunSQL;
	///
	/// let sql = RunSQL::new("CREATE TABLE temp (id INT)")
	///     .with_reverse_sql("DROP TABLE temp");
	///
	/// assert_eq!(sql.get_reverse_sql(), Some("DROP TABLE temp"));
	///
	/// let irreversible = RunSQL::new("DROP TABLE important_data");
	/// assert_eq!(irreversible.get_reverse_sql(), None);
	/// ```
	pub fn get_reverse_sql(&self) -> Option<&str> {
		self.reverse_sql.as_deref()
	}
}

/// Closure wrapper that the migration pipeline never runs.
///
/// `RunCode` is not an [`Operation`](crate::migrations::Operation): no migration,
/// executor, or command invokes it, so it is not an equivalent of Django's
/// `RunPython`. Call the function directly instead.
///
/// # Example
///
/// ```rust
/// # #![allow(deprecated)] // The example shows the deprecated API itself.
/// use reinhardt_db::migrations::operations::special::RunCode;
/// use reinhardt_db::backends::connection::DatabaseConnection;
///
/// // Create a code operation with description
/// let code = RunCode::new("Update user emails", |connection| {
///     // Access database through connection
///     println!("Updating emails...");
///     Ok(())
/// });
/// ```
#[deprecated(
	since = "0.4.0-alpha.24",
	note = "RunCode is never run by the migration pipeline; call the function directly. It will be removed in 0.4.0."
)]
pub struct RunCode {
	/// The description.
	pub description: String,
	#[allow(clippy::type_complexity)]
	/// The code.
	pub code: Box<dyn Fn(&DatabaseConnection) -> Result<(), String> + Send + Sync>,
	#[allow(clippy::type_complexity)]
	/// The reverse code.
	pub reverse_code: Option<Box<dyn Fn(&DatabaseConnection) -> Result<(), String> + Send + Sync>>,
}

// Implements the deprecated RunCode until its removal in 0.4.0.
#[allow(deprecated)]
impl std::fmt::Debug for RunCode {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("RunCode")
			.field("description", &self.description)
			.field("has_reverse", &self.reverse_code.is_some())
			.finish()
	}
}

// Implements the deprecated RunCode until its removal in 0.4.0.
#[allow(deprecated)]
impl RunCode {
	/// Create a new RunCode operation
	///
	/// # Example
	///
	/// ```rust
	/// # #![allow(deprecated)] // The example shows the deprecated API itself.
	/// use reinhardt_db::migrations::operations::special::RunCode;
	///
	/// let code = RunCode::new("Update user emails", |connection| {
	///     // Database operations using connection
	///     Ok(())
	/// });
	/// ```
	pub fn new<F>(description: impl Into<String>, code: F) -> Self
	where
		F: Fn(&DatabaseConnection) -> Result<(), String> + Send + Sync + 'static,
	{
		Self {
			description: description.into(),
			code: Box::new(code),
			reverse_code: None,
		}
	}

	/// Set reverse code for rollback
	///
	/// # Example
	///
	/// ```rust
	/// # #![allow(deprecated)] // The example shows the deprecated API itself.
	/// use reinhardt_db::migrations::operations::special::RunCode;
	///
	/// let code = RunCode::new("Update emails", |connection| Ok(()))
	///     .with_reverse_code(|connection| {
	///         // Rollback logic
	///         Ok(())
	///     });
	/// ```
	pub fn with_reverse_code<F>(mut self, reverse: F) -> Self
	where
		F: Fn(&DatabaseConnection) -> Result<(), String> + Send + Sync + 'static,
	{
		self.reverse_code = Some(Box::new(reverse));
		self
	}

	/// Execute the code
	///
	/// # Example
	///
	/// ```no_run
	/// # #![allow(deprecated)] // The example shows the deprecated API itself.
	/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
	/// use reinhardt_db::migrations::operations::special::RunCode;
	/// use reinhardt_db::backends::connection::DatabaseConnection;
	///
	/// let code = RunCode::new("Migrate data", |connection| Ok(()));
	/// let connection = DatabaseConnection::connect_postgres("postgres://localhost/db").await?;
	/// code.execute(&connection)?;
	/// # Ok(())
	/// # }
	/// ```
	pub fn execute(&self, connection: &DatabaseConnection) -> Result<(), String> {
		(self.code)(connection)
	}

	/// Execute reverse code
	///
	/// # Example
	///
	/// ```no_run
	/// # #![allow(deprecated)] // The example shows the deprecated API itself.
	/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
	/// use reinhardt_db::migrations::operations::special::RunCode;
	/// use reinhardt_db::backends::connection::DatabaseConnection;
	///
	/// let code = RunCode::new("Migrate data", |_| Ok(()))
	///     .with_reverse_code(|_| Ok(()));
	///
	/// let connection = DatabaseConnection::connect_postgres("postgres://localhost/db").await?;
	/// code.execute_reverse(&connection)?;
	/// # Ok(())
	/// # }
	/// ```
	pub fn execute_reverse(&self, connection: &DatabaseConnection) -> Result<(), String> {
		if let Some(reverse) = &self.reverse_code {
			reverse(connection)
		} else {
			Err("This operation is not reversible".to_string())
		}
	}

	/// Apply to project state (forward)
	///
	/// RunCode doesn't modify state by default
	pub fn state_forwards(&self, _app_label: &str, _state: &mut ProjectState) {
		// Custom code operations don't modify state
	}
}

// MigrationOperation trait implementation for Django-style naming
use crate::migrations::operation_trait::MigrationOperation;

// Implements the deprecated RunCode until its removal in 0.4.0.
#[allow(deprecated)]
impl MigrationOperation for RunCode {
	fn migration_name_fragment(&self) -> Option<String> {
		// Return "run_code" to indicate this is a custom code operation
		Some("run_code".to_string())
	}

	fn describe(&self) -> String {
		"RunCode: Custom code execution".to_string()
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn test_run_sql_basic() {
		let sql = RunSQL::new("CREATE INDEX idx_email ON users(email)");
		assert_eq!(sql.sql, "CREATE INDEX idx_email ON users(email)");
		assert!(sql.reverse_sql.is_none());
	}

	#[test]
	fn test_run_sql_with_reverse() {
		let sql = RunSQL::new("CREATE INDEX idx_email ON users(email)")
			.with_reverse_sql("DROP INDEX idx_email");

		assert_eq!(sql.sql, "CREATE INDEX idx_email ON users(email)");
		assert_eq!(sql.reverse_sql, Some("DROP INDEX idx_email".to_string()));
		assert_eq!(sql.get_reverse_sql(), Some("DROP INDEX idx_email"));
	}

	#[test]
	fn test_run_sql_multi() {
		let sql = RunSQL::new_multi(vec![
			"INSERT INTO roles (name) VALUES ('admin')".to_string(),
			"INSERT INTO roles (name) VALUES ('user')".to_string(),
		]);

		assert!(
			sql.sql
				.contains("INSERT INTO roles (name) VALUES ('admin')")
		);
		assert!(sql.sql.contains("INSERT INTO roles (name) VALUES ('user')"));
	}

	#[test]
	#[allow(deprecated)] // Exercises the deprecated RunCode on purpose.
	fn test_run_code_basic() {
		let code = RunCode::new("Test migration", |_connection| Ok(()));
		assert_eq!(code.description, "Test migration");
		assert!(code.reverse_code.is_none());
	}

	#[test]
	#[allow(deprecated)] // Exercises the deprecated RunCode on purpose.
	fn test_run_code_with_reverse() {
		let code = RunCode::new("Test migration", |_connection| Ok(()))
			.with_reverse_code(|_connection| Ok(()));
		assert!(code.reverse_code.is_some());
	}
}
