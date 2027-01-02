use super::{Model, QuerySet};
use crate::migrations::model_registry::{ModelMetadata, global_registry};
use crate::orm::registry::{ModelRuntimeDescriptor, global_model_registry};
use crate::orm::relation_loading::{Column, Kind, Relation};
use crate::orm::relations::{RelationJoinGraph, RelationMultiplicity};
use reinhardt_core::exception::{Error, Result};
use reinhardt_query::prelude::{
	Alias, ColumnRef, Condition, Expr, ExprTrait, Query, SelectStatement, TableRef, Value,
};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};

pub(super) struct Hop {
	pub field: String,
	pub parent: Option<usize>,
	pub relation: Relation,
	pub runtime: ModelRuntimeDescriptor,
	pub projection: Vec<(String, String)>,
}

pub(super) struct Plan {
	pub hops: Vec<Hop>,
}

struct PendingPath<'a> {
	parent: Option<usize>,
	path: Cow<'a, str>,
	parts: VecDeque<&'a str>,
	joined: bool,
}

impl<T: Model> QuerySet<T> {
	pub(super) fn loading_plan(&self) -> Result<Option<Plan>> {
		let mut queue = VecDeque::new();
		for path in &self.select_related_fields {
			queue.push_back(PendingPath {
				parent: None,
				path: Cow::Borrowed(path.as_str()),
				parts: path.split("__").collect(),
				joined: true,
			});
		}
		for typed in &self.typed_select_related {
			let parts: VecDeque<&str> = typed.steps.iter().map(|step| step.name.as_ref()).collect();
			let display = typed
				.steps
				.iter()
				.map(|step| step.name.as_ref())
				.collect::<Vec<_>>()
				.join("__");
			queue.push_back(PendingPath {
				parent: None,
				path: Cow::Owned(display),
				parts,
				joined: true,
			});
		}
		for path in &self.prefetch_related_fields {
			if self
				.typed_prefetch_related
				.iter()
				.any(|typed| typed.field == *path)
			{
				continue;
			}
			queue.push_back(PendingPath {
				parent: None,
				path: Cow::Borrowed(path.as_str()),
				parts: path.split("__").collect(),
				joined: false,
			});
		}
		if queue.is_empty() {
			return Ok(None);
		}
		let Some(root) = global_registry().get_model(T::app_label(), T::model_name()) else {
			return Ok(None);
		};
		let mut aliases: HashSet<_> = root
			.fields
			.iter()
			.flat_map(|(column, meta)| {
				std::iter::once(column.clone()).chain(meta.params.get("db_column").cloned())
			})
			.collect();
		let mut hops: Vec<Hop> = Vec::new();
		let mut prefixes = HashMap::new();
		while let Some(PendingPath {
			parent,
			path,
			mut parts,
			joined,
		}) = queue.pop_front()
		{
			let Some(field) = parts.pop_front() else {
				continue;
			};
			let index = if let Some(&index) = prefixes.get(&(parent, field)) {
				index
			} else {
				let source = parent.map_or(&root, |i: usize| &hops[i].relation.target);
				let relation = Relation::resolve(source, field).map_err(|error| {
					Error::Validation(format!("Invalid relationship path '{path}': {error}"))
				})?;
				if joined && relation.collection() {
					return Err(Error::Validation(format!(
						"select_related path '{path}' contains collection '{field}'. Use prefetch_related instead"
					)));
				}
				let target = &relation.target;
				let runtime = global_model_registry()
					.runtime(&target.app_label, &target.model_name)
					.ok_or_else(|| {
						Error::Validation(format!(
							"Missing decoder for {}.{} in '{path}'",
							target.app_label, target.model_name
						))
					})?;
				let index = hops.len();
				let mut projection = Vec::new();
				if joined {
					let mut columns: Vec<_> = target
						.fields
						.iter()
						.map(|(column, meta)| {
							meta.params.get("db_column").unwrap_or(column).clone()
						})
						.collect();
					columns.sort();
					for (n, column) in columns.into_iter().enumerate() {
						let mut alias = format!("__sr_{index}__{column}");
						// PostgreSQL truncates identifiers longer than 63 bytes.
						if alias.len() > 63
							|| aliases.contains(&alias)
							|| self.is_projection_alias(&alias)
						{
							alias = format!("__sr_{index}_c{n}");
							while aliases.contains(&alias) || self.is_projection_alias(&alias) {
								alias.push('_');
							}
						}
						aliases.insert(alias.clone());
						projection.push((column, alias));
					}
				}
				prefixes.insert((parent, field), index);
				hops.push(Hop {
					field: field.into(),
					parent,
					relation,
					runtime,
					projection,
				});
				index
			};
			queue.push_back(PendingPath {
				parent: Some(index),
				path,
				parts,
				joined,
			});
		}
		Ok(Some(Plan { hops }))
	}
}

