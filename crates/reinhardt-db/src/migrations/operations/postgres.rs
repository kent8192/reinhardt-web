//! PostgreSQL extension requests for migrations
//!
//! These types describe PostgreSQL extensions to create or drop. They carry no
//! SQL generation of their own: convert them into an [`Operation`] to execute,
//! preview, or reverse them.
//!
//! # Example
//!
//! ```rust
//! use reinhardt_db::migrations::Operation;
//! use reinhardt_db::migrations::operations::postgres::CreateExtension;
//!
//! let operation: Operation = CreateExtension::new("hstore").into();
//! assert!(matches!(operation, Operation::CreateExtension { .. }));
//! ```

use crate::migrations::Operation;
use serde::{Deserialize, Serialize};

/// Create a PostgreSQL extension
///
/// PostgreSQL extensions add additional functionality to the database.
/// Common extensions include hstore, postgis, pg_trgm, and many others.
///
/// # Example
///
/// ```rust
/// use reinhardt_db::migrations::operations::postgres::CreateExtension;
///
/// let ext = CreateExtension::new("hstore").with_schema("public");
/// assert_eq!(ext.schema.as_deref(), Some("public"));
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateExtension {
	/// The name.
	pub name: String,
	/// The schema.
	pub schema: Option<String>,
	/// Whether to tolerate an existing extension. Automatic rollback is only
	/// safe when this is false, because then successful creation proves ownership.
	#[serde(default = "default_if_not_exists")]
	pub if_not_exists: bool,
}

fn default_if_not_exists() -> bool {
	true
}

impl CreateExtension {
	/// Create a new CreateExtension operation
	///
	/// # Example
	///
	/// ```rust
	/// use reinhardt_db::migrations::operations::postgres::CreateExtension;
	///
	/// let ext = CreateExtension::new("hstore");
	/// assert_eq!(ext.name, "hstore");
	/// assert!(ext.schema.is_none());
	/// ```
	pub fn new(name: impl Into<String>) -> Self {
		Self {
			name: name.into(),
			schema: None,
			if_not_exists: true,
		}
	}

	/// Set the schema where the extension should be created.
	///
	/// For pgvector, the selected schema must be present in PostgreSQL's
	/// `search_path` before migrations create vector columns or indexes, because
	/// their DDL uses the unqualified `vector` type name.
	pub fn with_schema(mut self, schema: impl Into<String>) -> Self {
		self.schema = Some(schema.into());
		self
	}

	/// Choose whether to tolerate an existing extension (P0: native only).
	///
	/// Set this to false for a migration-owned extension that must be removed
	/// on rollback. The default is true and cannot be automatically reversed.
	pub fn with_if_not_exists(mut self, if_not_exists: bool) -> Self {
		self.if_not_exists = if_not_exists;
		self
	}

	/// Convert this PostgreSQL extension request into an executable migration operation.
	pub fn into_operation(self) -> Operation {
		self.into()
	}
}

impl From<CreateExtension> for Operation {
	fn from(extension: CreateExtension) -> Self {
		Self::CreateExtension {
			name: extension.name,
			if_not_exists: extension.if_not_exists,
			schema: extension.schema,
		}
	}
}

/// Drop a PostgreSQL extension
///
/// # Example
///
/// ```rust
/// use reinhardt_db::migrations::operations::postgres::DropExtension;
///
/// let drop = DropExtension::new("hstore");
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DropExtension {
	/// The name.
	pub name: String,
}

impl DropExtension {
	/// Create a new DropExtension operation
	pub fn new(name: impl Into<String>) -> Self {
		Self { name: name.into() }
	}

	/// Convert to a filesystem-representable migration operation (P0: native only).
	///
	/// Dropping an extension is irreversible without its original schema.
	pub fn into_operation(self) -> Operation {
		self.into()
	}
}

impl From<DropExtension> for Operation {
	fn from(extension: DropExtension) -> Self {
		Self::DropExtension {
			name: extension.name,
			if_exists: true,
			cascade: false,
		}
	}
}

/// Commonly used PostgreSQL extensions
pub mod extensions {
	use super::CreateExtension;

