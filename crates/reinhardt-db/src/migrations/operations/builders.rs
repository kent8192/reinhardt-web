//! Builders for Tier-1 migration enums (`Operation`, `Constraint`, `IndexType`).
//!
//! Each fielded variant exposes a snake_case constructor on its enum returning
//! a dedicated `*Builder` struct with private fields, no public `new`, and no
//! `.build()`. Convert any builder into its parent enum via `From` / `.into()`.

use std::collections::HashMap;

use super::{
	AlterTableOptions, BulkLoadFormat, BulkLoadOptions, BulkLoadSource, ColumnDefinition,
	Constraint, DeferrableOption, IndexType, InterleaveSpec, Operation, PartitionOptions,
};
use crate::field_domain::FieldDomain;
use crate::migrations::{
	AlterPolicyBuilder, AlterSequenceBuilder, CreatePolicyBuilder, CreateSequenceBuilder,
	DropPolicyBuilder, DropSequenceBuilder, ForeignKeyAction, GrantDefaultPrivilegeBuilder,
	GrantPrivilegeBuilder, IdentityOperation, PrivilegeOperation, RenameSequenceBuilder,
	RenameSequenceDeclarationBuilder, RestartSequenceBuilder, RevokeDefaultPrivilegeBuilder,
	RevokePrivilegeBuilder, RowSecurityOperation, SequenceOperation, SequenceOwnershipBuilder,
	SetTableRowSecurityBuilder,
};

// ============================================================================
// IndexType builders
// ============================================================================

/// Builder for [`IndexType::Hnsw`].
#[cfg(feature = "pgvector")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HnswIndexTypeBuilder {
	m: Option<u16>,
	ef_construction: Option<u16>,
}

#[cfg(feature = "pgvector")]
impl HnswIndexTypeBuilder {
	/// Sets the maximum number of connections per layer (`m`).
	#[must_use]
	pub fn with_m(mut self, m: u16) -> Self {
		self.m = Some(m);
		self
	}

	/// Sets the candidate list size used during index construction (`ef_construction`).
	#[must_use]
	pub fn with_ef_construction(mut self, ef_construction: u16) -> Self {
		self.ef_construction = Some(ef_construction);
		self
	}
}

#[cfg(feature = "pgvector")]
impl From<HnswIndexTypeBuilder> for IndexType {
	fn from(builder: HnswIndexTypeBuilder) -> Self {
		Self::Hnsw {
			m: builder.m,
			ef_construction: builder.ef_construction,
		}
	}
}

/// Builder for [`IndexType::Ivfflat`].
#[cfg(feature = "pgvector")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct IvfflatIndexTypeBuilder {
	lists: Option<u32>,
}

#[cfg(feature = "pgvector")]
impl IvfflatIndexTypeBuilder {
	/// Sets the number of inverted lists (`lists`).
	#[must_use]
	pub fn with_lists(mut self, lists: u32) -> Self {
		self.lists = Some(lists);
		self
	}
}

#[cfg(feature = "pgvector")]
impl From<IvfflatIndexTypeBuilder> for IndexType {
	fn from(builder: IvfflatIndexTypeBuilder) -> Self {
		Self::Ivfflat {
			lists: builder.lists,
		}
	}
}

impl IndexType {
	/// Starts building an [`IndexType::Hnsw`] approximate vector index.
	#[cfg(feature = "pgvector")]
	#[must_use]
	pub fn hnsw() -> HnswIndexTypeBuilder {
		HnswIndexTypeBuilder {
			m: None,
			ef_construction: None,
		}
	}

	/// Starts building an [`IndexType::Ivfflat`] approximate vector index.
	#[cfg(feature = "pgvector")]
	#[must_use]
	pub fn ivfflat() -> IvfflatIndexTypeBuilder {
		IvfflatIndexTypeBuilder { lists: None }
	}
}

// ============================================================================
// Constraint builders
// ============================================================================

/// Builder for [`Constraint::PrimaryKey`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct PrimaryKeyConstraintBuilder {
	name: String,
	columns: Vec<String>,
}

impl From<PrimaryKeyConstraintBuilder> for Constraint {
	fn from(builder: PrimaryKeyConstraintBuilder) -> Self {
		Self::PrimaryKey {
			name: builder.name,
			columns: builder.columns,
		}
	}
}

/// Builder for [`Constraint::ForeignKey`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ForeignKeyConstraintBuilder {
	name: String,
	columns: Vec<String>,
	referenced_table: String,
	referenced_columns: Vec<String>,
	on_delete: ForeignKeyAction,
	on_update: ForeignKeyAction,
	deferrable: Option<DeferrableOption>,
}

impl ForeignKeyConstraintBuilder {
	/// Sets the PostgreSQL deferrable constraint mode.
	#[must_use]
	pub fn with_deferrable(mut self, deferrable: DeferrableOption) -> Self {
		self.deferrable = Some(deferrable);
		self
	}
}

impl From<ForeignKeyConstraintBuilder> for Constraint {
	fn from(builder: ForeignKeyConstraintBuilder) -> Self {
		Self::ForeignKey {
			name: builder.name,
			columns: builder.columns,
			referenced_table: builder.referenced_table,
			referenced_columns: builder.referenced_columns,
			on_delete: builder.on_delete,
			on_update: builder.on_update,
			deferrable: builder.deferrable,
		}
	}
}

/// Builder for [`Constraint::Unique`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct UniqueConstraintBuilder {
	name: String,
	columns: Vec<String>,
}

impl From<UniqueConstraintBuilder> for Constraint {
	fn from(builder: UniqueConstraintBuilder) -> Self {
		Self::Unique {
			name: builder.name,
			columns: builder.columns,
		}
	}
}

/// Builder for [`Constraint::Check`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct CheckConstraintBuilder {
	name: String,
	expression: String,
}

impl From<CheckConstraintBuilder> for Constraint {
	fn from(builder: CheckConstraintBuilder) -> Self {
		Self::Check {
			name: builder.name,
			expression: builder.expression,
		}
	}
}

/// Builder for [`Constraint::EnumDomain`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct EnumDomainConstraintBuilder {
	name: String,
	column: String,
	domain: FieldDomain,
}

impl From<EnumDomainConstraintBuilder> for Constraint {
	fn from(builder: EnumDomainConstraintBuilder) -> Self {
		Self::EnumDomain {
			name: builder.name,
			column: builder.column,
			domain: builder.domain,
		}
	}
}

/// Builder for [`Constraint::OneToOne`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct OneToOneConstraintBuilder {
	name: String,
	column: String,
	referenced_table: String,
	referenced_column: String,
	on_delete: ForeignKeyAction,
	on_update: ForeignKeyAction,
	deferrable: Option<DeferrableOption>,
}

impl OneToOneConstraintBuilder {
	/// Sets the PostgreSQL deferrable constraint mode.
	#[must_use]
	pub fn with_deferrable(mut self, deferrable: DeferrableOption) -> Self {
		self.deferrable = Some(deferrable);
		self
	}
}

