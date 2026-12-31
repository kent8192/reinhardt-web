//! Native relationship declarations. Only forward edges are registered.
//! Reverse accessors are derived after the application has linked its models.
mod reverse;
mod snapshot;
mod validation;

pub use reverse::{ReverseAccessor, resolve_reverse_accessor, reverse_accessors_for_model};
pub(crate) use reverse::{assign_reverse_accessors, canonical_name};
pub use snapshot::{
	RegistrySnapshot, RelationshipLookupError, relationships_for_model, relationships_to_model,
	resolve_model,
};
pub use validation::{
	CycleSeedingWarning, RegistryValidationReport, RelationshipCycle, detect_relationship_cycles,
	register_compatible_key_types, validate_registry,
};

use linkme::distributed_slice;
use std::{any::TypeId, collections::HashMap, sync::OnceLock};

/// Metadata for a forward relationship
///
/// This structure contains information about a relationship field defined in a model.
/// It is populated at compile time via derive macros and stored in the global RELATIONSHIPS slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RelationshipMetadata {
	/// The model that owns this relationship (e.g., "blog.Post")
	pub from_model: &'static str,

	/// The target model of this relationship (e.g., "auth.User")
	pub to_model: &'static str,

	/// The type of relationship
	pub relationship_type: RelationshipType,

	/// The field name in the source model (e.g., "author", "tags")
	pub field_name: &'static str,

	/// The related name for reverse access (e.g., "posts", "authored_posts")
	/// Without an explicit name, derive `app_model_field_set` in snake case.
	/// A unique, unreserved `model_set` remains available as an alias.
	pub related_name: Option<&'static str>,

	/// The database column name (for ForeignKey fields)
	/// None for ManyToMany relationships
	pub db_column: Option<&'static str>,

	/// The through table name (for ManyToMany relationships)
	/// None for ForeignKey and OneToOne relationships
	pub through_table: Option<&'static str>,
}

/// Type of relationship between models
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelationshipType {
	/// Foreign key relationship (Many-to-One from the perspective of the field)
	ForeignKey,
	/// Many-to-Many relationship
	ManyToMany,
	/// One-to-One relationship
	OneToOne,
}

impl RelationshipMetadata {
	/// Create a new relationship metadata instance
	///
	/// # Examples
	///
	/// ```rust
	/// use reinhardt_core::relationship_registry::{RelationshipMetadata, RelationshipType};
	///
	/// let relationship = RelationshipMetadata::new(
	///     "blog.Post",
	///     "auth.User",
	///     RelationshipType::ForeignKey,
	///     "author",
	///     Some("posts"),
	///     Some("author_id"),
	///     None,
	/// );
	/// assert_eq!(relationship.field_name, "author");
	/// ```
	pub const fn new(
		from_model: &'static str,
		to_model: &'static str,
		relationship_type: RelationshipType,
		field_name: &'static str,
		related_name: Option<&'static str>,
		db_column: Option<&'static str>,
		through_table: Option<&'static str>,
	) -> Self {
		Self {
			from_model,
			to_model,
			relationship_type,
			field_name,
			related_name,
			db_column,
			through_table,
		}
	}

	/// Get the source model name without app label
	///
	/// # Examples
	///
	/// ```rust
	/// use reinhardt_core::relationship_registry::{RelationshipMetadata, RelationshipType};
	///
	/// let relationship = RelationshipMetadata::new(
	///     "blog.Post",
	///     "auth.User",
	///     RelationshipType::ForeignKey,
	///     "author",
	///     None,
	///     None,
	///     None,
	/// );
	/// assert_eq!(relationship.from_model_name(), "Post");
	/// ```
	pub fn from_model_name(&self) -> &str {
		self.from_model
			.split('.')
			.next_back()
			.unwrap_or(self.from_model)
	}

	/// Get the target model name without app label
	///
	/// # Examples
	///
	/// ```rust
	/// use reinhardt_core::relationship_registry::{RelationshipMetadata, RelationshipType};
	///
	/// let relationship = RelationshipMetadata::new(
	///     "blog.Post",
	///     "auth.User",
	///     RelationshipType::ForeignKey,
	///     "author",
	///     None,
	///     None,
	///     None,
	/// );
	/// assert_eq!(relationship.to_model_name(), "User");
	/// ```
	pub fn to_model_name(&self) -> &str {
		self.to_model
			.split('.')
			.next_back()
			.unwrap_or(self.to_model)
	}
}

/// Global distributed slice for relationship registration
///
/// This is the global registry where all relationships are collected at compile time.
/// Relationships can be registered by adding items to this slice using the `#[distributed_slice]`
/// attribute from the `linkme` crate.
///
/// # Examples
///
/// ```rust
/// use reinhardt_core::relationship_registry::{RELATIONSHIPS, RelationshipMetadata, RelationshipType};
///
/// #[linkme::distributed_slice(RELATIONSHIPS)]
/// static POST_AUTHOR: RelationshipMetadata = RelationshipMetadata {
///     from_model: "blog.Post",
///     to_model: "auth.User",
///     relationship_type: RelationshipType::ForeignKey,
///     field_name: "author",
///     related_name: Some("posts"),
///     db_column: Some("author_id"),
///     through_table: None,
/// };
/// ```
#[distributed_slice]
pub static RELATIONSHIPS: [RelationshipMetadata];

/// Cache for relationship lookups by model.
/// Lazily initialized on first access and immutable thereafter.
static RELATIONSHIP_CACHE: OnceLock<HashMap<&'static str, Vec<&'static RelationshipMetadata>>> =
	OnceLock::new();

