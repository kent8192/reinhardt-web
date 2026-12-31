//! Resolve identities only after collecting all declarations.
use super::{MODEL_DECLARATIONS, ModelDeclaration, RELATIONSHIPS, RelationshipMetadata};
use crate::relationships::{COLLECTIONS, CollectionMetadata};
use std::collections::BTreeMap;
use std::sync::LazyLock;

/// Failure to resolve a model or an edge in the selected registry.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RelationshipLookupError {
	/// No declaration has this identity.
	#[error("Model '{model}' was not found")]
	ModelNotFound {
		/// Requested name.
		model: String,
	},
	/// More than one app owns a model with this name.
	#[error("Ambiguous model '{model}' matches {candidates:?}")]
	AmbiguousModel {
		/// Unqualified input.
		model: String,
		/// Matching qualified names.
		candidates: Vec<&'static str>,
	},
	/// Distinct declarations claim a qualified name.
	#[error("Duplicate model '{model}' declared by {definitions:?}")]
	DuplicateModel {
		/// Conflicting qualified name.
		model: &'static str,
		/// Rust paths and source locations in deterministic order.
		definitions: Vec<(&'static str, &'static str)>,
	},
	/// A source exists but its target cannot be resolved.
	#[error("Cannot resolve target '{target}' of {model}.{field}")]
	UnresolvedTarget {
		/// Source model.
		model: &'static str,
		/// Source field.
		field: &'static str,
		/// Missing target.
		target: &'static str,
	},
	/// A reverse accessor or key declaration is invalid.
	#[error("{reason}")]
	InvalidRelationship {
		/// Field-level diagnostic including any affected cycle.
		reason: String,
	},
}

pub(super) type Lookup<T> = Result<T, RelationshipLookupError>;

/// Immutable native view over a complete or partial set of models.
#[derive(Clone, Debug, Default)]
pub struct RegistrySnapshot {
	pub(super) models: BTreeMap<&'static str, Vec<ModelDeclaration>>,
	pub(super) edges: Vec<RelationshipMetadata>,
	/// Explicit collections, which reserve names on their declaring model.
	pub(super) collections: &'static [CollectionMetadata],
}

pub(super) static LINKED: LazyLock<RegistrySnapshot> = LazyLock::new(RegistrySnapshot::linked);

impl RegistrySnapshot {
	/// Collect declarations without requiring the targets to be linked yet.
	pub fn new(declarations: &[ModelDeclaration]) -> Self {
		let mut registry = Self::default();
		let mut sorted = declarations.to_vec();
		sorted.sort_by_key(|m| (m.qualified_name, m.type_path, m.origin));
		for model in sorted {
			let bucket = registry.models.entry(model.qualified_name).or_default();
			if bucket.iter().any(|other| {
				(other.type_path, other.origin) == (model.type_path, model.origin)
					|| other
						.type_id_fn
						.zip(model.type_id_fn)
						.is_some_and(|(a, b)| a() == b())
			}) {
				continue;
			}
			bucket.push(model);
			registry.edges.extend(
				model
					.relationships
					.iter()
					.map(|r| r.metadata(model.qualified_name)),
			);
		}
		registry.sort_edges();
		registry
	}

	fn sort_edges(&mut self) {
		self.edges
			.sort_by_key(|r| (r.from_model, r.field_name, r.to_model));
		self.edges.dedup();
	}

	/// Collect the current binary's declarations and legacy hand-registered edges.
	pub fn linked() -> Self {
		let mut snapshot = Self::new(&MODEL_DECLARATIONS);
		snapshot.edges.extend_from_slice(&RELATIONSHIPS);
		snapshot.collections = &COLLECTIONS;
		snapshot.sort_edges();
		snapshot
	}