impl From<OneToOneConstraintBuilder> for Constraint {
	fn from(builder: OneToOneConstraintBuilder) -> Self {
		Self::OneToOne {
			name: builder.name,
			column: builder.column,
			referenced_table: builder.referenced_table,
			referenced_column: builder.referenced_column,
			on_delete: builder.on_delete,
			on_update: builder.on_update,
			deferrable: builder.deferrable,
		}
	}
}

/// Builder for [`Constraint::ManyToMany`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ManyToManyConstraintBuilder {
	name: String,
	through_table: String,
	source_column: String,
	target_column: String,
	target_table: String,
}

impl From<ManyToManyConstraintBuilder> for Constraint {
	fn from(builder: ManyToManyConstraintBuilder) -> Self {
		Self::ManyToMany {
			name: builder.name,
			through_table: builder.through_table,
			source_column: builder.source_column,
			target_column: builder.target_column,
			target_table: builder.target_table,
		}
	}
}

/// Builder for [`Constraint::Exclude`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ExcludeConstraintBuilder {
	name: String,
	elements: Vec<(String, String)>,
	using: Option<String>,
	where_clause: Option<String>,
}

impl ExcludeConstraintBuilder {
	/// Sets the PostgreSQL index access method (`USING ...`).
	#[must_use]
	pub fn with_using(mut self, using: impl Into<String>) -> Self {
		self.using = Some(using.into());
		self
	}

	/// Sets the partial exclusion predicate (`WHERE ...`).
	#[must_use]
	pub fn with_where_clause(mut self, where_clause: impl Into<String>) -> Self {
		self.where_clause = Some(where_clause.into());
		self
	}
}

impl From<ExcludeConstraintBuilder> for Constraint {
	fn from(builder: ExcludeConstraintBuilder) -> Self {
		Self::Exclude {
			name: builder.name,
			elements: builder.elements,
			using: builder.using,
			where_clause: builder.where_clause,
		}
	}
}

impl Constraint {
	/// Starts building a [`Constraint::PrimaryKey`] constraint.
	#[must_use]
	pub fn primary_key<I, S>(name: impl Into<String>, columns: I) -> PrimaryKeyConstraintBuilder
	where
		I: IntoIterator<Item = S>,
		S: Into<String>,
	{
		PrimaryKeyConstraintBuilder {
			name: name.into(),
			columns: columns.into_iter().map(Into::into).collect(),
		}
	}

	/// Starts building a [`Constraint::ForeignKey`] constraint.
	#[must_use]
	pub fn foreign_key<IC, SC, IR, SR>(
		name: impl Into<String>,
		columns: IC,
		referenced_table: impl Into<String>,
		referenced_columns: IR,
		on_delete: ForeignKeyAction,
		on_update: ForeignKeyAction,
	) -> ForeignKeyConstraintBuilder
	where
		IC: IntoIterator<Item = SC>,
		SC: Into<String>,
		IR: IntoIterator<Item = SR>,
		SR: Into<String>,
	{
		ForeignKeyConstraintBuilder {
			name: name.into(),
			columns: columns.into_iter().map(Into::into).collect(),
			referenced_table: referenced_table.into(),
			referenced_columns: referenced_columns.into_iter().map(Into::into).collect(),
			on_delete,
			on_update,
			deferrable: None,
		}
	}

	/// Starts building a [`Constraint::Unique`] constraint.
	#[must_use]
	pub fn unique<I, S>(name: impl Into<String>, columns: I) -> UniqueConstraintBuilder
	where
		I: IntoIterator<Item = S>,
		S: Into<String>,
	{
		UniqueConstraintBuilder {
			name: name.into(),
			columns: columns.into_iter().map(Into::into).collect(),
		}
	}

	/// Starts building a [`Constraint::Check`] constraint.
	#[must_use]
	pub fn check(name: impl Into<String>, expression: impl Into<String>) -> CheckConstraintBuilder {
		CheckConstraintBuilder {
			name: name.into(),
			expression: expression.into(),
		}
	}

	/// Starts building a [`Constraint::EnumDomain`] constraint.
	#[must_use]
	pub fn enum_domain(
		name: impl Into<String>,
		column: impl Into<String>,
		domain: impl Into<FieldDomain>,
	) -> EnumDomainConstraintBuilder {
		EnumDomainConstraintBuilder {
			name: name.into(),
			column: column.into(),
			domain: domain.into(),
		}
	}

	/// Starts building a [`Constraint::OneToOne`] constraint.
	#[must_use]
	pub fn one_to_one(
		name: impl Into<String>,
		column: impl Into<String>,
		referenced_table: impl Into<String>,
		referenced_column: impl Into<String>,
		on_delete: ForeignKeyAction,
		on_update: ForeignKeyAction,
	) -> OneToOneConstraintBuilder {
		OneToOneConstraintBuilder {
			name: name.into(),
			column: column.into(),
			referenced_table: referenced_table.into(),
			referenced_column: referenced_column.into(),
			on_delete,
			on_update,
			deferrable: None,
		}
	}

	/// Starts building a [`Constraint::ManyToMany`] constraint.
	#[must_use]
	pub fn many_to_many(
		name: impl Into<String>,
		through_table: impl Into<String>,
		source_column: impl Into<String>,
		target_column: impl Into<String>,
		target_table: impl Into<String>,
	) -> ManyToManyConstraintBuilder {
		ManyToManyConstraintBuilder {
			name: name.into(),
			through_table: through_table.into(),
			source_column: source_column.into(),
			target_column: target_column.into(),
			target_table: target_table.into(),
		}
	}

	/// Starts building a [`Constraint::Exclude`] constraint.
	#[must_use]
	pub fn exclude<I, C, O>(name: impl Into<String>, elements: I) -> ExcludeConstraintBuilder
	where
		I: IntoIterator<Item = (C, O)>,
		C: Into<String>,
		O: Into<String>,
	{
		ExcludeConstraintBuilder {
			name: name.into(),
			elements: elements
				.into_iter()
				.map(|(column, operator)| (column.into(), operator.into()))
				.collect(),
			using: None,
			where_clause: None,
		}
	}
}

// ============================================================================
// Operation builders
// ============================================================================

/// Builder for [`Operation::CreateTable`].
#[derive(Debug, Clone, PartialEq)]
pub struct CreateTableBuilder {
	name: String,
	columns: Vec<ColumnDefinition>,
	constraints: Vec<Constraint>,
	without_rowid: Option<bool>,
	interleave_in_parent: Option<InterleaveSpec>,
	partition: Option<PartitionOptions>,
}

impl CreateTableBuilder {
	/// Sets the table columns.
	#[must_use]
	pub fn with_columns(mut self, columns: impl IntoIterator<Item = ColumnDefinition>) -> Self {
		self.columns = columns.into_iter().collect();
		self
	}

	/// Sets the table-level constraints.
	#[must_use]
	pub fn with_constraints<I, C>(mut self, constraints: I) -> Self
	where
		I: IntoIterator<Item = C>,
		C: Into<Constraint>,
	{
		self.constraints = constraints.into_iter().map(Into::into).collect();
		self
	}

	/// Sets the SQLite `WITHOUT ROWID` option.
	#[must_use]
	pub fn with_without_rowid(mut self, without_rowid: bool) -> Self {
		self.without_rowid = Some(without_rowid);
		self
	}

