use super::{FieldMetadata, ModelMetadata, ModelRegistry};
use crate::migrations::{
	DeferrableOption, FieldType, ForeignKeyAction, ForeignKeyInfo, MigrationError, Result,
};
use reinhardt_core::relationships::{
	CollectionMetadata, HIDDEN_REVERSE_NAME, RelationshipContext, RelationshipValidator,
};
use std::any::TypeId;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

inventory::submit! {
	RelationshipValidator {
		validate: || {
			let registry = super::global_registry();
			let warnings = registry.validate_relationships().map_err(|error| error.to_string())?;
			let fields = registry.try_get_models().map_err(|error| error.to_string())?
				.into_iter()
				.map(|model| (model.qualified(), model.relationship_field_names()))
				.collect();
			Ok(RelationshipContext {
				fields,
				warnings: warnings.into_iter().map(|warning| warning.to_string()).collect(),
			})
		}
	}
}

/// A required, immediately checked cycle can prevent inserting the first row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelationshipWarning {
	/// Qualified relationship fields in traversal order.
	pub path: Vec<String>,
}

impl std::fmt::Display for RelationshipWarning {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(
			f,
			"Required foreign keys checked immediately form a cycle ({}). To insert initial data, make a reference optional or defer checks where supported.",
			self.path.join(" -> ")
		)
	}
}

fn key_pair(left: TypeId, right: TypeId) -> (TypeId, TypeId) {
	(left.min(right), left.max(right))
}

fn validate_storage(left: &FieldMetadata, right: &FieldMetadata, context: &str) -> Result<()> {
	if left.field_type != right.field_type {
		return Err(MigrationError::InvalidMigration(format!(
			"{context}: incompatible key storage or constraints {:?} and {:?}",
			left.field_type, right.field_type
		)));
	}
	for ((a, b), name) in
		left.dimensions()
			.iter()
			.zip(right.dimensions())
			.zip(["max_length", "precision", "scale"])
	{
		if *a != b {
			return Err(MigrationError::InvalidMigration(format!(
				"{context}: incompatible key {name} {a:?} and {b:?}"
			)));
		}
	}
	Ok(())
}

impl FieldMetadata {
	pub(super) fn target(&self) -> Option<(Option<&str>, &str)> {
		let target = self
			.params
			.get("fk_target")
			.or_else(|| self.params.get("fk_target_model"))?;
		let app = self
			.params
			.get("fk_target_app")
			.map(String::as_str)
			.filter(|s| !s.is_empty());
		Some(
			target
				.split_once('.')
				.map_or((app, target.as_str()), |(app, name)| (Some(app), name)),
		)
	}

	pub(super) fn shared_fields(&self) -> impl Iterator<Item = (&str, &str)> {
		let logical = self.params.get("fk_shared_fields");
		let pairs = self.foreign_key.iter().flat_map(|fk| &fk.shared_columns);
		logical
			.into_iter()
			.flat_map(|names| names.split(','))
			.map(str::trim)
			.filter(|s| !s.is_empty())
			.map(|name| (name, name))
			.chain(
				pairs
					.filter(move |_| logical.is_none())
					.map(|(a, b)| (a.as_str(), b.as_str())),
			)
	}

	fn dimensions(&self) -> [Option<String>; 3] {
		let mut dimensions = match self.field_type {
			FieldType::Char(n) | FieldType::VarChar(n) => [Some(n.to_string()), None, None],
			FieldType::Decimal { precision, scale } => {
				[None, Some(precision.to_string()), Some(scale.to_string())]
			}
			_ => [None, None, None],
		};
		let params = [
			self.params.get("max_length"),
			self.params
				.get("precision")
				.or_else(|| self.params.get("max_digits")),
			self.params
				.get("scale")
				.or_else(|| self.params.get("decimal_places")),
		];
		for (value, param) in dimensions.iter_mut().zip(params) {
			if let Some(param) = param {
				*value = Some(param.clone());
			}
		}
		dimensions
	}
}

impl ModelMetadata {
	fn qualified(&self) -> String {
		format!("{}.{}", self.app_label, self.model_name)
	}

