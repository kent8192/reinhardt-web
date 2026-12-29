//! Reverse names occupy a single namespace per target, including target fields.
use super::{
	RegistrySnapshot, RelationshipLookupError, RelationshipMetadata,
	snapshot::{LINKED, Lookup},
};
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
		let mut names = BTreeMap::new();
		let mut aliases = BTreeMap::new();
		let mut candidates = Vec::new();
		for r in self.relationships_to_model(model)? {
			let source = self.resolve_model(r.from_model)?;
			let identity = [source.app_label, source.model_name, r.field_name];
			let (name, alias) = if let Some(name) = r.related_name {
				if !reserved.insert(name.into()) {
					return Err(RelationshipLookupError::InvalidRelationship {
						reason: format!(
							"Reverse name '{}.{}' requested by {}.{} conflicts with a field or explicit reverse name",
							target.qualified_name, name, r.from_model, r.field_name
						),
					});
				}
				(name.to_owned(), None)
			} else {
				let name = format!("{}_set", identity.map(|s| s.to_snake_case()).join("_"));
				let alias = format!("{}_set", source.model_name.to_ascii_lowercase());
				*names.entry(name.clone()).or_insert(0) += 1;
				*aliases.entry(alias.clone()).or_insert(0) += 1;
				(name, Some(alias))
			};
			candidates.push((r, identity, name, alias));
		}
		// Allocate every uncontested name before falling back to suffixed names.
		let mut occupied = reserved.clone();
		occupied.extend(names.keys().cloned());
		let mut accessors = Vec::new();
		for (relationship, identity, mut name, legacy_alias) in candidates {
			if relationship.related_name.is_none() && (reserved.contains(&name) || names[&name] > 1)
			{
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