	/// Sets the CockroachDB `INTERLEAVE IN PARENT` specification.
	#[must_use]
	pub fn with_interleave_in_parent(mut self, interleave: InterleaveSpec) -> Self {
		self.interleave_in_parent = Some(interleave);
		self
	}

	/// Sets the MySQL table partitioning specification.
	#[must_use]
	pub fn with_partition(mut self, partition: PartitionOptions) -> Self {
		self.partition = Some(partition);
		self
	}
}

impl From<CreateTableBuilder> for Operation {
	fn from(builder: CreateTableBuilder) -> Self {
		Self::CreateTable {
			name: builder.name,
			columns: builder.columns,
			constraints: builder.constraints,
			without_rowid: builder.without_rowid,
			interleave_in_parent: builder.interleave_in_parent,
			partition: builder.partition,
		}
	}
}

/// Builder for [`Operation::DropTable`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DropTableBuilder {
	name: String,
}

impl From<DropTableBuilder> for Operation {
	fn from(builder: DropTableBuilder) -> Self {
		Self::DropTable { name: builder.name }
	}
}

/// Builder for [`Operation::AddColumn`].
#[derive(Debug, Clone, PartialEq)]
pub struct AddColumnBuilder {
	table: String,
	column: ColumnDefinition,
	mysql_options: Option<AlterTableOptions>,
}

impl AddColumnBuilder {
	/// Sets the MySQL `ALTER TABLE` algorithm and lock options.
	#[must_use]
	pub fn with_mysql_options(mut self, mysql_options: AlterTableOptions) -> Self {
		self.mysql_options = Some(mysql_options);
		self
	}
}

impl From<AddColumnBuilder> for Operation {
	fn from(builder: AddColumnBuilder) -> Self {
		Self::AddColumn {
			table: builder.table,
			column: builder.column,
			mysql_options: builder.mysql_options,
		}
	}
}

/// Builder for [`Operation::DropColumn`].
#[derive(Debug, Clone, PartialEq)]
pub struct DropColumnBuilder {
	table: String,
	column: String,
	old_definition: Option<ColumnDefinition>,
}

impl DropColumnBuilder {
	/// Records the original column definition for rollback SQL generation.
	#[must_use]
	pub fn with_old_definition(mut self, old_definition: ColumnDefinition) -> Self {
		self.old_definition = Some(old_definition);
		self
	}
}

impl From<DropColumnBuilder> for Operation {
	fn from(builder: DropColumnBuilder) -> Self {
		Self::DropColumn {
			table: builder.table,
			column: builder.column,
			old_definition: builder.old_definition,
		}
	}
}

/// Builder for [`Operation::AlterColumn`].
#[derive(Debug, Clone, PartialEq)]
pub struct AlterColumnBuilder {
	table: String,
	column: String,
	old_definition: Option<ColumnDefinition>,
	new_definition: ColumnDefinition,
	mysql_options: Option<AlterTableOptions>,
}

impl AlterColumnBuilder {
	/// Records the original column definition prior to alteration.
	#[must_use]
	pub fn with_old_definition(mut self, old_definition: ColumnDefinition) -> Self {
		self.old_definition = Some(old_definition);
		self
	}

	/// Sets the MySQL `ALTER TABLE` algorithm and lock options.
	#[must_use]
	pub fn with_mysql_options(mut self, mysql_options: AlterTableOptions) -> Self {
		self.mysql_options = Some(mysql_options);
		self
	}
}

impl From<AlterColumnBuilder> for Operation {
	fn from(builder: AlterColumnBuilder) -> Self {
		Self::AlterColumn {
			table: builder.table,
			column: builder.column,
			old_definition: builder.old_definition,
			new_definition: builder.new_definition,
			mysql_options: builder.mysql_options,
		}
	}
}

/// Builder for [`Operation::RenameTable`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameTableBuilder {
	old_name: String,
	new_name: String,
}

impl From<RenameTableBuilder> for Operation {
	fn from(builder: RenameTableBuilder) -> Self {
		Self::RenameTable {
			old_name: builder.old_name,
			new_name: builder.new_name,
		}
	}
}

/// Builder for [`Operation::RenameColumn`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameColumnBuilder {
	table: String,
	old_name: String,
	new_name: String,
}

impl From<RenameColumnBuilder> for Operation {
	fn from(builder: RenameColumnBuilder) -> Self {
		Self::RenameColumn {
			table: builder.table,
			old_name: builder.old_name,
			new_name: builder.new_name,
		}
	}
}

/// Builder for [`Operation::AddConstraint`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddConstraintBuilder {
	table: String,
	constraint_sql: String,
}

impl From<AddConstraintBuilder> for Operation {
	fn from(builder: AddConstraintBuilder) -> Self {
		Self::AddConstraint {
			table: builder.table,
			constraint_sql: builder.constraint_sql,
		}
	}
}

/// Builder for [`Operation::AddConstraintDefinition`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddConstraintDefinitionBuilder {
	table: String,
	constraint: Constraint,
}

impl From<AddConstraintDefinitionBuilder> for Operation {
	fn from(builder: AddConstraintDefinitionBuilder) -> Self {
		Self::AddConstraintDefinition {
			table: builder.table,
			constraint: builder.constraint,
		}
	}
}

/// Builder for [`Operation::AddConstraintRepair`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddConstraintRepairBuilder {
	table: String,
	constraint_sql: String,
}

impl From<AddConstraintRepairBuilder> for Operation {
	fn from(builder: AddConstraintRepairBuilder) -> Self {
		Self::AddConstraintRepair {
			table: builder.table,
			constraint_sql: builder.constraint_sql,
		}
	}
}

/// Builder for [`Operation::RestoreConstraintOnRollback`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreConstraintOnRollbackBuilder {
	table: String,
	constraint_sql: String,
}

impl From<RestoreConstraintOnRollbackBuilder> for Operation {
	fn from(builder: RestoreConstraintOnRollbackBuilder) -> Self {
		Self::RestoreConstraintOnRollback {
			table: builder.table,
			constraint_sql: builder.constraint_sql,
		}
	}
}

/// Builder for [`Operation::DropConstraint`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DropConstraintBuilder {
	table: String,
	constraint_name: String,
}

impl From<DropConstraintBuilder> for Operation {
	fn from(builder: DropConstraintBuilder) -> Self {
		Self::DropConstraint {
			table: builder.table,
			constraint_name: builder.constraint_name,
		}
	}
}

/// Builder for [`Operation::DropConstraintDefinition`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DropConstraintDefinitionBuilder {
	table: String,
	constraint: Constraint,
}

impl From<DropConstraintDefinitionBuilder> for Operation {
	fn from(builder: DropConstraintDefinitionBuilder) -> Self {
		Self::DropConstraintDefinition {
			table: builder.table,
			constraint: builder.constraint,
		}
	}
}

