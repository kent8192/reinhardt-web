//! Model-level operation descriptions
//!
//! These types describe table changes in Django's model vocabulary. They carry
//! only data that an [`Operation`](crate::migrations::Operation) can represent;
//! applying, replaying, and rendering SQL belong to `Operation` alone.
//!
//! # Example
//!
//! ```rust
//! use reinhardt_db::migrations::operations::models::{CreateModel, DeleteModel};
//! use reinhardt_db::migrations::operations::FieldDefinition;
//! use reinhardt_db::migrations::FieldType;
//!
//! let create = CreateModel::new(
//!     "users",
//!     vec![
//!         FieldDefinition::new("id", FieldType::Integer, true, false, Option::<&str>::None),
//!         FieldDefinition::new("email", FieldType::VarChar(255), false, false, Option::<&str>::None),
//!     ],
//! );
//! assert_eq!(create.fields.len(), 2);
//!
//! let delete = DeleteModel::new("users");
//! assert_eq!(delete.name, "users");
//! ```

use serde::{Deserialize, Serialize};
use std::fmt;

/// Validation errors that can occur during migration operations
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq)]
pub enum ValidationError {
	/// Composite primary key list is empty
	EmptyCompositePrimaryKey {
		/// The table name.
		table_name: String,
	},
	/// Field specified in composite primary key does not exist in table
	NonExistentField {
		/// The missing field name.
		field_name: String,
		/// The table name.
		table_name: String,
		/// The available field names in the table.
		available_fields: Vec<String>,
	},
}

impl fmt::Display for ValidationError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			ValidationError::EmptyCompositePrimaryKey { table_name } => {
				write!(
					f,
					"Composite primary key for table '{}' cannot be empty",
					table_name
				)
			}
			ValidationError::NonExistentField {
				field_name,
				table_name,
				available_fields,
			} => {
				write!(
					f,
					"Field '{}' does not exist in table '{}'. Available fields: [{}]",
					field_name,
					table_name,
					available_fields.join(", ")
				)
			}
		}
	}
}

impl std::error::Error for ValidationError {}

/// Result type for migration operations
pub type ValidationResult<T> = Result<T, ValidationError>;

/// Field definition for model operations
///
/// # Example
///
/// ```rust
/// use reinhardt_db::migrations::operations::FieldDefinition;
/// use reinhardt_db::migrations::FieldType;
///
/// let field = FieldDefinition::new("email", FieldType::VarChar(255), false, false, Some("''"));
/// assert_eq!(field.name, "email");
/// assert_eq!(field.field_type, FieldType::VarChar(255));
/// assert!(!field.primary_key);
/// assert!(!field.unique);
/// assert_eq!(field.default, Some("''".to_string()));
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FieldDefinition {
	/// The name.
	pub name: String,
	/// The field type.
	pub field_type: crate::migrations::FieldType,
	/// The primary key.
	pub primary_key: bool,
	/// The unique.
	pub unique: bool,
	/// The default.
	pub default: Option<String>,
	/// The null.
	pub null: bool,

	// Generated Columns (all DBMS)
	/// The generated.
	pub generated: Option<String>,
	/// The generated stored.
	pub generated_stored: Option<bool>,
	/// Whether the generated column is virtual (MySQL/SQLite).
	#[cfg(any(feature = "db-mysql", feature = "db-sqlite"))]
	pub generated_virtual: Option<bool>,

	// Identity/Auto-increment
	/// Whether IDENTITY ALWAYS is set (PostgreSQL).
	#[cfg(feature = "db-postgres")]
	pub identity_always: Option<bool>,
	/// Whether IDENTITY BY DEFAULT is set (PostgreSQL).
	#[cfg(feature = "db-postgres")]
	pub identity_by_default: Option<bool>,
	/// Whether AUTO_INCREMENT is set (MySQL).
	#[cfg(feature = "db-mysql")]
	pub auto_increment: Option<bool>,
	/// Whether AUTOINCREMENT is set (SQLite).
	#[cfg(feature = "db-sqlite")]
	pub autoincrement: Option<bool>,
}

