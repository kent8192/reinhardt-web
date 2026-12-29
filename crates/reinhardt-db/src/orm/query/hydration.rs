//! Decode physical rows, load each requested prefix once, then attach leaves first.

use super::loading::{Hop, Plan};
use super::{Model, OrmExecutor, QueryRow, QuerySet};
use crate::backends::types::{QueryValue, Row};
use crate::orm::registry::ModelRuntimeDescriptor;
use crate::orm::relation_loading::{Column, Kind};
use crate::orm::{DynamicRecord, ExecutionContextId, database_value_to_query_value};
use reinhardt_core::exception::{Error, Result};
use reinhardt_query::Value;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

type Key = Vec<Value>;

enum Parent<'a, T> {
	Root(&'a T),
	Related(&'a DynamicRecord, ModelRuntimeDescriptor),
}

impl<T: Model> Parent<'_, T> {
	fn columns(&self, columns: &[Column]) -> Result<Key> {
		match self {
			Self::Root(model) => {
				let mut fields = model
					.encode_database_fields()
					.map_err(|e| Error::Validation(e.to_string()))?;
				columns
					.iter()
					.map(|column| {
						fields
							.remove(&column.logical)
							.map(database_value_to_query_value)
							.ok_or_else(|| {
								Error::Validation(format!("Missing key field {}", column.logical))
							})
					})
					.collect()
			}
			Self::Related(record, runtime) => {
				let model = record.retained()?;
				columns
					.iter()
					.map(|column| (runtime.field_value)(model, &column.logical))
					.collect()
			}
		}
	}

	fn key(&self, hop: &Hop) -> Result<Option<Key>> {
		let key = if matches!(hop.relation.kind, Kind::Forward) {
			match self {
				Self::Root(model) => model.__relation_key_snapshot(&hop.field)?,
				Self::Related(record, runtime) => {
					(runtime.relation_key_snapshot)(record.retained()?, &hop.field)?
				}
			}
		} else {
			Some(self.columns(&hop.relation.source_columns)?)
		};
		if let Some(values) = &key
			&& values.len() != hop.relation.source_columns.len()
		{
			return Err(Error::Validation(format!(
				"Incomplete key for {}",
				hop.field
			)));
		}
		Ok(key.filter(|values| !values.iter().any(Value::is_null)))
	}

	fn cache(
		&self,
		field: &str,
		scope: Option<ExecutionContextId>,
		key: Key,
		record: Option<DynamicRecord>,
	) -> Result<()> {
		match self {
			Self::Root(model) => model.__cache_relation_value(field, scope, key, record),
			Self::Related(parent, runtime) => {
				(runtime.cache_relation_value)(parent.retained()?, field, scope, key, record)?
			}
		}
		Ok(())
	}
}

// Value includes floating-point and other non-Hash types. Bucket common
// scalar keys, then compare complete typed tuples even on a hash collision.
#[derive(Default)]
struct Keys {
	distinct: Vec<Key>,
	buckets: HashMap<u64, Vec<usize>>,
}

impl Keys {
	fn bucket(key: &[Value]) -> u64 {
		let mut hash = DefaultHasher::new();
		for part in key {
			match part {
				Value::Int(v) => v.hash(&mut hash),
				Value::BigInt(v) => v.hash(&mut hash),
				Value::Uuid(v) => v.hash(&mut hash),
				Value::String(v) => v.hash(&mut hash),
				Value::Bytes(v) => v.hash(&mut hash),
				_ => std::mem::discriminant(part).hash(&mut hash),
			}
		}
		hash.finish()
	}

	fn find(&self, key: &[Value]) -> Option<usize> {
		self.buckets
			.get(&Self::bucket(key))?
			.iter()
			.copied()
			.find(|&i| self.distinct[i] == key)
	}

	fn insert(&mut self, key: Key) -> usize {
		if let Some(i) = self.find(&key) {
			return i;
		}
		let i = self.distinct.len();
		self.buckets.entry(Self::bucket(&key)).or_default().push(i);
		self.distinct.push(key);
		i
	}
}

#[derive(Default)]
struct Batch {
	// Joined batches preserve root row positions, including unmatched rows.
	records: Vec<Option<DynamicRecord>>,
	links: Vec<(usize, Key, Option<usize>)>,
}