macro_rules! impl_index_option_setters {
	($builder:ident) => {
		impl $builder {
			/// Sets the indexed columns.
			#[must_use]
			pub fn with_columns<I, S>(mut self, columns: I) -> Self
			where
				I: IntoIterator<Item = S>,
				S: Into<String>,
			{
				self.columns = columns.into_iter().map(Into::into).collect();
				self
			}

			/// Sets whether the index enforces uniqueness.
			#[must_use]
			pub fn with_unique(mut self, unique: bool) -> Self {
				self.unique = unique;
				self
			}

			/// Sets the index method and options.
			#[must_use]
			pub fn with_index_type(mut self, index_type: impl Into<IndexType>) -> Self {
				self.index_type = Some(index_type.into());
				self
			}

			/// Sets the partial-index `WHERE` predicate.
			#[must_use]
			pub fn with_where_clause(mut self, where_clause: impl Into<String>) -> Self {
				self.where_clause = Some(where_clause.into());
				self
			}

			/// Sets whether the index is created or dropped concurrently.
			#[must_use]
			pub fn with_concurrently(mut self, concurrently: bool) -> Self {
				self.concurrently = concurrently;
				self
			}

			/// Sets expression-index SQL expressions.
			#[must_use]
			pub fn with_expressions<I, S>(mut self, expressions: I) -> Self
			where
				I: IntoIterator<Item = S>,
				S: Into<String>,
			{
				self.expressions = Some(expressions.into_iter().map(Into::into).collect());
				self
			}

			/// Sets the MySQL `ALTER TABLE` algorithm and lock options.
			#[must_use]
			pub fn with_mysql_options(mut self, mysql_options: AlterTableOptions) -> Self {
				self.mysql_options = Some(mysql_options);
				self
			}

			/// Sets the PostgreSQL operator class.
			#[must_use]
			pub fn with_operator_class(mut self, operator_class: impl Into<String>) -> Self {
				self.operator_class = Some(operator_class.into());
				self
			}
		}
	};
}

/// Builder for [`Operation::CreateIndex`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateIndexBuilder {
	table: String,
	columns: Vec<String>,
	unique: bool,
	index_type: Option<IndexType>,
	where_clause: Option<String>,
	concurrently: bool,
	expressions: Option<Vec<String>>,
	mysql_options: Option<AlterTableOptions>,
	operator_class: Option<String>,
}

impl_index_option_setters!(CreateIndexBuilder);

impl From<CreateIndexBuilder> for Operation {
	fn from(builder: CreateIndexBuilder) -> Self {
		Self::CreateIndex {
			table: builder.table,
			columns: builder.columns,
			unique: builder.unique,
			index_type: builder.index_type,
			where_clause: builder.where_clause,
			concurrently: builder.concurrently,
			expressions: builder.expressions,
			mysql_options: builder.mysql_options,
			operator_class: builder.operator_class,
		}
	}
}

/// Builder for [`Operation::CreateNamedIndex`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateNamedIndexBuilder {
	table: String,
	name: String,
	columns: Vec<String>,
	unique: bool,
	index_type: Option<IndexType>,
	where_clause: Option<String>,
	concurrently: bool,
	expressions: Option<Vec<String>>,
	mysql_options: Option<AlterTableOptions>,
	operator_class: Option<String>,
}

impl_index_option_setters!(CreateNamedIndexBuilder);

impl From<CreateNamedIndexBuilder> for Operation {
	fn from(builder: CreateNamedIndexBuilder) -> Self {
		Self::CreateNamedIndex {
			table: builder.table,
			name: builder.name,
			columns: builder.columns,
			unique: builder.unique,
			index_type: builder.index_type,
			where_clause: builder.where_clause,
			concurrently: builder.concurrently,
			expressions: builder.expressions,
			mysql_options: builder.mysql_options,
			operator_class: builder.operator_class,
		}
	}
}

/// Builder for [`Operation::CreateIndexRepair`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateIndexRepairBuilder {
	table: String,
	name: Option<String>,
	columns: Vec<String>,
	unique: bool,
	index_type: Option<IndexType>,
	where_clause: Option<String>,
	concurrently: bool,
	expressions: Option<Vec<String>>,
	mysql_options: Option<AlterTableOptions>,
	operator_class: Option<String>,
}

impl CreateIndexRepairBuilder {
	/// Sets the explicit physical index name.
	#[must_use]
	pub fn with_name(mut self, name: impl Into<String>) -> Self {
		self.name = Some(name.into());
		self
	}
}

impl_index_option_setters!(CreateIndexRepairBuilder);

impl From<CreateIndexRepairBuilder> for Operation {
	fn from(builder: CreateIndexRepairBuilder) -> Self {
		Self::CreateIndexRepair {
			table: builder.table,
			name: builder.name,
			columns: builder.columns,
			unique: builder.unique,
			index_type: builder.index_type,
			where_clause: builder.where_clause,
			concurrently: builder.concurrently,
			expressions: builder.expressions,
			mysql_options: builder.mysql_options,
			operator_class: builder.operator_class,
		}
	}
}

/// Builder for [`Operation::RestoreIndexOnRollback`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreIndexOnRollbackBuilder {
	table: String,
	name: Option<String>,
	columns: Vec<String>,
	unique: bool,
	index_type: Option<IndexType>,
	where_clause: Option<String>,
	concurrently: bool,
	expressions: Option<Vec<String>>,
	mysql_options: Option<AlterTableOptions>,
	operator_class: Option<String>,
}

impl RestoreIndexOnRollbackBuilder {
	/// Sets the explicit physical index name.
	#[must_use]
	pub fn with_name(mut self, name: impl Into<String>) -> Self {
		self.name = Some(name.into());
		self
	}
}

impl_index_option_setters!(RestoreIndexOnRollbackBuilder);

impl From<RestoreIndexOnRollbackBuilder> for Operation {
	fn from(builder: RestoreIndexOnRollbackBuilder) -> Self {
		Self::RestoreIndexOnRollback {
			table: builder.table,
			name: builder.name,
			columns: builder.columns,
			unique: builder.unique,
			index_type: builder.index_type,
			where_clause: builder.where_clause,
			concurrently: builder.concurrently,
			expressions: builder.expressions,
			mysql_options: builder.mysql_options,
			operator_class: builder.operator_class,
		}
	}
}

/// Builder for [`Operation::DropIndex`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DropIndexBuilder {
	table: String,
	columns: Vec<String>,
}

impl From<DropIndexBuilder> for Operation {
	fn from(builder: DropIndexBuilder) -> Self {
		Self::DropIndex {
			table: builder.table,
			columns: builder.columns,
		}
	}
}

/// Builder for [`Operation::DropNamedIndex`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DropNamedIndexBuilder {
	table: String,
	name: String,
	columns: Vec<String>,
	unique: bool,
	index_type: Option<IndexType>,
	where_clause: Option<String>,
	concurrently: bool,
	expressions: Option<Vec<String>>,
	mysql_options: Option<AlterTableOptions>,
	operator_class: Option<String>,
}

impl_index_option_setters!(DropNamedIndexBuilder);

impl From<DropNamedIndexBuilder> for Operation {
	fn from(builder: DropNamedIndexBuilder) -> Self {
		Self::DropNamedIndex {
			table: builder.table,
			name: builder.name,
			columns: builder.columns,
			unique: builder.unique,
			index_type: builder.index_type,
			where_clause: builder.where_clause,
			concurrently: builder.concurrently,
			expressions: builder.expressions,
			mysql_options: builder.mysql_options,
			operator_class: builder.operator_class,
		}
	}
}

