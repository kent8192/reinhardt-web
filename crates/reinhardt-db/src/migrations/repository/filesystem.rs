//! Filesystem-based migration repository
//!
//! Persists migrations as `.rs` files on disk.

use super::{Migration, MigrationError, MigrationRepository, Result};
#[cfg(any(unix, windows))]
use crate::migrations::SqlAssetContext;
use crate::migrations::ast_parser;
use crate::migrations::dependency::DependencyCondition;
use crate::migrations::source_assets::SqlAssetScope;
use async_trait::async_trait;
use cap_std::ambient_authority;
use cap_std::fs::{Dir, File, OpenOptions};
use quote::quote;
use reinhardt_query::prelude::{
	ColumnType as QueryColumnType, GeneratedStorage, SchemaBinOper, SchemaExpr, SchemaFunc, Value,
};
use std::io::Write;
use std::path::{Path, PathBuf};
use syn::parse_quote;

/// Controls optional content in rendered migration source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MigrationRenderOptions {
	/// Include the generated-file header.
	pub include_header: bool,
}

/// Repository that persists migrations as `.rs` files
///
/// This repository writes migrations to disk in the format:
/// ```rust,no_run
/// // <app_label>/migrations/<name>.rs
/// use reinhardt_db::migrations::Migration;
/// // use reinhardt::db::migrations::prelude::*;
/// // use reinhardt::db::migrations::FieldType;
///
/// fn migration() -> Migration {
///     Migration::new("0001_initial", "app")
/// }
/// ```
pub struct FilesystemRepository {
	/// Root directory for migration files
	root_dir: PathBuf,
}

#[derive(Debug, Eq, PartialEq)]
struct DirectoryIdentity(same_file::Handle);

fn directory_identity(directory: &Dir) -> std::io::Result<DirectoryIdentity> {
	let file = directory.try_clone()?.into_std_file();
	same_file::Handle::from_file(file).map(DirectoryIdentity)
}

fn root_directory_identity(root: &Dir, _path: &Path) -> std::io::Result<DirectoryIdentity> {
	directory_identity(root)
}

struct RootValidationHooks<B, V> {
	before_open: B,
	after_identity_open: V,
}

struct IncompleteFile<C>
where
	C: Fn(&Dir, &str) -> std::io::Result<()>,
{
	path: PathBuf,
	directory: Dir,
	name: String,
	file: Option<File>,
	complete: bool,
	cleanup: C,
}

impl<C> IncompleteFile<C>
where
	C: Fn(&Dir, &str) -> std::io::Result<()>,
{
	fn new(path: PathBuf, directory: Dir, name: String, file: File, cleanup: C) -> Self {
		Self {
			path,
			directory,
			name,
			file: Some(file),
			complete: false,
			cleanup,
		}
	}

	fn file_mut(&mut self) -> &mut File {
		self.file.as_mut().expect("incomplete file must be open")
	}

	fn complete(mut self) -> PathBuf {
		self.complete = true;
		self.path.clone()
	}

	fn cleanup_now(&mut self) -> std::io::Result<()> {
		self.file.take();
		(self.cleanup)(&self.directory, &self.name)?;
		self.complete = true;
		Ok(())
	}
}

impl<C> Drop for IncompleteFile<C>
where
	C: Fn(&Dir, &str) -> std::io::Result<()>,
{
	fn drop(&mut self) {
		self.file.take();
		if !self.complete {
			let _ = (self.cleanup)(&self.directory, &self.name);
		}
	}
}

impl FilesystemRepository {
	fn operation_kind(operation: &crate::migrations::Operation) -> &'static str {
		use crate::migrations::Operation;