impl Hop {
	fn extract(&self, row: &mut Row) -> Result<Option<DynamicRecord>> {
		let mut target = Row::new();
		for (column, alias) in &self.projection {
			let value = row
				.data
				.remove(alias)
				.ok_or_else(|| Error::Validation(format!("Missing joined column {alias}")))?;
			target.insert(column.clone(), value);
		}
		if self
			.relation
			.target_columns
			.iter()
			.any(|column| matches!(target.data.get(&column.physical), Some(QueryValue::Null)))
		{
			return Ok(None);
		}
		(self.runtime.decode_dynamic_record)(QueryRow::from_backend_row(target)).map(Some)
	}

	async fn prefetch<T: Model, E: OrmExecutor + ?Sized>(
		&self,
		parents: &[(usize, Parent<'_, T>)],
		db: &mut E,
		scope: Option<ExecutionContextId>,
	) -> Result<Batch> {
		let mut keys = Keys::default();
		let mut slots = Vec::new();
		for (parent_index, parent) in parents {
			if let Some(key) = parent.key(self)? {
				slots.push((*parent_index, keys.insert(key)));
			} else if !self.relation.collection() {
				parent.cache(&self.field, scope, Vec::new(), None)?;
			}
		}
		let mut batch = Batch::default();
		if keys.distinct.is_empty() {
			return Ok(batch);
		}
		let built = QuerySet::<T>::build_select_for_backend(
			&self.batch_query(&keys.distinct),
			db.backend(),
			db.is_cockroachdb(),
		)?;
		let mut matches = vec![None; keys.distinct.len()];
		for row in db.fetch_all_generated(built, None).await? {
			let target = (self.runtime.decode_dynamic_record)(QueryRow::from_backend_row(row))?;
			if !self.relation.collection() {
				let key = Parent::<T>::Related(&target, self.runtime)
					.columns(&self.relation.target_columns)?;
				let Some(slot) = keys.find(&key) else {
					continue;
				};
				matches[slot] = Some(batch.records.len());
			}
			batch.records.push(Some(target));
		}
		if !self.relation.collection() {
			for (parent, slot) in slots {
				batch
					.links
					.push((parent, keys.distinct[slot].clone(), matches[slot]));
			}
		}
		Ok(batch)
	}
}

impl Plan {
	fn parents<'a, T: Model>(
		&self,
		roots: &'a [T],
		batches: &'a [Batch],
		parent: Option<usize>,
	) -> Vec<(usize, Parent<'a, T>)> {
		match parent {
			None => roots.iter().map(Parent::Root).enumerate().collect(),
			Some(index) => batches[index]
				.records
				.iter()
				.enumerate()
				.filter_map(|(i, record)| {
					Some((
						i,
						Parent::Related(record.as_ref()?, self.hops[index].runtime),
					))
				})
				.collect(),
		}
	}

	pub(super) async fn hydrate<T: Model, E: OrmExecutor + ?Sized>(
		&self,
		mut rows: Vec<Row>,
		db: &mut E,
	) -> Result<Vec<T>> {
		if rows.is_empty() {
			return Ok(Vec::new());
		}
		let scope = db.execution_context_id();
		let mut batches = Vec::with_capacity(self.hops.len());
		for hop in &self.hops {
			let mut batch = Batch::default();
			if !hop.projection.is_empty() {
				batch.records = rows
					.iter_mut()
					.map(|row| hop.extract(row))
					.collect::<Result<_>>()?;
			}
			batches.push(batch);
		}
		let roots = QuerySet::<T>::decode_backend_rows(rows)?;
		for (index, hop) in self.hops.iter().enumerate() {
			let (previous, next) = batches.split_at_mut(index);
			let parents = self.parents(&roots, previous, hop.parent);
			let batch = &mut next[0];
			if hop.projection.is_empty() {
				*batch = hop.prefetch(&parents, db, scope).await?;
			} else {
				for (i, parent) in parents {
					let key = parent.key(hop)?.unwrap_or_default();
					let matched = batch.records[i].as_ref().map(|_| i);
					batch.links.push((i, key, matched));
				}
			}
		}
		// Child caches live on the retained models. Complete them before
		// cloning any of the records into their parents' markers.
		for hop in self.hops.iter().rev() {
			let batch = batches.pop().expect("one batch per hop");
			if hop.relation.collection() {
				continue;
			}
			let parents = self.parents(&roots, &batches, hop.parent);
			let mut links = batch.links.into_iter().peekable();
			for (i, parent) in parents {
				if let Some((_, key, matched)) = links.next_if(|link| link.0 == i) {
					let target = matched.and_then(|slot| batch.records[slot].clone());
					parent.cache(&hop.field, scope, key, target)?;
				}
			}
		}
		Ok(roots)
	}
}