/// Builder for [`Operation::RunSQL`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunSQLBuilder {
	sql: String,
	reverse_sql: Option<String>,
}

impl RunSQLBuilder {
	/// Sets the reverse SQL statement executed during rollback.
	#[must_use]
	pub fn with_reverse_sql(mut self, reverse_sql: impl Into<String>) -> Self {
		self.reverse_sql = Some(reverse_sql.into());
		self
	}
}

impl From<RunSQLBuilder> for Operation {
	fn from(builder: RunSQLBuilder) -> Self {
		Self::RunSQL {
			sql: builder.sql,
			reverse_sql: builder.reverse_sql,
		}
	}
}

/// Builder for [`Operation::AlterTableComment`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlterTableCommentBuilder {
	table: String,
	comment: Option<String>,
}

impl AlterTableCommentBuilder {
	/// Sets the table comment text.
	#[must_use]
	pub fn with_comment(mut self, comment: impl Into<String>) -> Self {
		self.comment = Some(comment.into());
		self
	}
}

impl From<AlterTableCommentBuilder> for Operation {
	fn from(builder: AlterTableCommentBuilder) -> Self {
		Self::AlterTableComment {
			table: builder.table,
			comment: builder.comment,
		}
	}
}

/// Builder for [`Operation::AlterUniqueTogether`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlterUniqueTogetherBuilder {
	table: String,
	unique_together: Vec<Vec<String>>,
}

impl AlterUniqueTogetherBuilder {
	/// Sets the unique-together column groups.
	#[must_use]
	pub fn with_unique_together<I, J, S>(mut self, sets: I) -> Self
	where
		I: IntoIterator<Item = J>,
		J: IntoIterator<Item = S>,
		S: Into<String>,
	{
		self.unique_together = sets
			.into_iter()
			.map(|set| set.into_iter().map(Into::into).collect())
			.collect();
		self
	}
}

impl From<AlterUniqueTogetherBuilder> for Operation {
	fn from(builder: AlterUniqueTogetherBuilder) -> Self {
		Self::AlterUniqueTogether {
			table: builder.table,
			unique_together: builder.unique_together,
		}
	}
}

/// Builder for [`Operation::AlterModelOptions`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlterModelOptionsBuilder {
	table: String,
	options: HashMap<String, String>,
}

impl AlterModelOptionsBuilder {
	/// Sets the model options map.
	#[must_use]
	pub fn with_options<I, K, V>(mut self, options: I) -> Self
	where
		I: IntoIterator<Item = (K, V)>,
		K: Into<String>,
		V: Into<String>,
	{
		self.options = options
			.into_iter()
			.map(|(key, value)| (key.into(), value.into()))
			.collect();
		self
	}
}

impl From<AlterModelOptionsBuilder> for Operation {
	fn from(builder: AlterModelOptionsBuilder) -> Self {
		Self::AlterModelOptions {
			table: builder.table,
			options: builder.options,
		}
	}
}

/// Builder for [`Operation::CreateInheritedTable`].
#[derive(Debug, Clone, PartialEq)]
pub struct CreateInheritedTableBuilder {
	name: String,
	columns: Vec<ColumnDefinition>,
	base_table: String,
	join_column: String,
}

impl CreateInheritedTableBuilder {
	/// Sets the child-table columns.
	#[must_use]
	pub fn with_columns(mut self, columns: impl IntoIterator<Item = ColumnDefinition>) -> Self {
		self.columns = columns.into_iter().collect();
		self
	}
}

impl From<CreateInheritedTableBuilder> for Operation {
	fn from(builder: CreateInheritedTableBuilder) -> Self {
		Self::CreateInheritedTable {
			name: builder.name,
			columns: builder.columns,
			base_table: builder.base_table,
			join_column: builder.join_column,
		}
	}
}

/// Builder for [`Operation::AddDiscriminatorColumn`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddDiscriminatorColumnBuilder {
	table: String,
	column_name: String,
	default_value: String,
}

impl From<AddDiscriminatorColumnBuilder> for Operation {
	fn from(builder: AddDiscriminatorColumnBuilder) -> Self {
		Self::AddDiscriminatorColumn {
			table: builder.table,
			column_name: builder.column_name,
			default_value: builder.default_value,
		}
	}
}

/// Builder for [`Operation::MoveModel`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveModelBuilder {
	model_name: String,
	from_app: String,
	to_app: String,
	rename_table: bool,
	old_table_name: Option<String>,
	new_table_name: Option<String>,
}

impl MoveModelBuilder {
	/// Sets whether the move also renames the underlying database table.
	#[must_use]
	pub fn with_rename_table(mut self, rename_table: bool) -> Self {
		self.rename_table = rename_table;
		self
	}

	/// Sets the source table name for state replay or table renaming.
	#[must_use]
	pub fn with_old_table_name(mut self, old_table_name: impl Into<String>) -> Self {
		self.old_table_name = Some(old_table_name.into());
		self
	}

	/// Sets the destination table name when renaming the table.
	#[must_use]
	pub fn with_new_table_name(mut self, new_table_name: impl Into<String>) -> Self {
		self.new_table_name = Some(new_table_name.into());
		self
	}
}

impl From<MoveModelBuilder> for Operation {
	fn from(builder: MoveModelBuilder) -> Self {
		Self::MoveModel {
			model_name: builder.model_name,
			from_app: builder.from_app,
			to_app: builder.to_app,
			rename_table: builder.rename_table,
			old_table_name: builder.old_table_name,
			new_table_name: builder.new_table_name,
		}
	}
}

/// Builder for [`Operation::CreateSchema`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateSchemaBuilder {
	name: String,
	if_not_exists: bool,
}

impl CreateSchemaBuilder {
	/// Sets whether to include `IF NOT EXISTS`.
	#[must_use]
	pub fn with_if_not_exists(mut self, if_not_exists: bool) -> Self {
		self.if_not_exists = if_not_exists;
		self
	}
}

impl From<CreateSchemaBuilder> for Operation {
	fn from(builder: CreateSchemaBuilder) -> Self {
		Self::CreateSchema {
			name: builder.name,
			if_not_exists: builder.if_not_exists,
		}
	}
}

/// Builder for [`Operation::DropSchema`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DropSchemaBuilder {
	name: String,
	cascade: bool,
	if_exists: bool,
}

impl DropSchemaBuilder {
	/// Sets whether to drop contained objects with `CASCADE`.
	#[must_use]
	pub fn with_cascade(mut self, cascade: bool) -> Self {
		self.cascade = cascade;
		self
	}

	/// Sets whether to include `IF EXISTS`.
	#[must_use]
	pub fn with_if_exists(mut self, if_exists: bool) -> Self {
		self.if_exists = if_exists;
		self
	}
}

impl From<DropSchemaBuilder> for Operation {
	fn from(builder: DropSchemaBuilder) -> Self {
		Self::DropSchema {
			name: builder.name,
			cascade: builder.cascade,
			if_exists: builder.if_exists,
		}
	}
}

/// Builder for [`Operation::CreateExtension`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateExtensionBuilder {
	name: String,
	if_not_exists: bool,
	schema: Option<String>,
}

