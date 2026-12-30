//! Forward relationship declarations shared by the ORM and apps (P0, native only).

use linkme::distributed_slice;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{PoisonError, RwLock};

/// Linked model fields and cycle diagnostics for native app discovery (P0).
#[doc(hidden)]
#[derive(Default)]
pub struct RelationshipContext {
	/// Reserved field names by qualified model name.
	pub fields: BTreeMap<String, BTreeSet<String>>,
	/// Required cycles whose first rows may need deferred checks.
	pub warnings: Vec<String>,
}

/// Native database validation hook for applications with a linked ORM (P0).
#[doc(hidden)]
pub struct RelationshipValidator {
	/// Resolves all declarations before reverse accessors are published.
	pub validate: fn() -> Result<RelationshipContext, String>,
}

inventory::collect!(RelationshipValidator);

/// One forward declaration in [`RELATIONSHIPS`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelationshipMetadata {
	/// The model that owns this relationship (e.g., "blog.Post")
	pub from_model: &'static str,

	/// The target model of this relationship (e.g., "auth.User")
	pub to_model: &'static str,

	/// The type of relationship
	pub relationship_type: RelationshipType,

	/// The field name in the source model (e.g., "author", "tags")
	pub field_name: &'static str,

	/// Explicit reverse accessor, such as `authored_posts`. By default, discovery
	/// derives `{app}_{model_snake}_{field}_set` and keeps the shorter
	/// `{model_lower}_set` alias only when it is available and unambiguous.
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
	/// use reinhardt_core::relationships::{RelationshipMetadata, RelationshipType};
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
	/// use reinhardt_core::relationships::{RelationshipMetadata, RelationshipType};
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
	/// use reinhardt_core::relationships::{RelationshipMetadata, RelationshipType};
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
/// Relationships can be registered by adding items to this slice using the `#[distributed_slice]`
/// attribute from the `linkme` crate.
///
/// # Examples
///
/// ```rust
/// use reinhardt_core::relationships::{RELATIONSHIPS, RelationshipMetadata, RelationshipType};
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

/// One explicit `#[rel(one_to_many)]` field in [`COLLECTIONS`] (P0, native only).
///
/// It names the referencing side of a declaration in [`RELATIONSHIPS`], so it
/// is not a forward declaration and gets no reverse accessor.
#[doc(hidden)]
pub struct CollectionMetadata {
	/// The model that declares the field (e.g., "auth.User").
	pub from_model: &'static str,
	/// The declared field name.
	pub field_name: &'static str,
	/// Returns the qualified name of the referencing model (e.g., "blog.Post").
	pub to_model: fn() -> String,
	/// The column of the referencing model which holds the key.
	pub foreign_key: &'static str,
	/// The referenced field of the declaring model, or `None` for its primary key.
	pub to_field: Option<&'static str>,
}

impl CollectionMetadata {
	/// Finds the collection `field` which `model` declares.
	pub fn find(model: &str, field: &str) -> Option<&'static Self> {
		COLLECTIONS
			.iter()
			.find(|rel| rel.from_model == model && rel.field_name == field)
	}

	/// Whether this is the other side of the reference which `field` of the
	/// qualified model `from` stores in `column`.
	pub fn reverses(&self, from: &str, field: &str, column: Option<&str>) -> bool {
		column.is_some_and(|column| {
			self.foreign_key == column || self.foreign_key.strip_suffix("_id") == Some(field)
		}) && (self.to_model)() == from
	}
}

/// Explicit collections of all linked models (P0, native only).
#[doc(hidden)]
#[distributed_slice]
pub static COLLECTIONS: [CollectionMetadata];

/// The `related_name` which hides the reverse side of a relationship.
///
/// It is not an accessor name, so any number of relationships can share it.
#[doc(hidden)]
pub const HIDDEN_REVERSE_NAME: &str = "+";

/// Returns the default reverse accessor of `field` on the qualified model `from`.
#[doc(hidden)]
pub fn canonical_reverse_name(from: &str, field: &str) -> String {
	let Some((app, model)) = from.split_once('.') else {
		return format!("{}_set", from.to_lowercase());
	};
	let mut snake = String::new();
	let mut chars = model.chars().peekable();
	let mut previous: char = '_';
	while let Some(ch) = chars.next() {
		if ch.is_ascii_uppercase()
			&& (previous.is_ascii_lowercase()
				|| (previous.is_ascii_uppercase()
					&& chars.peek().is_some_and(char::is_ascii_lowercase)))
		{
			snake.push('_');
		}
		if ch != '_' || (!snake.is_empty() && !snake.ends_with('_')) {
			snake.push(ch.to_ascii_lowercase());
		}
		previous = ch;
	}
	format!("{app}_{}_{field}_set", snake.trim_end_matches('_'))
}

