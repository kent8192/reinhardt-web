//! Field-level operation descriptions
//!
//! These types describe column changes in Django's field vocabulary. They carry
//! only data that an [`Operation`](crate::migrations::Operation) can represent;
//! applying, replaying, and rendering SQL belong to `Operation` alone.
//!
//! # Example
//!
//! ```rust
//! use reinhardt_db::migrations::operations::fields::{AddField, RemoveField};
//! use reinhardt_db::migrations::operations::FieldDefinition;
//! use reinhardt_db::migrations::FieldType;
//!
//! let add = AddField::new(
//!     "users",
//!     FieldDefinition::new("email", FieldType::VarChar(255), false, false, Option::<&str>::None),
//! );
//! assert_eq!(add.field.name, "email");
//!
//! let remove = RemoveField::new("users", "email");
//! assert_eq!(remove.field_name, "email");
//! ```

use serde::{Deserialize, Serialize};

pub use super::models::FieldDefinition;

/// Add a field to an existing model
///
/// # Example
///
/// ```rust
/// use reinhardt_db::migrations::operations::fields::AddField;
/// use reinhardt_db::migrations::operations::FieldDefinition;
/// use reinhardt_db::migrations::FieldType;
///
/// let add = AddField::new(
///     "users",
///     FieldDefinition::new("email", FieldType::VarChar(255), false, false, Option::<&str>::None),
/// );
/// assert_eq!(add.model_name, "users");
/// assert_eq!(add.field.name, "email");
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddField {
	/// The model name.
	pub model_name: String,
	/// The field.
	pub field: FieldDefinition,
}

impl AddField {
	/// Create a new AddField operation
	pub fn new(model_name: impl Into<String>, field: FieldDefinition) -> Self {
		Self {
			model_name: model_name.into(),
			field,
		}
	}
}

/// Remove a field from a model
///
/// # Example
///
/// ```rust
/// use reinhardt_db::migrations::operations::fields::RemoveField;
///
/// let remove = RemoveField::new("users", "email");
/// assert_eq!(remove.model_name, "users");
/// assert_eq!(remove.field_name, "email");
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoveField {
	/// The model name.
	pub model_name: String,
	/// The field name.
	pub field_name: String,
}

impl RemoveField {
	/// Create a new RemoveField operation
	pub fn new(model_name: impl Into<String>, field_name: impl Into<String>) -> Self {
		Self {
			model_name: model_name.into(),
			field_name: field_name.into(),
		}
	}
}

/// Alter a field's definition
///
/// # Example
///
/// ```rust
/// use reinhardt_db::migrations::operations::fields::AlterField;
/// use reinhardt_db::migrations::operations::FieldDefinition;
/// use reinhardt_db::migrations::FieldType;
///
/// let alter = AlterField::new(
///     "users",
///     FieldDefinition::new("email", FieldType::VarChar(255), false, false, Option::<&str>::None),
/// );
/// assert_eq!(alter.field.field_type, FieldType::VarChar(255));
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlterField {
	/// The model name.
	pub model_name: String,
	/// The field.
	pub field: FieldDefinition,
}

impl AlterField {
	/// Create a new AlterField operation
	pub fn new(model_name: impl Into<String>, field: FieldDefinition) -> Self {
		Self {
			model_name: model_name.into(),
			field,
		}
	}
}

/// Rename a field
///
/// # Example
///
/// ```rust
/// use reinhardt_db::migrations::operations::fields::RenameField;
///
/// let rename = RenameField::new("users", "email", "email_address");
/// assert_eq!(rename.old_name, "email");
/// assert_eq!(rename.new_name, "email_address");
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenameField {
	/// The model name.
	pub model_name: String,
	/// The old name.
	pub old_name: String,
	/// The new name.
	pub new_name: String,
}

impl RenameField {
	/// Create a new RenameField operation
	pub fn new(
		model_name: impl Into<String>,
		old_name: impl Into<String>,
		new_name: impl Into<String>,
	) -> Self {
		Self {
			model_name: model_name.into(),
			old_name: old_name.into(),
			new_name: new_name.into(),
		}
	}
}