	fn required_shared_field(
		&self,
		name: &str,
		side: &str,
		context: &str,
	) -> Result<&FieldMetadata> {
		let (_, component) = self.relation_column(Some(name)).ok_or_else(|| {
			MigrationError::InvalidMigration(format!(
				"{context}: missing {side} shared field {name}"
			))
		})?;
		if component.is_nullable() {
			return Err(MigrationError::InvalidMigration(format!(
				"{context}: nullable {side} shared field {name}"
			)));
		}
		Ok(component)
	}

	/// Names reserved on this model before assigning reverse accessors.
	pub fn relationship_field_names(&self) -> BTreeSet<String> {
		let mut names = BTreeSet::new();
		for (name, field) in &self.fields {
			names.insert(name.clone());
			for param in ["rust_field_name", "logical_name", "db_column"] {
				if let Some(value) = field.params.get(param) {
					names.insert(value.clone());
				}
			}
		}
		names.extend(
			self.many_to_many_fields
				.iter()
				.map(|rel| rel.field_name.clone()),
		);
		names
	}
}

impl ModelRegistry {
	/// Permits exactly this pair of Rust key types in either direction (native only).
	#[cfg(feature = "orm")]
	pub fn register_key_compatibility<SourceKey, TargetKey>(&self) -> Result<()>
	where
		SourceKey: crate::orm::DatabaseField + 'static,
		TargetKey: crate::orm::DatabaseField + 'static,
	{
		self.compatible_keys
			.write()
			.map_err(|_| {
				MigrationError::InvalidMigration(
					"key compatibility registry lock is poisoned".into(),
				)
			})?
			.insert(
				key_pair(TypeId::of::<SourceKey>(), TypeId::of::<TargetKey>()),
				<SourceKey::Storage as crate::orm::DatabaseScalar>::STORAGE_KIND
					== <TargetKey::Storage as crate::orm::DatabaseScalar>::STORAGE_KIND,
			);
		Ok(())
	}

	/// Tests Rust identity or a direct compatibility declaration, independent of SQL storage.
	pub fn are_rust_keys_compatible(&self, left: TypeId, right: TypeId) -> bool {
		self.shares_rust_storage(left, right).is_some()
	}

	/// Tells whether two compatible Rust key types use the same scalar storage.
	fn shares_rust_storage(&self, left: TypeId, right: TypeId) -> Option<bool> {
		if left == right {
			return Some(true);
		}
		let pairs = self.compatible_keys.read().ok()?;
		pairs.get(&key_pair(left, right)).copied()
	}

