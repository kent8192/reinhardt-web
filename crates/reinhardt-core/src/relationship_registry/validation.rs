//! Declaration cycles are diagnostics. Only invalid field resolution prevents startup.
use super::{
	DeclaredRelationshipEdge, Deferrable, ModelDeclaration, RegistrySnapshot,
	RelationshipLookupError, RelationshipMetadata, RelationshipType,
	snapshot::{LINKED, Lookup},
};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::{PoisonError, RwLock};

/// Pairs of distinct Rust key types which may reference each other.
static COMPATIBLE_KEY_TYPES: RwLock<BTreeSet<(&str, &str)>> = RwLock::new(BTreeSet::new());

/// Permits references between exactly these two key types in either direction.
///
/// The ORM also compares their storage, so an entry here never replaces its checks.
#[doc(hidden)]
pub fn register_compatible_key_types(left: &'static str, right: &'static str) {
	COMPATIBLE_KEY_TYPES
		.write()
		.unwrap_or_else(PoisonError::into_inner)
		.insert((left.min(right), left.max(right)));
}

fn compatible_key_types(left: &str, right: &str) -> bool {
	left == right
		|| COMPATIBLE_KEY_TYPES
			.read()
			.unwrap_or_else(PoisonError::into_inner)
			.contains(&(left.min(right), left.max(right)))
}

/// One elementary cycle in forward declaration order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelationshipCycle {
	/// Closing edge points to the first edge's source.
	pub edges: Vec<RelationshipMetadata>,
}

impl fmt::Display for RelationshipCycle {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		for edge in &self.edges {
			write!(f, "{}.{} -> ", edge.from_model, edge.field_name)?;
		}
		if let Some(last) = self.edges.last() {
			f.write_str(last.to_model)?;
		}
		Ok(())
	}
}

/// A non-blocking diagnostic for inserting the first rows into empty tables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CycleSeedingWarning {
	/// Only mandatory, immediately checked references appear here.
	pub cycle: RelationshipCycle,
}

impl fmt::Display for CycleSeedingWarning {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(
			f,
			"Required, immediately checked foreign keys can prevent inserting initial data in {}. Make a reference optional (null = true), defer checks (deferrable = Deferred) where supported, or use a database trigger to create both rows in one statement.",
			self.cycle
		)
	}
}

/// Successful validation including any non-fatal diagnostics.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RegistryValidationReport {
	/// Mandatory, immediately checked cycles.
	pub warnings: Vec<CycleSeedingWarning>,
}

type Graph = BTreeMap<&'static str, Vec<RelationshipMetadata>>;

// The least qualified name is the unique start of a cycle. Limit each
// search to nodes that can reach that start, avoiding paths through DAGs.
fn cycles(edges: impl Iterator<Item = RelationshipMetadata>) -> Vec<RelationshipCycle> {
	let mut graph = Graph::new();
	let mut parents = Graph::new();
	for edge in edges {
		graph.entry(edge.from_model).or_default().push(edge);
		parents.entry(edge.to_model).or_default().push(edge);
	}
	let mut found = Vec::new();
	for &start in graph.keys() {
		let mut reachable = BTreeSet::new();
		let mut pending = vec![start];
		while let Some(node) = pending.pop() {
			if !reachable.insert(node) {
				continue;
			}
			pending.extend(
				parents
					.get(node)
					.into_iter()
					.flatten()
					.map(|e| e.from_model)
					.filter(|&name| name >= start),
			);
		}
		// Removing the active path, then restoring on backtracking, preserves
		// parallel fields and overlapping cycles that a global visited set loses.
		walk(
			&graph,
			start,
			start,
			&mut reachable,
			&mut Vec::new(),
			&mut found,
		);
	}
	found
}

fn walk(
	graph: &Graph,
	start: &str,
	node: &'static str,
	available: &mut BTreeSet<&'static str>,
	path: &mut Vec<RelationshipMetadata>,
	found: &mut Vec<RelationshipCycle>,
) {
	available.remove(node);
	for &edge in graph.get(node).into_iter().flatten() {
		path.push(edge);
		if edge.to_model == start {
			found.push(RelationshipCycle {
				edges: path.clone(),
			});
		} else if available.contains(edge.to_model) {
			walk(graph, start, edge.to_model, available, path, found);
		}
		path.pop();
	}
	available.insert(node);
}