impl CreateExtensionBuilder {
	/// Sets whether to tolerate an existing extension (`IF NOT EXISTS`).
	#[must_use]
	pub fn with_if_not_exists(mut self, if_not_exists: bool) -> Self {
		self.if_not_exists = if_not_exists;
		self
	}

	/// Sets the target PostgreSQL schema for installing the extension.
	#[must_use]
	pub fn with_schema(mut self, schema: impl Into<String>) -> Self {
		self.schema = Some(schema.into());
		self
	}
}

impl From<CreateExtensionBuilder> for Operation {
	fn from(builder: CreateExtensionBuilder) -> Self {
		Self::CreateExtension {
			name: builder.name,
			if_not_exists: builder.if_not_exists,
			schema: builder.schema,
		}
	}
}

/// Builder for [`Operation::DropExtension`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DropExtensionBuilder {
	name: String,
	if_exists: bool,
	cascade: bool,
}

impl DropExtensionBuilder {
	/// Sets whether to include `IF EXISTS`.
	#[must_use]
	pub fn with_if_exists(mut self, if_exists: bool) -> Self {
		self.if_exists = if_exists;
		self
	}

	/// Sets whether to remove dependent objects with `CASCADE`.
	#[must_use]
	pub fn with_cascade(mut self, cascade: bool) -> Self {
		self.cascade = cascade;
		self
	}
}

impl From<DropExtensionBuilder> for Operation {
	fn from(builder: DropExtensionBuilder) -> Self {
		Self::DropExtension {
			name: builder.name,
			if_exists: builder.if_exists,
			cascade: builder.cascade,
		}
	}
}

/// Builder for [`Operation::BulkLoad`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BulkLoadBuilder {
	table: String,
	source: BulkLoadSource,
	format: BulkLoadFormat,
	options: BulkLoadOptions,
}

impl BulkLoadBuilder {
	/// Sets the bulk-load data format.
	#[must_use]
	pub fn with_format(mut self, format: BulkLoadFormat) -> Self {
		self.format = format;
		self
	}

	/// Sets the bulk-load parsing options.
	#[must_use]
	pub fn with_options(mut self, options: BulkLoadOptions) -> Self {
		self.options = options;
		self
	}
}

impl From<BulkLoadBuilder> for Operation {
	fn from(builder: BulkLoadBuilder) -> Self {
		Self::BulkLoad {
			table: builder.table,
			source: builder.source,
			format: builder.format,
			options: builder.options,
		}
	}
}

/// Builder for [`Operation::SetAutoIncrementValue`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetAutoIncrementValueBuilder {
	table: String,
	column: String,
	value: i64,
}

impl From<SetAutoIncrementValueBuilder> for Operation {
	fn from(builder: SetAutoIncrementValueBuilder) -> Self {
		Self::SetAutoIncrementValue {
			table: builder.table,
			column: builder.column,
			value: builder.value,
		}
	}
}

/// Builder for [`Operation::CreateCompositePrimaryKey`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateCompositePrimaryKeyBuilder {
	table: String,
	columns: Vec<String>,
	constraint_name: Option<String>,
}

impl CreateCompositePrimaryKeyBuilder {
	/// Sets an explicit constraint name instead of `{table}_pkey`.
	#[must_use]
	pub fn with_constraint_name(mut self, constraint_name: impl Into<String>) -> Self {
		self.constraint_name = Some(constraint_name.into());
		self
	}
}

impl From<CreateCompositePrimaryKeyBuilder> for Operation {
	fn from(builder: CreateCompositePrimaryKeyBuilder) -> Self {
		Self::CreateCompositePrimaryKey {
			table: builder.table,
			columns: builder.columns,
			constraint_name: builder.constraint_name,
		}
	}
}

/// Builder for [`Operation::RowSecurity`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowSecurityBuilder {
	operation: RowSecurityOperation,
}

impl From<RowSecurityBuilder> for Operation {
	fn from(builder: RowSecurityBuilder) -> Self {
		Self::RowSecurity {
			operation: builder.operation,
		}
	}
}

impl From<RowSecurityOperation> for Operation {
	fn from(operation: RowSecurityOperation) -> Self {
		Self::RowSecurity { operation }
	}
}

impl From<CreatePolicyBuilder> for Operation {
	fn from(builder: CreatePolicyBuilder) -> Self {
		Self::RowSecurity {
			operation: builder.into(),
		}
	}
}

impl From<AlterPolicyBuilder> for Operation {
	fn from(builder: AlterPolicyBuilder) -> Self {
		Self::RowSecurity {
			operation: builder.into(),
		}
	}
}

impl From<DropPolicyBuilder> for Operation {
	fn from(builder: DropPolicyBuilder) -> Self {
		Self::RowSecurity {
			operation: builder.into(),
		}
	}
}

impl From<SetTableRowSecurityBuilder> for Operation {
	fn from(builder: SetTableRowSecurityBuilder) -> Self {
		Self::RowSecurity {
			operation: builder.into(),
		}
	}
}

/// Builder for [`Operation::Sequence`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SequenceBuilder {
	operation: SequenceOperation,
}

impl From<SequenceBuilder> for Operation {
	fn from(builder: SequenceBuilder) -> Self {
		Self::Sequence {
			operation: builder.operation,
		}
	}
}

impl From<SequenceOperation> for Operation {
	fn from(operation: SequenceOperation) -> Self {
		Self::Sequence { operation }
	}
}

impl From<CreateSequenceBuilder> for Operation {
	fn from(builder: CreateSequenceBuilder) -> Self {
		Self::Sequence {
			operation: builder.into(),
		}
	}
}

impl From<AlterSequenceBuilder> for Operation {
	fn from(builder: AlterSequenceBuilder) -> Self {
		Self::Sequence {
			operation: builder.into(),
		}
	}
}

impl From<DropSequenceBuilder> for Operation {
	fn from(builder: DropSequenceBuilder) -> Self {
		Self::Sequence {
			operation: builder.into(),
		}
	}
}

impl From<RenameSequenceBuilder> for Operation {
	fn from(builder: RenameSequenceBuilder) -> Self {
		Self::Sequence {
			operation: builder.into(),
		}
	}
}

impl From<SequenceOwnershipBuilder> for Operation {
	fn from(builder: SequenceOwnershipBuilder) -> Self {
		Self::Sequence {
			operation: builder.into(),
		}
	}
}

impl From<RenameSequenceDeclarationBuilder> for Operation {
	fn from(builder: RenameSequenceDeclarationBuilder) -> Self {
		Self::Sequence {
			operation: builder.into(),
		}
	}
}

impl From<RestartSequenceBuilder> for Operation {
	fn from(builder: RestartSequenceBuilder) -> Self {
		Self::Sequence {
			operation: builder.into(),
		}
	}
}

/// Builder for [`Operation::Identity`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentityBuilder {
	operation: IdentityOperation,
}

impl From<IdentityBuilder> for Operation {
	fn from(builder: IdentityBuilder) -> Self {
		Self::Identity {
			operation: builder.operation,
		}
	}
}

impl From<IdentityOperation> for Operation {
	fn from(operation: IdentityOperation) -> Self {
		Self::Identity { operation }
	}
}

/// Builder for [`Operation::Privilege`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrivilegeBuilder {
	operation: PrivilegeOperation,
}

