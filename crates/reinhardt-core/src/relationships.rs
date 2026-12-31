//! ORM extensions of the [`relationship_registry`](crate::relationship_registry)
//! declarations (P0, native only).

pub use crate::relationship_registry::{RELATIONSHIPS, RelationshipMetadata, RelationshipType};
use crate::relationship_registry::{assign_reverse_accessors, canonical_name};
use linkme::distributed_slice;
use std::collections::BTreeSet;

/// Database validation which the linked ORM adds to the declaration checks.
///
/// Only the ORM knows storage types, shared columns, and models which were
/// registered without a macro.
#[doc(hidden)]
pub struct RelationshipValidator {
	/// Resolves all registered models before reverse accessors are published.
	pub validate: fn() -> Result<(), String>,
}

inventory::collect!(RelationshipValidator);

/// One explicit `#[rel(one_to_many)]` field in [`COLLECTIONS`] (P0, native only).
///
/// It names the referencing side of a declaration in [`RELATIONSHIPS`], so it
/// is not a forward declaration and gets no reverse accessor.
#[doc(hidden)]
#[derive(Debug)]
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
	/// Finds the linked collection `field` which `model` declares.
	pub fn find(model: &str, field: &str) -> Option<&'static Self> {
		Self::find_in(&COLLECTIONS, model, field)
	}

	/// Finds the collection `field` which `model` declares in `collections`.
	pub(crate) fn find_in<'a>(
		collections: &'a [Self],
		model: &str,
		field: &str,
	) -> Option<&'a Self> {
		collections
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
	match from.split_once('.') {
		Some((app, model)) => canonical_name([app, model, field]),
		None => format!("{}_set", from.to_lowercase()),
	}
}

/// Assigns the reverse accessors of `target`, followed by its unambiguous
/// `{model}_set` aliases.
///
/// `reserved` holds the field and column names of `target`. App discovery and
/// ORM loading share the assignment, so a published name always resolves.
#[doc(hidden)]
pub fn reverse_accessors<'a>(
	declarations: &'a [RelationshipMetadata],
	target: &str,
	reserved: BTreeSet<String>,
) -> Result<Vec<(String, &'a RelationshipMetadata)>, String> {
	reverse_accessors_with(declarations, &COLLECTIONS, target, reserved)
}

fn reverse_accessors_with<'a>(
	declarations: &'a [RelationshipMetadata],
	collections: &[CollectionMetadata],
	target: &str,
	mut reserved: BTreeSet<String>,
) -> Result<Vec<(String, &'a RelationshipMetadata)>, String> {
	for rel in declarations.iter().filter(|rel| rel.from_model == target) {
		reserved.insert(rel.field_name.into());
		reserved.extend(rel.db_column.map(str::to_owned));
	}
	let incoming = declarations
		.iter()
		.filter(|rel| rel.to_model == target)
		.copied()
		.collect();
	let accessors = assign_reverse_accessors(target, reserved, incoming, collections)
		.map_err(|error| error.to_string())?;
	let mut names = Vec::new();
	let mut aliases = Vec::new();
	for accessor in accessors {
		let Some(rel) = declarations
			.iter()
			.find(|rel| **rel == accessor.relationship)
		else {
			continue;
		};
		names.push((accessor.canonical_name, rel));
		aliases.extend(accessor.legacy_alias.map(|alias| (alias, rel)));
	}
	names.extend(aliases);
	Ok(names)
}

#[cfg(test)]
mod tests;