	/// Finds the field which declares the storage of `field`.
	///
	/// A reference registers only the storage inferred from its Rust type. Its
	/// column has the type which the referenced field declares.
	pub(super) fn stored_field<'a>(&self, field: &'a FieldMetadata) -> Cow<'a, FieldMetadata> {
		let mut stored = Cow::Borrowed(field);
		let mut seen = BTreeSet::new();
		while stored.params.contains_key("fk_target") {
			let Some(target) = self.relationship_target(&stored) else {
				break;
			};
			let key = stored.params.get("fk_target_field").map(String::as_str);
			let Some((column, declared)) =
				target.referenced_column(key, stored.foreign_key.as_ref())
			else {
				break;
			};
			if !seen.insert((target.qualified(), column.to_owned())) {
				break;
			}
			stored = Cow::Owned(declared.clone());
		}
		stored
	}

	/// Validates a relationship field against the field which it references.
	///
	/// The reference has no storage of its own, so any storage which the target
	/// declares is valid as long as both Rust keys use the same scalar.
	pub fn validate_reference(
		&self,
		reference: &FieldMetadata,
		referenced: &FieldMetadata,
		context: &str,
	) -> Result<()> {
		let shares_storage = reference
			.rust_type_id()
			.zip(referenced.rust_type_id())
			.and_then(|(left, right)| self.shares_rust_storage(left, right));
		if shares_storage != Some(true) {
			validate_storage(reference, referenced, context)?;
		}
		self.validate_key_type(reference, referenced, context)
	}

	/// Validates two columns which hold the same component of a key.
	pub fn validate_key_pair(
		&self,
		left: &FieldMetadata,
		right: &FieldMetadata,
		context: &str,
	) -> Result<()> {
		validate_storage(&self.stored_field(left), &self.stored_field(right), context)?;
		self.validate_key_type(left, right, context)
	}

	fn validate_key_type(
		&self,
		left: &FieldMetadata,
		right: &FieldMetadata,
		context: &str,
	) -> Result<()> {
		if left.domain != right.domain || left.params.get("domain") != right.params.get("domain") {
			return Err(MigrationError::InvalidMigration(format!(
				"{context}: incompatible key domain"
			)));
		}
		if let (Some(a), Some(b)) = (left.rust_type_id(), right.rust_type_id())
			&& !self.are_rust_keys_compatible(a, b)
		{
			return Err(MigrationError::InvalidMigration(format!(
				"{context}: incompatible Rust keys {} and {} (register_key_compatibility required)",
				left.rust_type_name().unwrap_or("unknown"),
				right.rust_type_name().unwrap_or("unknown")
			)));
		}
		Ok(())
	}

	/// Resolves only qualified identities or a unique legacy short name.
	pub fn relationship_target(&self, field: &FieldMetadata) -> Option<ModelMetadata> {
		match field.target()? {
			(Some(app), name) => self.find_model_qualified(app, name),
			(None, name) => self.find_model_by_name(name),
		}
	}

	/// Validates every linked model without requiring database uniqueness evidence.
	pub fn validate_relationships(&self) -> Result<Vec<RelationshipWarning>> {
		self.validate_relationships_for_apps(None)
	}

	/// Validates selected sources against all linked targets. Name conflicts are global.
	pub fn validate_relationships_for_apps(
		&self,
		installed_apps: Option<&[String]>,
	) -> Result<Vec<RelationshipWarning>> {
		let mut models = self.try_get_models()?;
		models.sort_by_key(ModelMetadata::qualified);
		let mut required = BTreeMap::new();
		let mut explicit = BTreeMap::new();
		for source in &models {
			if installed_apps.is_some_and(|apps| !apps.contains(&source.app_label)) {
				continue;
			}
			let from = source.qualified();
			let linked = reinhardt_core::relationships::get_relationships_for_model(&from);
			let mut fields = source.fields.iter().collect::<Vec<_>>();
			fields.sort_by_key(|(name, _)| *name);
			for (name, field) in fields {
				let Some((app, model)) = field.target() else {
					continue;
				};
				let relation = field.params.get("rust_field_name").unwrap_or(name);
				let expected = app.map_or_else(|| model.to_owned(), |app| format!("{app}.{model}"));
				let context = format!("{from}.{relation} -> {expected}");
				let target = self.relationship_target(field).ok_or_else(|| {
					MigrationError::InvalidMigration(format!(
						"{context}: missing or ambiguous target model"
					))
				})?;
				let key = field.params.get("fk_target_field").map(String::as_str);
				let (_, selected) = target
					.referenced_column(key, field.foreign_key.as_ref())
					.ok_or_else(|| {
						let declared = field
							.foreign_key
							.as_ref()
							.and_then(ForeignKeyInfo::declared_column);
						MigrationError::InvalidMigration(format!(
							"{context}: missing target field {}",
							key.or(declared).unwrap_or("primary key")
						))
					})?;
				self.validate_reference(field, selected, &context)?;
				for (local, remote) in field.shared_fields() {
					self.validate_key_pair(
						source.required_shared_field(local, "source", &context)?,
						target.required_shared_field(remote, "target", &context)?,
						&format!("{context} shared field {local}"),
					)?;
					if field.foreign_key.as_ref().is_some_and(|fk| {
						[fk.on_delete, fk.on_update].iter().any(|action| {
							matches!(
								action,
								ForeignKeyAction::SetNull | ForeignKeyAction::SetDefault
							)
						})
					}) {
						return Err(MigrationError::InvalidMigration(format!(
							"{context}: SET NULL and SET DEFAULT cannot modify shared field {local}"
						)));
					}
				}
				let related = field
					.params
					.get("related_name")
					.map(String::as_str)
					.or_else(|| {
						linked
							.iter()
							.find(|rel| {
								rel.field_name == relation || rel.db_column == Some(name.as_str())
							})
							.and_then(|rel| rel.related_name)
					});
				let column = field.params.get("db_column").unwrap_or(name);
				let reference = (from.as_str(), relation.as_str(), Some(column.as_str()));
				reserve_explicit(&mut explicit, &target, related, reference, &context)?;
				if !field.is_nullable()
					&& field.foreign_key.as_ref().and_then(|fk| fk.deferrable)
						!= Some(DeferrableOption::Deferred)
				{
					required
						.entry(from.clone())
						.or_insert_with(Vec::new)
						.push((target.qualified(), format!("{from}.{relation}")));
				}
			}
			for relation in &source.many_to_many_fields {
				let context = format!("{from}.{} -> {}", relation.field_name, relation.to_model);
				let target = match relation.to_model.split_once('.') {
					Some((app, name)) => self.find_model_qualified(app, name),
					None => self.find_model_by_name(&relation.to_model),
				}
				.ok_or_else(|| {
					MigrationError::InvalidMigration(format!(
						"{context}: missing or ambiguous target model"
					))
				})?;
				reserve_explicit(
					&mut explicit,
					&target,
					relation.related_name.as_deref(),
					(&from, &relation.field_name, None),
					&context,
				)?;
			}
		}
		Ok(required_cycles(&required))
	}
}