/// Assigns the reverse accessors of `target`, followed by its unambiguous
/// `{model}_set` aliases.
///
/// `reserved` holds the field and column names of `target`. Its [`COLLECTIONS`]
/// are reserved as well, except for a `related_name` which names the collection
/// that reverses the same reference. App discovery and
/// ORM loading share this function, so a published name always resolves.
/// Relationships named [`HIDDEN_REVERSE_NAME`] get no accessor.
#[doc(hidden)]
pub fn reverse_accessors<'a>(
	declarations: &'a [RelationshipMetadata],
	target: &str,
	mut reserved: BTreeSet<String>,
) -> Result<Vec<(String, &'a RelationshipMetadata)>, String> {
	for rel in declarations.iter().filter(|rel| rel.from_model == target) {
		reserved.insert(rel.field_name.into());
		reserved.extend(rel.db_column.map(str::to_owned));
	}
	let mut incoming: Vec<_> = declarations
		.iter()
		.filter(|rel| rel.to_model == target && rel.related_name != Some(HIDDEN_REVERSE_NAME))
		.collect();
	incoming.sort_by_key(|rel| (rel.from_model, rel.field_name, rel.related_name));
	incoming.dedup();
	let mut aliases = BTreeMap::new();
	for rel in &incoming {
		let alias = format!("{}_set", rel.from_model_name().to_lowercase());
		*aliases.entry(alias).or_insert(0) += 1;
		if let Some(name) = rel.related_name
			&& (!reserved.insert(name.into())
				|| CollectionMetadata::find(target, name).is_some_and(|collection| {
					!collection.reverses(rel.from_model, rel.field_name, rel.db_column)
				})) {
			return Err(format!(
				"{}.{}: related_name '{name}' conflicts on {target}",
				rel.from_model, rel.field_name
			));
		}
	}
	reserved.extend(
		COLLECTIONS
			.iter()
			.filter(|rel| rel.from_model == target)
			.map(|rel| rel.field_name.to_owned()),
	);
	let mut names = Vec::new();
	let mut legacy = Vec::new();
	for rel in incoming {
		if let Some(name) = rel.related_name {
			names.push((name.to_owned(), rel));
			continue;
		}
		let base = canonical_reverse_name(rel.from_model, rel.field_name);
		let mut name = base.clone();
		let mut suffix = 2;
		while !reserved.insert(name.clone()) {
			name = format!("{base}_{suffix}");
			suffix += 1;
		}
		names.push((name, rel));
		let alias = format!("{}_set", rel.from_model_name().to_lowercase());
		if aliases[&alias] == 1 {
			legacy.push((alias, rel));
		}
	}
	names.extend(
		legacy
			.into_iter()
			.filter(|(alias, _)| !reserved.contains(alias)),
	);
	Ok(names)
}

type RelationshipIndex = HashMap<&'static str, Vec<&'static RelationshipMetadata>>;
static RELATIONSHIP_CACHE: RwLock<Option<RelationshipIndex>> = RwLock::new(None);

/// Clears the source index without touching linked declarations.
#[doc(hidden)]
pub fn reset_relationship_cache() {
	*RELATIONSHIP_CACHE
		.write()
		.unwrap_or_else(PoisonError::into_inner) = None;
}

/// This function returns a slice of all relationships that have been registered
/// in the global relationship registry.
///
/// # Examples
///
/// ```rust
/// use reinhardt_core::relationships::get_registered_relationships;
///
/// let relationships = get_registered_relationships();
/// println!("Found {} registered relationships", relationships.len());
/// ```
pub fn get_registered_relationships() -> &'static [RelationshipMetadata] {
	&RELATIONSHIPS
}

/// Get all relationships originating from a specific model.
pub fn get_relationships_for_model(model: &str) -> Vec<&'static RelationshipMetadata> {
	if let Some(cache) = RELATIONSHIP_CACHE
		.read()
		.unwrap_or_else(PoisonError::into_inner)
		.as_ref()
	{
		return cache.get(model).cloned().unwrap_or_default();
	}
	let mut guard = RELATIONSHIP_CACHE
		.write()
		.unwrap_or_else(PoisonError::into_inner);
	let cache = guard.get_or_insert_with(|| {
		let mut index = RelationshipIndex::new();
		for rel in RELATIONSHIPS.iter() {
			index.entry(rel.from_model).or_default().push(rel);
		}
		index
	});
	cache.get(model).cloned().unwrap_or_default()
}

/// This function returns all relationships that point to the specified target model.
///
/// # Examples
///
/// ```rust
/// use reinhardt_core::relationships::get_relationships_to_model;
///
/// let user_reverse_rels = get_relationships_to_model("auth.User");
/// for rel in user_reverse_rels {
///     println!("Reverse relationship from {}.{}", rel.from_model, rel.field_name);
/// }
/// ```
pub fn get_relationships_to_model(target_model: &str) -> Vec<&'static RelationshipMetadata> {
	RELATIONSHIPS
		.iter()
		.filter(|r| r.to_model == target_model)
		.collect()
}