/// Returns the cached relationship metadata indexed by source model.
fn relationship_cache() -> &'static HashMap<&'static str, Vec<&'static RelationshipMetadata>> {
	RELATIONSHIP_CACHE.get_or_init(|| {
		let mut cache: HashMap<&'static str, Vec<&'static RelationshipMetadata>> = HashMap::new();
		for rel in RELATIONSHIPS.iter() {
			cache.entry(rel.from_model).or_default().push(rel);
		}
		cache
	})
}

/// Get all registered relationships
///
/// This function returns a slice of all relationships that have been registered
/// in the global relationship registry.
///
/// # Examples
///
/// ```rust
/// use reinhardt_core::relationship_registry::get_registered_relationships;
///
/// let relationships = get_registered_relationships();
/// println!("Found {} registered relationships", relationships.len());
/// ```
pub fn get_registered_relationships() -> &'static [RelationshipMetadata] {
	&RELATIONSHIPS
}

// Hand-registered app relationships can predate typed declarations. Keep
// their exact lookup, but never pick a winner for a conflicting identity.
fn registered_name(model: &str) -> Option<&str> {
	match resolve_model(model) {
		Ok(declaration) => Some(declaration.qualified_name),
		Err(RelationshipLookupError::ModelNotFound { .. }) => Some(model),
		Err(_) => None,
	}
}

/// Get all relationships originating from a specific model.
pub fn get_relationships_for_model(model: &str) -> Vec<&'static RelationshipMetadata> {
	registered_name(model)
		.and_then(|name| relationship_cache().get(name))
		.cloned()
		.unwrap_or_default()
}

/// Find relationships by target model
///
/// This function returns all relationships that point to the specified target model.
/// Useful for discovering reverse relationships.
///
/// # Examples
///
/// ```rust
/// use reinhardt_core::relationship_registry::get_relationships_to_model;
///
/// let user_reverse_rels = get_relationships_to_model("auth.User");
/// for rel in user_reverse_rels {
///     println!("Reverse relationship from {}.{}", rel.from_model, rel.field_name);
/// }
/// ```
pub fn get_relationships_to_model(target_model: &str) -> Vec<&'static RelationshipMetadata> {
	let Some(target_model) = registered_name(target_model) else {
		return Vec::new();
	};
	RELATIONSHIPS
		.iter()
		.filter(|r| r.to_model == target_model)
		.collect()
}

/// Returns a concrete Rust key type after resolving imports and type aliases.
pub type KeyType = fn() -> &'static str;

/// A logical field and the column it occupies.
#[derive(Clone, Copy, Debug)]
pub struct DeclaredField {
	/// Logical name, including generated identifiers.
	pub name: &'static str,
	/// Physical name.
	pub db_column: &'static str,
	/// Whether this field participates in the primary key.
	pub is_primary_key: bool,
	/// Whether storage accepts null.
	pub nullable: bool,
	/// Concrete type, or None for a key inferred from another field.
	pub key_type: Option<KeyType>,
}

/// Initial timing of a foreign key check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Deferrable {
	/// Checked at the end of each statement by default.
	Immediate,
	/// Initially deferred until commit.
	Deferred,
}

/// Detailed declaration for validating one relationship.
#[derive(Clone, Copy, Debug)]
pub struct DeclaredRelationshipEdge {
	/// Logical source field.
	pub field_name: &'static str,
	/// Declared target identity.
	pub to_model: &'static str,
	/// Cardinality of this relationship.
	pub relationship_type: RelationshipType,
	/// Requested reverse accessor.
	pub related_name: Option<&'static str>,
	/// Reference column, if stored locally.
	pub db_column: Option<&'static str>,
	/// Explicit join table.
	pub through_table: Option<&'static str>,
	/// Logical target field, defaulting to the primary key.
	pub to_field: Option<&'static str>,
	/// Leading columns shared by the two endpoints.
	pub shared_fields: &'static [&'static str],
	/// Whether the reference itself is mandatory.
	pub required: bool,
	/// Explicit initial check timing.
	pub deferrable: Option<Deferrable>,
	/// Concrete storage type or None when inferred from the target.
	pub reference_key_type: Option<KeyType>,
}

impl DeclaredRelationshipEdge {
	/// Project the declaration onto the existing app registry API.
	pub const fn metadata(&self, from_model: &'static str) -> RelationshipMetadata {
		RelationshipMetadata {
			from_model,
			to_model: self.to_model,
			relationship_type: self.relationship_type,
			field_name: self.field_name,
			related_name: self.related_name,
			db_column: self.db_column,
			through_table: self.through_table,
		}
	}
}

/// A linked model, including models without outgoing edges or an app configuration.
#[derive(Clone, Copy, Debug)]
pub struct ModelDeclaration {
	/// Application owning the model.
	pub app_label: &'static str,
	/// Declared Rust name.
	pub model_name: &'static str,
	/// Qualified identity.
	pub qualified_name: &'static str,
	/// Physical table.
	pub table_name: &'static str,
	/// Runtime identity for concrete types.
	pub type_id_fn: Option<fn() -> TypeId>,
	/// Fully qualified Rust path.
	pub type_path: &'static str,
	/// Source location of the declaration.
	pub origin: &'static str,
	/// All fields, including generated columns.
	pub fields: &'static [DeclaredField],
	/// Declared forward relationships.
	pub relationships: &'static [DeclaredRelationshipEdge],
}

/// All native model declarations, independent of installed app selection.
#[distributed_slice]
pub static MODEL_DECLARATIONS: [ModelDeclaration];

#[cfg(test)]
mod tests;
