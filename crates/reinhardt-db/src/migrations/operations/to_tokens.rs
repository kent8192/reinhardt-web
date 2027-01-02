use super::{
	AlterTableOptions, BulkLoadFormat, BulkLoadOptions, BulkLoadSource, InterleaveSpec,
	MySqlAlgorithm, MySqlLock, PartitionDef, PartitionOptions, PartitionType, PartitionValues,
};
use crate::migrations::dependency::DependencyCondition;
use crate::migrations::{
	ColumnDefinition, Constraint, DeferrableOption, FieldType, ForeignKeyAction,
	GeneratedColumnDefinition, IndexType, Migration, Operation,
};
use proc_macro2::TokenStream;
use quote::{ToTokens, quote};
use reinhardt_query::prelude::{
	ColumnType as QueryColumnType, GeneratedStorage, SchemaBinOper, SchemaExpr, SchemaFunc, Value,
};
use std::collections::HashMap;

/// Which policy slot inside a [`crate::migrations::RowSecurityOperation`] holds an SQL payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum PolicySlot {
	Definition,
	Old,
	New,
}

/// Identifies one of the 4 allowlisted SQL payload slots in a migration's operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum SqlPayloadSlot {
	RunSqlForward(usize),
	RunSqlReverse(usize),
	RowSecurityUsing { op_index: usize, policy: PolicySlot },
	RowSecurityCheck { op_index: usize, policy: PolicySlot },
}

/// Preserved `include_str!(...)` token streams for SQL payload slots during source upgrades.
pub(crate) type SqlSlotOverrides = HashMap<SqlPayloadSlot, TokenStream>;