impl FieldDefinition {
	/// Create a new field definition
	///
	/// # Example
	///
	/// ```rust
	/// use reinhardt_db::migrations::operations::FieldDefinition;
	/// use reinhardt_db::migrations::FieldType;
	///
	/// let field = FieldDefinition::new("id", FieldType::Integer, true, false, Option::<&str>::None);
	/// assert_eq!(field.name, "id");
	/// assert!(field.primary_key);
	/// ```
	pub fn new(
		name: impl Into<String>,
		field_type: crate::migrations::FieldType,
		primary_key: bool,
		unique: bool,
		default: Option<impl Into<String>>,
	) -> Self {
		Self {
			name: name.into(),
			field_type,
			primary_key,
			unique,
			default: default.map(|d| d.into()),
			null: false,
			// Generated Columns
			generated: None,
			generated_stored: None,
			#[cfg(any(feature = "db-mysql", feature = "db-sqlite"))]
			generated_virtual: None,
			// Identity/Auto-increment
			#[cfg(feature = "db-postgres")]
			identity_always: None,
			#[cfg(feature = "db-postgres")]
			identity_by_default: None,
			#[cfg(feature = "db-mysql")]
			auto_increment: None,
			#[cfg(feature = "db-sqlite")]
			autoincrement: None,
		}
	}

	/// Set nullable
	pub fn nullable(mut self, null: bool) -> Self {
		self.null = null;
		self
	}
}

/// Create a new model (table)
///
/// # Example
///
/// ```rust
/// use reinhardt_db::migrations::operations::models::CreateModel;
/// use reinhardt_db::migrations::operations::FieldDefinition;
/// use reinhardt_db::migrations::FieldType;
///
/// let create = CreateModel::new(
///     "users",
///     vec![
///         FieldDefinition::new("id", FieldType::Integer, true, false, Option::<&str>::None),
///         FieldDefinition::new("name", FieldType::VarChar(100), false, false, Option::<&str>::None),
///     ],
/// );
///
/// assert_eq!(create.name, "users");
/// assert_eq!(create.fields.len(), 2);
/// assert!(create.composite_primary_key.is_none());
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateModel {
	/// The name.
	pub name: String,
	/// The fields.
	pub fields: Vec<FieldDefinition>,
	/// Composite primary key fields (field names)
	pub composite_primary_key: Option<Vec<String>>,
}

impl CreateModel {
	/// Create a new CreateModel operation
	pub fn new(name: impl Into<String>, fields: Vec<FieldDefinition>) -> Self {
		Self {
			name: name.into(),
			fields,
			composite_primary_key: None,
		}
	}

	/// Set composite primary key with validation
	///
	/// # Errors
	///
	/// Returns `ValidationError::EmptyCompositePrimaryKey` if the fields list is empty.
	/// Returns `ValidationError::NonExistentField` if any field name doesn't exist in the table.
	///
	/// # Example
	///
	/// ```rust
	/// use reinhardt_db::migrations::operations::models::CreateModel;
	/// use reinhardt_db::migrations::operations::FieldDefinition;
	/// use reinhardt_db::migrations::FieldType;
	///
	/// let create = CreateModel::new(
	///     "post_tags",
	///     vec![
	///         FieldDefinition::new("post_id", FieldType::Integer, false, false, Option::<&str>::None),
	///         FieldDefinition::new("tag_id", FieldType::Integer, false, false, Option::<&str>::None),
	///     ],
	/// )
	/// .with_composite_primary_key(vec!["post_id".to_string(), "tag_id".to_string()])
	/// .expect("Valid composite primary key");
	///
	/// assert!(create.composite_primary_key.is_some());
	/// ```
	pub fn with_composite_primary_key(mut self, fields: Vec<String>) -> ValidationResult<Self> {
		// Validation: Check for empty list
		if fields.is_empty() {
			return Err(ValidationError::EmptyCompositePrimaryKey {
				table_name: self.name.clone(),
			});
		}

		// Validation: Verify all fields exist in table schema
		let available_field_names: Vec<String> =
			self.fields.iter().map(|f| f.name.clone()).collect();

		for field_name in &fields {
			if !available_field_names.contains(field_name) {
				return Err(ValidationError::NonExistentField {
					field_name: field_name.clone(),
					table_name: self.name.clone(),
					available_fields: available_field_names.clone(),
				});
			}
		}

		self.composite_primary_key = Some(fields);
		Ok(self)
	}
}

/// Delete a model (drop table)
///
/// # Example
///
/// ```rust
/// use reinhardt_db::migrations::operations::models::DeleteModel;
///
/// let delete = DeleteModel::new("users");
/// assert_eq!(delete.name, "users");
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeleteModel {
	/// The name.
	pub name: String,
}

impl DeleteModel {
	/// Create a new DeleteModel operation
	pub fn new(name: impl Into<String>) -> Self {
		Self { name: name.into() }
	}
}

/// Rename a model (rename table)
///
/// # Example
///
/// ```rust
/// use reinhardt_db::migrations::operations::models::RenameModel;
///
/// let rename = RenameModel::new("users", "customers");
/// assert_eq!(rename.old_name, "users");
/// assert_eq!(rename.new_name, "customers");
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenameModel {
	/// The old name.
	pub old_name: String,
	/// The new name.
	pub new_name: String,
}