/// Reserves the related name of a reference, given as its qualified source
/// model, field, and column.
fn reserve_explicit(
	names: &mut BTreeMap<(String, String), String>,
	target: &ModelMetadata,
	name: Option<&str>,
	(from, field, column): (&str, &str, Option<&str>),
	context: &str,
) -> Result<()> {
	if let Some(name) = name.filter(|name| *name != HIDDEN_REVERSE_NAME) {
		let other_collection = CollectionMetadata::find(&target.qualified(), name)
			.is_some_and(|collection| !collection.reverses(from, field, column));
		if other_collection || target.relationship_field_names().contains(name) {
			return Err(MigrationError::InvalidMigration(format!(
				"{context}: related_name '{name}' conflicts with a target field"
			)));
		}
		if let Some(other) = names.insert((target.qualified(), name.to_owned()), context.to_owned())
		{
			return Err(MigrationError::InvalidMigration(format!(
				"{context}: related_name '{name}' conflicts with {other}"
			)));
		}
	}
	Ok(())
}

type RequiredGraph = BTreeMap<String, Vec<(String, String)>>;

fn required_cycles(graph: &RequiredGraph) -> Vec<RelationshipWarning> {
	fn visit<'a>(
		node: &'a str,
		graph: &'a RequiredGraph,
		seen: &mut BTreeSet<&'a str>,
		stack: &mut BTreeMap<&'a str, usize>,
		path: &mut Vec<String>,
		warnings: &mut Vec<RelationshipWarning>,
	) {
		if let Some(&start) = stack.get(node) {
			warnings.push(RelationshipWarning {
				path: path[start..].to_vec(),
			});
		} else if seen.insert(node) {
			stack.insert(node, path.len());
			for (next, field) in graph.get(node).into_iter().flatten() {
				path.push(field.clone());
				visit(next, graph, seen, stack, path, warnings);
				path.pop();
			}
			stack.remove(node);
		}
	}
	let mut warnings = Vec::new();
	let mut seen = BTreeSet::new();
	for node in graph.keys() {
		visit(
			node,
			graph,
			&mut seen,
			&mut BTreeMap::new(),
			&mut Vec::new(),
			&mut warnings,
		);
	}
	warnings
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::migrations::model_registry::ManyToManyMetadata;
	use crate::migrations::{ForeignKeyInfo, MigrationAutodetector, ProjectState};
	use rstest::rstest;

	fn model(name: &str) -> ModelMetadata {
		let mut model = ModelMetadata::new("app", name, format!("table_{name}"));
		model.add_field(
			"pk".into(),
			FieldMetadata::new(FieldType::Integer)
				.with_param("primary_key", "true")
				.with_rust_type::<i32>(),
		);
		model
	}

	fn reference(target: &str) -> FieldMetadata {
		FieldMetadata::new(FieldType::Integer)
			.with_rust_type::<i32>()
			.with_param("fk_target", target)
			.with_param("fk_target_app", "app")
			.with_foreign_key(ForeignKeyInfo {
				referenced_table: "unresolved".into(),
				referenced_column: "id".into(),
				shared_columns: vec![],
				deferrable: None,
				constraint_name: None,
				on_delete: ForeignKeyAction::NoAction,
				on_update: ForeignKeyAction::Cascade,
			})
	}

	#[rstest]
	fn explicit_referenced_columns_are_not_replaced_by_the_primary_key() {
		// Arrange
		let registry = ModelRegistry::new();
		let mut author = model("Author");
		author.add_field(
			"slug".into(),
			FieldMetadata::new(FieldType::VarChar(64)).with_param("db_column", "public_slug"),
		);
		registry.register_model(author.clone());
		let mut post = model("Post");
		let mut field = reference("Author");
		field.field_type = FieldType::VarChar(64);
		field.foreign_key.as_mut().unwrap().referenced_column = "public_slug".into();
		post.add_field("author_slug".into(), field.clone());
		post.add_field("editor_id".into(), reference("Author"));
		registry.register_model(post.clone());

		// Act
		let state = post.to_model_state_with_registry(&registry);

		// Assert
		assert!(registry.validate_relationships().unwrap().is_empty());
		for (name, column, field_type) in [
			("author_slug", "public_slug", FieldType::VarChar(64)),
			("editor_id", "pk", FieldType::Integer),
		] {
			let field = &state.fields[name];
			assert_eq!(field.field_type, field_type);
			assert_eq!(field.params["fk_target_column"], column);
			let fk = field.foreign_key.as_ref().unwrap();
			assert_eq!(fk.referenced_column, column);
			let constraint = state
				.constraints
				.iter()
				.find(|constraint| constraint.fields == [name])
				.unwrap();
			let info = constraint.foreign_key_info.as_ref().unwrap();
			assert_eq!(info.referenced_columns, [column]);
		}

		let registry = ModelRegistry::new();
		field.foreign_key.as_mut().unwrap().referenced_column = "missing".into();
		post.add_field("author_slug".into(), field);
		registry.register_model(author);
		registry.register_model(post);
		let error = registry.validate_relationships().unwrap_err().to_string();
		assert!(error.contains("missing target field missing"), "{error}");
	}

	#[rstest]
	fn partial_and_full_resolution_use_the_selected_physical_tuple() {
		let registry = ModelRegistry::new();
		let mut source = model("Attachment");
		let mut target = model("Object");
		for key in ["area", "tenant"] {
			for (model, prefix) in [(&mut source, "src"), (&mut target, "dst")] {
				model.add_field(
					format!("{prefix}_{key}"),
					FieldMetadata::new(FieldType::Integer).with_param("logical_name", key),
				);
			}
		}
		target.add_field(
			"external_code".into(),
			FieldMetadata::new(FieldType::VarChar(32))
				.with_rust_type::<String>()
				.with_param("rust_field_name", "code"),
		);
		let mut field = reference("Object")
			.with_rust_type::<String>()
			.with_nullable(true)
			.with_param("rust_field_name", "object")
			.with_param("fk_shared_fields", "tenant,area")
			.with_param("fk_target_field", "code")
			.with_param("db_index", "false");
		field.field_type = FieldType::Text;
		field.foreign_key.as_mut().unwrap().constraint_name = Some("object_fk".into());
		source.add_field("object_ref".into(), field);
		registry.register_model(source.clone());
		let mut other = target.clone();
		other.app_label = "other".into();
		registry.register_model(other);

		let partial = source.to_model_state_with_registry(&registry);
		let error = registry.validate_relationships().unwrap_err().to_string();
		assert!(
			error.contains("app.Attachment.object") && error.contains("app.Object"),
			"{error}"
		);
		assert_eq!(
			partial.fields["object_ref"]
				.foreign_key
				.as_ref()
				.unwrap()
				.referenced_table,
			"unresolved"
		);
		registry.register_model(target);
		assert!(registry.validate_relationships().unwrap().is_empty());
		let state = source.to_model_state_with_registry(&registry);
		let field = &state.fields["object_ref"];
		assert_eq!(field.field_type, FieldType::VarChar(32));
		assert!(field.nullable);
		assert!(state.indexes.is_empty());
		assert_eq!(
			state.constraints[0].fields,
			["src_tenant", "src_area", "object_ref"]
		);
		let fk = state.constraints[0].foreign_key_info.as_ref().unwrap();
		assert_eq!(
			fk.referenced_columns,
			["dst_tenant", "dst_area", "external_code"]
		);
		assert_eq!(fk.referenced_table, "table_Object");
		let mut typed = source.clone();
		let info = typed
			.fields
			.get_mut("object_ref")
			.unwrap()
			.foreign_key
			.as_mut()
			.unwrap();
		info.referenced_table = "table_Object".into();
		info.referenced_column = "external_code".into();
		info.shared_columns = vec![
			("src_tenant".into(), "dst_tenant".into()),
			("src_area".into(), "dst_area".into()),
		];
		let mut before = ProjectState::new();
		before.add_model(typed.to_model_state_with_registry(&registry));
		let mut after = ProjectState::new();
		after.add_model(state);
		assert!(
			MigrationAutodetector::new(before, after)
				.try_generate_migrations()
				.unwrap()
				.is_empty()
		);
	}

	#[rstest]
	#[case("source")]
	#[case("target")]
	fn shared_keys_must_be_required_even_for_optional_references(#[case] side: &str) {
		let registry = ModelRegistry::new();
		let mut source = model("Attachment");
		let mut target = model("Object");
		source.add_field(
			"object".into(),
			reference("Object")
				.with_nullable(true)
				.with_param("fk_shared_fields", "tenant"),
		);
		source.add_field(
			"tenant".into(),
			FieldMetadata::new(FieldType::Uuid).with_nullable(side == "source"),
		);
		target.add_field(
			"tenant".into(),
			FieldMetadata::new(FieldType::Uuid).with_nullable(side == "target"),
		);
		registry.register_model(target);
		registry.register_model(source);

		let message = registry.validate_relationships().unwrap_err().to_string();

		assert!(
			message.contains("app.Attachment.object")
				&& message.contains(side)
				&& message.contains("tenant"),
			"{message}"
		);
	}

	#[cfg(feature = "orm")]
	#[rstest]
	fn rust_compatibility_is_symmetric_non_transitive_and_cannot_override_constraints() {
		let registry = ModelRegistry::new();
		let a = FieldMetadata::new(FieldType::VarChar(32)).with_rust_type::<i32>();
		let b = a.clone().with_rust_type::<i64>().with_nullable(true);
		let c = a.clone().with_rust_type::<String>();

		assert!(registry.validate_key_pair(&a, &b, "key").is_err());
		registry.register_key_compatibility::<i32, i64>().unwrap();
		registry
			.register_key_compatibility::<String, i64>()
			.unwrap();

		registry.validate_key_pair(&b, &a, "key").unwrap();
		assert!(registry.validate_key_pair(&a, &c, "key").is_err());
		for ty in [FieldType::VarChar(64), FieldType::Integer] {
			let bad = FieldMetadata::new(ty).with_rust_type::<i64>();
			assert!(registry.validate_key_pair(&a, &bad, "key").is_err());
		}
		for param in ["max_length", "precision", "scale", "domain"] {
			assert!(
				registry
					.validate_key_pair(&a, &b.clone().with_param(param, "64"), "key")
					.is_err()
			);
		}
		registry.clear();
		assert!(registry.validate_key_pair(&a, &b, "key").is_err());
	}

	fn text_reference(target: &str, key: &str) -> FieldMetadata {
		let mut field = reference(target)
			.with_rust_type::<String>()
			.with_param("fk_target_field", key);
		field.field_type = FieldType::Text;
		field
	}

	#[rstest]
	#[case::length(FieldType::VarChar(64), &[("max_length", "64")])]
	#[case::citext(FieldType::CIText, &[("max_length", "64")])]
	#[case::text(FieldType::Text, &[("max_length", "64")])]
	#[case::uuid(FieldType::Uuid, &[])]
	fn references_take_the_storage_their_target_declares(
		#[case] declared: FieldType,
		#[case] params: &[(&str, &str)],
	) {
		// Arrange
		let registry = ModelRegistry::new();
		let mut author = model("Author");
		let mut code = FieldMetadata::new(declared.clone()).with_rust_type::<String>();
		for (name, value) in params {
			code = code.with_param(*name, *value);
		}
		author.add_field("code".into(), code);
		registry.register_model(author);
		let mut profile = model("Profile");
		profile.add_field("author_id".into(), text_reference("Author", "code"));
		registry.register_model(profile.clone());
		let mut badge = model("Badge");
		badge.add_field("profile_id".into(), text_reference("Profile", "author_id"));
		registry.register_model(badge.clone());

		// Act
		let warnings = registry.validate_relationships().unwrap();

		// Assert
		assert_eq!(warnings, []);
		for (model, column) in [(profile, "author_id"), (badge, "profile_id")] {
			let state = model.to_model_state_with_registry(&registry);
			assert_eq!(state.fields[column].field_type, declared, "{column}");
		}
	}

	#[rstest]
	#[case::same_width(16, true)]
	#[case::other_width(32, false)]
	fn shared_references_compare_the_storage_their_targets_declare(
		#[case] width: u32,
		#[case] compatible: bool,
		#[values(true, false)] source_refers: bool,
	) {
		// Arrange
		let registry = ModelRegistry::new();
		let mut tenant = model("Tenant");
		tenant.add_field(
			"code".into(),
			FieldMetadata::new(FieldType::VarChar(16)).with_rust_type::<String>(),
		);
		let refers = text_reference("Tenant", "code");
		let plain = FieldMetadata::new(FieldType::VarChar(width)).with_rust_type::<String>();
		let (local, remote) = if source_refers {
			(refers, plain)
		} else {
			(plain, refers)
		};
		let mut object = model("Object");
		object.add_field("tenant_id".into(), remote);
		let mut attachment = model("Attachment");
		attachment.add_field("tenant_id".into(), local);
		attachment.add_field(
			"object_id".into(),
			reference("Object").with_param("fk_shared_fields", "tenant_id"),
		);
		for model in [tenant, object, attachment] {
			registry.register_model(model);
		}

		// Act
		let result = registry.validate_relationships();

		// Assert
		match result {
			Ok(warnings) => assert!(compatible && warnings.is_empty(), "{warnings:?}"),
			Err(error) => assert!(
				!compatible && error.to_string().contains("shared field tenant_id"),
				"{error}"
			),
		}
	}

	#[rstest]
	#[case(true, None, 0)]
	#[case(false, Some(DeferrableOption::Deferred), 0)]
	#[case(false, Some(DeferrableOption::Immediate), 1)]
	#[case(false, None, 1)]
	fn only_required_immediate_cycles_warn(
		#[case] nullable: bool,
		#[case] timing: Option<DeferrableOption>,
		#[case] expected: usize,
	) {
		let registry = ModelRegistry::new();
		let mut a = model("A");
		let mut b = model("B");
		let mut key = reference("A").with_nullable(nullable);
		key.foreign_key.as_mut().unwrap().deferrable = timing;
		b.add_field("a".into(), key);
		a.add_field("b".into(), reference("B"));
		a.add_field("optional_self".into(), reference("A").with_nullable(true));
		registry.register_model(b);
		registry.register_model(a.clone());
		registry.register_model(a);

		let warnings = registry.validate_relationships().unwrap();

		assert_eq!(warnings.len(), expected);
		if expected > 0 {
			assert_eq!(warnings[0].path, ["app.A.b", "app.B.a"]);
		}
	}

	#[rstest]
	fn conflicting_models_never_resolve_even_outside_the_installed_set() {
		let registry = ModelRegistry::new();
		registry.register_model(model("User"));
		registry.register_model(ModelMetadata::new("app", "User", "conflict"));

		let message = registry
			.validate_relationships_for_apps(Some(&["other".into()]))
			.unwrap_err()
			.to_string();

		assert!(
			message.contains("app.User")
				&& message.contains("conflict")
				&& message.contains("table_User"),
			"{message}"
		);
		assert!(registry.find_model_qualified("app", "User").is_none());
	}

	#[rstest]
	fn hidden_reverse_relations_reserve_no_name() {
		let registry = ModelRegistry::new();
		let mut source = model("Attachment");
		for field in ["author", "editor"] {
			source.add_field(
				field.into(),
				reference("User").with_param("related_name", "+"),
			);
		}
		for field in ["readers", "reviewers"] {
			source.add_many_to_many(
				ManyToManyMetadata::new(field, "app.User").with_related_name("+"),
			);
		}
		registry.register_model(source);
		registry.register_model(model("User"));

		let warnings = registry.validate_relationships().unwrap();

		assert_eq!(warnings, []);
	}

	#[rstest]
	#[case("pk")]
	#[case("duplicate")]
	fn explicit_reverse_names_cannot_shadow_existing_names(#[case] name: &str) {
		let registry = ModelRegistry::new();
		let mut source = model("Attachment");
		source.add_field(
			"author".into(),
			reference("User").with_param("related_name", name),
		);
		source.add_field(
			"editor".into(),
			reference("User").with_param("related_name", "duplicate"),
		);
		registry.register_model(source);
		registry.register_model(model("User"));

		let message = registry.validate_relationships().unwrap_err().to_string();

		assert!(
			message.contains("related_name") && message.contains(name),
			"{message}"
		);
	}
}