fn string_vec_tokens(values: &[String]) -> TokenStream {
	if values.is_empty() {
		quote! { Vec::<String>::new() }
	} else {
		quote! { vec![#(#values),*] }
	}
}

/// Renders a complete Format-2 `Migration::new(...)...` builder expression.
///
/// Both [`crate::migrations::FilesystemRepository::render`] and
/// [`crate::migrations::source_format`] delegate here so Format-2 rendering has
/// a single source of truth.
pub(crate) fn render_migration_builder_tokens(
	migration: &Migration,
	migration_path: Option<&syn::Path>,
	overrides: &SqlSlotOverrides,
) -> TokenStream {
	let app_label = &migration.app_label;
	let name = &migration.name;
	let mut migration_builder = match migration_path {
		Some(path) => quote! { #path::new(#name, #app_label) },
		None => quote! { Migration::new(#name, #app_label) },
	};
	for (index, operation) in migration.operations.iter().enumerate() {
		let op_tokens = operation_to_tokens(operation, index, overrides);
		migration_builder.extend(quote! { .add_operation(#op_tokens) });
	}
	for (dependency_app, dependency_name) in &migration.dependencies {
		migration_builder.extend(quote! { .add_dependency(#dependency_app, #dependency_name) });
	}
	for (replacement_app, replacement_name) in &migration.replaces {
		migration_builder.extend(quote! { .add_replacement(#replacement_app, #replacement_name) });
	}
	if !migration.atomic {
		migration_builder.extend(quote! { .with_atomic(false) });
	}
	if let Some(initial) = migration.initial {
		migration_builder.extend(quote! { .with_initial(#initial) });
	}
	if migration.state_only {
		migration_builder.extend(quote! { .with_state_only(true) });
	}
	if migration.database_only {
		migration_builder.extend(quote! { .with_database_only(true) });
	}
	for dependency in &migration.swappable_dependencies {
		let setting_key = &dependency.setting_key;
		let default_app = &dependency.default_app;
		let default_model = &dependency.default_model;
		let migration_name = &dependency.migration_name;
		migration_builder.extend(quote! {
			.add_swappable_dependency(SwappableDependency::new(
				#setting_key,
				#default_app,
				#default_model,
				#migration_name,
			))
		});
	}
	for dependency in &migration.optional_dependencies {
		let dep_app = &dependency.app_label;
		let dep_name = &dependency.migration_name;
		let condition = match &dependency.condition {
			DependencyCondition::AppInstalled(value) => {
				quote! { DependencyCondition::app_installed(#value) }
			}
			DependencyCondition::SettingEnabled(value) => {
				quote! { DependencyCondition::setting_enabled(#value) }
			}
			DependencyCondition::FeatureEnabled(value) => {
				quote! { DependencyCondition::feature_enabled(#value) }
			}
		};
		migration_builder.extend(quote! {
			.add_optional_dependency(OptionalDependency::new(#dep_app, #dep_name, #condition))
		});
	}
	migration_builder
}

impl ToTokens for crate::field_domain::FieldDomain {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		match self {
			Self::Enum { repr, values } => {
				let repr = match repr {
					crate::field_domain::ModelEnumRepr::String => {
						quote! { ModelEnumRepr::String }
					}
					crate::field_domain::ModelEnumRepr::I32 => quote! { ModelEnumRepr::I32 },
				};
				let values = values.iter().map(|value| match value {
					crate::field_domain::ModelEnumValue::String(value) => {
						quote! { ModelEnumValue::string(#value) }
					}
					crate::field_domain::ModelEnumValue::I32(value) => {
						quote! { ModelEnumValue::i32(#value) }
					}
				});
				tokens.extend(quote! {
					FieldDomain::enum_domain(#repr, vec![#(#values),*])
				});
			}
		}
	}
}

impl ToTokens for FieldType {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		let rendered = match self {
			// Integer types
			FieldType::BigInteger => quote! { FieldType::BigInteger },
			FieldType::Integer => quote! { FieldType::Integer },
			FieldType::SmallInteger => quote! { FieldType::SmallInteger },
			FieldType::TinyInt => quote! { FieldType::TinyInt },
			FieldType::MediumInt => quote! { FieldType::MediumInt },

			// String types
			FieldType::Char(len) => quote! { FieldType::char(#len) },
			FieldType::VarChar(len) => quote! { FieldType::varchar(#len) },
			FieldType::Text => quote! { FieldType::Text },
			FieldType::TinyText => quote! { FieldType::TinyText },
			FieldType::MediumText => quote! { FieldType::MediumText },
			FieldType::LongText => quote! { FieldType::LongText },

			// Date/Time types
			FieldType::Date => quote! { FieldType::Date },
			FieldType::Time => quote! { FieldType::Time },
			FieldType::DateTime => quote! { FieldType::DateTime },
			FieldType::TimestampTz => quote! { FieldType::TimestampTz },

			// Numeric types
			FieldType::Decimal { precision, scale } => {
				quote! { FieldType::decimal(#precision, #scale) }
			}
			FieldType::Float => quote! { FieldType::Float },
			FieldType::Double => quote! { FieldType::Double },
			FieldType::Real => quote! { FieldType::Real },

			// Boolean
			FieldType::Boolean => quote! { FieldType::Boolean },

			// Binary types
			FieldType::Binary => quote! { FieldType::Binary },
			FieldType::Blob => quote! { FieldType::Blob },
			FieldType::TinyBlob => quote! { FieldType::TinyBlob },
			FieldType::MediumBlob => quote! { FieldType::MediumBlob },
			FieldType::LongBlob => quote! { FieldType::LongBlob },
			FieldType::Bytea => quote! { FieldType::Bytea },

			// JSON types
			FieldType::Json => quote! { FieldType::Json },
			FieldType::Jsonb => quote! { FieldType::Jsonb },

			// PostgreSQL-specific types
			FieldType::Array(inner) => {
				let inner_token = inner.to_token_stream();
				quote! { FieldType::array(#inner_token) }
			}
			FieldType::HStore => quote! { FieldType::HStore },
			FieldType::CIText => quote! { FieldType::CIText },
			FieldType::Int4Range => quote! { FieldType::Int4Range },
			FieldType::Int8Range => quote! { FieldType::Int8Range },
			FieldType::NumRange => quote! { FieldType::NumRange },
			FieldType::DateRange => quote! { FieldType::DateRange },
			FieldType::TsRange => quote! { FieldType::TsRange },
			FieldType::TsTzRange => quote! { FieldType::TsTzRange },
			FieldType::TsVector => quote! { FieldType::TsVector },
			FieldType::TsQuery => quote! { FieldType::TsQuery },
			#[cfg(feature = "pgvector")]
			FieldType::Vector { dimensions } => {
				quote! { FieldType::vector(#dimensions) }
			}

			// UUID and Year
			FieldType::Uuid => quote! { FieldType::Uuid },
			FieldType::Year => quote! { FieldType::Year },

			// Collection types
			FieldType::Enum { values } => {
				let values_tokens = string_vec_tokens(values);
				quote! { FieldType::enum_values(#values_tokens) }
			}
			FieldType::Set { values } => {
				let values_tokens = string_vec_tokens(values);
				quote! { FieldType::set(#values_tokens) }
			}

			// Relationship types
			FieldType::OneToOne {
				to,
				on_delete,
				on_update,
			} => {
				quote! { FieldType::one_to_one(#to, #on_delete, #on_update) }
			}
			FieldType::ManyToMany { to, through } => {
				let mut builder = quote! { FieldType::many_to_many(#to) };
				if let Some(through) = through {
					builder.extend(quote! { .with_through(#through) });
				}
				builder
			}

			// Custom types
			FieldType::Custom(sql_type) => quote! { FieldType::custom(#sql_type) },

			// Foreign key
			FieldType::ForeignKey {
				to_table,
				to_field,
				on_delete,
			} => {
				quote! { FieldType::foreign_key(#to_table, #to_field, #on_delete) }
			}
		};
		tokens.extend(rendered);
	}
}

impl ToTokens for IndexType {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		let rendered = match self {
			IndexType::BTree => quote! { IndexType::BTree },
			IndexType::Hash => quote! { IndexType::Hash },
			IndexType::Gin => quote! { IndexType::Gin },
			IndexType::Gist => quote! { IndexType::Gist },
			IndexType::Brin => quote! { IndexType::Brin },
			IndexType::Fulltext => quote! { IndexType::Fulltext },
			IndexType::Spatial => quote! { IndexType::Spatial },
			#[cfg(feature = "pgvector")]
			IndexType::Hnsw { m, ef_construction } => {
				let mut builder = quote! { IndexType::hnsw() };
				if let Some(m) = m {
					builder.extend(quote! { .with_m(#m) });
				}
				if let Some(ef_construction) = ef_construction {
					builder.extend(quote! { .with_ef_construction(#ef_construction) });
				}
				builder
			}
			#[cfg(feature = "pgvector")]
			IndexType::Ivfflat { lists } => {
				let mut builder = quote! { IndexType::ivfflat() };
				if let Some(lists) = lists {
					builder.extend(quote! { .with_lists(#lists) });
				}
				builder
			}
		};
		tokens.extend(rendered);
	}
}

impl ToTokens for ForeignKeyAction {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		let variant = match self {
			ForeignKeyAction::Restrict => quote! { ForeignKeyAction::Restrict },
			ForeignKeyAction::Cascade => quote! { ForeignKeyAction::Cascade },
			ForeignKeyAction::SetNull => quote! { ForeignKeyAction::SetNull },
			ForeignKeyAction::NoAction => quote! { ForeignKeyAction::NoAction },
			ForeignKeyAction::SetDefault => quote! { ForeignKeyAction::SetDefault },
		};
		tokens.extend(variant);
	}
}

impl ToTokens for MySqlAlgorithm {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		let variant = match self {
			MySqlAlgorithm::Instant => quote! { MySqlAlgorithm::Instant },
			MySqlAlgorithm::Inplace => quote! { MySqlAlgorithm::Inplace },
			MySqlAlgorithm::Copy => quote! { MySqlAlgorithm::Copy },
			MySqlAlgorithm::Default => quote! { MySqlAlgorithm::Default },
		};
		tokens.extend(variant);
	}
}

impl ToTokens for MySqlLock {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		let variant = match self {
			MySqlLock::None => quote! { MySqlLock::None },
			MySqlLock::Shared => quote! { MySqlLock::Shared },
			MySqlLock::Exclusive => quote! { MySqlLock::Exclusive },
			MySqlLock::Default => quote! { MySqlLock::Default },
		};
		tokens.extend(variant);
	}
}

impl ToTokens for AlterTableOptions {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		let algorithm_token = self
			.algorithm
			.as_ref()
			.map(|algorithm| quote! { .with_algorithm(#algorithm) });
		let lock_token = self.lock.as_ref().map(|lock| quote! { .with_lock(#lock) });
		tokens.extend(quote! { AlterTableOptions::new() #algorithm_token #lock_token });
	}
}

impl ToTokens for DeferrableOption {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		let variant = match self {
			DeferrableOption::Immediate => quote! { DeferrableOption::Immediate },
			DeferrableOption::Deferred => quote! { DeferrableOption::Deferred },
		};
		tokens.extend(variant);
	}
}

impl ToTokens for PartitionType {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		let variant = match self {
			PartitionType::Range => quote! { PartitionType::Range },
			PartitionType::List => quote! { PartitionType::List },
			PartitionType::Hash => quote! { PartitionType::Hash },
			PartitionType::Key => quote! { PartitionType::Key },
		};
		tokens.extend(variant);
	}
}

impl ToTokens for PartitionValues {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		let variant = match self {
			PartitionValues::LessThan(value) => {
				quote! { PartitionValues::less_than(#value) }
			}
			PartitionValues::In(values) => {
				let values_tokens = string_vec_tokens(values);
				quote! { PartitionValues::list_in(#values_tokens) }
			}
			PartitionValues::ModuloCount(count) => {
				quote! { PartitionValues::modulo_count(#count) }
			}
		};
		tokens.extend(variant);
	}
}

impl ToTokens for PartitionDef {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		let name = &self.name;
		let values = &self.values;
		tokens.extend(quote! {
			PartitionDef::new(#name, #values)
		});
	}
}

impl ToTokens for PartitionOptions {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		let column = &self.column;
		if let [
			PartitionDef {
				name,
				values: PartitionValues::ModuloCount(count),
			},
		] = self.partitions.as_slice()
			&& name.is_empty()
		{
			match self.partition_type {
				PartitionType::Hash => {
					tokens.extend(quote! { PartitionOptions::hash(#column, #count) });
					return;
				}
				PartitionType::Key => {
					tokens.extend(quote! { PartitionOptions::key(#column, #count) });
					return;
				}
				_ => {}
			}
		}
		let partition_type = &self.partition_type;
		let partitions = &self.partitions;
		tokens.extend(quote! {
			PartitionOptions::new(#partition_type, #column, vec![#(#partitions),*])
		});
	}
}

impl ToTokens for InterleaveSpec {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		let parent_table = &self.parent_table;
		let parent_columns = string_vec_tokens(&self.parent_columns);
		tokens.extend(quote! {
			InterleaveSpec::new(#parent_table, #parent_columns)
		});
	}
}

impl ToTokens for Constraint {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		match self {
			Constraint::PrimaryKey { name, columns } => {
				let columns_tokens = string_vec_tokens(columns);
				tokens.extend(quote! {
					Constraint::primary_key(#name, #columns_tokens)
				});
			}
			Constraint::ForeignKey {
				name,
				columns,
				referenced_table,
				referenced_columns,
				on_delete,
				on_update,
				deferrable,
			} => {
				let columns_tokens = string_vec_tokens(columns);
				let ref_columns_tokens = string_vec_tokens(referenced_columns);
				let mut builder = quote! {
					Constraint::foreign_key(
						#name,
						#columns_tokens,
						#referenced_table,
						#ref_columns_tokens,
						#on_delete,
						#on_update,
					)
				};
				if let Some(deferrable) = deferrable {
					builder.extend(quote! { .with_deferrable(#deferrable) });
				}
				tokens.extend(builder);
			}
			Constraint::Unique { name, columns } => {
				let columns_tokens = string_vec_tokens(columns);
				tokens.extend(quote! {
					Constraint::unique(#name, #columns_tokens)
				});
			}
			Constraint::Check { name, expression } => {
				tokens.extend(quote! {
					Constraint::check(#name, #expression)
				});
			}
			Constraint::EnumDomain {
				name,
				column,
				domain,
			} => {
				tokens.extend(quote! {
					Constraint::enum_domain(#name, #column, #domain)
				});
			}
			Constraint::OneToOne {
				name,
				column,
				referenced_table,
				referenced_column,
				on_delete,
				on_update,
				deferrable,
			} => {
				let mut builder = quote! {
					Constraint::one_to_one(
						#name,
						#column,
						#referenced_table,
						#referenced_column,
						#on_delete,
						#on_update,
					)
				};
				if let Some(deferrable) = deferrable {
					builder.extend(quote! { .with_deferrable(#deferrable) });
				}
				tokens.extend(builder);
			}
			Constraint::ManyToMany {
				name,
				through_table,
				source_column,
				target_column,
				target_table,
			} => {
				tokens.extend(quote! {
					Constraint::many_to_many(
						#name,
						#through_table,
						#source_column,
						#target_column,
						#target_table,
					)
				});
			}
			Constraint::Exclude {
				name,
				elements,
				using,
				where_clause,
			} => {
				let elements_tokens = if elements.is_empty() {
					quote! { Vec::<(String, String)>::new() }
				} else {
					let pairs = elements.iter().map(|(col, op)| quote! { (#col, #op) });
					quote! { vec![#(#pairs),*] }
				};
				let mut builder = quote! {
					Constraint::exclude(#name, #elements_tokens)
				};
				if let Some(using) = using {
					builder.extend(quote! { .with_using(#using) });
				}
				if let Some(where_clause) = where_clause {
					builder.extend(quote! { .with_where_clause(#where_clause) });
				}
				tokens.extend(builder);
			}
		}
	}
}

#[allow(clippy::too_many_arguments)]
// All 8 optional index parameters mirror the shared index builder setter surface.
fn append_index_setters(
	builder: &mut TokenStream,
	columns: &[String],
	unique: bool,
	index_type: &Option<IndexType>,
	where_clause: &Option<String>,
	concurrently: bool,
	expressions: &Option<Vec<String>>,
	mysql_options: &Option<AlterTableOptions>,
	operator_class: &Option<String>,
) {
	if !columns.is_empty() {
		builder.extend(quote! { .with_columns(vec![#(#columns),*]) });
	}
	if unique {
		builder.extend(quote! { .with_unique(true) });
	}
	if let Some(index_type) = index_type {
		builder.extend(quote! { .with_index_type(#index_type) });
	}
	if let Some(where_clause) = where_clause {
		builder.extend(quote! { .with_where_clause(#where_clause) });
	}
	if concurrently {
		builder.extend(quote! { .with_concurrently(true) });
	}
	if let Some(expressions) = expressions {
		let exprs_tokens = string_vec_tokens(expressions);
		builder.extend(quote! { .with_expressions(#exprs_tokens) });
	}
	if let Some(mysql_options) = mysql_options {
		builder.extend(quote! { .with_mysql_options(#mysql_options) });
	}
	if let Some(operator_class) = operator_class {
		builder.extend(quote! { .with_operator_class(#operator_class) });
	}
}

pub(crate) fn operation_to_tokens(
	operation: &Operation,
	op_index: usize,
	overrides: &SqlSlotOverrides,
) -> TokenStream {
	match operation {
		Operation::Sequence { operation } => {
			quote! { Operation::sequence(#operation) }
		}
		Operation::Identity { operation } => {
			quote! { Operation::identity(#operation) }
		}
		Operation::Privilege { operation } => {
			quote! { Operation::privilege(#operation) }
		}
		Operation::RowSecurity { operation } => {
			let inner = crate::migrations::row_security::row_security_operation_to_tokens(
				operation, op_index, overrides,
			);
			quote! { Operation::row_security(#inner) }
		}
		Operation::CreateTable {
			name,
			columns,
			constraints,
			without_rowid,
			interleave_in_parent,
			partition,
		} => {
			let mut builder = quote! { Operation::create_table(#name) };
			if !columns.is_empty() {
				builder.extend(quote! { .with_columns(vec![#(#columns),*]) });
			}
			if !constraints.is_empty() {
				let first = std::mem::discriminant(&constraints[0]);
				let heterogeneous = constraints
					.iter()
					.skip(1)
					.any(|constraint| std::mem::discriminant(constraint) != first);
				if heterogeneous {
					builder.extend(quote! {
						.with_constraints(Vec::<Constraint>::from([#(#constraints.into()),*]))
					});
				} else {
					builder.extend(quote! { .with_constraints(vec![#(#constraints),*]) });
				}
			}
			if let Some(without_rowid) = without_rowid {
				builder.extend(quote! { .with_without_rowid(#without_rowid) });
			}
			if let Some(interleave) = interleave_in_parent {
				builder.extend(quote! { .with_interleave_in_parent(#interleave) });
			}
			if let Some(partition) = partition {
				builder.extend(quote! { .with_partition(#partition) });
			}
			builder
		}
		Operation::DropTable { name } => {
			quote! { Operation::drop_table(#name) }
		}
		Operation::AddColumn {
			table,
			column,
			mysql_options,
		} => {
			let mut builder = quote! { Operation::add_column(#table, #column) };
			if let Some(mysql_options) = mysql_options {
				builder.extend(quote! { .with_mysql_options(#mysql_options) });
			}
			builder
		}
		Operation::DropColumn {
			table,
			column,
			old_definition,
		} => {
			let mut builder = quote! { Operation::drop_column(#table, #column) };
			if let Some(old_definition) = old_definition {
				builder.extend(quote! { .with_old_definition(#old_definition) });
			}
			builder
		}
		Operation::AlterColumn {
			table,
			column,
			old_definition,
			new_definition,
			mysql_options,
		} => {
			let mut builder = quote! { Operation::alter_column(#table, #column, #new_definition) };
			if let Some(old_definition) = old_definition {
				builder.extend(quote! { .with_old_definition(#old_definition) });
			}
			if let Some(mysql_options) = mysql_options {
				builder.extend(quote! { .with_mysql_options(#mysql_options) });
			}
			builder
		}
		Operation::RenameTable { old_name, new_name } => {
			quote! { Operation::rename_table(#old_name, #new_name) }
		}
		Operation::RenameColumn {
			table,
			old_name,
			new_name,
		} => {
			quote! { Operation::rename_column(#table, #old_name, #new_name) }
		}
		Operation::AddConstraint {
			table,
			constraint_sql,
		} => {
			quote! { Operation::add_constraint(#table, #constraint_sql) }
		}
		Operation::AddConstraintDefinition { table, constraint } => {
			quote! { Operation::add_constraint_definition(#table, #constraint) }
		}
		Operation::AddConstraintRepair {
			table,
			constraint_sql,
		} => {
			quote! { Operation::add_constraint_repair(#table, #constraint_sql) }
		}
		Operation::RestoreConstraintOnRollback {
			table,
			constraint_sql,
		} => {
			quote! { Operation::restore_constraint_on_rollback(#table, #constraint_sql) }
		}
		Operation::DropConstraint {
			table,
			constraint_name,
		} => {
			quote! { Operation::drop_constraint(#table, #constraint_name) }
		}
		Operation::DropConstraintDefinition { table, constraint } => {
			quote! { Operation::drop_constraint_definition(#table, #constraint) }
		}
		Operation::CreateIndex {
			table,
			columns,
			unique,
			index_type,
			where_clause,
			concurrently,
			expressions,
			mysql_options,
			operator_class,
		} => {
			let mut builder = quote! { Operation::create_index(#table) };
			append_index_setters(
				&mut builder,
				columns,
				*unique,
				index_type,
				where_clause,
				*concurrently,
				expressions,
				mysql_options,
				operator_class,
			);
			builder
		}
		Operation::CreateNamedIndex {
			table,
			name,
			columns,
			unique,
			index_type,
			where_clause,
			concurrently,
			expressions,
			mysql_options,
			operator_class,
		} => {
			let mut builder = quote! { Operation::create_named_index(#table, #name) };
			append_index_setters(
				&mut builder,
				columns,
				*unique,
				index_type,
				where_clause,
				*concurrently,
				expressions,
				mysql_options,
				operator_class,
			);
			builder
		}
		Operation::CreateIndexRepair {
			table,
			name,
			columns,
			unique,
			index_type,
			where_clause,
			concurrently,
			expressions,
			mysql_options,
			operator_class,
		} => {
			let mut builder = quote! { Operation::create_index_repair(#table) };
			if let Some(name) = name {
				builder.extend(quote! { .with_name(#name) });
			}
			append_index_setters(
				&mut builder,
				columns,
				*unique,
				index_type,
				where_clause,
				*concurrently,
				expressions,
				mysql_options,
				operator_class,
			);
			builder
		}
		Operation::RestoreIndexOnRollback {
			table,
			name,
			columns,
			unique,
			index_type,
			where_clause,
			concurrently,
			expressions,
			mysql_options,
			operator_class,
		} => {
			let mut builder = quote! { Operation::restore_index_on_rollback(#table) };
			if let Some(name) = name {
				builder.extend(quote! { .with_name(#name) });
			}
			append_index_setters(
				&mut builder,
				columns,
				*unique,
				index_type,
				where_clause,
				*concurrently,
				expressions,
				mysql_options,
				operator_class,
			);
			builder
		}
		Operation::DropIndex { table, columns } => {
			let columns_tokens = string_vec_tokens(columns);
			quote! { Operation::drop_index(#table, #columns_tokens) }
		}
		Operation::DropNamedIndex {
			table,
			name,
			columns,
			unique,
			index_type,
			where_clause,
			concurrently,
			expressions,
			mysql_options,
			operator_class,
		} => {
			let mut builder = quote! { Operation::drop_named_index(#table, #name) };
			append_index_setters(
				&mut builder,
				columns,
				*unique,
				index_type,
				where_clause,
				*concurrently,
				expressions,
				mysql_options,
				operator_class,
			);
			builder
		}
		Operation::RunSQL { sql, reverse_sql } => {
			let sql_tokens = overrides
				.get(&SqlPayloadSlot::RunSqlForward(op_index))
				.cloned()
				.unwrap_or_else(|| quote! { #sql });
			let mut builder = quote! { Operation::run_sql(#sql_tokens) };
			if let Some(reverse_override) = overrides.get(&SqlPayloadSlot::RunSqlReverse(op_index))
			{
				builder.extend(quote! { .with_reverse_sql(#reverse_override) });
			} else if let Some(reverse_sql) = reverse_sql {
				builder.extend(quote! { .with_reverse_sql(#reverse_sql) });
			}
			builder
		}
		Operation::AlterTableComment { table, comment } => {
			let mut builder = quote! { Operation::alter_table_comment(#table) };
			if let Some(comment) = comment {
				builder.extend(quote! { .with_comment(#comment) });
			}
			builder
		}
		Operation::AlterUniqueTogether {
			table,
			unique_together,
		} => {
			let mut builder = quote! { Operation::alter_unique_together(#table) };
			if !unique_together.is_empty() {
				let all_empty = unique_together.iter().all(Vec::is_empty);
				let groups = unique_together.iter().map(|fields| {
					if all_empty {
						quote! { Vec::<String>::new() }
					} else {
						quote! { vec![#(#fields),*] }
					}
				});
				builder.extend(quote! { .with_unique_together(vec![#(#groups),*]) });
			}
			builder
		}
		Operation::AlterModelOptions { table, options } => {
			let mut builder = quote! { Operation::alter_model_options(#table) };
			if !options.is_empty() {
				let mut entries: Vec<_> = options.iter().collect();
				entries.sort_unstable_by_key(|(key, _)| *key);
				let pairs = entries.iter().map(|(key, value)| quote! { (#key, #value) });
				builder.extend(quote! { .with_options(vec![#(#pairs),*]) });
			}
			builder
		}
		Operation::CreateInheritedTable {
			name,
			columns,
			base_table,
			join_column,
		} => {
			let mut builder =
				quote! { Operation::create_inherited_table(#name, #base_table, #join_column) };
			if !columns.is_empty() {
				builder.extend(quote! { .with_columns(vec![#(#columns),*]) });
			}
			builder
		}
		Operation::AddDiscriminatorColumn {
			table,
			column_name,
			default_value,
		} => {
			quote! { Operation::add_discriminator_column(#table, #column_name, #default_value) }
		}
		Operation::MoveModel {
			model_name,
			from_app,
			to_app,
			rename_table,
			old_table_name,
			new_table_name,
		} => {
			let mut builder = quote! { Operation::move_model(#model_name, #from_app, #to_app) };
			if *rename_table {
				builder.extend(quote! { .with_rename_table(true) });
			}
			if let Some(old_table_name) = old_table_name {
				builder.extend(quote! { .with_old_table_name(#old_table_name) });
			}
			if let Some(new_table_name) = new_table_name {
				builder.extend(quote! { .with_new_table_name(#new_table_name) });
			}
			builder
		}
		Operation::CreateSchema {
			name,
			if_not_exists,
		} => {
			let mut builder = quote! { Operation::create_schema(#name) };
			if *if_not_exists {
				builder.extend(quote! { .with_if_not_exists(true) });
			}
			builder
		}
		Operation::DropSchema {
			name,
			cascade,
			if_exists,
		} => {
			let mut builder = quote! { Operation::drop_schema(#name) };
			if *cascade {
				builder.extend(quote! { .with_cascade(true) });
			}
			if !*if_exists {
				builder.extend(quote! { .with_if_exists(false) });
			}
			builder
		}
		Operation::CreateExtension {
			name,
			if_not_exists,
			schema,
		} => {
			let mut builder = quote! { Operation::create_extension(#name) };
			if !*if_not_exists {
				builder.extend(quote! { .with_if_not_exists(false) });
			}
			if let Some(schema) = schema {
				builder.extend(quote! { .with_schema(#schema) });
			}
			builder
		}
		Operation::DropExtension {
			name,
			if_exists,
			cascade,
		} => {
			let mut builder = quote! { Operation::drop_extension(#name) };
			if !*if_exists {
				builder.extend(quote! { .with_if_exists(false) });
			}
			if *cascade {
				builder.extend(quote! { .with_cascade(true) });
			}
			builder
		}
		Operation::BulkLoad {
			table,
			source,
			format,
			options,
		} => {
			let mut builder = quote! { Operation::bulk_load(#table, #source) };
			if *format != BulkLoadFormat::Text {
				builder.extend(quote! { .with_format(#format) });
			}
			if *options != BulkLoadOptions::new() {
				builder.extend(quote! { .with_options(#options) });
			}
			builder
		}
		Operation::SetAutoIncrementValue {
			table,
			column,
			value,
		} => {
			quote! { Operation::set_auto_increment_value(#table, #column, #value) }
		}
		Operation::CreateCompositePrimaryKey {
			table,
			columns,
			constraint_name,
		} => {
			let columns_tokens = string_vec_tokens(columns);
			let mut builder =
				quote! { Operation::create_composite_primary_key(#table, #columns_tokens) };
			if let Some(constraint_name) = constraint_name {
				builder.extend(quote! { .with_constraint_name(#constraint_name) });
			}
			builder
		}
	}
}

impl ToTokens for Operation {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		tokens.extend(operation_to_tokens(self, 0, &SqlSlotOverrides::new()));
	}
}

impl ToTokens for ColumnDefinition {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		let name = &self.name;
		let field_type = &self.type_definition;
		let mut builder = quote! { ColumnDefinition::new(#name, #field_type) };
		if self.not_null {
			builder.extend(quote! { .with_not_null(true) });
		}
		if self.unique {
			builder.extend(quote! { .with_unique(true) });
		}
		if self.primary_key {
			builder.extend(quote! { .with_primary_key(true) });
		}
		if self.auto_increment {
			builder.extend(quote! { .with_auto_increment(true) });
		}
		if let Some(default) = &self.default {
			builder.extend(quote! { .with_default(#default) });
		}
		if let Some(generated) = &self.generated {
			builder.extend(quote! { .with_generated(#generated) });
		}
		if let Some(domain) = &self.domain {
			builder.extend(quote! { .with_domain(#domain) });
		}
		if let Some(identity) = &self.identity {
			builder.extend(quote! { .with_identity(#identity) });
		}
		if let Some(sequence_default) = &self.sequence_default {
			builder.extend(quote! { .with_sequence_default(#sequence_default) });
		}
		tokens.extend(builder);
	}
}

impl ToTokens for GeneratedColumnDefinition {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		let storage_token = match self.storage {
			GeneratedStorage::Stored => quote! { GeneratedStorage::Stored },
			GeneratedStorage::Virtual => quote! { GeneratedStorage::Virtual },
			_ => panic!("unsupported generated-column storage: {:?}", self.storage),
		};

		let canonical_expr = self.typed_expr();
		let canonical_expr_tokens = canonical_expr.as_ref().map(schema_expr_to_tokens);
		if let Some(expr_stream) = canonical_expr_tokens {
			tokens.extend(quote! {
				GeneratedColumnDefinition::typed(#expr_stream, #storage_token)
			});
		} else if let Some(raw_sql) = &self.raw_sql {
			tokens.extend(quote! {
				GeneratedColumnDefinition::raw_sql(#raw_sql, #storage_token)
			});
		} else if let Some(expr_tokens) = &self.expr_tokens {
			tokens.extend(quote! {
				GeneratedColumnDefinition::tokens(#expr_tokens, #storage_token)
			});
		} else {
			panic!("generated-column definition has no expression or raw SQL");
		}
	}
}

pub(crate) fn try_schema_expr_to_tokens(expr: &SchemaExpr) -> Option<TokenStream> {
	match expr {
		SchemaExpr::Column(iden) => {
			let name = iden.to_string();
			Some(quote! { SchemaExpr::col(#name) })
		}
		SchemaExpr::Value(value) => try_schema_value_expr_to_tokens(value),
		SchemaExpr::Binary { left, op, right } => {
			let left = try_schema_expr_to_tokens(left)?;
			let op = try_schema_bin_oper_to_tokens(*op)?;
			let right = try_schema_expr_to_tokens(right)?;
			Some(quote! { #left.binary(#op, #right) })
		}
		SchemaExpr::Function { func, args } => {
			let args = args
				.iter()
				.map(try_schema_expr_to_tokens)
				.collect::<Option<Vec<_>>>()?;
			match func {
				SchemaFunc::Concat => Some(quote! { SchemaExpr::concat([#(#args),*]) }),
				SchemaFunc::Coalesce if !args.is_empty() => {
					Some(quote! { SchemaExpr::coalesce([#(#args),*]) })
				}
				_ => None,
			}
		}
		SchemaExpr::Cast { expr, ty } => {
			let expr = try_schema_expr_to_tokens(expr)?;
			let ty = try_query_column_type_to_tokens(ty)?;
			Some(quote! { #expr.cast(#ty) })
		}
		_ => None,
	}
}

fn schema_expr_to_tokens(expr: &SchemaExpr) -> TokenStream {
	try_schema_expr_to_tokens(expr)
		.unwrap_or_else(|| panic!("unsupported generated-column schema expression: {:?}", expr))
}

fn try_schema_bin_oper_to_tokens(op: SchemaBinOper) -> Option<TokenStream> {
	match op {
		SchemaBinOper::Add => Some(quote! { SchemaBinOper::Add }),
		SchemaBinOper::Sub => Some(quote! { SchemaBinOper::Sub }),
		SchemaBinOper::Mul => Some(quote! { SchemaBinOper::Mul }),
		SchemaBinOper::Div => Some(quote! { SchemaBinOper::Div }),
		_ => None,
	}
}

fn try_schema_value_expr_to_tokens(value: &Value) -> Option<TokenStream> {
	match value {
		Value::Bool(Some(value)) => Some(quote! { SchemaExpr::val(#value) }),
		Value::Bool(None) => Some(quote! { SchemaExpr::null_bool() }),
		Value::TinyInt(Some(value)) => Some(quote! { SchemaExpr::val(#value) }),
		Value::TinyInt(None) => Some(quote! { SchemaExpr::null_i8() }),
		Value::SmallInt(Some(value)) => Some(quote! { SchemaExpr::val(#value) }),
		Value::SmallInt(None) => Some(quote! { SchemaExpr::null_i16() }),
		Value::Int(Some(value)) => Some(quote! { SchemaExpr::val(#value) }),
		Value::Int(None) => Some(quote! { SchemaExpr::null_i32() }),
		Value::BigInt(Some(value)) => Some(quote! { SchemaExpr::val(#value) }),
		Value::BigInt(None) => Some(quote! { SchemaExpr::null_i64() }),
		Value::TinyUnsigned(Some(value)) => Some(quote! { SchemaExpr::val(#value) }),
		Value::TinyUnsigned(None) => Some(quote! { SchemaExpr::null_u8() }),
		Value::SmallUnsigned(Some(value)) => Some(quote! { SchemaExpr::val(#value) }),
		Value::SmallUnsigned(None) => Some(quote! { SchemaExpr::null_u16() }),
		Value::Unsigned(Some(value)) => Some(quote! { SchemaExpr::val(#value) }),
		Value::Unsigned(None) => Some(quote! { SchemaExpr::null_u32() }),
		Value::BigUnsigned(Some(value)) => Some(quote! { SchemaExpr::val(#value) }),
		Value::BigUnsigned(None) => Some(quote! { SchemaExpr::null_u64() }),
		Value::Float(Some(value)) if value.is_finite() => Some(quote! { SchemaExpr::val(#value) }),
		Value::Float(None) => Some(quote! { SchemaExpr::null_f32() }),
		Value::Double(Some(value)) if value.is_finite() => Some(quote! { SchemaExpr::val(#value) }),
		Value::Double(None) => Some(quote! { SchemaExpr::null_f64() }),
		Value::Char(Some(value)) => Some(quote! { SchemaExpr::val(#value) }),
		Value::Char(None) => Some(quote! { SchemaExpr::null_char() }),
		Value::String(Some(value)) => {
			let value = value.as_str();
			Some(quote! { SchemaExpr::val(#value) })
		}
		Value::String(None) => Some(quote! { SchemaExpr::null_string() }),
		_ => None,
	}
}

fn try_query_column_type_to_tokens(ty: &QueryColumnType) -> Option<TokenStream> {
	match ty {
		QueryColumnType::Char(Some(len)) => Some(quote! { ColumnType::char_len(#len) }),
		QueryColumnType::Char(None) => Some(quote! { ColumnType::char_unbounded() }),
		QueryColumnType::String(Some(len)) => Some(quote! { ColumnType::string_len(#len) }),
		QueryColumnType::String(None) => Some(quote! { ColumnType::string_unbounded() }),
		QueryColumnType::Text => Some(quote! { ColumnType::Text }),
		QueryColumnType::TinyInteger => Some(quote! { ColumnType::TinyInteger }),
		QueryColumnType::SmallInteger => Some(quote! { ColumnType::SmallInteger }),
		QueryColumnType::Integer => Some(quote! { ColumnType::Integer }),
		QueryColumnType::BigInteger => Some(quote! { ColumnType::BigInteger }),
		QueryColumnType::Float => Some(quote! { ColumnType::Float }),
		QueryColumnType::Double => Some(quote! { ColumnType::Double }),
		QueryColumnType::Decimal(Some((precision, scale))) => {
			Some(quote! { ColumnType::decimal_len(#precision, #scale) })
		}
		QueryColumnType::Decimal(None) => Some(quote! { ColumnType::decimal_unbounded() }),
		QueryColumnType::Boolean => Some(quote! { ColumnType::Boolean }),
		QueryColumnType::Date => Some(quote! { ColumnType::Date }),
		QueryColumnType::Time => Some(quote! { ColumnType::Time }),
		QueryColumnType::DateTime => Some(quote! { ColumnType::DateTime }),
		QueryColumnType::Timestamp => Some(quote! { ColumnType::Timestamp }),
		QueryColumnType::TimestampWithTimeZone => {
			Some(quote! { ColumnType::TimestampWithTimeZone })
		}
		QueryColumnType::Binary(Some(len)) => Some(quote! { ColumnType::binary_len(#len) }),
		QueryColumnType::Binary(None) => Some(quote! { ColumnType::binary_unbounded() }),
		QueryColumnType::VarBinary(len) => Some(quote! { ColumnType::var_binary(#len) }),
		QueryColumnType::Blob => Some(quote! { ColumnType::Blob }),
		QueryColumnType::Uuid => Some(quote! { ColumnType::Uuid }),
		QueryColumnType::Json => Some(quote! { ColumnType::Json }),
		QueryColumnType::Jsonb => Some(quote! { ColumnType::Jsonb }),
		QueryColumnType::Array(inner) => {
			let inner = try_query_column_type_to_tokens(inner)?;
			Some(quote! { ColumnType::array(#inner) })
		}
		#[cfg(feature = "pgvector")]
		QueryColumnType::Vector(dimensions) => Some(quote! { ColumnType::vector(#dimensions) }),
		QueryColumnType::Custom(name) => Some(quote! { ColumnType::custom(#name) }),
		_ => None,
	}
}

impl ToTokens for BulkLoadSource {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		let variant = match self {
			BulkLoadSource::File(path) => quote! { BulkLoadSource::file(#path) },
			BulkLoadSource::Stdin => quote! { BulkLoadSource::Stdin },
			BulkLoadSource::Program(cmd) => quote! { BulkLoadSource::program(#cmd) },
		};
		tokens.extend(variant);
	}
}

impl ToTokens for BulkLoadFormat {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		let variant = match self {
			BulkLoadFormat::Text => quote! { BulkLoadFormat::Text },
			BulkLoadFormat::Csv => quote! { BulkLoadFormat::Csv },
			BulkLoadFormat::Binary => quote! { BulkLoadFormat::Binary },
		};
		tokens.extend(variant);
	}
}

impl ToTokens for BulkLoadOptions {
	fn to_tokens(&self, tokens: &mut TokenStream) {
		let mut builder = quote! { BulkLoadOptions::new() };
		if let Some(delimiter) = self.delimiter {
			builder.extend(quote! { .with_delimiter(#delimiter) });
		}
		if let Some(null_string) = &self.null_string {
			builder.extend(quote! { .with_null_string(#null_string) });
		}
		if self.header {
			builder.extend(quote! { .with_header(true) });
		}
		if let Some(columns) = &self.columns {
			let columns_tokens = string_vec_tokens(columns);
			builder.extend(quote! { .with_columns(#columns_tokens) });
		}
		if self.local {
			builder.extend(quote! { .with_local(true) });
		}
		if let Some(quote_char) = self.quote {
			builder.extend(quote! { .with_quote(#quote_char) });
		}
		if let Some(escape) = self.escape {
			builder.extend(quote! { .with_escape(#escape) });
		}
		if let Some(line_terminator) = &self.line_terminator {
			builder.extend(quote! { .with_line_terminator(#line_terminator) });
		}
		if let Some(encoding) = &self.encoding {
			builder.extend(quote! { .with_encoding(#encoding) });
		}
		tokens.extend(builder);
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use quote::{ToTokens, quote};
	use rstest::rstest;
	use std::collections::HashMap;

	fn normalized_tokens<T: ToTokens>(value: &T) -> String {
		let expression: syn::Expr = syn::parse2(value.to_token_stream())
			.expect("generated migration tokens must parse as a Rust expression");
		quote!(#expression).to_string()
	}

	fn normalized_expected(tokens: proc_macro2::TokenStream) -> String {
		let expression: syn::Expr =
			syn::parse2(tokens).expect("expected tokens must parse as a Rust expression");
		quote!(#expression).to_string()
	}

	fn assert_tokens<T: ToTokens>(value: &T, expected: proc_macro2::TokenStream) {
		assert_eq!(normalized_tokens(value), normalized_expected(expected));
	}

	fn column(name: &str, type_definition: FieldType) -> ColumnDefinition {
		ColumnDefinition::new(name, type_definition)
	}

	#[test]
	fn drop_constraint_definition_tokens_preserve_typed_constraint() {
		let operation = Operation::DropConstraintDefinition {
			table: "jobs".to_string(),
			constraint: Constraint::EnumDomain {
				name: "jobs_status_check".to_string(),
				column: "status".to_string(),
				domain: crate::field_domain::FieldDomain::Enum {
					repr: crate::field_domain::ModelEnumRepr::String,
					values: vec![crate::field_domain::ModelEnumValue::String(
						"queued".to_string(),
					)],
				},
			},
		};

		assert_tokens(
			&operation,
			quote!(Operation::drop_constraint_definition(
				"jobs",
				Constraint::enum_domain(
					"jobs_status_check",
					"status",
					FieldDomain::enum_domain(
						ModelEnumRepr::String,
						vec![ModelEnumValue::string("queued")]
					)
				)
			)),
		);
	}

	#[test]
	fn column_definition_tokens_preserve_model_enum_domain() {
		let column = ColumnDefinition::new("job_status", FieldType::VarChar(32)).with_domain(
			crate::field_domain::FieldDomain::Enum {
				repr: crate::field_domain::ModelEnumRepr::String,
				values: vec![
					crate::field_domain::ModelEnumValue::String("queued".to_string()),
					crate::field_domain::ModelEnumValue::String("running".to_string()),
				],
			},
		);

		assert_tokens(
			&column,
			quote!(
				ColumnDefinition::new("job_status", FieldType::varchar(32u32)).with_domain(
					FieldDomain::enum_domain(
						ModelEnumRepr::String,
						vec![
							ModelEnumValue::string("queued"),
							ModelEnumValue::string("running")
						]
					)
				)
			),
		);
	}

	#[test]
	fn field_domain_tokens_preserve_i32_min() {
		let domain = crate::field_domain::FieldDomain::Enum {
			repr: crate::field_domain::ModelEnumRepr::I32,
			values: vec![crate::field_domain::ModelEnumValue::I32(i32::MIN)],
		};

		let tokens = domain.to_token_stream().to_string();

		assert!(
			tokens.contains("ModelEnumValue :: i32 (- 2147483648i32)"),
			"tokens must preserve i32::MIN: {tokens}"
		);
	}

	#[test]
	fn generated_schema_expr_tokens_emit_option_free_cast_lengths() {
		let expr = SchemaExpr::col("name").cast(QueryColumnType::String(Some(64)));
		let tokens = schema_expr_to_tokens(&expr).to_string();

		assert!(
			tokens.contains("ColumnType :: string_len (64u32)"),
			"tokens must emit option-free cast length constructor: {tokens}"
		);
		assert!(!tokens.contains("Some"), "{tokens}");
		assert_eq!(
			crate::migrations::ast_parser::parse_schema_expr_tokens(&tokens),
			Some(expr)
		);
	}

	#[test]
	fn generated_schema_expr_tokens_reparse_null_literals() {
		let expressions = [
			SchemaExpr::Value(Value::Bool(None)),
			SchemaExpr::Value(Value::Int(None)),
			SchemaExpr::Value(Value::Unsigned(None)),
			SchemaExpr::Value(Value::Double(None)),
			SchemaExpr::Value(Value::String(None)),
		];

		for expr in expressions {
			let tokens = schema_expr_to_tokens(&expr).to_string();
			assert!(!tokens.contains("Option"), "{tokens}");
			assert!(!tokens.contains("None"), "{tokens}");
			assert_eq!(
				crate::migrations::ast_parser::parse_schema_expr_tokens(&tokens),
				Some(expr),
				"tokens must reparse: {tokens}"
			);
		}
	}

	#[test]
	fn generated_schema_expr_tokens_reparse_suffixed_literals() {
		let expressions = [
			SchemaExpr::Value(Value::TinyInt(Some(1))),
			SchemaExpr::Value(Value::SmallInt(Some(1))),
			SchemaExpr::Value(Value::Unsigned(Some(1))),
			SchemaExpr::Value(Value::BigUnsigned(Some(1))),
			SchemaExpr::Value(Value::Float(Some(1.5))),
			SchemaExpr::Value(Value::Double(Some(1.5))),
		];

		for expr in expressions {
			let tokens = schema_expr_to_tokens(&expr).to_string();
			assert_eq!(
				crate::migrations::ast_parser::parse_schema_expr_tokens(&tokens),
				Some(expr),
				"tokens must preserve suffixed literal types: {tokens}"
			);
		}
	}

	#[rstest]
	#[case::i8(SchemaExpr::Value(Value::TinyInt(Some(i8::MIN))))]
	#[case::i16(SchemaExpr::Value(Value::SmallInt(Some(i16::MIN))))]
	#[case::i32(SchemaExpr::Value(Value::Int(Some(i32::MIN))))]
	#[case::i64(SchemaExpr::Value(Value::BigInt(Some(i64::MIN))))]
	fn generated_schema_expr_tokens_reparse_minimum_signed_literals(
		#[case] expression: SchemaExpr,
	) {
		let tokens = schema_expr_to_tokens(&expression).to_string();

		assert_eq!(
			crate::migrations::ast_parser::parse_schema_expr_tokens(&tokens),
			Some(expression),
			"tokens must preserve minimum signed literal: {tokens}"
		);
	}

	#[test]
	fn alter_model_options_tokens_are_order_independent() {
		let mut first_options = HashMap::new();
		first_options.insert("managed".to_string(), "true".to_string());
		first_options.insert("verbose_name".to_string(), "Job".to_string());
		let mut second_options = HashMap::new();
		second_options.insert("verbose_name".to_string(), "Job".to_string());
		second_options.insert("managed".to_string(), "true".to_string());

		let first = Operation::AlterModelOptions {
			table: "jobs".to_string(),
			options: first_options,
		};
		let second = Operation::AlterModelOptions {
			table: "jobs".to_string(),
			options: second_options,
		};

		assert_eq!(
			first.to_token_stream().to_string(),
			second.to_token_stream().to_string()
		);
	}

	#[test]
	fn partition_values_preserve_the_selected_data() {
		let cases = [
			(
				PartitionValues::LessThan("100".to_string()),
				quote!(PartitionValues::less_than("100")),
			),
			(
				PartitionValues::In(vec!["eu".to_string(), "us".to_string()]),
				quote!(PartitionValues::list_in(vec!["eu", "us"])),
			),
			(
				PartitionValues::ModuloCount(8),
				quote!(PartitionValues::modulo_count(8u32)),
			),
		];

		for (value, expected) in cases {
			assert_tokens(&value, expected);
		}
	}

	#[test]
	fn table_options_and_partition_specs_preserve_nested_values() {
		let option_cases = [
			(AlterTableOptions::new(), quote!(AlterTableOptions::new())),
			(
				AlterTableOptions::new()
					.with_algorithm(MySqlAlgorithm::Inplace)
					.with_lock(MySqlLock::Shared),
				quote!(
					AlterTableOptions::new()
						.with_algorithm(MySqlAlgorithm::Inplace)
						.with_lock(MySqlLock::Shared)
				),
			),
		];

		for (value, expected) in option_cases {
			assert_tokens(&value, expected);
		}

		let partition = PartitionOptions::new(
			PartitionType::Range,
			"id",
			vec![
				PartitionDef::new("before_100", PartitionValues::LessThan("100".to_string())),
				PartitionDef::new(
					"after_100",
					PartitionValues::LessThan("MAXVALUE".to_string()),
				),
			],
		);
		assert_tokens(
			&partition,
			quote!(PartitionOptions::new(
				PartitionType::Range,
				"id",
				vec![
					PartitionDef::new("before_100", PartitionValues::less_than("100")),
					PartitionDef::new("after_100", PartitionValues::less_than("MAXVALUE"))
				]
			)),
		);
		assert_tokens(
			&PartitionOptions::hash("id", 4),
			quote!(PartitionOptions::hash("id", 4u32)),
		);
		assert_tokens(
			&PartitionOptions::key("id", 4),
			quote!(PartitionOptions::key("id", 4u32)),
		);

		let interleave =
			InterleaveSpec::new("accounts", vec!["tenant_id".to_string(), "id".to_string()]);
		assert_tokens(
			&interleave,
			quote!(InterleaveSpec::new("accounts", vec!["tenant_id", "id"])),
		);
	}

	#[test]
	fn column_definitions_omit_default_flags_and_preserve_non_default_values() {
		let fully_populated = ColumnDefinition::new("id", FieldType::BigInteger)
			.with_not_null(true)
			.with_unique(true)
			.with_primary_key(true)
			.with_auto_increment(true)
			.with_default("42");
		assert_tokens(
			&fully_populated,
			quote!(
				ColumnDefinition::new("id", FieldType::BigInteger)
					.with_not_null(true)
					.with_unique(true)
					.with_primary_key(true)
					.with_auto_increment(true)
					.with_default("42")
			),
		);

		let minimal = column("name", FieldType::VarChar(255));
		assert_tokens(
			&minimal,
			quote!(ColumnDefinition::new("name", FieldType::varchar(255u32))),
		);
	}

	#[test]
	fn constraints_emit_format2_builders_including_exclude() {
		assert_tokens(
			&Constraint::Exclude {
				name: "no_overlap".to_string(),
				elements: vec![
					("room".to_string(), "=".to_string()),
					("period".to_string(), "&&".to_string()),
				],
				using: Some("gist".to_string()),
				where_clause: Some("cancelled = false".to_string()),
			},
			quote!(
				Constraint::exclude("no_overlap", vec![("room", "="), ("period", "&&")])
					.with_using("gist")
					.with_where_clause("cancelled = false")
			),
		);
	}

	#[test]
	fn create_table_emits_into_for_heterogeneous_constraints_only() {
		let homogeneous = Operation::CreateTable {
			name: "users".to_string(),
			columns: vec![],
			constraints: vec![
				Constraint::unique("u1", ["a"]).into(),
				Constraint::unique("u2", ["b"]).into(),
			],
			without_rowid: None,
			interleave_in_parent: None,
			partition: None,
		};
		assert_tokens(
			&homogeneous,
			quote!(Operation::create_table("users").with_constraints(vec![
				Constraint::unique("u1", vec!["a"]),
				Constraint::unique("u2", vec!["b"])
			])),
		);

		let heterogeneous = Operation::CreateTable {
			name: "users".to_string(),
			columns: vec![],
			constraints: vec![
				Constraint::unique("u1", ["a"]).into(),
				Constraint::check("c1", "a > 0").into(),
			],
			without_rowid: None,
			interleave_in_parent: None,
			partition: None,
		};
		assert_tokens(
			&heterogeneous,
			quote!(
				Operation::create_table("users").with_constraints(Vec::<Constraint>::from([
					Constraint::unique("u1", vec!["a"]).into(),
					Constraint::check("c1", "a > 0").into()
				]))
			),
		);
	}

	#[test]
	fn extension_and_schema_operations_emit_only_non_default_flags() {
		assert_tokens(
			&Operation::CreateExtension {
				name: "pg_trgm".to_string(),
				if_not_exists: true,
				schema: None,
			},
			quote!(Operation::create_extension("pg_trgm")),
		);
		assert_tokens(
			&Operation::CreateExtension {
				name: "pg_trgm".to_string(),
				if_not_exists: false,
				schema: Some("extensions".to_string()),
			},
			quote!(
				Operation::create_extension("pg_trgm")
					.with_if_not_exists(false)
					.with_schema("extensions")
			),
		);
		assert_tokens(
			&Operation::DropExtension {
				name: "pg_trgm".to_string(),
				if_exists: true,
				cascade: false,
			},
			quote!(Operation::drop_extension("pg_trgm")),
		);
		assert_tokens(
			&Operation::DropExtension {
				name: "pg_trgm".to_string(),
				if_exists: false,
				cascade: true,
			},
			quote!(
				Operation::drop_extension("pg_trgm")
					.with_if_exists(false)
					.with_cascade(true)
			),
		);
		assert_tokens(
			&Operation::DropSchema {
				name: "reporting".to_string(),
				cascade: false,
				if_exists: true,
			},
			quote!(Operation::drop_schema("reporting")),
		);
		assert_tokens(
			&Operation::DropSchema {
				name: "reporting".to_string(),
				cascade: true,
				if_exists: false,
			},
			quote!(
				Operation::drop_schema("reporting")
					.with_cascade(true)
					.with_if_exists(false)
			),
		);
	}

	#[test]
	fn bulk_load_omits_default_format_and_options() {
		assert_tokens(
			&Operation::BulkLoad {
				table: "events".to_string(),
				source: BulkLoadSource::Stdin,
				format: BulkLoadFormat::Text,
				options: BulkLoadOptions::default(),
			},
			quote!(Operation::bulk_load("events", BulkLoadSource::Stdin)),
		);

		assert_tokens(
			&Operation::BulkLoad {
				table: "events".to_string(),
				source: BulkLoadSource::File("/tmp/events.csv".to_string()),
				format: BulkLoadFormat::Csv,
				options: BulkLoadOptions::new().with_delimiter(',').with_header(true),
			},
			quote!(
				Operation::bulk_load("events", BulkLoadSource::file("/tmp/events.csv"))
					.with_format(BulkLoadFormat::Csv)
					.with_options(BulkLoadOptions::new().with_delimiter(',').with_header(true))
			),
		);
	}
}