impl RenameModel {
	/// Create a new RenameModel operation
	pub fn new(old_name: impl Into<String>, new_name: impl Into<String>) -> Self {
		Self {
			old_name: old_name.into(),
			new_name: new_name.into(),
		}
	}
}

/// Move a model from one app to another
///
/// This operation moves a model from one application to another while preserving
/// its data and structure. Unlike Django which requires manual migration steps,
/// Reinhardt provides an explicit MoveModel operation.
///
/// # Example
///
/// ```rust
/// use reinhardt_db::migrations::operations::models::MoveModel;
///
/// let move_op = MoveModel::new("User", "myapp", "auth");
/// assert_eq!(move_op.from_app, "myapp");
/// assert_eq!(move_op.to_app, "auth");
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MoveModel {
	/// The model name.
	pub model_name: String,
	/// The from app.
	pub from_app: String,
	/// The to app.
	pub to_app: String,
	/// The rename table.
	pub rename_table: bool,
	/// The old table name.
	pub old_table_name: Option<String>,
	/// The new table name.
	pub new_table_name: Option<String>,
}

impl MoveModel {
	/// Create a new MoveModel operation
	///
	/// # Example
	///
	/// ```rust
	/// use reinhardt_db::migrations::operations::models::MoveModel;
	///
	/// let move_op = MoveModel::new("User", "myapp", "auth");
	/// assert_eq!(move_op.model_name, "User");
	/// assert_eq!(move_op.from_app, "myapp");
	/// assert_eq!(move_op.to_app, "auth");
	/// assert!(!move_op.rename_table);
	/// ```
	pub fn new(
		model_name: impl Into<String>,
		from_app: impl Into<String>,
		to_app: impl Into<String>,
	) -> Self {
		Self {
			model_name: model_name.into(),
			from_app: from_app.into(),
			to_app: to_app.into(),
			rename_table: false,
			old_table_name: None,
			new_table_name: None,
		}
	}

	/// Enable table renaming during the move
	///
	/// # Example
	///
	/// ```rust
	/// use reinhardt_db::migrations::operations::models::MoveModel;
	///
	/// let move_op = MoveModel::new("User", "myapp", "auth")
	///     .with_table_rename("myapp_user", "auth_user");
	///
	/// assert!(move_op.rename_table);
	/// assert_eq!(move_op.old_table_name, Some("myapp_user".to_string()));
	/// assert_eq!(move_op.new_table_name, Some("auth_user".to_string()));
	/// ```
	pub fn with_table_rename(
		mut self,
		old_table: impl Into<String>,
		new_table: impl Into<String>,
	) -> Self {
		self.rename_table = true;
		self.old_table_name = Some(old_table.into());
		self.new_table_name = Some(new_table.into());
		self
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::migrations::FieldType;
	use rstest::rstest;

	fn post_tags() -> CreateModel {
		CreateModel::new(
			"post_tags",
			vec![
				FieldDefinition::new("post_id", FieldType::Integer, false, false, None::<&str>),
				FieldDefinition::new("tag_id", FieldType::Integer, false, false, None::<&str>),
			],
		)
	}

	#[rstest]
	fn composite_primary_key_accepts_existing_fields() {
		// Act
		let create = post_tags()
			.with_composite_primary_key(vec!["post_id".to_string(), "tag_id".to_string()])
			.expect("both fields exist");

		// Assert
		assert_eq!(
			create.composite_primary_key,
			Some(vec!["post_id".to_string(), "tag_id".to_string()])
		);
	}

	#[rstest]
	fn composite_primary_key_rejects_an_empty_field_list() {
		// Act
		let error = post_tags()
			.with_composite_primary_key(vec![])
			.expect_err("an empty composite key is invalid");

		// Assert
		assert_eq!(
			error,
			ValidationError::EmptyCompositePrimaryKey {
				table_name: "post_tags".to_string(),
			}
		);
	}

	#[rstest]
	fn composite_primary_key_rejects_a_missing_field() {
		// Act
		let error = post_tags()
			.with_composite_primary_key(vec!["post_id".to_string(), "author_id".to_string()])
			.expect_err("author_id is not a field of post_tags");

		// Assert
		assert_eq!(
			error,
			ValidationError::NonExistentField {
				field_name: "author_id".to_string(),
				table_name: "post_tags".to_string(),
				available_fields: vec!["post_id".to_string(), "tag_id".to_string()],
			}
		);
		assert_eq!(
			error.to_string(),
			"Field 'author_id' does not exist in table 'post_tags'. Available fields: [post_id, tag_id]"
		);
	}
}
