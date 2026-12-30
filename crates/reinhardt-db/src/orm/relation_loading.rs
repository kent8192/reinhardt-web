use crate::migrations::ForeignKeyInfo;
use crate::migrations::model_registry::{FieldMetadata, ModelMetadata, global_registry};
use crate::naming::to_snake_case;
use reinhardt_core::exception::{Error, Result};
use reinhardt_core::relationships::{RELATIONSHIPS, RelationshipMetadata, RelationshipType};
use std::collections::{HashMap, HashSet};

pub(super) struct Column {
	pub logical: String,
	pub physical: String,
}

impl Column {
	fn new(column: &str, metadata: &FieldMetadata) -> Self {
		Self {
			logical: metadata
				.params
				.get("logical_name")
				.map_or(column, String::as_str)
				.into(),
			physical: column.into(),
		}
	}

	fn resolve<'a>(
		model: &'a ModelMetadata,
		field: Option<&str>,
	) -> Result<(Self, &'a FieldMetadata)> {
		let (column, metadata) = model
			.relation_column(field)
			.ok_or_else(|| invalid(model, field.unwrap_or("primary key"), "missing column"))?;
		Ok((Self::new(column, metadata), metadata))
	}

	/// Finds the column of `target` which `reference` selects.
	fn referenced<'a>(
		target: &'a ModelMetadata,
		reference: &FieldMetadata,
	) -> Result<(Self, &'a FieldMetadata)> {
		let logical = reference.params.get("fk_target_field").map(String::as_str);
		let foreign_key = reference.foreign_key.as_ref();
		let (column, metadata) =
			target
				.referenced_column(logical, foreign_key)
				.ok_or_else(|| {
					let declared = foreign_key.and_then(ForeignKeyInfo::declared_column);
					let name = logical.or(declared).unwrap_or("primary key");
					invalid(target, name, "missing column")
				})?;
		Ok((Self::new(column, metadata), metadata))
	}
}

fn invalid(model: &ModelMetadata, field: &str, reason: &str) -> Error {
	Error::Validation(format!(
		"{}.{}.{field}: {reason}",
		model.app_label, model.model_name
	))
}

fn lookup(name: &str) -> Result<ModelMetadata> {
	let registry = global_registry();
	match name.split_once('.') {
		Some((app, model)) => registry.get_model(app, model),
		None => registry.find_model_by_name(name),
	}
	.ok_or_else(|| Error::Validation(format!("Unregistered or ambiguous model {name}")))
}

fn identity(model: &ModelMetadata) -> String {
	format!("{}.{}", model.app_label, model.model_name)
}

pub(super) struct Through {
	pub table: String,
	pub source: Vec<String>,
	pub target: Vec<String>,
}

pub(super) enum Kind {
	Forward,
	ReverseOne,
	ReverseMany,
	ManyToMany(Through),
}

pub(super) struct Relation {
	pub target: ModelMetadata,
	pub source_columns: Vec<Column>,
	pub target_columns: Vec<Column>,
	pub kind: Kind,
}

impl Relation {
	pub(super) fn collection(&self) -> bool {
		matches!(self.kind, Kind::ReverseMany | Kind::ManyToMany(_))
	}

	pub(super) fn forward(source: &ModelMetadata, field: &str) -> Result<Self> {
		let id = format!("{field}_id");
		let (_, reference) = source
			.relation_column(Some(&id))
			.ok_or_else(|| invalid(source, field, "missing reference column"))?;
		let params = &reference.params;
		let name = params
			.get("fk_target")
			.ok_or_else(|| invalid(source, field, "missing target model"))?;
		let qualified = params
			.get("fk_target_app")
			.map(|app| format!("{app}.{name}"));
		let target = lookup(qualified.as_deref().unwrap_or(name))
			.map_err(|err| invalid(source, field, &err.to_string()))?;
		let shared = params
			.get("fk_shared_fields")
			.into_iter()
			.flat_map(|fields| fields.split(','));
		let pairs = shared.chain(std::iter::once(id.as_str()));
		let mut source_columns = Vec::new();
		let mut target_columns = Vec::new();
		for local in pairs {
			let (left, local_field) = Column::resolve(source, Some(local))?;
			let (right, remote_field) = if local == id {
				Column::referenced(&target, reference)?
			} else {
				Column::resolve(&target, Some(local))?
			};
			if local != id && (local_field.is_nullable() || remote_field.is_nullable()) {
				let side = if local_field.is_nullable() {
					"source"
				} else {
					"target"
				};
				return Err(invalid(
					source,
					field,
					&format!("nullable {side} shared field {local}"),
				));
			}
			let context = format!(
				"{}.{}.{field}: {local} -> {}.{}.{}",
				source.app_label,
				source.model_name,
				target.app_label,
				target.model_name,
				right.physical
			);
			global_registry()
				.validate_key_pair(local_field, remote_field, &context)
				.map_err(|error| Error::Validation(error.to_string()))?;
			source_columns.push(left);
			target_columns.push(right);
		}
		Ok(Self {
			target,
			source_columns,
			target_columns,
			kind: Kind::Forward,
		})
	}