impl RegistrySnapshot {
	fn detail(&self, r: &RelationshipMetadata) -> Option<&'static DeclaredRelationshipEdge> {
		self.models
			.get(r.from_model)?
			.first()?
			.relationships
			.iter()
			.find(|e| e.field_name == r.field_name)
	}

	fn resolved_edges(&self) -> Lookup<Vec<RelationshipMetadata>> {
		let mut edges = Vec::new();
		for &edge in &self.edges {
			edges.push(RelationshipMetadata {
				from_model: self.resolve_model(edge.from_model)?.qualified_name,
				to_model: self.target(&edge)?.qualified_name,
				..edge
			});
		}
		Ok(edges)
	}

	/// Discover all elementary cycles without treating them as errors.
	pub fn detect_relationship_cycles(&self) -> Lookup<Vec<RelationshipCycle>> {
		Ok(cycles(self.resolved_edges()?.into_iter()))
	}

	// Follow field dependencies, not model dependencies. A typed PK ends
	// inference even when the models refer back to one another.
	fn target_key(
		&self,
		mut target: ModelDeclaration,
		mut field: Option<&str>,
	) -> Result<&'static str, String> {
		let mut path = Vec::new();
		loop {
			let name = target.qualified_name;
			let column = target
				.fields
				.iter()
				.find(|f| field.map_or(f.is_primary_key, |key| f.name == key));
			let key = column
				.map(|f| f.name)
				.or(field)
				.ok_or_else(|| format!("{name} has no primary key"))?;
			if let Some(concrete) = column.and_then(|f| f.key_type) {
				return Ok(concrete());
			}
			let Some(next) = target.relationships.iter().find(|e| e.field_name == key) else {
				return Err(if column.is_none() {
					format!("missing target field {name}.{key}")
				} else {
					format!("unresolved key type for {name}.{key}")
				});
			};
			if let Some(concrete) = next.reference_key_type {
				return Ok(concrete());
			}
			let step = format!("{name}.{key}");
			if path.contains(&step) {
				path.push(step);
				return Err(format!(
					"circular key inference with unresolved key types in {}",
					path.join(" -> ")
				));
			}
			path.push(step);
			target = self
				.target(&next.metadata(name))
				.map_err(|e| e.to_string())?;
			field = next.to_field;
		}
	}

	/// Validate all linked models before startup or migration work. Valid cycles
	/// are accepted, including self-references and mutual references.
	pub fn validate_registry(&self) -> Lookup<RegistryValidationReport> {
		for name in self.models.keys() {
			self.resolve_model(name)?;
		}
		let edges = self.resolved_edges()?;
		for name in self.models.keys() {
			self.reverse_accessors_for_model(name)?;
		}
		let mut immediate = Vec::new();
		for edge in &edges {
			let Some(detail) = self.detail(edge) else {
				continue;
			};
			if matches!(edge.relationship_type, RelationshipType::ManyToMany) {
				continue;
			}
			let target = self.target(edge)?;
			let check = self.target_key(target, detail.to_field).and_then(|key| {
				if let Some(reference) = detail.reference_key_type
					&& !compatible_key_types(reference(), key)
				{
					return Err(format!(
						"incompatible reference type {} and target {}.{} of type {key}",
						reference(),
						target.qualified_name,
						detail.to_field.unwrap_or("primary key")
					));
				}
				Ok(())
			});
			if let Err(reason) = check {
				let path = cycles(edges.iter().copied())
					.into_iter()
					.find(|c| c.edges.contains(edge))
					.map(|c| c.to_string())
					.unwrap_or_else(|| {
						format!(
							"{}.{} -> {}",
							edge.from_model, edge.field_name, edge.to_model
						)
					});
				return Err(RelationshipLookupError::InvalidRelationship {
					reason: format!("{path}: {reason}"),
				});
			}
			if detail.required && detail.deferrable != Some(Deferrable::Deferred) {
				immediate.push(*edge);
			}
		}
		Ok(RegistryValidationReport {
			warnings: cycles(immediate.into_iter())
				.into_iter()
				.map(|cycle| CycleSeedingWarning { cycle })
				.collect(),
		})
	}
}

/// Find cycles among all linked declarations.
pub fn detect_relationship_cycles() -> Lookup<Vec<RelationshipCycle>> {
	LINKED.detect_relationship_cycles()
}

/// Validate the entire linked graph, irrespective of installed app filters.
pub fn validate_registry() -> Lookup<RegistryValidationReport> {
	LINKED.validate_registry()
}
