//! Reverse names occupy a single namespace per target, including target fields.
use super::{
	RegistrySnapshot, RelationshipLookupError, RelationshipMetadata,
	snapshot::{LINKED, Lookup},
};
use crate::relationships::{CollectionMetadata, HIDDEN_REVERSE_NAME};
use heck::ToSnakeCase;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

/// A derived accessor and its unique forward declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReverseAccessor {
	/// Stable generated name or the explicit related name.
	pub canonical_name: String,
	/// Legacy short name when it remains unambiguous.
	pub legacy_alias: Option<String>,
	/// Original forward edge.
	pub relationship: RelationshipMetadata,
}

fn suffix(identity: [&str; 3]) -> String {
	let mut hash = Sha256::new();
	for part in identity {
		hash.update((part.len() as u64).to_be_bytes());
		hash.update(part.as_bytes());
	}
	hex::encode(&hash.finalize()[..6])
}

/// Returns the default accessor name for an app, model, and field.
pub(crate) fn canonical_name(identity: [&str; 3]) -> String {
	format!("{}_set", identity.map(|s| s.to_snake_case()).join("_"))
}

/// Names the reverse side of every edge in `incoming`, which must use qualified
/// models and refer to `target`.
///
/// `reserved` holds the field and column names of `target`. Its explicit
/// `collections` are reserved as well, except for a `related_name` which names
/// the collection that reverses the same reference. Hidden edges get no accessor.
pub(crate) fn assign_reverse_accessors(
	target: &str,
	mut reserved: BTreeSet<String>,
	mut incoming: Vec<RelationshipMetadata>,
	collections: &[CollectionMetadata],
) -> Lookup<Vec<ReverseAccessor>> {
	incoming.retain(|r| r.related_name != Some(HIDDEN_REVERSE_NAME));
	incoming.sort_by_key(|r| (r.from_model, r.field_name, r.related_name));
	incoming.dedup();
	let mut names = BTreeMap::new();
	let mut aliases = BTreeMap::new();
	let mut candidates = Vec::new();
	for r in incoming {
		let (app, model) = r.from_model.split_once('.').unwrap_or(("", r.from_model));
		let identity = [app, model, r.field_name];
		let (name, alias) = if let Some(name) = r.related_name {
			let other_collection = CollectionMetadata::find_in(collections, target, name)
				.is_some_and(|field| !field.reverses(r.from_model, r.field_name, r.db_column));
			if !reserved.insert(name.into()) || other_collection {
				return Err(RelationshipLookupError::InvalidRelationship {
					reason: format!(
						"Reverse name '{target}.{name}' requested by {}.{} conflicts with a field or explicit reverse name",
						r.from_model, r.field_name
					),
				});
			}
			(name.to_owned(), None)
		} else {
			let name = canonical_name(identity);
			let alias = format!("{}_set", model.to_ascii_lowercase());
			*names.entry(name.clone()).or_insert(0) += 1;
			*aliases.entry(alias.clone()).or_insert(0) += 1;
			(name, Some(alias))
		};
		candidates.push((r, identity, name, alias));
	}
	reserved.extend(
		collections
			.iter()
			.filter(|field| field.from_model == target)
			.map(|field| field.field_name.to_owned()),
	);
	// Allocate every uncontested name before falling back to suffixed names.
	let mut occupied = reserved.clone();
	occupied.extend(names.keys().cloned());
	let mut accessors = Vec::new();
	for (relationship, identity, mut name, legacy_alias) in candidates {
		if relationship.related_name.is_none() && (reserved.contains(&name) || names[&name] > 1) {
			let base = format!("{name}_{}", suffix(identity));
			name.clone_from(&base);
			let mut n = 0;
			while !occupied.insert(name.clone()) {
				n += 1;
				name = format!("{base}_{n}");
			}
		}
		accessors.push(ReverseAccessor {
			canonical_name: name,
			legacy_alias,
			relationship,
		});
	}
	for accessor in &mut accessors {
		accessor.legacy_alias = accessor
			.legacy_alias
			.take()
			.filter(|alias| aliases[alias] == 1 && !occupied.contains(alias));
	}
	Ok(accessors)
}

impl RegistrySnapshot {
	/// Derive reverse accessors without adding relationships to the graph.
	pub fn reverse_accessors_for_model(&self, model: &str) -> Lookup<Vec<ReverseAccessor>> {
		let target = self.resolve_model(model)?;
		let mut reserved: BTreeSet<_> = target
			.fields
			.iter()
			.flat_map(|f| [f.name.to_owned(), f.db_column.to_owned()])
			.collect();
		for edge in target.relationships {
			reserved.insert(edge.field_name.into());
			if let Some(column) = edge.db_column {
				reserved.insert(column.into());
				if !target
					.fields
					.iter()
					.any(|f| f.name == edge.field_name && f.key_type.is_some())
				{
					reserved.insert(format!("{}_id", edge.field_name));
				}
			}
		}
		assign_reverse_accessors(
			target.qualified_name,
			reserved,
			self.relationships_to_model(model)?,
			self.collections,
		)
	}

	/// Resolve either the canonical name or an available short alias.
	pub fn resolve_reverse_accessor(
		&self,
		model: &str,
		name: &str,
	) -> Lookup<Option<ReverseAccessor>> {
		Ok(self
			.reverse_accessors_for_model(model)?
			.into_iter()
			.find(|a| a.canonical_name == name || a.legacy_alias.as_deref() == Some(name)))
	}
}

/// Derive accessors for a linked model.
pub fn reverse_accessors_for_model(model: &str) -> Lookup<Vec<ReverseAccessor>> {
	LINKED.reverse_accessors_for_model(model)
}

/// Resolve a linked reverse accessor by its canonical name or alias.
pub fn resolve_reverse_accessor(model: &str, name: &str) -> Lookup<Option<ReverseAccessor>> {
	LINKED.resolve_reverse_accessor(model, name)
}