	pub(super) fn resolve(source: &ModelMetadata, field: &str) -> Result<Self> {
		let name = identity(source);
		let forward = RELATIONSHIPS
			.iter()
			.find(|rel| rel.from_model == name && rel.field_name == field);
		let reverse = forward.is_none();
		let declaration = match forward {
			Some(rel) => rel,
			None => reverse_accessor(source, field)?,
		};
		let destination = lookup(if reverse {
			declaration.from_model
		} else {
			declaration.to_model
		})?;
		if declaration.relationship_type == RelationshipType::ManyToMany {
			return Self::many_to_many(source, destination, declaration, reverse);
		}
		let mut relation = Self::forward(
			if reverse { &destination } else { source },
			declaration.field_name,
		)?;
		let expected = if reverse { source } else { &destination };
		if identity(&relation.target) != identity(expected) {
			return Err(invalid(source, field, "conflicting target identities"));
		}
		if reverse {
			relation.target = destination;
			std::mem::swap(&mut relation.source_columns, &mut relation.target_columns);
			relation.kind = if declaration.relationship_type == RelationshipType::OneToOne {
				Kind::ReverseOne
			} else {
				Kind::ReverseMany
			};
		}
		Ok(relation)
	}

	fn many_to_many(
		source: &ModelMetadata,
		target: ModelMetadata,
		declaration: &RelationshipMetadata,
		reverse: bool,
	) -> Result<Self> {
		let (left, right) = if reverse {
			(&target, source)
		} else {
			(source, &target)
		};
		let field = declaration.field_name;
		let options = left
			.many_to_many_fields
			.iter()
			.find(|m| m.field_name == field);
		let table = options
			.and_then(|m| m.through.as_deref())
			.or(declaration.through_table)
			.map(str::to_owned)
			.unwrap_or_else(|| crate::m2m_naming::default_through_table(&left.table_name, field));
		let (from, to) =
			crate::m2m_naming::default_m2m_columns(&left.table_name, &right.table_name);
		let from = options
			.and_then(|m| m.source_field.as_ref())
			.unwrap_or(&from);
		let to = options.and_then(|m| m.target_field.as_ref()).unwrap_or(&to);
		let through = options.and_then(|m| m.through.as_ref()).and_then(|name| {
			global_registry()
				.get_models()
				.into_iter()
				.find(|model| model.table_name == *name)
		});
		let endpoint =
			|model: &ModelMetadata, column: &str| -> Result<(Vec<Column>, Vec<String>)> {
				if let Some(join) = &through
					&& let Some(reference) = join.fields.get(column)
					&& let Some(name) = reference.params.get("rust_field_name")
					&& reference.params.contains_key("fk_target")
				{
					let link = Self::forward(join, name)?;
					if identity(&link.target) != identity(model) {
						return Err(invalid(join, name, "conflicting through endpoint"));
					}
					return Ok((
						link.target_columns,
						link.source_columns
							.into_iter()
							.map(|c| c.physical)
							.collect(),
					));
				}
				Ok((vec![Column::resolve(model, None)?.0], vec![column.into()]))
			};
		let (mut source_columns, mut from) = endpoint(left, from)?;
		let (mut target_columns, mut to) = endpoint(right, to)?;
		if reverse {
			std::mem::swap(&mut source_columns, &mut target_columns);
			std::mem::swap(&mut from, &mut to);
		}
		Ok(Self {
			target,
			source_columns,
			target_columns,
			kind: Kind::ManyToMany(Through {
				table,
				source: from,
				target: to,
			}),
		})
	}
}

fn reverse_accessor(target: &ModelMetadata, field: &str) -> Result<&'static RelationshipMetadata> {
	let name = identity(target);
	let mut incoming: Vec<_> = RELATIONSHIPS
		.iter()
		.filter(|rel| rel.to_model == name)
		.collect();
	incoming.sort_by_key(|rel| (rel.from_model, rel.field_name));
	let mut reserved: HashSet<_> = target
		.fields
		.iter()
		.map(|(name, meta)| meta.params.get("logical_name").unwrap_or(name).clone())
		.chain(
			RELATIONSHIPS
				.iter()
				.filter(|rel| rel.from_model == name)
				.map(|rel| rel.field_name.to_owned()),
		)
		.collect();
	let mut names = HashMap::new();
	for rel in &incoming {
		if let Some(explicit) = rel.related_name
			&& explicit != "+"
		{
			if !reserved.insert(explicit.into()) {
				return Err(invalid(target, explicit, "conflicting reverse accessor"));
			}
			names.insert(explicit.to_owned(), *rel);
		}
	}
	let mut aliases = HashMap::new();
	for rel in incoming
		.into_iter()
		.filter(|rel| rel.related_name.is_none())
	{
		let (app, model) = rel
			.from_model
			.split_once('.')
			.ok_or_else(|| invalid(target, field, "missing source app"))?;
		let base = format!("{app}_{}_{}_set", to_snake_case(model), rel.field_name);
		let mut canonical = base.clone();
		let mut index = 2;
		while !reserved.insert(canonical.clone()) {
			canonical = format!("{base}_{index}");
			index += 1;
		}
		names.insert(canonical, rel);
		aliases
			.entry(format!("{}_set", model.to_lowercase()))
			.and_modify(|entry| *entry = None)
			.or_insert(Some(rel));
	}
	names
		.get(field)
		.copied()
		.or_else(|| {
			if reserved.contains(field) {
				None
			} else {
				aliases.remove(field).flatten()
			}
		})
		.ok_or_else(|| invalid(target, field, "unknown or ambiguous relationship"))
}