	/// Include legacy app metadata for endpoints without typed declarations.
	#[doc(hidden)]
	pub fn with_app_models(
		mut self,
		models: impl IntoIterator<Item = (&'static str, &'static str, &'static str)>,
	) -> Self {
		for (app_label, model_name, table_name) in models {
			let Some(qualified_name) = self
				.edges
				.iter()
				.flat_map(|r| [r.from_model, r.to_model])
				.find(|s| s.split_once('.') == Some((app_label, model_name)))
			else {
				continue;
			};
			self.models.entry(qualified_name).or_insert_with(|| {
				vec![ModelDeclaration {
					app_label,
					model_name,
					qualified_name,
					table_name,
					type_id_fn: None,
					type_path: model_name,
					origin: table_name,
					fields: &[],
					relationships: &[],
				}]
			});
		}
		self
	}

	/// Resolve a qualified identity exactly or a unique short name.
	pub fn resolve_model(&self, model: &str) -> Lookup<ModelDeclaration> {
		use RelationshipLookupError::*;
		let missing = || ModelNotFound {
			model: model.into(),
		};
		let definitions = if model.contains('.') {
			self.models.get(model).ok_or_else(missing)?
		} else {
			let mut matches = self.models.values().filter(|v| v[0].model_name == model);
			let first = matches.next().ok_or_else(missing)?;
			if let Some(second) = matches.next() {
				return Err(AmbiguousModel {
					model: model.into(),
					candidates: [first, second]
						.into_iter()
						.chain(matches)
						.map(|v| v[0].qualified_name)
						.collect(),
				});
			}
			first
		};
		if definitions.len() != 1 {
			return Err(DuplicateModel {
				model: definitions[0].qualified_name,
				definitions: definitions
					.iter()
					.map(|d| (d.type_path, d.origin))
					.collect(),
			});
		}
		Ok(definitions[0])
	}

	pub(super) fn target(&self, edge: &RelationshipMetadata) -> Lookup<ModelDeclaration> {
		self.resolve_model(edge.to_model)
			.map_err(|error| match error {
				RelationshipLookupError::ModelNotFound { .. } => {
					RelationshipLookupError::UnresolvedTarget {
						model: edge.from_model,
						field: edge.field_name,
						target: edge.to_model,
					}
				}
				other => other,
			})
	}

	/// Return outgoing declarations and fail on unresolved targets.
	pub fn relationships_for_model(&self, model: &str) -> Lookup<Vec<RelationshipMetadata>> {
		let source = self.resolve_model(model)?;
		self.edges
			.iter()
			.filter(|r| r.from_model == source.qualified_name || r.from_model == source.model_name)
			.map(|r| {
				let mut resolved = *r;
				resolved.from_model = self.resolve_model(r.from_model)?.qualified_name;
				resolved.to_model = self.target(r)?.qualified_name;
				Ok(resolved)
			})
			.collect()
	}

	/// Return incoming declarations, rejecting ambiguous or conflicting endpoints.
	pub fn relationships_to_model(&self, model: &str) -> Lookup<Vec<RelationshipMetadata>> {
		let target = self.resolve_model(model)?;
		self.edges
			.iter()
			.filter(|r| r.to_model == target.qualified_name || r.to_model == target.model_name)
			.map(|r| {
				let mut resolved = *r;
				resolved.from_model = self.resolve_model(r.from_model)?.qualified_name;
				resolved.to_model = self.target(r)?.qualified_name;
				Ok(resolved)
			})
			.collect()
	}
}

/// Resolve a model in the linked application.
pub fn resolve_model(model: &str) -> Lookup<ModelDeclaration> {
	LINKED.resolve_model(model)
}

/// Return declared outgoing relationships of a linked model.
pub fn relationships_for_model(model: &str) -> Lookup<Vec<RelationshipMetadata>> {
	LINKED.relationships_for_model(model)
}

/// Return declared incoming relationships of a linked model.
pub fn relationships_to_model(model: &str) -> Lookup<Vec<RelationshipMetadata>> {
	LINKED.relationships_to_model(model)
}