fn column(table: &str, name: &str) -> (Alias, Alias) {
	(Alias::new(table), Alias::new(name))
}

/// Joins a referenced key to the columns which reference it.
///
/// The key is the left operand because SQLite compares two columns with the
/// collation of the left one, and checks foreign keys with the key's collation.
fn references<'a>(
	table: &str,
	key: &[Column],
	referencing: &str,
	columns: impl Iterator<Item = &'a str>,
) -> Condition {
	key.iter()
		.zip(columns)
		.fold(Condition::all(), |condition, (key, local)| {
			condition
				.add(Expr::col(column(table, &key.physical)).equals(column(referencing, local)))
		})
}

/// Joins both sides of a relationship stored without a link table.
fn direct_join(relation: &Relation, source: &str, target: &str) -> Condition {
	let (source, target) = (
		(source, &relation.source_columns),
		(target, &relation.target_columns),
	);
	let (key, referencing) = if matches!(relation.kind, Kind::Forward) {
		(target, source)
	} else {
		(source, target)
	};
	references(
		key.0,
		key.1,
		referencing.0,
		referencing.1.iter().map(|column| column.physical.as_str()),
	)
}

impl Plan {
	/// Adds the keys of the root models which a projection of `query` omits.
	///
	/// Without them, the decoded models would hold default values instead of the
	/// keys which select their related rows.
	pub(super) fn project_keys<'a, T: Model>(
		&self,
		query: &'a QuerySet<T>,
	) -> Cow<'a, QuerySet<T>> {
		if query.selected_fields.is_none() && query.deferred_fields.is_empty() {
			return Cow::Borrowed(query);
		}
		let mut query = query.clone();
		let keys = self
			.hops
			.iter()
			.filter(|hop| hop.parent.is_none())
			.flat_map(|hop| &hop.relation.source_columns);
		for key in keys {
			let qualified = format!("{}.{}", query.root_alias(), key.physical);
			if let Some(fields) = &mut query.selected_fields
				&& !fields.contains(&key.physical)
				&& !fields.contains(&qualified)
			{
				fields.push(key.physical.clone());
			}
			query.deferred_fields.retain(|field| *field != key.logical);
		}
		Cow::Owned(query)
	}

	pub(super) fn select<T: Model>(
		&self,
		query: &QuerySet<T>,
		relation_joins: &RelationJoinGraph,
		stmt: &mut SelectStatement,
	) {
		let root = query.root_alias();
		let mut reserved: HashSet<_> = query.manual_join_aliases().collect();
		reserved.insert(root.to_owned());
		reserved.extend(relation_joins.joins().iter().map(|join| join.alias.clone()));
		let mut aliases = Vec::<String>::new();
		for (index, hop) in self.hops.iter().enumerate() {
			let source = hop.parent.map_or(root, |i| aliases[i].as_str());
			let existing_alias = relation_joins
				.joins()
				.iter()
				.find(|join| {
					join.source_alias == source
						&& join.relation_name == hop.field
						&& join.target_table == hop.relation.target.table_name
						&& join.multiplicity == RelationMultiplicity::Single
				})
				.map(|join| join.alias.clone());
			let alias = if let Some(alias) = existing_alias {
				alias
			} else {
				let mut alias = format!("__sr_{index}");
				while !reserved.insert(alias.clone()) {
					alias.push('_');
				}
				if !hop.projection.is_empty() {
					let relation = &hop.relation;
					stmt.left_join(
						TableRef::table_alias(
							Alias::new(&relation.target.table_name),
							Alias::new(&alias),
						),
						direct_join(relation, source, &alias),
					);
				}
				alias
			};
			if !hop.projection.is_empty() {
				for (name, projected) in &hop.projection {
					stmt.expr_as(Expr::col(column(&alias, name)), Alias::new(projected));
				}
			}
			aliases.push(alias);
		}
	}
}