	/// Create the hstore extension for key-value storage
	///
	/// # Example
	///
	/// ```rust
	/// use reinhardt_db::migrations::operations::postgres::extensions::hstore;
	///
	/// let ext = hstore();
	/// assert_eq!(ext.name, "hstore");
	/// ```
	pub fn hstore() -> CreateExtension {
		CreateExtension::new("hstore")
	}

	/// Create the pg_trgm extension for trigram matching
	pub fn pg_trgm() -> CreateExtension {
		CreateExtension::new("pg_trgm")
	}

	/// Create the uuid-ossp extension for UUID generation
	pub fn uuid_ossp() -> CreateExtension {
		CreateExtension::new("uuid-ossp")
	}

	/// Create the postgis extension for geographic data
	pub fn postgis() -> CreateExtension {
		CreateExtension::new("postgis")
	}

	/// Create the btree_gin extension for B-tree GIN indexes
	pub fn btree_gin() -> CreateExtension {
		CreateExtension::new("btree_gin")
	}

	/// Create the btree_gist extension for B-tree GiST indexes
	pub fn btree_gist() -> CreateExtension {
		CreateExtension::new("btree_gist")
	}

	/// Create the citext extension for case-insensitive text
	pub fn citext() -> CreateExtension {
		CreateExtension::new("citext")
	}

	/// Create the unaccent extension for removing accents
	pub fn unaccent() -> CreateExtension {
		CreateExtension::new("unaccent")
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::migrations::ProjectState;
	use crate::migrations::operations::SqlDialect;
	use rstest::rstest;

	#[rstest]
	fn create_extension_defaults_to_tolerating_an_existing_extension() {
		// Act
		let ext = CreateExtension::new("hstore");

		// Assert
		assert_eq!(ext.name, "hstore");
		assert_eq!(ext.schema, None);
		assert!(ext.if_not_exists);
	}

	#[rstest]
	fn create_extension_converts_to_an_executable_migration_operation() {
		// Act
		let operation = CreateExtension::new("vector")
			.with_schema("extensions")
			.into_operation();

		// Assert
		assert_eq!(
			operation,
			Operation::CreateExtension {
				name: "vector".to_string(),
				if_not_exists: true,
				schema: Some("extensions".to_string()),
			}
		);
	}

	#[rstest]
	fn create_vector_extension_emits_explicit_setup_sql() {
		// Arrange
		let operation = CreateExtension::new("vector").into_operation();

		// Act
		let sql = operation
			.try_to_sql(&SqlDialect::Postgres)
			.expect("PostgreSQL supports extension migrations");

		// Assert
		assert_eq!(sql, "CREATE EXTENSION IF NOT EXISTS vector;");
	}

	#[rstest]
	fn owned_extension_sql_quotes_unsafe_identifiers_in_both_directions() {
		// Arrange
		let operation = CreateExtension::new("vector\"; DROP TABLE documents; --")
			.with_schema("extension\"schema")
			.with_if_not_exists(false)
			.into_operation();

		// Act
		let forward = operation
			.try_to_sql(&SqlDialect::Postgres)
			.expect("PostgreSQL supports extension migrations");
		let reverse = operation
			.to_reverse_sql(&SqlDialect::Postgres, &ProjectState::new())
			.expect("an owned extension has a typed inverse");

		// Assert
		assert_eq!(
			forward,
			"CREATE EXTENSION \"vector\"\"; DROP TABLE documents; --\" SCHEMA \"extension\"\"schema\";"
		);
		assert_eq!(
			reverse,
			Some(vec![
				"DROP EXTENSION \"vector\"\"; DROP TABLE documents; --\";".to_string()
			])
		);
	}

	#[rstest]
	fn drop_extension_converts_to_a_tolerant_non_cascading_drop() {
		// Act
		let operation = DropExtension::new("hstore").into_operation();

		// Assert
		assert_eq!(
			operation,
			Operation::DropExtension {
				name: "hstore".to_string(),
				if_exists: true,
				cascade: false,
			}
		);
	}

	#[rstest]
	#[case(extensions::hstore(), "hstore")]
	#[case(extensions::pg_trgm(), "pg_trgm")]
	#[case(extensions::uuid_ossp(), "uuid-ossp")]
	#[case(extensions::postgis(), "postgis")]
	fn extension_helpers_name_the_extension(
		#[case] extension: CreateExtension,
		#[case] expected_name: &str,
	) {
		// Assert
		assert_eq!(extension.name, expected_name);
	}
}