impl From<PrivilegeBuilder> for Operation {
	fn from(builder: PrivilegeBuilder) -> Self {
		Self::Privilege {
			operation: builder.operation,
		}
	}
}

impl From<PrivilegeOperation> for Operation {
	fn from(operation: PrivilegeOperation) -> Self {
		Self::Privilege { operation }
	}
}

impl From<GrantPrivilegeBuilder> for Operation {
	fn from(builder: GrantPrivilegeBuilder) -> Self {
		Self::Privilege {
			operation: builder.into(),
		}
	}
}

impl From<RevokePrivilegeBuilder> for Operation {
	fn from(builder: RevokePrivilegeBuilder) -> Self {
		Self::Privilege {
			operation: builder.into(),
		}
	}
}

impl From<GrantDefaultPrivilegeBuilder> for Operation {
	fn from(builder: GrantDefaultPrivilegeBuilder) -> Self {
		Self::Privilege {
			operation: builder.into(),
		}
	}
}

impl From<RevokeDefaultPrivilegeBuilder> for Operation {
	fn from(builder: RevokeDefaultPrivilegeBuilder) -> Self {
		Self::Privilege {
			operation: builder.into(),
		}
	}
}

impl Operation {
	/// Starts building an [`Operation::CreateTable`] operation.
	#[must_use]
	pub fn create_table(name: impl Into<String>) -> CreateTableBuilder {
		CreateTableBuilder {
			name: name.into(),
			columns: Vec::new(),
			constraints: Vec::new(),
			without_rowid: None,
			interleave_in_parent: None,
			partition: None,
		}
	}

	/// Starts building an [`Operation::DropTable`] operation.
	#[must_use]
	pub fn drop_table(name: impl Into<String>) -> DropTableBuilder {
		DropTableBuilder { name: name.into() }
	}

	/// Starts building an [`Operation::AddColumn`] operation.
	#[must_use]
	pub fn add_column(table: impl Into<String>, column: ColumnDefinition) -> AddColumnBuilder {
		AddColumnBuilder {
			table: table.into(),
			column,
			mysql_options: None,
		}
	}

	/// Starts building an [`Operation::DropColumn`] operation.
	#[must_use]
	pub fn drop_column(table: impl Into<String>, column: impl Into<String>) -> DropColumnBuilder {
		DropColumnBuilder {
			table: table.into(),
			column: column.into(),
			old_definition: None,
		}
	}

	/// Starts building an [`Operation::AlterColumn`] operation.
	#[must_use]
	pub fn alter_column(
		table: impl Into<String>,
		column: impl Into<String>,
		new_definition: ColumnDefinition,
	) -> AlterColumnBuilder {
		AlterColumnBuilder {
			table: table.into(),
			column: column.into(),
			old_definition: None,
			new_definition,
			mysql_options: None,
		}
	}

	/// Starts building an [`Operation::RenameTable`] operation.
	#[must_use]
	pub fn rename_table(
		old_name: impl Into<String>,
		new_name: impl Into<String>,
	) -> RenameTableBuilder {
		RenameTableBuilder {
			old_name: old_name.into(),
			new_name: new_name.into(),
		}
	}

	/// Starts building an [`Operation::RenameColumn`] operation.
	#[must_use]
	pub fn rename_column(
		table: impl Into<String>,
		old_name: impl Into<String>,
		new_name: impl Into<String>,
	) -> RenameColumnBuilder {
		RenameColumnBuilder {
			table: table.into(),
			old_name: old_name.into(),
			new_name: new_name.into(),
		}
	}

	/// Starts building an [`Operation::AddConstraint`] operation.
	#[must_use]
	pub fn add_constraint(
		table: impl Into<String>,
		constraint_sql: impl Into<String>,
	) -> AddConstraintBuilder {
		AddConstraintBuilder {
			table: table.into(),
			constraint_sql: constraint_sql.into(),
		}
	}

	/// Starts building an [`Operation::AddConstraintDefinition`] operation.
	#[must_use]
	pub fn add_constraint_definition(
		table: impl Into<String>,
		constraint: impl Into<Constraint>,
	) -> AddConstraintDefinitionBuilder {
		AddConstraintDefinitionBuilder {
			table: table.into(),
			constraint: constraint.into(),
		}
	}

	/// Starts building an [`Operation::AddConstraintRepair`] operation.
	#[must_use]
	pub fn add_constraint_repair(
		table: impl Into<String>,
		constraint_sql: impl Into<String>,
	) -> AddConstraintRepairBuilder {
		AddConstraintRepairBuilder {
			table: table.into(),
			constraint_sql: constraint_sql.into(),
		}
	}

	/// Starts building an [`Operation::RestoreConstraintOnRollback`] operation.
	#[must_use]
	pub fn restore_constraint_on_rollback(
		table: impl Into<String>,
		constraint_sql: impl Into<String>,
	) -> RestoreConstraintOnRollbackBuilder {
		RestoreConstraintOnRollbackBuilder {
			table: table.into(),
			constraint_sql: constraint_sql.into(),
		}
	}

	/// Starts building an [`Operation::DropConstraint`] operation.
	#[must_use]
	pub fn drop_constraint(
		table: impl Into<String>,
		constraint_name: impl Into<String>,
	) -> DropConstraintBuilder {
		DropConstraintBuilder {
			table: table.into(),
			constraint_name: constraint_name.into(),
		}
	}

	/// Starts building an [`Operation::DropConstraintDefinition`] operation.
	#[must_use]
	pub fn drop_constraint_definition(
		table: impl Into<String>,
		constraint: impl Into<Constraint>,
	) -> DropConstraintDefinitionBuilder {
		DropConstraintDefinitionBuilder {
			table: table.into(),
			constraint: constraint.into(),
		}
	}

	/// Starts building an [`Operation::CreateIndex`] operation.
	#[must_use]
	pub fn create_index(table: impl Into<String>) -> CreateIndexBuilder {
		CreateIndexBuilder {
			table: table.into(),
			columns: Vec::new(),
			unique: false,
			index_type: None,
			where_clause: None,
			concurrently: false,
			expressions: None,
			mysql_options: None,
			operator_class: None,
		}
	}

	/// Starts building an [`Operation::CreateNamedIndex`] operation.
	#[must_use]
	pub fn create_named_index(
		table: impl Into<String>,
		name: impl Into<String>,
	) -> CreateNamedIndexBuilder {
		CreateNamedIndexBuilder {
			table: table.into(),
			name: name.into(),
			columns: Vec::new(),
			unique: false,
			index_type: None,
			where_clause: None,
			concurrently: false,
			expressions: None,
			mysql_options: None,
			operator_class: None,
		}
	}

	/// Starts building an [`Operation::CreateIndexRepair`] operation.
	#[must_use]
	pub fn create_index_repair(table: impl Into<String>) -> CreateIndexRepairBuilder {
		CreateIndexRepairBuilder {
			table: table.into(),
			name: None,
			columns: Vec::new(),
			unique: false,
			index_type: None,
			where_clause: None,
			concurrently: false,
			expressions: None,
			mysql_options: None,
			operator_class: None,
		}
	}