impl Hop {
	pub(super) fn batch_query(&self, keys: &[Vec<Value>]) -> SelectStatement {
		let relation = &self.relation;
		let table = &relation.target.table_name;
		let mut stmt = Query::select();
		stmt.from(Alias::new(table));
		let (filter_table, columns): (&str, Vec<_>) = match &relation.kind {
			Kind::ManyToMany(link) => {
				let through = if table == "__through" {
					"__links"
				} else {
					"__through"
				};
				stmt.column(ColumnRef::table_asterisk(Alias::new(table)))
					.inner_join(
						TableRef::table_alias(Alias::new(&link.table), Alias::new(through)),
						references(
							table,
							&relation.target_columns,
							through,
							link.target.iter().map(String::as_str),
						),
					);
				(through, link.source.iter().map(String::as_str).collect())
			}
			_ => {
				stmt.column(ColumnRef::Asterisk);
				(
					table,
					relation
						.target_columns
						.iter()
						.map(|c| c.physical.as_str())
						.collect(),
				)
			}
		};
		if let [name] = columns.as_slice() {
			stmt.and_where(
				Expr::col(column(filter_table, name)).is_in(keys.iter().map(|key| key[0].clone())),
			);
		} else {
			let mut any = Condition::any();
			for key in keys {
				let mut all = Condition::all();
				for (name, value) in columns.iter().zip(key) {
					all =
						all.add(Expr::col(column(filter_table, name)).eq(Expr::val(value.clone())));
				}
				any = any.add(all);
			}
			stmt.cond_where(any);
		}
		stmt
	}

	/// Names the column which carries the slot of the matching key in
	/// [`Self::slot_query`]. No column of the target has the same name.
	pub(super) fn slot_column(&self) -> String {
		let columns: HashSet<_> = self
			.relation
			.target
			.fields
			.iter()
			.map(|(column, meta)| meta.params.get("db_column").unwrap_or(column).as_str())
			.collect();
		let mut name = "__slot".to_owned();
		while columns.contains(name.as_str()) {
			name.push('_');
		}
		name
	}

	/// Selects the target of each key separately and tags it with the slot of
	/// that key in the column `tag`.
	///
	/// The predicate is the one lazy loading uses, so the database applies the
	/// same collation to both.
	pub(super) fn slot_query<'a>(
		&self,
		tag: &str,
		keys: impl IntoIterator<Item = (usize, &'a [Value])>,
	) -> Option<SelectStatement> {
		let mut branches = keys.into_iter().map(|(slot, key)| {
			let mut stmt = Query::select();
			stmt.column(ColumnRef::Asterisk)
				.expr_as(Expr::val(slot as i64), Alias::new(tag))
				.from(Alias::new(&self.relation.target.table_name));
			for (column, value) in self.relation.target_columns.iter().zip(key) {
				stmt.and_where(
					Expr::col(Alias::new(&column.physical)).eq(Expr::val(value.clone())),
				);
			}
			stmt
		});
		let mut stmt = branches.next()?;
		for branch in branches {
			stmt.union_all(branch);
		}
		Some(stmt)
	}
}

impl Plan {
	pub(super) fn preview(
		&self,
		root: &ModelMetadata,
		path: &str,
		pks: &[i64],
	) -> Option<SelectStatement> {
		let (pk, _) = root.relation_column(None)?;
		let mut stmt = Query::select();
		let mut parent = None;
		let mut source = "root".to_owned();
		stmt.from_as(Alias::new(&root.table_name), Alias::new(&source))
			.and_where(Expr::col(column(&source, pk)).is_in(pks.iter().copied()));
		for field in path.split("__") {
			let (index, hop) = self
				.hops
				.iter()
				.enumerate()
				.find(|(_, hop)| hop.parent == parent && hop.field == field)?;
			let relation = &hop.relation;
			let target = format!("__pf_{index}");
			let condition = if let Kind::ManyToMany(link) = &relation.kind {
				let through = format!("__link_{index}");
				stmt.inner_join(
					TableRef::table_alias(Alias::new(&link.table), Alias::new(&through)),
					references(
						&source,
						&relation.source_columns,
						&through,
						link.source.iter().map(String::as_str),
					),
				);
				references(
					&target,
					&relation.target_columns,
					&through,
					link.target.iter().map(String::as_str),
				)
			} else {
				direct_join(relation, &source, &target)
			};
			stmt.inner_join(
				TableRef::table_alias(Alias::new(&relation.target.table_name), Alias::new(&target)),
				condition,
			);
			source = target;
			parent = Some(index);
		}
		stmt.column(ColumnRef::table_asterisk(Alias::new(source)));
		Some(stmt)
	}
}

#[cfg(all(test, feature = "migrations", feature = "associations"))]
mod tests;