		match operation {
			Operation::RowSecurity { .. } => "RowSecurity",
			Operation::Sequence { .. } => "Sequence",
			Operation::Identity { .. } => "Identity",
			Operation::Privilege { .. } => "Privilege",
			Operation::CreateTable { .. } => "CreateTable",
			Operation::DropTable { .. } => "DropTable",
			Operation::AddColumn { .. } => "AddColumn",
			Operation::DropColumn { .. } => "DropColumn",
			Operation::AlterColumn { .. } => "AlterColumn",
			Operation::RenameTable { .. } => "RenameTable",
			Operation::RenameColumn { .. } => "RenameColumn",
			Operation::AddConstraint { .. } => "AddConstraint",
			Operation::AddConstraintDefinition { .. } => "AddConstraintDefinition",
			Operation::AddConstraintRepair { .. } => "AddConstraintRepair",
			Operation::RestoreConstraintOnRollback { .. } => "RestoreConstraintOnRollback",
			Operation::DropConstraint { .. } => "DropConstraint",
			Operation::DropConstraintDefinition { .. } => "DropConstraintDefinition",
			Operation::CreateIndex { .. } => "CreateIndex",
			Operation::CreateNamedIndex { .. } => "CreateNamedIndex",
			Operation::CreateIndexRepair { .. } => "CreateIndexRepair",
			Operation::RestoreIndexOnRollback { .. } => "RestoreIndexOnRollback",
			Operation::DropIndex { .. } => "DropIndex",
			Operation::DropNamedIndex { .. } => "DropNamedIndex",
			Operation::RunSQL { .. } => "RunSQL",
			Operation::AlterTableComment { .. } => "AlterTableComment",
			Operation::AlterUniqueTogether { .. } => "AlterUniqueTogether",
			Operation::AlterModelOptions { .. } => "AlterModelOptions",
			Operation::CreateInheritedTable { .. } => "CreateInheritedTable",
			Operation::AddDiscriminatorColumn { .. } => "AddDiscriminatorColumn",
			Operation::MoveModel { .. } => "MoveModel",
			Operation::CreateSchema { .. } => "CreateSchema",
			Operation::DropSchema { .. } => "DropSchema",
			Operation::CreateExtension { .. } => "CreateExtension",
			Operation::DropExtension { .. } => "DropExtension",
			Operation::BulkLoad { .. } => "BulkLoad",
			Operation::SetAutoIncrementValue { .. } => "SetAutoIncrementValue",
			Operation::CreateCompositePrimaryKey { .. } => "CreateCompositePrimaryKey",
		}
	}

	/// Create a new FilesystemRepository
	///
	/// # Arguments
	///
	/// * `root_dir` - Root directory where migration files will be stored
	///
	/// # Example
	///
	/// ```rust,no_run
	/// use reinhardt_db::migrations::FilesystemRepository;
	/// let repo = FilesystemRepository::new("./migrations");
	/// ```
	pub fn new<P: AsRef<Path>>(root_dir: P) -> Self {
		Self {
			root_dir: root_dir.as_ref().to_path_buf(),
		}
	}

	/// Validate that a path component does not contain traversal sequences.
	///
	/// Rejects components containing `..`, path separators, or null bytes
	/// to prevent directory traversal attacks that could escape the
	/// migration root directory.
	fn validate_path_component(component: &str, label: &str) -> Result<()> {
		if component.is_empty() {
			return Err(MigrationError::PathTraversal(format!(
				"{} cannot be empty",
				label
			)));
		}

		// Reject path traversal sequences
		if component.contains("..") {
			return Err(MigrationError::PathTraversal(format!(
				"{} contains path traversal sequence '..': {}",
				label, component
			)));
		}

		// Reject path separators (both Unix and Windows)
		if component.contains('/') || component.contains('\\') {
			return Err(MigrationError::PathTraversal(format!(
				"{} contains path separator: {}",
				label, component
			)));
		}

		// Reject null bytes
		if component.contains('\0') {
			return Err(MigrationError::PathTraversal(format!(
				"{} contains null byte: {}",
				label, component
			)));
		}

		let valid = if label == "Migration name" {
			let Some((number, description)) = component.split_once('_') else {
				return Err(MigrationError::PathTraversal(format!(
					"{} is not a numbered migration name: {}",
					label, component
				)));
			};
			!number.is_empty()
				&& number.bytes().all(|byte| byte.is_ascii_digit())
				&& !description.is_empty()
				&& description
					.bytes()
					.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
		} else {
			component
				.as_bytes()
				.first()
				.is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b'_')
				&& component
					.bytes()
					.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
		};
		if !valid {
			return Err(MigrationError::PathTraversal(format!(
				"{} is not a safe ASCII component: {}",
				label, component
			)));
		}

		Ok(())
	}

	/// Get the path for a migration file
	///
	/// Returns: `<root_dir>/<app_label>/<name>.rs`
	///
	/// Validates that `app_label` and `name` do not contain path traversal
	/// sequences before constructing the path.
	fn migration_path(&self, app_label: &str, name: &str) -> Result<PathBuf> {
		Self::validate_path_component(app_label, "App label")?;
		Self::validate_path_component(name, "Migration name")?;

		let path = self.root_dir.join(app_label).join(format!("{}.rs", name));

		// Final safety check: if both paths can be canonicalized (i.e., exist on disk),
		// verify the resolved path stays within root_dir.
		// When directories don't exist yet (e.g., during save), the component-level
		// validation above is sufficient to prevent traversal.
		if let (Ok(canonical_root), Some(parent)) = (self.root_dir.canonicalize(), path.parent())
			&& let Ok(canonical_parent) = parent.canonicalize()
			&& !canonical_parent.starts_with(&canonical_root)
		{
			return Err(MigrationError::PathTraversal(format!(
				"Resolved path escapes migration root directory: {}",
				path.display()
			)));
		}

		Ok(path)
	}

	/// Render a complete Rust migration source file.
	pub fn render(&self, migration: &Migration, options: MigrationRenderOptions) -> Result<String> {
		for (index, operation) in migration.operations.iter().enumerate() {
			Self::validate_renderable_operation(index, operation)?;
		}
		// Build the migration through the stable constructor and builders. This
		// keeps generated sources independent of the public struct layout.
		let swappable_dependencies = migration.swappable_dependencies.iter().map(|dependency| {
			let setting_key = &dependency.setting_key;
			let default_app = &dependency.default_app;
			let default_model = &dependency.default_model;
			let migration_name = &dependency.migration_name;
			quote! {
				SwappableDependency::new(
					#setting_key,
					#default_app,
					#default_model,
					#migration_name,
				)
			}
		});
		let optional_dependencies = migration.optional_dependencies.iter().map(|dependency| {
			let app_label = &dependency.app_label;
			let migration_name = &dependency.migration_name;
			let condition = match &dependency.condition {
				DependencyCondition::AppInstalled(value) => {
					quote! { DependencyCondition::AppInstalled(#value.to_string()) }
				}
				DependencyCondition::SettingEnabled(value) => {
					quote! { DependencyCondition::SettingEnabled(#value.to_string()) }
				}
				DependencyCondition::FeatureEnabled(value) => {
					quote! { DependencyCondition::FeatureEnabled(#value.to_string()) }
				}
			};
			quote! {
				OptionalDependency::new(#app_label, #migration_name, #condition)
			}
		});
		let dependency_imports = match (
			migration.swappable_dependencies.is_empty(),
			migration.optional_dependencies.is_empty(),
		) {
			(true, true) => quote! {},
			(false, true) => quote! {
				use reinhardt::db::migrations::dependency::SwappableDependency;
			},
			(true, false) => quote! {
				use reinhardt::db::migrations::dependency::{DependencyCondition, OptionalDependency};
			},
			(false, false) => quote! {
				use reinhardt::db::migrations::dependency::{
					DependencyCondition, OptionalDependency, SwappableDependency,
				};
			},
		};
		let bulk_load_imports = if migration
			.operations
			.iter()
			.any(|operation| matches!(operation, crate::migrations::Operation::BulkLoad { .. }))
		{
			quote! {
				use reinhardt::db::migrations::{BulkLoadFormat, BulkLoadOptions, BulkLoadSource};
			}
		} else {
			quote! {}
		};

		let app_label = &migration.app_label;
		let name = &migration.name;
		let atomic = migration.atomic;
		let state_only = migration.state_only;
		let database_only = migration.database_only;

		let mut migration_builder = quote! { Migration::new(#name, #app_label) };
		for operation in &migration.operations {
			migration_builder.extend(quote! { .add_operation(#operation) });
		}
		for (dependency_app, dependency_name) in &migration.dependencies {
			migration_builder.extend(quote! { .add_dependency(#dependency_app, #dependency_name) });
		}
		for (replacement_app, replacement_name) in &migration.replaces {
			migration_builder
				.extend(quote! { .add_replacement(#replacement_app, #replacement_name) });
		}
		migration_builder.extend(quote! { .with_atomic(#atomic) });
		if let Some(initial) = migration.initial {
			migration_builder.extend(quote! { .with_initial(#initial) });
		}
		migration_builder.extend(quote! {
			.with_state_only(#state_only)
			.with_database_only(#database_only)
		});
		for dependency in swappable_dependencies {
			migration_builder.extend(quote! { .add_swappable_dependency(#dependency) });
		}
		for dependency in optional_dependencies {
			migration_builder.extend(quote! { .add_optional_dependency(#dependency) });
		}

		// Generate full migration file
		let file: syn::File = parse_quote! {
			use reinhardt::db::migrations::prelude::*;
			#dependency_imports
			#bulk_load_imports
			use reinhardt::db::migrations::FieldType;

			pub(super) fn migration() -> Migration {
				#migration_builder
			}
		};

		// Format with prettyplease first, then apply rustfmt
		let prettyplease_output = prettyplease::unparse(&file);
		let formatted = Self::format_with_rustfmt(&prettyplease_output)?;
		let parsed = syn::parse_file(&formatted).map_err(|error| {
			let operations = migration
				.operations
				.iter()
				.map(Self::operation_kind)
				.collect::<Vec<_>>()
				.join(", ");
			MigrationError::UnsupportedMigrationRendering {
				operation: format!("{operations}: {error}"),
			}
		})?;
		let reparsed = ast_parser::extract_migration_metadata_strict(
			&parsed,
			&migration.app_label,
			&migration.name,
		)
		.map_err(|error| {
			let context = match error {
				MigrationError::InvalidMigration(message) if message.starts_with("operations[") => {
					message
				}
				other => format!("Migration.metadata: {other}"),
			};
			MigrationError::UnsupportedMigrationRendering { operation: context }
		})?;
		if let Some((index, (expected, _))) = migration
			.operations
			.iter()
			.zip(&reparsed.operations)
			.enumerate()
			.find(|(_, (expected, actual))| expected != actual)
		{
			return Err(MigrationError::UnsupportedMigrationRendering {
				operation: format!(
					"operations[{}].{}: semantic mismatch",
					index,
					Self::operation_kind(expected)
				),
			});
		}
		if migration.operations.len() != reparsed.operations.len() {
			let index = migration.operations.len().min(reparsed.operations.len());
			let kind = migration
				.operations
				.get(index)
				.map(Self::operation_kind)
				.unwrap_or("unexpected");
			return Err(MigrationError::UnsupportedMigrationRendering {
				operation: format!("operations[{index}].{kind}: operation count mismatch"),
			});
		}
		let metadata_mismatch = [
			(
				migration.dependencies != reparsed.dependencies,
				"Migration.dependencies",
			),
			(
				migration.replaces != reparsed.replaces,
				"Migration.replaces",
			),
			(migration.atomic != reparsed.atomic, "Migration.atomic"),
			(migration.initial != reparsed.initial, "Migration.initial"),
			(
				migration.state_only != reparsed.state_only,
				"Migration.state_only",
			),
			(
				migration.database_only != reparsed.database_only,
				"Migration.database_only",
			),
			(
				migration.swappable_dependencies != reparsed.swappable_dependencies,
				"Migration.swappable_dependencies",
			),
			(
				migration.optional_dependencies != reparsed.optional_dependencies,
				"Migration.optional_dependencies",
			),
		]
		.into_iter()
		.find_map(|(mismatch, context)| mismatch.then_some(context));
		if let Some(context) = metadata_mismatch {
			return Err(MigrationError::UnsupportedMigrationRendering {
				operation: format!("{context}: semantic mismatch"),
			});
		}

		let header = if options.include_header {
			"// Generated by Reinhardt migrations.\n\n"
		} else {
			""
		};
		Ok(format!(
			"// reinhardt-migration-source: {}\n{header}{formatted}",
			crate::migrations::CURRENT_SOURCE_FORMAT_VERSION
		))
	}

	fn validate_renderable_operation(
		index: usize,
		operation: &crate::migrations::Operation,
	) -> Result<()> {
		use crate::migrations::{Constraint, Operation};

		let kind = Self::operation_kind(operation);
		let context = format!("operations[{index}].{kind}");
		match operation {
			Operation::CreateTable { columns, .. }
			| Operation::CreateInheritedTable { columns, .. } => {
				for column in columns {
					Self::validate_renderable_column(&context, column)?;
				}
			}
			Operation::AddColumn { column, .. } => {
				Self::validate_renderable_column(&context, column)?;
			}
			Operation::DropColumn {
				old_definition: Some(column),
				..
			} => {
				Self::validate_renderable_column(&context, column)?;
			}
			Operation::AlterColumn {
				old_definition,
				new_definition,
				..
			} => {
				if let Some(column) = old_definition {
					Self::validate_renderable_column(&context, column)?;
				}
				Self::validate_renderable_column(&context, new_definition)?;
			}
			_ => {}
		}
		let constraints = match operation {
			Operation::CreateTable { constraints, .. } => Some(constraints.as_slice()),
			Operation::AddConstraintDefinition { constraint, .. }
			| Operation::DropConstraintDefinition { constraint, .. } => {
				Some(std::slice::from_ref(constraint))
			}
			_ => None,
		};
		if constraints.is_some_and(|constraints| {
			constraints
				.iter()
				.any(|constraint| matches!(constraint, Constraint::Exclude { .. }))
		}) {
			return Err(MigrationError::UnsupportedMigrationRendering {
				operation: format!("{context}.Constraint::Exclude"),
			});
		}
		Ok(())
	}

	fn validate_renderable_column(
		context: &str,
		column: &crate::migrations::ColumnDefinition,
	) -> Result<()> {
		let Some(generated) = &column.generated else {
			return Ok(());
		};
		let context = format!("{context}.GeneratedColumnDefinition");
		match generated.storage {
			GeneratedStorage::Stored | GeneratedStorage::Virtual => {}
			_ => return Self::unsupported_rendering(format!("{context}.GeneratedStorage")),
		}
		let has_typed_expression = generated.expr.is_some();
		let has_token_expression = generated.expr_tokens.is_some();
		let has_raw_sql = generated.raw_sql.is_some();
		if !has_typed_expression && !has_token_expression && !has_raw_sql {
			return Self::unsupported_rendering(format!(
				"{context}: no expression, expression tokens, or raw SQL"
			));
		}
		if has_raw_sql && (has_typed_expression || has_token_expression) {
			return Self::unsupported_rendering(format!(
				"{context}: conflicting expression representations"
			));
		}
		// Validate typed expressions before token parse so unsupported values
		// are attributed to SchemaExpr.Value rather than opaque token failures.
		if let Some(expression) = generated.expr.as_deref() {
			Self::validate_schema_expr(&context, expression)?;
		}
		let token_expression = if let Some(tokens) = generated.expr_tokens.as_deref() {
			let Some(expression) = ast_parser::parse_schema_expr_tokens(tokens) else {
				return Self::unsupported_rendering(format!("{context}.expr_tokens"));
			};
			Some(expression)
		} else {
			None
		};
		if let Some(token_expression) = token_expression.as_ref() {
			Self::validate_schema_expr(&context, token_expression)?;
			if generated
				.expr
				.as_deref()
				.is_some_and(|expression| expression != token_expression)
			{
				return Self::unsupported_rendering(format!("{context}.expr_tokens"));
			}
		}
		Ok(())
	}

	fn validate_schema_expr(context: &str, expression: &SchemaExpr) -> Result<()> {
		match expression {
			SchemaExpr::Column(_) => Ok(()),
			SchemaExpr::Value(value) => Self::validate_schema_value(context, value),
			SchemaExpr::Binary { left, op, right } => {
				match op {
					SchemaBinOper::Add
					| SchemaBinOper::Sub
					| SchemaBinOper::Mul
					| SchemaBinOper::Div => {}
					_ => {
						return Self::unsupported_rendering(format!(
							"{context}.SchemaExpr.SchemaBinOper"
						));
					}
				}
				Self::validate_schema_expr(context, left)?;
				Self::validate_schema_expr(context, right)
			}
			SchemaExpr::Function { func, args } => {
				match func {
					SchemaFunc::Concat => {}
					SchemaFunc::Coalesce if !args.is_empty() => {}
					SchemaFunc::Coalesce => {
						return Self::unsupported_rendering(format!(
							"{context}.SchemaExpr.SchemaFunc::Coalesce"
						));
					}
					_ => {
						return Self::unsupported_rendering(format!(
							"{context}.SchemaExpr.SchemaFunc"
						));
					}
				}
				for argument in args {
					Self::validate_schema_expr(context, argument)?;
				}
				Ok(())
			}
			SchemaExpr::Cast { expr, ty } => {
				Self::validate_schema_expr(context, expr)?;
				Self::validate_query_column_type(context, ty)
			}
			_ => Self::unsupported_rendering(format!("{context}.SchemaExpr")),
		}
	}

	fn validate_schema_value(context: &str, value: &Value) -> Result<()> {
		match value {
			Value::Float(Some(value)) if !value.is_finite() => {
				Self::unsupported_rendering(format!("{context}.SchemaExpr.Value::Float"))
			}
			Value::Double(Some(value)) if !value.is_finite() => {
				Self::unsupported_rendering(format!("{context}.SchemaExpr.Value::Double"))
			}
			Value::Bool(_)
			| Value::TinyInt(_)
			| Value::SmallInt(_)
			| Value::Int(_)
			| Value::BigInt(_)
			| Value::TinyUnsigned(_)
			| Value::SmallUnsigned(_)
			| Value::Unsigned(_)
			| Value::BigUnsigned(_)
			| Value::Float(_)
			| Value::Double(_)
			| Value::Char(_)
			| Value::String(_) => Ok(()),
			Value::Bytes(_) => {
				Self::unsupported_rendering(format!("{context}.SchemaExpr.Value::Bytes"))
			}
			#[cfg(feature = "pgvector")]
			Value::Vector(_) => Self::unsupported_rendering(format!("{context}.SchemaExpr.Value::Vector")),
			Value::ChronoDate(_) => {
				Self::unsupported_rendering(format!("{context}.SchemaExpr.Value::ChronoDate"))
			}
			Value::ChronoTime(_) => {
				Self::unsupported_rendering(format!("{context}.SchemaExpr.Value::ChronoTime"))
			}
			Value::ChronoDateTime(_) => {
				Self::unsupported_rendering(format!("{context}.SchemaExpr.Value::ChronoDateTime"))
			}
			Value::ChronoDateTimeUtc(_) => Self::unsupported_rendering(format!(
				"{context}.SchemaExpr.Value::ChronoDateTimeUtc"
			)),
			Value::ChronoDateTimeLocal(_) => Self::unsupported_rendering(format!(
				"{context}.SchemaExpr.Value::ChronoDateTimeLocal"
			)),
			Value::ChronoDateTimeWithTimeZone(_) => Self::unsupported_rendering(format!(
				"{context}.SchemaExpr.Value::ChronoDateTimeWithTimeZone"
			)),
			Value::Uuid(_) => {
				Self::unsupported_rendering(format!("{context}.SchemaExpr.Value::Uuid"))
			}
			Value::Json(_) => {
				Self::unsupported_rendering(format!("{context}.SchemaExpr.Value::Json"))
			}
			Value::Decimal(_) => {
				Self::unsupported_rendering(format!("{context}.SchemaExpr.Value::Decimal"))
			}
			Value::BigDecimal(_) => {
				Self::unsupported_rendering(format!("{context}.SchemaExpr.Value::BigDecimal"))
			}
			Value::Array(_, _) => {
				Self::unsupported_rendering(format!("{context}.SchemaExpr.Value::Array"))
			}
		}
	}

	fn validate_query_column_type(context: &str, column_type: &QueryColumnType) -> Result<()> {
		match column_type {
			QueryColumnType::Char(_)
			| QueryColumnType::String(_)
			| QueryColumnType::Text
			| QueryColumnType::TinyInteger
			| QueryColumnType::SmallInteger
			| QueryColumnType::Integer
			| QueryColumnType::BigInteger
			| QueryColumnType::Float
			| QueryColumnType::Double
			| QueryColumnType::Decimal(_)
			| QueryColumnType::Boolean
			| QueryColumnType::Date
			| QueryColumnType::Time
			| QueryColumnType::DateTime
			| QueryColumnType::Timestamp
			| QueryColumnType::TimestampWithTimeZone
			| QueryColumnType::Binary(_)
			| QueryColumnType::VarBinary(_)
			| QueryColumnType::Blob
			| QueryColumnType::Uuid
			| QueryColumnType::Json
			| QueryColumnType::Jsonb
			| QueryColumnType::Custom(_) => Ok(()),
			QueryColumnType::Array(inner) => Self::validate_query_column_type(context, inner),
			#[cfg(feature = "pgvector")]
			QueryColumnType::Vector(_) => Ok(()),
			_ => Self::unsupported_rendering(format!("{context}.SchemaExpr.ColumnType")),
		}
	}

	fn unsupported_rendering<T>(operation: String) -> Result<T> {
		Err(MigrationError::UnsupportedMigrationRendering { operation })
	}

	/// Create a new migration source file without overwriting an existing file.
	pub fn create_new_source(
		&self,
		app_label: &str,
		migration_name: &str,
		source: &str,
	) -> Result<PathBuf> {
		self.create_new_source_with_hooks(
			app_label,
			migration_name,
			source,
			RootValidationHooks {
				before_open: || Ok(()),
				after_identity_open: || Ok(()),
			},
			|file, formatted| {
				file.write_all(formatted.as_bytes())?;
				file.flush()?;
				file.sync_all()
			},
			|directory, name| directory.remove_file(name),
		)
	}

	fn create_new_source_with_hooks<B, V, W, C>(
		&self,
		app_label: &str,
		migration_name: &str,
		source: &str,
		hooks: RootValidationHooks<B, V>,
		write_source: W,
		cleanup: C,
	) -> Result<PathBuf>
	where
		B: FnOnce() -> std::io::Result<()>,
		V: FnOnce() -> std::io::Result<()>,
		W: FnOnce(&mut File, &str) -> std::io::Result<()>,
		C: Fn(&Dir, &str) -> std::io::Result<()>,
	{
		let RootValidationHooks {
			before_open,
			after_identity_open,
		} = hooks;
		let path = self.migration_path(app_label, migration_name)?;
		syn::parse_file(source).map_err(|error| {
			MigrationError::InvalidMigration(format!("Failed to parse migration source: {error}"))
		})?;
		let formatted = Self::format_with_rustfmt(source)?;
		std::fs::create_dir_all(&self.root_dir)?;
		let root = Dir::open_ambient_dir(&self.root_dir, ambient_authority())?;
		let root_identity = root_directory_identity(&root, &self.root_dir)?;
		before_open()?;
		self.validate_root_identity(&root_identity, || Ok(()))?;
		root.create_dir_all(app_label)?;
		let app_directory = root.open_dir(app_label)?;
		let app_directory_path = self.root_dir.join(app_label);
		let app_directory_identity = root_directory_identity(&app_directory, &app_directory_path)?;
		let file_name = format!("{migration_name}.rs");
		let mut options = OpenOptions::new();
		options.write(true).create_new(true);
		let file = app_directory.open_with(&file_name, &options)?;
		let mut incomplete = IncompleteFile::new(path, app_directory, file_name, file, cleanup);
		if let Err(write_error) = write_source(incomplete.file_mut(), &formatted) {
			return match incomplete.cleanup_now() {
				Ok(()) => Err(MigrationError::IoError(write_error)),
				Err(cleanup_error) => Err(MigrationError::IoError(std::io::Error::other(format!(
					"Failed to write migration source: {write_error}; failed to remove incomplete \
					 file: {cleanup_error}"
				)))),
			};
		}
		if let Err(identity_error) =
			self.validate_root_identity(&root_identity, after_identity_open)
		{
			return match incomplete.cleanup_now() {
				Ok(()) => Err(identity_error),
				Err(cleanup_error) => Err(MigrationError::IoError(std::io::Error::other(format!(
					"{identity_error}; failed to remove incomplete file after root directory \
					 identity validation: {cleanup_error}"
				)))),
			};
		}
		if let Err(identity_error) = self.validate_directory_identity(
			&app_directory_path,
			&app_directory_identity,
			"Migration application directory",
			|| Ok(()),
		) {
			return match incomplete.cleanup_now() {
				Ok(()) => Err(identity_error),
				Err(cleanup_error) => Err(MigrationError::IoError(std::io::Error::other(format!(
					"{identity_error}; failed to remove incomplete file after application directory \
					 identity validation: {cleanup_error}"
				)))),
			};
		}
		Ok(incomplete.complete())
	}

	fn validate_root_identity<V>(&self, expected: &DirectoryIdentity, after_open: V) -> Result<()>
	where
		V: FnOnce() -> std::io::Result<()>,
	{
		self.validate_directory_identity(
			&self.root_dir,
			expected,
			"Migration root directory",
			after_open,
		)
	}

	fn validate_directory_identity<V>(
		&self,
		path: &Path,
		expected: &DirectoryIdentity,
		label: &str,
		after_open: V,
	) -> Result<()>
	where
		V: FnOnce() -> std::io::Result<()>,
	{
		let before_open = std::fs::symlink_metadata(path).map_err(|error| {
			MigrationError::PathTraversal(format!("{label} identity is unavailable: {error}"))
		})?;
		if before_open.file_type().is_symlink() {
			return Err(MigrationError::PathTraversal(format!(
				"{label} identity changed to a symbolic link"
			)));
		}
		let ambient = Dir::open_ambient_dir(path, ambient_authority()).map_err(|error| {
			MigrationError::PathTraversal(format!("{label} identity is unavailable: {error}"))
		})?;
		let actual = root_directory_identity(&ambient, path).map_err(|error| {
			MigrationError::PathTraversal(format!("{label} identity is unavailable: {error}"))
		})?;
		after_open()?;
		let after_open = std::fs::symlink_metadata(path).map_err(|error| {
			MigrationError::PathTraversal(format!("{label} identity is unavailable: {error}"))
		})?;
		if after_open.file_type().is_symlink() || &actual != expected {
			return Err(MigrationError::PathTraversal(format!(
				"{label} identity changed during source creation: expected \
				 {expected:?}, found {actual:?}"
			)));
		}
		let after_open_directory =
			Dir::open_ambient_dir(path, ambient_authority()).map_err(|error| {
				MigrationError::PathTraversal(format!("{label} identity is unavailable: {error}"))
			})?;
		let after_open_identity =
			root_directory_identity(&after_open_directory, path).map_err(|error| {
				MigrationError::PathTraversal(format!("{label} identity is unavailable: {error}"))
			})?;
		if &after_open_identity != expected {
			return Err(MigrationError::PathTraversal(format!(
				"{label} identity changed during source creation: expected \
				 {expected:?}, found {after_open_identity:?}"
			)));
		}
		Ok(())
	}

	/// Format code with rustfmt, applying project's rustfmt.toml settings (hard_tabs = true)
	///
	/// Falls back to prettyplease output if rustfmt is not available or fails.
	fn format_with_rustfmt(code: &str) -> Result<String> {
		use std::process::{Command, Stdio};

		// Try to run rustfmt
		let child = Command::new("rustfmt")
			.arg("--edition=2024")
			.stdin(Stdio::piped())
			.stdout(Stdio::piped())
			.stderr(Stdio::piped())
			.spawn();

		match child {
			Ok(mut child_process) => {
				// Write code to stdin
				if let Some(stdin) = child_process.stdin.as_mut() {
					stdin.write_all(code.as_bytes()).map_err(|e| {
						MigrationError::IoError(std::io::Error::other(format!(
							"Failed to write to rustfmt stdin: {}",
							e
						)))
					})?;
				}

				// Get formatted output
				let output = child_process.wait_with_output().map_err(|e| {
					MigrationError::IoError(std::io::Error::other(format!(
						"Failed to read rustfmt output: {}",
						e
					)))
				})?;

				if output.status.success() {
					String::from_utf8(output.stdout).map_err(|e| {
						MigrationError::IoError(std::io::Error::other(format!(
							"Invalid UTF-8 from rustfmt: {}",
							e
						)))
					})
				} else {
					// rustfmt failed, fallback to prettyplease output
					eprintln!("Warning: rustfmt failed, using prettyplease output");
					Ok(code.to_string())
				}
			}
			Err(_) => {
				// rustfmt not available, use prettyplease output
				eprintln!("Warning: rustfmt not found, using prettyplease output (space-indented)");
				Ok(code.to_string())
			}
		}
	}

	/// Check if two migrations have identical operations
	///
	/// Returns true if the operations vectors are equal.
	fn has_identical_operations(&self, m1: &Migration, m2: &Migration) -> bool {
		m1.operations == m2.operations
	}

	async fn read_migration(
		&self,
		path: &Path,
		app_label: &str,
		name: &str,
		assets: &mut Option<SqlAssetScope<'_>>,
	) -> Result<Migration> {
		if !path.exists() {
			return Err(MigrationError::NotFound(format!("{}.{}", app_label, name)));
		}
		#[cfg(any(unix, windows))]
		if let Some(scope) = assets.as_mut() {
			scope.context.register_migration_source(path)?;
		}

		let content = tokio::fs::read_to_string(path).await.map_err(|error| {
			MigrationError::IoError(std::io::Error::other(format!(
				"Failed to read {}: {error}",
				path.display()
			)))
		})?;
		crate::migrations::source_format::validate_source_version_with_assets(&content, assets)?;
		let ast: syn::File = syn::parse_file(&content).map_err(|error| {
			MigrationError::InvalidMigration(format!("Failed to parse {}: {error}", path.display()))
		})?;
		ast_parser::extract_migration_metadata_with_assets(&ast, app_label, name, assets)
	}

	#[cfg(any(unix, windows))]
	fn sql_asset_context(&self) -> Result<SqlAssetContext> {
		let mut context = SqlAssetContext::new(&self.root_dir)?;
		let canonical_root = self.root_dir.canonicalize()?;
		let scan_error = |error: std::io::Error| {
			MigrationError::IoError(std::io::Error::other(format!(
				"Failed to scan migration sources under {}: {error}",
				self.root_dir.display()
			)))
		};
		// Register source identities across the root without parsing unrelated
		// history. Includes must not consume another migration or its aliases.
		for entry in walkdir::WalkDir::new(&self.root_dir)
			.min_depth(1)
			.follow_links(false)
		{
			let entry = entry.map_err(|error| scan_error(std::io::Error::other(error)))?;
			let path = entry.path();
			let file_type = if entry.file_type().is_symlink() {
				let target = path.canonicalize().map_err(scan_error)?;
				let metadata = std::fs::metadata(&target).map_err(scan_error)?;
				if metadata.is_dir() && !target.starts_with(&canonical_root) {
					return Err(MigrationError::InvalidMigration(format!(
						"Migration directory {} resolves outside migration root {}",
						path.display(),
						canonical_root.display()
					)));
				}
				if metadata.is_dir()
					&& path
						.parent()
						.unwrap_or(&self.root_dir)
						.canonicalize()
						.map_err(scan_error)?
						.starts_with(&target)
				{
					return Err(scan_error(std::io::Error::other(format!(
						"Directory link {} creates a cycle",
						path.display()
					))));
				}
				// Internal directory targets are already scanned through the root's
				// real directories. Never open a directory through a symlink.
				metadata.file_type()
			} else {
				entry.file_type()
			};
			if entry.depth() >= 2
				&& file_type.is_file()
				&& path.extension().and_then(|extension| extension.to_str()) == Some("rs")
				&& path
					.file_stem()
					.and_then(|stem| stem.to_str())
					.is_some_and(|stem| {
						stem.starts_with(|character: char| character.is_ascii_digit())
					}) {
				context.register_migration_source(path)?;
			}
		}
		Ok(context)
	}
}

#[async_trait]
impl MigrationRepository for FilesystemRepository {
	async fn save(&mut self, migration: &Migration) -> Result<()> {
		let path = self.migration_path(&migration.app_label, &migration.name)?;

		// Check if migration file already exists to prevent overwriting
		if tokio::fs::try_exists(&path).await.unwrap_or(false) {
			return Err(MigrationError::IoError(std::io::Error::other(format!(
				"Migration file already exists: {}. \
				If you want to replace it, please delete the existing file first.",
				path.display()
			))));
		}

		// Check for duplicate operations with existing migrations.
		// Skip for migrations with empty operations (e.g., merge migrations)
		// since empty-vs-empty comparison is never a meaningful duplicate signal.
		// The file-exists check above already prevents actual overwrites.
		if !migration.operations.is_empty() {
			let existing_migrations = self.list(&migration.app_label).await?;
			for existing in &existing_migrations {
				if self.has_identical_operations(existing, migration) {
					return Err(MigrationError::DuplicateOperations(format!(
						"Migration '{}' has identical operations to existing migration '{}'. \
						This usually indicates a problem with from_state construction. \
						The existing migration was created at the same location and performs \
						the same database changes.",
						migration.name, existing.name
					)));
				}
			}
		}

		// Create parent directories
		if let Some(parent) = path.parent() {
			tokio::fs::create_dir_all(parent).await.map_err(|e| {
				MigrationError::IoError(std::io::Error::other(format!(
					"Failed to create directory {}: {}",
					parent.display(),
					e
				)))
			})?;
		}

		let code = self.render(
			migration,
			MigrationRenderOptions {
				include_header: true,
			},
		)?;
		self.create_new_source(&migration.app_label, &migration.name, &code)?;

		Ok(())
	}

	async fn get(&self, app_label: &str, name: &str) -> Result<Migration> {
		let path = self.migration_path(app_label, name)?;

		if !path.exists() {
			return Err(MigrationError::NotFound(format!("{}.{}", app_label, name)));
		}

		#[cfg(any(unix, windows))]
		let mut context = self.sql_asset_context()?;
		#[cfg(any(unix, windows))]
		let mut assets = Some(SqlAssetScope {
			context: &mut context,
			source: &path,
		});
		#[cfg(not(any(unix, windows)))]
		let mut assets = None;
		self.read_migration(&path, app_label, name, &mut assets)
			.await
	}

	async fn list(&self, app_label: &str) -> Result<Vec<Migration>> {
		Self::validate_path_component(app_label, "App label")?;
		let migrations_dir = self.root_dir.join(app_label);

		if !migrations_dir.exists() {
			return Ok(vec![]);
		}

		let mut migrations = Vec::new();

		// Read directory
		let mut entries = tokio::fs::read_dir(&migrations_dir).await.map_err(|e| {
			MigrationError::IoError(std::io::Error::other(format!(
				"Failed to read directory {}: {}",
				migrations_dir.display(),
				e
			)))
		})?;
		#[cfg(any(unix, windows))]
		let mut context = self.sql_asset_context()?;

		while let Some(entry) = entries.next_entry().await.map_err(|e| {
			MigrationError::IoError(std::io::Error::other(format!(
				"Failed to read directory entry: {}",
				e
			)))
		})? {
			let path = entry.path();

			// Skip non-.rs files
			if path.extension().and_then(|s| s.to_str()) != Some("rs") {
				continue;
			}

			let Some(name) = path.file_stem().and_then(|stem| stem.to_str()) else {
				continue;
			};
			// Rust helper and module files share the extension but migration files
			// always begin with their numeric sequence.
			if !name.starts_with(|character: char| character.is_ascii_digit()) {
				continue;
			}
			let path = self.migration_path(app_label, name)?;
			#[cfg(any(unix, windows))]
			let mut assets = Some(SqlAssetScope {
				context: &mut context,
				source: &path,
			});
			#[cfg(not(any(unix, windows)))]
			let mut assets = None;
			migrations.push(
				self.read_migration(&path, app_label, name, &mut assets)
					.await?,
			);
		}

		Ok(migrations)
	}

	async fn delete(&mut self, app_label: &str, name: &str) -> Result<()> {
		let path = self.migration_path(app_label, name)?;

		if !path.exists() {
			return Err(MigrationError::NotFound(format!("{}.{}", app_label, name)));
		}

		tokio::fs::remove_file(&path).await.map_err(|e| {
			MigrationError::IoError(std::io::Error::other(format!(
				"Failed to delete {}: {}",
				path.display(),
				e
			)))
		})?;

		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::migrations::fields::FieldType;
	use crate::migrations::operations::{
		ColumnDefinition, GeneratedColumnDefinition, InterleaveSpec, Operation, PartitionOptions,
	};
	use crate::migrations::{FilesystemSource, MigrationSource};
	use rstest::rstest;
	use serial_test::serial;
	use tempfile::TempDir;

	/// Creates a test migration with a unique CreateTable operation based on the migration name.
	/// This ensures each migration has distinct operations to avoid duplicate detection errors.
	fn create_test_migration(app_label: &str, name: &str) -> Migration {
		let mut migration = Migration::new(name, app_label);

		// Create a unique table name derived from the migration name
		let table_name = format!("table_{}", name.replace('-', "_"));
		migration.operations.push(Operation::CreateTable {
			name: table_name,
			columns: vec![ColumnDefinition::new("id", FieldType::Integer)],
			constraints: vec![],
			without_rowid: None,
			partition: None,
			interleave_in_parent: None,
		});

		migration
	}

	#[tokio::test]
	async fn get_rejects_leftover_run_rust_migration_source_with_remedy() {
		// Arrange
		let temp_dir = TempDir::new().unwrap();
		let app_dir = temp_dir.path().join("polls");
		std::fs::create_dir_all(&app_dir).unwrap();
		std::fs::write(
			app_dir.join("0001_seed_data.rs"),
			r#"use reinhardt::db::migrations::prelude::*;
pub fn migration() -> Migration {
	Migration::new("0001_seed_data", "polls").add_operation(Operation::RunRust {
		code: "seed_data()".to_string(),
		reverse_code: None,
	})
}
"#,
		)
		.unwrap();
		let repository = FilesystemRepository::new(temp_dir.path());

		// Act
		let error = repository
			.get("polls", "0001_seed_data")
			.await
			.expect_err("leftover RunRust source must be rejected");

		// Assert
		assert!(matches!(error, MigrationError::InvalidMigration(_)));
		let message = error.to_string();
		assert!(message.contains("polls.0001_seed_data"), "{message}");
		assert!(message.contains("Operation::RunRust"), "{message}");
		assert!(message.contains("Operation::RunSQL"), "{message}");
	}

	fn migration_with_generated_column(generated: GeneratedColumnDefinition) -> Migration {
		Migration::new("0001_generated", "polls").add_operation(Operation::CreateTable {
			name: "items".to_string(),
			columns: vec![
				ColumnDefinition::new("computed", FieldType::Integer).with_generated(generated),
			],
			constraints: vec![],
			without_rowid: None,
			partition: None,
			interleave_in_parent: None,
		})
	}

	#[test]
	fn render_uses_current_source_format_version() {
		let repository = FilesystemRepository::new(TempDir::new().unwrap().path());

		let rendered = repository
			.render(
				&Migration::new("0001_initial", "polls"),
				MigrationRenderOptions {
					include_header: false,
				},
			)
			.unwrap();

		let expected_marker = format!(
			"// reinhardt-migration-source: {}",
			crate::migrations::CURRENT_SOURCE_FORMAT_VERSION
		);
		assert_eq!(rendered.lines().next(), Some(expected_marker.as_str()));
	}

	#[rstest]
	#[case::float_nan(
		Value::Float(Some(f32::NAN)),
		"operations[0].CreateTable.GeneratedColumnDefinition.SchemaExpr.Value::Float"
	)]
	#[case::float_positive_infinity(
		Value::Float(Some(f32::INFINITY)),
		"operations[0].CreateTable.GeneratedColumnDefinition.SchemaExpr.Value::Float"
	)]
	#[case::float_negative_infinity(
		Value::Float(Some(f32::NEG_INFINITY)),
		"operations[0].CreateTable.GeneratedColumnDefinition.SchemaExpr.Value::Float"
	)]
	#[case::double_nan(
		Value::Double(Some(f64::NAN)),
		"operations[0].CreateTable.GeneratedColumnDefinition.SchemaExpr.Value::Double"
	)]
	#[case::double_positive_infinity(
		Value::Double(Some(f64::INFINITY)),
		"operations[0].CreateTable.GeneratedColumnDefinition.SchemaExpr.Value::Double"
	)]
	#[case::double_negative_infinity(
		Value::Double(Some(f64::NEG_INFINITY)),
		"operations[0].CreateTable.GeneratedColumnDefinition.SchemaExpr.Value::Double"
	)]
	fn render_rejects_non_finite_generated_column_literals(
		#[case] value: Value,
		#[case] expected_operation: &str,
	) {
		let repository = FilesystemRepository::new(TempDir::new().unwrap().path());
		let migration = migration_with_generated_column(GeneratedColumnDefinition::from_parts(
			Some(Box::new(SchemaExpr::Value(value))),
			None,
			None,
			GeneratedStorage::Stored,
		));

		let error = repository
			.render(
				&migration,
				MigrationRenderOptions {
					include_header: false,
				},
			)
			.unwrap_err();

		match error {
			MigrationError::UnsupportedMigrationRendering { operation } => {
				assert_eq!(operation, expected_operation);
			}
			other => panic!("expected unsupported rendering error, got {other}"),
		}
	}

	#[test]
	fn render_rejects_empty_generated_column_metadata() {
		let repository = FilesystemRepository::new(TempDir::new().unwrap().path());
		let migration = migration_with_generated_column(GeneratedColumnDefinition::from_parts(
			None,
			None,
			None,
			GeneratedStorage::Stored,
		));

		let error = repository
			.render(
				&migration,
				MigrationRenderOptions {
					include_header: false,
				},
			)
			.unwrap_err();

		assert!(error.to_string().contains("no expression"));
	}

	#[test]
	fn render_rejects_conflicting_generated_column_metadata() {
		let repository = FilesystemRepository::new(TempDir::new().unwrap().path());
		let migration = migration_with_generated_column(GeneratedColumnDefinition::from_parts(
			Some(Box::new(SchemaExpr::col("source"))),
			None,
			Some("source".to_string()),
			GeneratedStorage::Stored,
		));

		let error = repository
			.render(
				&migration,
				MigrationRenderOptions {
					include_header: false,
				},
			)
			.unwrap_err();

		assert!(
			error
				.to_string()
				.contains("conflicting expression representations")
		);
	}

	#[rstest]
	#[case("not valid Rust")]
	#[case("SchemaExpr::col(\"other\")")]
	fn render_rejects_inconsistent_generated_column_tokens(#[case] expr_tokens: &str) {
		let repository = FilesystemRepository::new(TempDir::new().unwrap().path());
		let migration = migration_with_generated_column(GeneratedColumnDefinition::from_parts(
			Some(Box::new(SchemaExpr::col("source"))),
			Some(expr_tokens.to_string()),
			None,
			GeneratedStorage::Stored,
		));

		let error = repository
			.render(
				&migration,
				MigrationRenderOptions {
					include_header: false,
				},
			)
			.unwrap_err();

		match error {
			MigrationError::UnsupportedMigrationRendering { operation } => assert_eq!(
				operation,
				"operations[0].CreateTable.GeneratedColumnDefinition.expr_tokens"
			),
			other => panic!("expected unsupported rendering error, got {other}"),
		}
	}

	#[test]
	fn render_round_trips_supported_public_operations() {
		let repository = FilesystemRepository::new(TempDir::new().unwrap().path());
		let mut migration = Migration::new("0001_public_operations", "polls");
		migration.operations = vec![
			Operation::AlterTableComment {
				table: "polls".to_string(),
				comment: Some("poll questions".to_string()),
			},
			Operation::AlterUniqueTogether {
				table: "polls".to_string(),
				unique_together: vec![vec!["question".to_string(), "position".to_string()]],
			},
			Operation::AlterModelOptions {
				table: "polls".to_string(),
				options: std::collections::HashMap::from([(
					"verbose_name".to_string(),
					"poll".to_string(),
				)]),
			},
			Operation::CreateInheritedTable {
				name: "featured_polls".to_string(),
				columns: vec![ColumnDefinition::new("id", FieldType::Integer)],
				base_table: "polls".to_string(),
				join_column: "poll_id".to_string(),
			},
			Operation::AddDiscriminatorColumn {
				table: "polls".to_string(),
				column_name: "kind".to_string(),
				default_value: "poll".to_string(),
			},
			Operation::CreateSchema {
				name: "analytics".to_string(),
				if_not_exists: true,
			},
			Operation::DropSchema {
				name: "archive".to_string(),
				cascade: true,
				if_exists: true,
			},
			Operation::BulkLoad {
				table: "polls".to_string(),
				source: crate::migrations::operations::BulkLoadSource::File(
					"polls.csv".to_string(),
				),
				format: crate::migrations::operations::BulkLoadFormat::Csv,
				options: crate::migrations::operations::BulkLoadOptions::new()
					.with_delimiter(',')
					.with_header(true)
					.with_columns(vec!["id".to_string(), "question".to_string()]),
			},
		];

		let rendered = repository
			.render(
				&migration,
				MigrationRenderOptions {
					include_header: false,
				},
			)
			.expect("public operations should render and strict-round-trip");

		assert!(rendered.contains("Operation::CreateInheritedTable"));
		assert!(rendered.contains("Operation::DropSchema"));
		assert!(rendered.contains("BulkLoadSource"));
		assert!(rendered.contains("BulkLoadFormat"));
		assert!(rendered.contains("BulkLoadOptions"));
	}

	#[rstest]
	#[tokio::test]
	#[serial(filesystem_repository)]
	async fn render_round_trips_supported_create_table_backend_options() {
		let temp_dir = TempDir::new().unwrap();
		let repository = FilesystemRepository::new(temp_dir.path());
		let mut migration = Migration::new("0001_backend_options", "polls");
		migration.operations = vec![Operation::CreateTable {
			name: "events".to_string(),
			columns: vec![ColumnDefinition::new("id", FieldType::Integer)],
			constraints: vec![],
			without_rowid: Some(true),
			interleave_in_parent: Some(InterleaveSpec {
				parent_table: "accounts".to_string(),
				parent_columns: vec!["id".to_string()],
			}),
			partition: Some(PartitionOptions::hash("id", 4)),
		}];

		let rendered = repository
			.render(
				&migration,
				MigrationRenderOptions {
					include_header: false,
				},
			)
			.expect("backend-specific CreateTable options should render");
		let app_dir = temp_dir.path().join("polls");
		std::fs::create_dir_all(&app_dir).unwrap();
		std::fs::write(app_dir.join("0001_backend_options.rs"), rendered).unwrap();

		let loaded = FilesystemSource::new(temp_dir.path())
			.all_migrations()
			.await
			.unwrap();

		assert_eq!(loaded.len(), 1);
		assert_eq!(loaded[0].operations, migration.operations);
	}

	#[rstest]
	#[tokio::test]
	#[serial(filesystem_repository)]
	async fn test_filesystem_repository_new() {
		// Arrange
		let temp_dir = TempDir::new().unwrap();

		// Act
		let repo = FilesystemRepository::new(temp_dir.path());

		// Assert
		assert_eq!(repo.root_dir, temp_dir.path());
	}

	#[rstest]
	#[tokio::test]
	#[serial(filesystem_repository)]
	async fn test_filesystem_repository_save() {
		// Arrange
		let temp_dir = TempDir::new().unwrap();
		let mut repo = FilesystemRepository::new(temp_dir.path());
		let migration = create_test_migration("polls", "0001_initial");

		// Act
		repo.save(&migration).await.unwrap();

		// Assert
		let path = repo.migration_path("polls", "0001_initial").unwrap();
		assert!(tokio::fs::try_exists(&path).await.unwrap());

		let content = tokio::fs::read_to_string(&path).await.unwrap();
		assert!(content.contains("pub(super) fn migration() -> Migration"));
		assert!(content.contains("Migration::new"));
		assert!(content.contains("\"polls\""));
		assert!(content.contains("\"0001_initial\""));
	}

	#[rstest]
	#[tokio::test]
	#[serial(filesystem_repository)]
	async fn test_filesystem_repository_get() {
		// Arrange
		let temp_dir = TempDir::new().unwrap();
		let mut repo = FilesystemRepository::new(temp_dir.path());
		let migration = create_test_migration("polls", "0001_initial");
		repo.save(&migration).await.unwrap();

		// Act
		let retrieved = repo.get("polls", "0001_initial").await.unwrap();

		// Assert
		assert_eq!(retrieved.app_label, "polls");
		assert_eq!(retrieved.name, "0001_initial");
	}

	#[cfg(any(unix, windows))]
	fn write_sql_asset_history(root: &Path, header: &str, sql: &str, reverse_sql: &str) -> PathBuf {
		let app_dir = root.join("sample");
		std::fs::create_dir_all(&app_dir).unwrap();
		let path = app_dir.join("0001_initial.rs");
		std::fs::write(
			&path,
			format!(
				r#"{header}use reinhardt::db::migrations::prelude::*;
fn migration() -> Migration {{
    Migration::new("0001_initial", "sample")
        .add_operation(Operation::RunSQL {{
            sql: include_str!({sql:?}).to_owned(),
            reverse_sql: Some(include_str!({reverse_sql:?}).into()),
        }})
}}
"#
			),
		)
		.unwrap();
		path
	}

	#[cfg(any(unix, windows))]
	#[rstest]
	#[case::unmarked("")]
	#[case::current("// reinhardt-migration-source: 1\n")]
	#[tokio::test]
	async fn repository_reads_sql_asset_history(#[case] header: &str) {
		// Arrange
		let temp_dir = TempDir::new().unwrap();
		write_sql_asset_history(temp_dir.path(), header, "query.sql", "../reverse.sql");
		let sql = "-- café\r\nSELECT 1;\r\n";
		let reverse_sql = "-- reverse\nSELECT 0;\n";
		let asset = temp_dir.path().join("sample/query.sql");
		std::fs::write(&asset, sql).unwrap();
		std::fs::write(temp_dir.path().join("reverse.sql"), reverse_sql).unwrap();
		let repo = FilesystemRepository::new(temp_dir.path());
		let loaded = FilesystemSource::new(temp_dir.path())
			.all_migrations()
			.await
			.unwrap();

		// Act
		let retrieved = repo.get("sample", "0001_initial").await.unwrap();
		let listed = repo.list("sample").await.unwrap();

		// Assert
		let expected = vec![Operation::RunSQL {
			sql: sql.into(),
			reverse_sql: Some(reverse_sql.into()),
		}];
		assert_eq!(loaded.len(), 1);
		assert_eq!(retrieved.app_label, "sample");
		assert_eq!(retrieved.name, "0001_initial");
		assert_eq!(retrieved.operations, expected);
		assert_eq!(retrieved.operations, loaded[0].operations);
		assert_eq!(listed.len(), 1);
		assert_eq!(listed[0].operations, expected);

		// A later read must observe deployed asset changes.
		std::fs::write(&asset, "SELECT 3;\n").unwrap();
		assert_eq!(
			repo.get("sample", "0001_initial").await.unwrap().operations,
			vec![Operation::RunSQL {
				sql: "SELECT 3;\n".into(),
				reverse_sql: Some(reverse_sql.into()),
			}]
		);
	}

	#[cfg(any(unix, windows))]
	#[rstest]
	#[tokio::test]
	async fn repository_saves_after_sql_asset_history() {
		// Arrange
		let temp_dir = TempDir::new().unwrap();
		let history = write_sql_asset_history(
			temp_dir.path(),
			"// reinhardt-migration-source: 1\n",
			"query.sql",
			"reverse.sql",
		);
		let original = std::fs::read(&history).unwrap();
		let app_dir = temp_dir.path().join("sample");
		std::fs::write(app_dir.join("query.sql"), "SELECT 1;\n").unwrap();
		std::fs::write(app_dir.join("reverse.sql"), "SELECT 0;\n").unwrap();
		let mut repo = FilesystemRepository::new(temp_dir.path());
		let migration = Migration::new("0002_next", "sample")
			.add_dependency("sample", "0001_initial")
			.add_operation(Operation::RunSQL {
				sql: "SELECT 2;".into(),
				reverse_sql: Some("SELECT 0;".into()),
			});

		// Act
		repo.save(&migration).await.unwrap();
		let saved = repo.get("sample", "0002_next").await.unwrap();

		// Assert
		assert_eq!(saved.operations, migration.operations);
		assert_eq!(saved.dependencies, migration.dependencies);
		assert_eq!(repo.list("sample").await.unwrap().len(), 2);
		assert_eq!(std::fs::read(&history).unwrap(), original);
		assert_eq!(
			std::fs::read(app_dir.join("query.sql")).unwrap(),
			b"SELECT 1;\n"
		);
		assert_eq!(
			std::fs::read(app_dir.join("reverse.sql")).unwrap(),
			b"SELECT 0;\n"
		);
	}

	#[cfg(any(unix, windows))]
	#[rstest]
	#[tokio::test]
	async fn repository_detects_duplicate_sql_asset_operations() {
		// Arrange
		let temp_dir = TempDir::new().unwrap();
		write_sql_asset_history(
			temp_dir.path(),
			"// reinhardt-migration-source: 1\n",
			"query.sql",
			"reverse.sql",
		);
		let app_dir = temp_dir.path().join("sample");
		std::fs::write(app_dir.join("query.sql"), "SELECT 1;\n").unwrap();
		std::fs::write(app_dir.join("reverse.sql"), "SELECT 0;\n").unwrap();
		let mut repo = FilesystemRepository::new(temp_dir.path());
		let duplicate =
			Migration::new("0002_duplicate", "sample").add_operation(Operation::RunSQL {
				sql: "SELECT 1;\n".into(),
				reverse_sql: Some("SELECT 0;\n".into()),
			});

		// Act
		let error = repo.save(&duplicate).await.unwrap_err();

		// Assert
		let MigrationError::DuplicateOperations(message) = error else {
			panic!("expected duplicate operations error, got {error}");
		};
		assert!(message.contains("0001_initial"), "{message}");
		assert!(message.contains("0002_duplicate"), "{message}");
		assert!(!app_dir.join("0002_duplicate.rs").exists());
	}

	#[cfg(any(unix, windows))]
	#[rstest]
	#[case::missing_sql("missing.sql", "reverse.sql", "RunSQL.sql", "cannot resolve asset")]
	#[case::missing_reverse(
		"query.sql",
		"missing.sql",
		"RunSQL.reverse_sql",
		"cannot resolve asset"
	)]
	#[case::source_as_sql(
		"0001_initial.rs",
		"reverse.sql",
		"RunSQL.sql",
		"both a migration source and an SQL asset"
	)]
	#[case::source_as_reverse(
		"query.sql",
		"0001_initial.rs",
		"RunSQL.reverse_sql",
		"both a migration source and an SQL asset"
	)]
	#[tokio::test]
	async fn repository_rejects_invalid_sql_assets(
		#[case] sql: &str,
		#[case] reverse_sql: &str,
		#[case] field: &str,
		#[case] reason: &str,
	) {
		// Arrange
		let temp_dir = TempDir::new().unwrap();
		let history = write_sql_asset_history(
			temp_dir.path(),
			"// reinhardt-migration-source: 1\n",
			sql,
			reverse_sql,
		);
		let app_dir = temp_dir.path().join("sample");
		std::fs::write(app_dir.join("query.sql"), "SELECT 1;").unwrap();
		std::fs::write(app_dir.join("reverse.sql"), "SELECT 0;").unwrap();
		let mut repo = FilesystemRepository::new(temp_dir.path());
		let next = create_test_migration("sample", "0002_next");

		// Act
		let read_error = repo.get("sample", "0001_initial").await.unwrap_err();
		let save_error = repo.save(&next).await.unwrap_err();

		// Assert
		for error in [read_error, save_error] {
			let MigrationError::InvalidMigration(message) = error else {
				panic!("expected invalid migration error, got {error}");
			};
			assert!(
				message.contains(&history.display().to_string()),
				"{message}"
			);
			assert!(message.contains(field), "{message}");
			assert!(message.contains(reason), "{message}");
		}
		assert!(!app_dir.join("0002_next.rs").exists());
	}

	#[cfg(unix)]
	#[rstest]
	#[tokio::test]
	async fn repository_rejects_sql_asset_symlink_escaping_root() {
		// Arrange
		let temp_dir = TempDir::new().unwrap();
		let outside = TempDir::new().unwrap();
		let history = write_sql_asset_history(
			temp_dir.path(),
			"// reinhardt-migration-source: 1\n",
			"query.sql",
			"reverse.sql",
		);
		let app_dir = temp_dir.path().join("sample");
		let external_asset = outside.path().join("query.sql");
		std::fs::write(&external_asset, "SELECT 1;").unwrap();
		std::os::unix::fs::symlink(&external_asset, app_dir.join("query.sql")).unwrap();
		std::fs::write(app_dir.join("reverse.sql"), "SELECT 0;").unwrap();
		let repo = FilesystemRepository::new(temp_dir.path());

		// Act
		let error = repo.get("sample", "0001_initial").await.unwrap_err();

		// Assert
		let MigrationError::InvalidMigration(message) = error else {
			panic!("expected invalid migration error, got {error}");
		};
		assert!(
			message.contains(&history.display().to_string()),
			"{message}"
		);
		assert!(message.contains("RunSQL.sql"), "{message}");
		assert!(message.contains("escapes migration root"), "{message}");
	}

	#[cfg(any(unix, windows))]
	#[rstest]
	#[case::direct(false)]
	#[case::hard_link(true)]
	#[tokio::test]
	async fn repository_rejects_sql_asset_aliasing_another_migration_source(#[case] alias: bool) {
		// Arrange
		let temp_dir = TempDir::new().unwrap();
		let other_app = temp_dir.path().join("other");
		std::fs::create_dir(&other_app).unwrap();
		let other_source = other_app.join("0001_other.rs");
		std::fs::write(&other_source, "malformed sibling migration").unwrap();
		write_sql_asset_history(
			temp_dir.path(),
			"// reinhardt-migration-source: 1\n",
			if alias {
				"query.sql"
			} else {
				"../other/0001_other.rs"
			},
			"reverse.sql",
		);
		let app_dir = temp_dir.path().join("sample");
		if alias {
			std::fs::hard_link(&other_source, app_dir.join("query.sql")).unwrap();
		}
		std::fs::write(app_dir.join("reverse.sql"), "SELECT 0;").unwrap();
		let repo = FilesystemRepository::new(temp_dir.path());

		// Act
		let error = repo.get("sample", "0001_initial").await.unwrap_err();

		// Assert
		let MigrationError::InvalidMigration(message) = error else {
			panic!("expected invalid migration error, got {error}");
		};
		assert!(message.contains("RunSQL.sql"), "{message}");
		assert!(
			message.contains("both a migration source and an SQL asset"),
			"{message}"
		);
	}

	#[cfg(unix)]
	#[rstest]
	#[case::broken_link(false)]
	#[case::directory_loop(true)]
	#[tokio::test]
	async fn repository_rejects_incomplete_source_scans(#[case] directory_loop: bool) {
		// Arrange
		let root = TempDir::new().unwrap();
		write_sql_asset_history(root.path(), "", "query.sql", "reverse.sql");
		let app_dir = root.path().join("sample");
		std::fs::write(app_dir.join("query.sql"), "SELECT 1;").unwrap();
		std::fs::write(app_dir.join("reverse.sql"), "SELECT 0;").unwrap();
		let other_app = root.path().join("other");
		std::fs::create_dir(&other_app).unwrap();
		let target = if directory_loop {
			other_app.clone()
		} else {
			root.path().join("missing")
		};
		std::os::unix::fs::symlink(target, other_app.join("unreadable")).unwrap();
		let mut repo = FilesystemRepository::new(root.path());
		let next = create_test_migration("sample", "0002_next");

		// Act
		let errors = [
			repo.get("sample", "0001_initial").await.unwrap_err(),
			repo.list("sample").await.unwrap_err(),
			repo.save(&next).await.unwrap_err(),
		];

		// Assert
		for error in errors {
			let MigrationError::IoError(error) = error else {
				panic!("expected source scan I/O error, got {error}");
			};
			let message = error.to_string();
			assert!(
				message.contains("Failed to scan migration sources"),
				"{message}"
			);
		}
		assert!(!app_dir.join("0002_next.rs").exists());
	}

	#[cfg(unix)]
	#[rstest]
	#[case::app_link(false)]
	#[case::nested_link(true)]
	#[tokio::test]
	async fn repository_rejects_directory_links_outside_root(#[case] nested: bool) {
		// Arrange
		let root = TempDir::new().unwrap();
		let outside = TempDir::new().unwrap();
		write_sql_asset_history(root.path(), "", "query.sql", "reverse.sql");
		let app_dir = root.path().join("sample");
		std::fs::write(app_dir.join("query.sql"), "SELECT 1;").unwrap();
		std::fs::write(app_dir.join("reverse.sql"), "SELECT 0;").unwrap();
		// An external traversal would encounter this loop. The boundary error
		// must identify the directory link before attempting to enumerate it.
		std::os::unix::fs::symlink(outside.path(), outside.path().join("loop")).unwrap();
		let link = if nested {
			app_dir.join("external")
		} else {
			root.path().join("external")
		};
		std::os::unix::fs::symlink(outside.path(), &link).unwrap();
		let mut repo = FilesystemRepository::new(root.path());
		let next = create_test_migration("sample", "0002_next");

		// Act
		let errors = [
			repo.get("sample", "0001_initial").await.unwrap_err(),
			repo.list("sample").await.unwrap_err(),
			repo.save(&next).await.unwrap_err(),
		];

		// Assert
		for error in errors {
			let MigrationError::InvalidMigration(message) = error else {
				panic!("expected directory boundary error, got {error}");
			};
			assert_eq!(
				message,
				format!(
					"Migration directory {} resolves outside migration root {}",
					link.display(),
					root.path().canonicalize().unwrap().display()
				)
			);
		}
		assert!(!app_dir.join("0002_next.rs").exists());
	}

	#[cfg(unix)]
	#[rstest]
	#[tokio::test]
	async fn repository_supports_directory_links_inside_root() {
		// Arrange
		let root = TempDir::new().unwrap();
		let assets = root.path().join("assets");
		std::fs::create_dir(&assets).unwrap();
		std::fs::write(assets.join("query.sql"), "SELECT 1;").unwrap();
		std::fs::write(assets.join("reverse.sql"), "SELECT 0;").unwrap();
		write_sql_asset_history(root.path(), "", "linked/query.sql", "linked/reverse.sql");
		std::os::unix::fs::symlink(&assets, root.path().join("sample/linked")).unwrap();
		let repo = FilesystemRepository::new(root.path());

		// Act
		let migration = repo.get("sample", "0001_initial").await.unwrap();
		let listed = repo.list("sample").await.unwrap();

		// Assert
		assert_eq!(
			migration.operations,
			vec![Operation::RunSQL {
				sql: "SELECT 1;".to_string(),
				reverse_sql: Some("SELECT 0;".to_string()),
			}]
		);
		assert_eq!(listed.len(), 1);
		assert_eq!(listed[0].operations, migration.operations);
	}

	#[rstest]
	#[tokio::test]
	#[serial(filesystem_repository)]
	async fn test_filesystem_repository_round_trips_supported_operations() {
		// Arrange
		let temp_dir = TempDir::new().unwrap();
		let mut repo = FilesystemRepository::new(temp_dir.path());
		let migration = Migration::new("0001_supported_operations", "_internal")
			.add_operation(Operation::MoveModel {
				model_name: "User".to_string(),
				from_app: "accounts".to_string(),
				to_app: "_internal".to_string(),
				rename_table: true,
				old_table_name: Some("accounts_user".to_string()),
				new_table_name: Some("internal_user".to_string()),
			})
			.add_operation(Operation::SetAutoIncrementValue {
				table: "internal_user".to_string(),
				column: "id".to_string(),
				value: -7,
			})
			.add_operation(Operation::CreateCompositePrimaryKey {
				table: "membership".to_string(),
				columns: vec!["user_id".to_string(), "group_id".to_string()],
				constraint_name: Some("membership_pkey".to_string()),
			});

		// Act
		repo.save(&migration).await.unwrap();
		let retrieved = repo
			.get("_internal", "0001_supported_operations")
			.await
			.unwrap();

		// Assert
		assert_eq!(retrieved.operations, migration.operations);
	}

	#[rstest]
	#[tokio::test]
	#[serial(filesystem_repository)]
	async fn test_filesystem_repository_get_not_found() {
		// Arrange
		let temp_dir = TempDir::new().unwrap();
		let repo = FilesystemRepository::new(temp_dir.path());

		// Act
		let result = repo.get("polls", "0001_initial").await;

		// Assert
		assert!(result.is_err());
		assert!(matches!(result.unwrap_err(), MigrationError::NotFound(_)));
	}

	#[rstest]
	#[tokio::test]
	#[serial(filesystem_repository)]
	async fn test_filesystem_repository_get_rejects_newer_source_format() {
		let temp_dir = TempDir::new().unwrap();
		let app_dir = temp_dir.path().join("polls");
		std::fs::create_dir_all(&app_dir).unwrap();
		std::fs::write(
			app_dir.join("0001_initial.rs"),
			"// reinhardt-migration-source: 2\n",
		)
		.unwrap();
		let repo = FilesystemRepository::new(temp_dir.path());

		let error = repo
			.get("polls", "0001_initial")
			.await
			.expect_err("future source format must be rejected");

		assert!(error.to_string().contains("newer Reinhardt tool"));
	}

	#[rstest]
	#[tokio::test]
	#[serial(filesystem_repository)]
	async fn test_filesystem_repository_get_rejects_current_marker_with_legacy_syntax() {
		let temp_dir = TempDir::new().unwrap();
		let app_dir = temp_dir.path().join("polls");
		std::fs::create_dir_all(&app_dir).unwrap();
		std::fs::write(
			app_dir.join("0001_initial.rs"),
			r#"// reinhardt-migration-source: 1
fn migration() -> Migration {
    Migration {
        name: "0001_initial".to_string(),
        app_label: "polls".to_string(),
        operations: vec![],
        dependencies: vec![],
        replaces: vec![],
        atomic: true,
        initial: None,
        state_only: false,
        database_only: false,
        swappable_dependencies: vec![],
        optional_dependencies: vec![],
    }
}
"#,
		)
		.unwrap();
		let repo = FilesystemRepository::new(temp_dir.path());

		let error = repo
			.get("polls", "0001_initial")
			.await
			.expect_err("current source format must use current syntax");

		assert!(
			error
				.to_string()
				.contains("legacy struct-literal syntax remains"),
			"unexpected error: {error}"
		);
	}

	#[rstest]
	#[tokio::test]
	#[serial(filesystem_repository)]
	async fn test_filesystem_repository_list() {
		// Arrange
		let temp_dir = TempDir::new().unwrap();
		let mut repo = FilesystemRepository::new(temp_dir.path());
		repo.save(&create_test_migration("polls", "0001_initial"))
			.await
			.unwrap();
		repo.save(&create_test_migration("polls", "0002_add_field"))
			.await
			.unwrap();

		// Act
		let migrations = repo.list("polls").await.unwrap();

		// Assert
		assert_eq!(migrations.len(), 2);
	}

	#[rstest]
	#[tokio::test]
	#[serial(filesystem_repository)]
	async fn test_filesystem_repository_save_and_list_ignore_non_migration_rust_files() {
		// Arrange
		let temp_dir = TempDir::new().unwrap();
		let app_dir = temp_dir.path().join("polls");
		std::fs::create_dir_all(&app_dir).unwrap();
		std::fs::write(app_dir.join("helpers.rs"), "pub fn shared_helper() {}\n").unwrap();
		let mut repo = FilesystemRepository::new(temp_dir.path());
		let migration = create_test_migration("polls", "0001_initial");

		// Act
		repo.save(&migration)
			.await
			.expect("non-migration Rust files must not block saving");
		let migrations = repo
			.list("polls")
			.await
			.expect("non-migration Rust files must not block listing");

		// Assert
		assert_eq!(migrations.len(), 1);
		assert_eq!(migrations[0].name, "0001_initial");
	}

	#[rstest]
	#[tokio::test]
	#[serial(filesystem_repository)]
	async fn test_filesystem_repository_list_empty() {
		// Arrange
		let temp_dir = TempDir::new().unwrap();
		let repo = FilesystemRepository::new(temp_dir.path());

		// Act
		let migrations = repo.list("polls").await.unwrap();

		// Assert
		assert_eq!(migrations.len(), 0);
	}

	#[rstest]
	#[tokio::test]
	#[serial(filesystem_repository)]
	async fn test_filesystem_repository_list_propagates_newer_source_format() {
		let temp_dir = TempDir::new().unwrap();
		let app_dir = temp_dir.path().join("polls");
		std::fs::create_dir_all(&app_dir).unwrap();
		std::fs::write(
			app_dir.join("0001_initial.rs"),
			"// reinhardt-migration-source: 2\n",
		)
		.unwrap();
		let repo = FilesystemRepository::new(temp_dir.path());

		let error = repo
			.list("polls")
			.await
			.expect_err("future source format must not be omitted");

		assert!(error.to_string().contains("newer Reinhardt tool"));
	}

	#[rstest]
	#[tokio::test]
	#[serial(filesystem_repository)]
	async fn test_filesystem_repository_delete() {
		// Arrange
		let temp_dir = TempDir::new().unwrap();
		let mut repo = FilesystemRepository::new(temp_dir.path());
		let migration = create_test_migration("polls", "0001_initial");
		repo.save(&migration).await.unwrap();
		let path = repo.migration_path("polls", "0001_initial").unwrap();
		assert!(tokio::fs::try_exists(&path).await.unwrap());

		// Act
		repo.delete("polls", "0001_initial").await.unwrap();

		// Assert
		assert!(!tokio::fs::try_exists(&path).await.unwrap());
	}

	#[rstest]
	#[tokio::test]
	#[serial(filesystem_repository)]
	async fn test_filesystem_repository_delete_not_found() {
		// Arrange
		let temp_dir = TempDir::new().unwrap();
		let mut repo = FilesystemRepository::new(temp_dir.path());

		// Act
		let result = repo.delete("polls", "0001_initial").await;

		// Assert
		assert!(result.is_err());
		assert!(matches!(result.unwrap_err(), MigrationError::NotFound(_)));
	}

	#[rstest]
	#[tokio::test]
	#[serial(filesystem_repository)]
	async fn test_filesystem_repository_save_with_dependencies() {
		// Arrange
		let temp_dir = TempDir::new().unwrap();
		let mut repo = FilesystemRepository::new(temp_dir.path());
		let migration =
			Migration::new("0002_add_field", "polls").add_dependency("polls", "0001_initial");

		// Act
		repo.save(&migration).await.unwrap();

		// Assert
		let path = repo.migration_path("polls", "0002_add_field").unwrap();
		let content = tokio::fs::read_to_string(&path).await.unwrap();
		assert!(content.contains(".add_dependency"));
	}

	#[rstest]
	#[tokio::test]
	#[serial(filesystem_repository)]
	async fn test_filesystem_repository_save_prevents_overwrite() {
		// Arrange
		let temp_dir = TempDir::new().unwrap();
		let mut repo = FilesystemRepository::new(temp_dir.path());
		let migration = create_test_migration("polls", "0001_initial");
		repo.save(&migration).await.unwrap();
		let path = repo.migration_path("polls", "0001_initial").unwrap();
		assert!(tokio::fs::try_exists(&path).await.unwrap());

		// Act
		let duplicate_migration = create_test_migration("polls", "0001_initial");
		let result = repo.save(&duplicate_migration).await;

		// Assert
		assert!(result.is_err());
		let err = result.unwrap_err();
		assert!(matches!(err, MigrationError::IoError(_)));
		assert!(err.to_string().contains("already exists"));
	}

	#[rstest]
	#[case("../etc", "0001_initial", "App label")]
	#[case("polls", "../secret", "Migration name")]
	#[case("../../root", "0001_initial", "App label")]
	#[case("polls", "../../etc/passwd", "Migration name")]
	fn test_path_traversal_rejected(
		#[case] app_label: &str,
		#[case] name: &str,
		#[case] expected_label: &str,
	) {
		// Arrange
		let temp_dir = TempDir::new().unwrap();
		let repo = FilesystemRepository::new(temp_dir.path());

		// Act
		let result = repo.migration_path(app_label, name);

		// Assert
		assert!(result.is_err(), "Path traversal should be rejected");
		let err = result.unwrap_err();
		assert!(matches!(err, MigrationError::PathTraversal(_)));
		assert!(
			err.to_string().contains(expected_label),
			"Error should mention '{}', got: {}",
			expected_label,
			err
		);
	}

	#[rstest]
	#[case("polls/subdir", "0001_initial")]
	#[case("polls\\subdir", "0001_initial")]
	#[case("polls", "name/with/slashes")]
	fn test_path_separator_rejected(#[case] app_label: &str, #[case] name: &str) {
		// Arrange
		let temp_dir = TempDir::new().unwrap();
		let repo = FilesystemRepository::new(temp_dir.path());

		// Act
		let result = repo.migration_path(app_label, name);

		// Assert
		assert!(result.is_err(), "Path separators should be rejected");
		assert!(matches!(
			result.unwrap_err(),
			MigrationError::PathTraversal(_)
		));
	}

	#[rstest]
	#[case("polls\0evil", "0001_initial")]
	#[case("polls", "0001\0evil")]
	fn test_null_byte_rejected(#[case] app_label: &str, #[case] name: &str) {
		// Arrange
		let temp_dir = TempDir::new().unwrap();
		let repo = FilesystemRepository::new(temp_dir.path());

		// Act
		let result = repo.migration_path(app_label, name);

		// Assert
		assert!(result.is_err(), "Null bytes should be rejected");
		assert!(matches!(
			result.unwrap_err(),
			MigrationError::PathTraversal(_)
		));
	}

	#[rstest]
	#[case("", "0001_initial")]
	#[case("polls", "")]
	fn test_empty_component_rejected(#[case] app_label: &str, #[case] name: &str) {
		// Arrange
		let temp_dir = TempDir::new().unwrap();
		let repo = FilesystemRepository::new(temp_dir.path());

		// Act
		let result = repo.migration_path(app_label, name);

		// Assert
		assert!(result.is_err(), "Empty components should be rejected");
		assert!(matches!(
			result.unwrap_err(),
			MigrationError::PathTraversal(_)
		));
	}

	#[rstest]
	fn test_valid_path_accepted() {
		// Arrange
		let temp_dir = TempDir::new().unwrap();
		let repo = FilesystemRepository::new(temp_dir.path());

		// Act
		let result = repo.migration_path("polls", "0001_initial");

		// Assert
		assert!(result.is_ok(), "Valid path should be accepted");
		let path = result.unwrap();
		assert!(path.starts_with(temp_dir.path()));
		assert!(path.ends_with("0001_initial.rs"));
	}

	#[rstest]
	#[tokio::test]
	#[serial(filesystem_repository)]
	async fn test_save_rejects_traversal_in_app_label() {
		// Arrange
		let temp_dir = TempDir::new().unwrap();
		let mut repo = FilesystemRepository::new(temp_dir.path());
		let migration = create_test_migration("../etc", "0001_initial");

		// Act
		let result = repo.save(&migration).await;

		// Assert
		assert!(result.is_err());
		assert!(matches!(
			result.unwrap_err(),
			MigrationError::PathTraversal(_)
		));
	}

	#[rstest]
	#[tokio::test]
	#[serial(filesystem_repository)]
	async fn test_list_rejects_traversal_in_app_label() {
		// Arrange
		let temp_dir = TempDir::new().unwrap();
		let repo = FilesystemRepository::new(temp_dir.path());

		// Act
		let result = repo.list("../etc").await;

		// Assert
		assert!(result.is_err());
		assert!(matches!(
			result.unwrap_err(),
			MigrationError::PathTraversal(_)
		));
	}

	#[rstest]
	#[tokio::test]
	#[serial(filesystem_repository)]
	async fn test_filesystem_repository_save_with_initial_true() {
		// Arrange
		let temp_dir = TempDir::new().unwrap();
		let mut repo = FilesystemRepository::new(temp_dir.path());
		let mut migration = create_test_migration("polls", "0001_initial_true");
		migration.initial = Some(true);

		// Act
		repo.save(&migration).await.unwrap();

		// Assert - verify generated code contains .with_initial(true)
		let path = repo.migration_path("polls", "0001_initial_true").unwrap();
		let content = tokio::fs::read_to_string(&path).await.unwrap();
		assert!(
			content.contains(".with_initial(true)"),
			"Generated code should contain .with_initial(true), got: {}",
			content
		);

		// Assert - round-trip: get() parses back the same initial value
		let retrieved = repo.get("polls", "0001_initial_true").await.unwrap();
		assert_eq!(retrieved.initial, Some(true));
	}

	#[rstest]
	#[tokio::test]
	#[serial(filesystem_repository)]
	async fn test_filesystem_repository_save_with_initial_false() {
		// Arrange
		let temp_dir = TempDir::new().unwrap();
		let mut repo = FilesystemRepository::new(temp_dir.path());
		let mut migration = create_test_migration("polls", "0001_initial_false");
		migration.initial = Some(false);

		// Act
		repo.save(&migration).await.unwrap();

		// Assert - verify generated code contains .with_initial(false)
		let path = repo.migration_path("polls", "0001_initial_false").unwrap();
		let content = tokio::fs::read_to_string(&path).await.unwrap();
		assert!(
			content.contains(".with_initial(false)"),
			"Generated code should contain .with_initial(false), got: {}",
			content
		);

		// Assert - round-trip: get() parses back the same initial value
		let retrieved = repo.get("polls", "0001_initial_false").await.unwrap();
		assert_eq!(retrieved.initial, Some(false));
	}

	#[test]
	fn create_new_source_removes_partial_file_when_injected_write_fails() {
		use std::io::Write;

		let temp_dir = TempDir::new().unwrap();
		let repo = FilesystemRepository::new(temp_dir.path());
		let source = repo
			.render(
				&create_test_migration("polls", "0001_squashed"),
				MigrationRenderOptions {
					include_header: false,
				},
			)
			.unwrap();

		let result = repo.create_new_source_with_hooks(
			"polls",
			"0001_squashed",
			&source,
			RootValidationHooks {
				before_open: || Ok(()),
				after_identity_open: || Ok(()),
			},
			|file, formatted| {
				file.write_all(&formatted.as_bytes()[..16])?;
				Err(std::io::Error::other("injected write failure"))
			},
			|directory, name| directory.remove_file(name),
		);

		assert!(matches!(result, Err(MigrationError::IoError(_))));
		assert!(!temp_dir.path().join("polls/0001_squashed.rs").exists());
	}

	#[cfg(unix)]
	#[test]
	fn create_new_source_resists_symlink_swap_after_validation() {
		use std::os::unix::fs::symlink;

		let root = TempDir::new().unwrap();
		let outside = TempDir::new().unwrap();
		std::fs::create_dir(root.path().join("polls")).unwrap();
		let repo = FilesystemRepository::new(root.path());
		let source = repo
			.render(
				&create_test_migration("polls", "0001_squashed"),
				MigrationRenderOptions {
					include_header: false,
				},
			)
			.unwrap();

		let result = repo.create_new_source_with_hooks(
			"polls",
			"0001_squashed",
			&source,
			RootValidationHooks {
				before_open: || {
					std::fs::remove_dir(root.path().join("polls"))?;
					symlink(outside.path(), root.path().join("polls"))
				},
				after_identity_open: || Ok(()),
			},
			|file, formatted| {
				file.write_all(formatted.as_bytes())?;
				file.sync_all()
			},
			|directory, name| directory.remove_file(name),
		);

		assert!(result.is_err());
		assert!(!outside.path().join("0001_squashed.rs").exists());
	}

	#[cfg(unix)]
	#[test]
	fn create_new_source_rejects_preexisting_root_symlink_before_file_creation() {
		use std::cell::Cell;
		use std::os::unix::fs::symlink;

		let container = TempDir::new().unwrap();
		let root = container.path().join("migrations");
		let outside = TempDir::new().unwrap();
		symlink(outside.path(), &root).unwrap();
		let repo = FilesystemRepository::new(&root);
		let source = repo
			.render(
				&create_test_migration("polls", "0001_squashed"),
				MigrationRenderOptions {
					include_header: false,
				},
			)
			.unwrap();
		let cleanup_called = Cell::new(false);

		let error = repo
			.create_new_source_with_hooks(
				"polls",
				"0001_squashed",
				&source,
				RootValidationHooks {
					before_open: || Ok(()),
					after_identity_open: || Ok(()),
				},
				|file, formatted| {
					file.write_all(formatted.as_bytes())?;
					file.sync_all()
				},
				|_: &Dir, _: &str| {
					cleanup_called.set(true);
					Err(std::io::Error::other("injected cleanup failure"))
				},
			)
			.unwrap_err();

		assert!(matches!(error, MigrationError::PathTraversal(_)));
		assert!(!cleanup_called.get());
		assert!(!outside.path().join("polls/0001_squashed.rs").exists());
	}

	#[cfg(unix)]
	#[test]
	fn create_new_source_anchors_root_before_path_replacement() {
		use std::os::unix::fs::symlink;

		let container = TempDir::new().unwrap();
		let root = container.path().join("migrations");
		let anchored_root = container.path().join("anchored-migrations");
		let outside = TempDir::new().unwrap();
		std::fs::create_dir(&root).unwrap();
		let repo = FilesystemRepository::new(&root);
		let source = repo
			.render(
				&create_test_migration("polls", "0001_squashed"),
				MigrationRenderOptions {
					include_header: false,
				},
			)
			.unwrap();

		let result = repo.create_new_source_with_hooks(
			"polls",
			"0001_squashed",
			&source,
			RootValidationHooks {
				before_open: || {
					std::fs::rename(&root, &anchored_root)?;
					symlink(outside.path(), &root)
				},
				after_identity_open: || Ok(()),
			},
			|file, formatted| {
				file.write_all(formatted.as_bytes())?;
				file.sync_all()
			},
			|directory, name| directory.remove_file(name),
		);

		let error = result.unwrap_err();
		assert!(matches!(error, MigrationError::PathTraversal(_)));
		assert!(!anchored_root.join("polls/0001_squashed.rs").exists());
		assert!(!outside.path().join("polls").exists());
	}

	#[cfg(unix)]
	#[test]
	fn create_new_source_rejects_root_swap_before_cleanup_is_needed() {
		use std::cell::Cell;
		use std::os::unix::fs::symlink;

		let container = TempDir::new().unwrap();
		let root = container.path().join("migrations");
		let anchored_root = container.path().join("anchored-migrations");
		let outside = TempDir::new().unwrap();
		std::fs::create_dir(&root).unwrap();
		let repo = FilesystemRepository::new(&root);
		let source = repo
			.render(
				&create_test_migration("polls", "0001_squashed"),
				MigrationRenderOptions {
					include_header: false,
				},
			)
			.unwrap();
		let cleanup_called = Cell::new(false);

		let error = repo
			.create_new_source_with_hooks(
				"polls",
				"0001_squashed",
				&source,
				RootValidationHooks {
					before_open: || {
						std::fs::rename(&root, &anchored_root)?;
						symlink(outside.path(), &root)
					},
					after_identity_open: || Ok(()),
				},
				|file, formatted| {
					file.write_all(formatted.as_bytes())?;
					file.sync_all()
				},
				|_: &Dir, _: &str| {
					cleanup_called.set(true);
					Err(std::io::Error::other("injected identity cleanup failure"))
				},
			)
			.unwrap_err();

		assert!(error.to_string().contains("root directory identity"));
		assert!(!cleanup_called.get());
		assert!(!anchored_root.join("polls/0001_squashed.rs").exists());
		assert!(!outside.path().join("polls").exists());
	}

	#[test]
	fn create_new_source_reports_write_and_cleanup_failures() {
		let temp_dir = TempDir::new().unwrap();
		let repo = FilesystemRepository::new(temp_dir.path());
		let source = repo
			.render(
				&create_test_migration("polls", "0001_squashed"),
				MigrationRenderOptions {
					include_header: false,
				},
			)
			.unwrap();

		let error = repo
			.create_new_source_with_hooks(
				"polls",
				"0001_squashed",
				&source,
				RootValidationHooks {
					before_open: || Ok(()),
					after_identity_open: || Ok(()),
				},
				|file, _| {
					file.write_all(b"partial")?;
					Err(std::io::Error::other("injected write failure"))
				},
				|_: &Dir, _: &str| Err(std::io::Error::other("injected cleanup failure")),
			)
			.unwrap_err();

		assert!(error.to_string().contains("injected write failure"));
		assert!(error.to_string().contains("injected cleanup failure"));
	}

	#[test]
	fn create_new_source_rejects_empty_migration_number_prefix() {
		// Arrange
		let temp_dir = TempDir::new().unwrap();
		let repository = FilesystemRepository::new(temp_dir.path());

		// Act
		let error = repository
			.create_new_source("polls", "_initial", "pub fn migration() {}")
			.unwrap_err();

		// Assert
		assert!(matches!(error, MigrationError::PathTraversal(_)));
	}

	#[cfg(unix)]
	#[test]
	fn create_new_source_rejects_root_directory_swap_after_identity_open() {
		let container = TempDir::new().unwrap();
		let root = container.path().join("migrations");
		let anchored_root = container.path().join("anchored-migrations");
		let replacement_root = container.path().join("replacement-migrations");
		std::fs::create_dir(&root).unwrap();
		std::fs::create_dir(&replacement_root).unwrap();
		std::fs::write(replacement_root.join("marker"), b"replacement root").unwrap();
		let repo = FilesystemRepository::new(&root);
		let source = repo
			.render(
				&create_test_migration("polls", "0001_squashed"),
				MigrationRenderOptions {
					include_header: false,
				},
			)
			.unwrap();

		let result = repo.create_new_source_with_hooks(
			"polls",
			"0001_squashed",
			&source,
			RootValidationHooks {
				before_open: || Ok(()),
				after_identity_open: || {
					std::fs::rename(&root, &anchored_root)?;
					std::fs::rename(&replacement_root, &root)
				},
			},
			|file, formatted| {
				file.write_all(formatted.as_bytes())?;
				file.sync_all()
			},
			|directory, name| directory.remove_file(name),
		);

		let anchored_file = anchored_root.join("polls/0001_squashed.rs");
		assert_eq!(
			std::fs::read(root.join("marker")).unwrap(),
			b"replacement root"
		);
		assert!(!root.join("polls/0001_squashed.rs").exists());
		assert!(
			matches!(result, Err(MigrationError::PathTraversal(_))) && !anchored_file.exists(),
			"expected root identity error and anchored cleanup, got {result:?}; anchored file \
			 exists: {}",
			anchored_file.exists()
		);
	}

	#[cfg(unix)]
	#[test]
	fn create_new_source_rejects_application_directory_swap_after_open() {
		let container = TempDir::new().unwrap();
		let root = container.path().join("migrations");
		let anchored_app = container.path().join("anchored-polls");
		let replacement_app = container.path().join("replacement-polls");
		std::fs::create_dir_all(root.join("polls")).unwrap();
		std::fs::create_dir(&replacement_app).unwrap();
		let repo = FilesystemRepository::new(&root);
		let source = repo
			.render(
				&create_test_migration("polls", "0001_squashed"),
				MigrationRenderOptions {
					include_header: false,
				},
			)
			.unwrap();

		let result = repo.create_new_source_with_hooks(
			"polls",
			"0001_squashed",
			&source,
			RootValidationHooks {
				before_open: || Ok(()),
				after_identity_open: || Ok(()),
			},
			|file, formatted| {
				file.write_all(formatted.as_bytes())?;
				file.sync_all()?;
				std::fs::rename(root.join("polls"), &anchored_app)?;
				std::fs::rename(&replacement_app, root.join("polls"))
			},
			|directory, name| directory.remove_file(name),
		);

		assert!(matches!(result, Err(MigrationError::PathTraversal(_))));
		assert!(!root.join("polls/0001_squashed.rs").exists());
		assert!(!anchored_app.join("0001_squashed.rs").exists());
	}
}