	/// Starts building an [`Operation::RestoreIndexOnRollback`] operation.
	#[must_use]
	pub fn restore_index_on_rollback(table: impl Into<String>) -> RestoreIndexOnRollbackBuilder {
		RestoreIndexOnRollbackBuilder {
			table: table.into(),
			name: None,
			columns: Vec::new(),
			unique: false,
			index_type: None,
			where_clause: None,
			concurrently: false,
			expressions: None,
			mysql_options: None,
			operator_class: None,
		}
	}

	/// Starts building an [`Operation::DropIndex`] operation.
	#[must_use]
	pub fn drop_index<I, S>(table: impl Into<String>, columns: I) -> DropIndexBuilder
	where
		I: IntoIterator<Item = S>,
		S: Into<String>,
	{
		DropIndexBuilder {
			table: table.into(),
			columns: columns.into_iter().map(Into::into).collect(),
		}
	}

	/// Starts building an [`Operation::DropNamedIndex`] operation.
	#[must_use]
	pub fn drop_named_index(
		table: impl Into<String>,
		name: impl Into<String>,
	) -> DropNamedIndexBuilder {
		DropNamedIndexBuilder {
			table: table.into(),
			name: name.into(),
			columns: Vec::new(),
			unique: false,
			index_type: None,
			where_clause: None,
			concurrently: false,
			expressions: None,
			mysql_options: None,
			operator_class: None,
		}
	}

	/// Starts building an [`Operation::RunSQL`] operation.
	#[must_use]
	pub fn run_sql(sql: impl Into<String>) -> RunSQLBuilder {
		RunSQLBuilder {
			sql: sql.into(),
			reverse_sql: None,
		}
	}

	/// Starts building an [`Operation::AlterTableComment`] operation.
	#[must_use]
	pub fn alter_table_comment(table: impl Into<String>) -> AlterTableCommentBuilder {
		AlterTableCommentBuilder {
			table: table.into(),
			comment: None,
		}
	}

	/// Starts building an [`Operation::AlterUniqueTogether`] operation.
	#[must_use]
	pub fn alter_unique_together(table: impl Into<String>) -> AlterUniqueTogetherBuilder {
		AlterUniqueTogetherBuilder {
			table: table.into(),
			unique_together: Vec::new(),
		}
	}

	/// Starts building an [`Operation::AlterModelOptions`] operation.
	#[must_use]
	pub fn alter_model_options(table: impl Into<String>) -> AlterModelOptionsBuilder {
		AlterModelOptionsBuilder {
			table: table.into(),
			options: HashMap::new(),
		}
	}

	/// Starts building an [`Operation::CreateInheritedTable`] operation.
	#[must_use]
	pub fn create_inherited_table(
		name: impl Into<String>,
		base_table: impl Into<String>,
		join_column: impl Into<String>,
	) -> CreateInheritedTableBuilder {
		CreateInheritedTableBuilder {
			name: name.into(),
			columns: Vec::new(),
			base_table: base_table.into(),
			join_column: join_column.into(),
		}
	}

	/// Starts building an [`Operation::AddDiscriminatorColumn`] operation.
	#[must_use]
	pub fn add_discriminator_column(
		table: impl Into<String>,
		column_name: impl Into<String>,
		default_value: impl Into<String>,
	) -> AddDiscriminatorColumnBuilder {
		AddDiscriminatorColumnBuilder {
			table: table.into(),
			column_name: column_name.into(),
			default_value: default_value.into(),
		}
	}

	/// Starts building an [`Operation::MoveModel`] operation.
	#[must_use]
	pub fn move_model(
		model_name: impl Into<String>,
		from_app: impl Into<String>,
		to_app: impl Into<String>,
	) -> MoveModelBuilder {
		MoveModelBuilder {
			model_name: model_name.into(),
			from_app: from_app.into(),
			to_app: to_app.into(),
			rename_table: false,
			old_table_name: None,
			new_table_name: None,
		}
	}

	/// Starts building an [`Operation::CreateSchema`] operation.
	#[must_use]
	pub fn create_schema(name: impl Into<String>) -> CreateSchemaBuilder {
		CreateSchemaBuilder {
			name: name.into(),
			if_not_exists: false,
		}
	}

	/// Starts building an [`Operation::DropSchema`] operation.
	#[must_use]
	pub fn drop_schema(name: impl Into<String>) -> DropSchemaBuilder {
		DropSchemaBuilder {
			name: name.into(),
			cascade: false,
			if_exists: true,
		}
	}

	/// Starts building an [`Operation::CreateExtension`] operation.
	#[must_use]
	pub fn create_extension(name: impl Into<String>) -> CreateExtensionBuilder {
		CreateExtensionBuilder {
			name: name.into(),
			if_not_exists: true,
			schema: None,
		}
	}

	/// Starts building an [`Operation::DropExtension`] operation.
	#[must_use]
	pub fn drop_extension(name: impl Into<String>) -> DropExtensionBuilder {
		DropExtensionBuilder {
			name: name.into(),
			if_exists: true,
			cascade: false,
		}
	}

	/// Starts building an [`Operation::BulkLoad`] operation.
	#[must_use]
	pub fn bulk_load(table: impl Into<String>, source: BulkLoadSource) -> BulkLoadBuilder {
		BulkLoadBuilder {
			table: table.into(),
			source,
			format: BulkLoadFormat::Text,
			options: BulkLoadOptions::default(),
		}
	}

	/// Starts building an [`Operation::SetAutoIncrementValue`] operation.
	#[must_use]
	pub fn set_auto_increment_value(
		table: impl Into<String>,
		column: impl Into<String>,
		value: i64,
	) -> SetAutoIncrementValueBuilder {
		SetAutoIncrementValueBuilder {
			table: table.into(),
			column: column.into(),
			value,
		}
	}

	/// Starts building an [`Operation::CreateCompositePrimaryKey`] operation.
	#[must_use]
	pub fn create_composite_primary_key<I, S>(
		table: impl Into<String>,
		columns: I,
	) -> CreateCompositePrimaryKeyBuilder
	where
		I: IntoIterator<Item = S>,
		S: Into<String>,
	{
		CreateCompositePrimaryKeyBuilder {
			table: table.into(),
			columns: columns.into_iter().map(Into::into).collect(),
			constraint_name: None,
		}
	}

	/// Starts building an [`Operation::RowSecurity`] operation.
	#[must_use]
	pub fn row_security(operation: impl Into<RowSecurityOperation>) -> RowSecurityBuilder {
		RowSecurityBuilder {
			operation: operation.into(),
		}
	}

	/// Starts building an [`Operation::Sequence`] operation.
	#[must_use]
	pub fn sequence(operation: impl Into<SequenceOperation>) -> SequenceBuilder {
		SequenceBuilder {
			operation: operation.into(),
		}
	}

	/// Starts building an [`Operation::Identity`] operation.
	#[must_use]
	pub fn identity(operation: IdentityOperation) -> IdentityBuilder {
		IdentityBuilder { operation }
	}

	/// Starts building an [`Operation::Privilege`] operation.
	#[must_use]
	pub fn privilege(operation: impl Into<PrivilegeOperation>) -> PrivilegeBuilder {
		PrivilegeBuilder {
			operation: operation.into(),
		}
	}
}
