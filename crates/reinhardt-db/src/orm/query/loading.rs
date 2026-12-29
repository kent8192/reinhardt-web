//! A finite, breadth-first plan shared by the SQL projection and row decoder.

use super::{Model, QuerySet};
use crate::migrations::model_registry::{ModelMetadata, global_registry};
use crate::orm::registry::{ModelRuntimeDescriptor, global_model_registry};
use crate::orm::relation_loading::{Column, Kind, Relation};
use reinhardt_core::exception::{Error, Result};
use reinhardt_query::prelude::{
	Alias, ColumnRef, Condition, Expr, ExprTrait, Query, SelectStatement, TableRef, Value,
};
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

impl<T: Model> QuerySet<T> {
	pub(super) fn loading_plan(&self) -> Result<Option<Plan>> {
		let mut queue = VecDeque::new();
		for (paths, joined) in [
			(&self.select_related_fields, true),
			(&self.prefetch_related_fields, false),
		] {
			for path in paths {
				if !joined
					&& self
						.typed_prefetch_related
						.iter()
						.any(|typed| typed.field == *path)
				{
					continue;
				}
				queue.push_back((None, path, path.split("__"), joined));
			}
		}
		if queue.is_empty() {
			return Ok(None);
		}
		let Some(root) = global_registry().get_model(T::app_label(), T::model_name()) else {
			return Ok(None);
		};
		let mut aliases: HashSet<_> = root.fields.keys().cloned().collect();
		let mut hops: Vec<Hop> = Vec::new();
		let mut prefixes = HashMap::new();
		while let Some((parent, path, mut parts, joined)) = queue.pop_front() {
			let Some(field) = parts.next() else { continue };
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
			queue.push_back((Some(index), path, parts, joined));
		}
		Ok(Some(Plan { hops }))
	}
}

fn column(table: &str, name: &str) -> (Alias, Alias) {
	(Alias::new(table), Alias::new(name))
}

fn matches_columns<'a>(
	left: &str,
	source: impl Iterator<Item = &'a str>,
	right: &str,
	target: &[Column],
) -> Condition {
	source
		.zip(target)
		.fold(Condition::all(), |condition, (local, remote)| {
			condition.add(Expr::col(column(left, local)).equals(column(right, &remote.physical)))
		})
}

impl Plan {
	pub(super) fn select<T: Model>(&self, query: &QuerySet<T>, stmt: &mut SelectStatement) {
		let root = query.root_alias();
		let mut reserved: HashSet<_> = query.manual_join_aliases().collect();
		reserved.insert(root.to_owned());
		reserved.extend(
			query
				.expression_relation_join_graph_for_query()
				.joins()
				.iter()
				.map(|join| join.alias.clone()),
		);
		let mut aliases = Vec::<String>::new();
		for (index, hop) in self.hops.iter().enumerate() {
			let mut alias = format!("__sr_{index}");
			while !reserved.insert(alias.clone()) {
				alias.push('_');
			}
			if !hop.projection.is_empty() {
				let source = hop.parent.map_or(root, |i| &aliases[i]);
				let relation = &hop.relation;
				stmt.left_join(
					TableRef::table_alias(
						Alias::new(&relation.target.table_name),
						Alias::new(&alias),
					),
					matches_columns(
						source,
						relation.source_columns.iter().map(|c| c.physical.as_str()),
						&alias,
						&relation.target_columns,
					),
				);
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
						matches_columns(
							through,
							link.target.iter().map(String::as_str),
							table,
							&relation.target_columns,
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
}

impl Plan {
	// The preview API has root PKs only. Walk from those rows in SQL when a
	// foreign key or a shared component cannot be derived from the PK alone.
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
					matches_columns(
						&through,
						link.source.iter().map(String::as_str),
						&source,
						&relation.source_columns,
					),
				);
				matches_columns(
					&through,
					link.target.iter().map(String::as_str),
					&target,
					&relation.target_columns,
				)
			} else {
				matches_columns(
					&source,
					relation.source_columns.iter().map(|c| c.physical.as_str()),
					&target,
					&relation.target_columns,
				)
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
