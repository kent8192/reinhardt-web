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
}
