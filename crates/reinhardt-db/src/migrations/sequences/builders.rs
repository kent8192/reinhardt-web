//! Builders for [`SequenceOperation`] variants.

use super::{QualifiedName, SequenceDefinition, SequenceKey, SequenceOperation, SequenceOwner};

/// Builder for [`SequenceOperation::Create`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateSequenceBuilder {
	definition: SequenceDefinition,
}

impl From<CreateSequenceBuilder> for SequenceOperation {
	fn from(builder: CreateSequenceBuilder) -> Self {
		Self::Create {
			definition: builder.definition,
		}
	}
}

/// Builder for [`SequenceOperation::Alter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlterSequenceBuilder {
	old: SequenceDefinition,
	new: SequenceDefinition,
}

impl From<AlterSequenceBuilder> for SequenceOperation {
	fn from(builder: AlterSequenceBuilder) -> Self {
		Self::Alter {
			old: builder.old,
			new: builder.new,
		}
	}
}

/// Builder for [`SequenceOperation::Drop`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DropSequenceBuilder {
	definition: SequenceDefinition,
}

impl From<DropSequenceBuilder> for SequenceOperation {
	fn from(builder: DropSequenceBuilder) -> Self {
		Self::Drop {
			definition: builder.definition,
		}
	}
}

/// Builder for [`SequenceOperation::Rename`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameSequenceBuilder {
	key: SequenceKey,
	old: QualifiedName,
	new: QualifiedName,
}

impl From<RenameSequenceBuilder> for SequenceOperation {
	fn from(builder: RenameSequenceBuilder) -> Self {
		Self::Rename {
			key: builder.key,
			old: builder.old,
			new: builder.new,
		}
	}
}

/// Builder for [`SequenceOperation::Ownership`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SequenceOwnershipBuilder {
	key: SequenceKey,
	name: QualifiedName,
	old: Option<SequenceOwner>,
	new: Option<SequenceOwner>,
}

impl SequenceOwnershipBuilder {
	/// Sets the previous sequence ownership.
	#[must_use]
	pub fn with_old(mut self, old: SequenceOwner) -> Self {
		self.old = Some(old);
		self
	}

	/// Sets the desired sequence ownership.
	#[must_use]
	pub fn with_new(mut self, new: SequenceOwner) -> Self {
		self.new = Some(new);
		self
	}
}

impl From<SequenceOwnershipBuilder> for SequenceOperation {
	fn from(builder: SequenceOwnershipBuilder) -> Self {
		Self::Ownership {
			key: builder.key,
			name: builder.name,
			old: builder.old,
			new: builder.new,
		}
	}
}

/// Builder for [`SequenceOperation::RenameDeclaration`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameSequenceDeclarationBuilder {
	old: SequenceKey,
	new: SequenceKey,
}

impl From<RenameSequenceDeclarationBuilder> for SequenceOperation {
	fn from(builder: RenameSequenceDeclarationBuilder) -> Self {
		Self::RenameDeclaration {
			old: builder.old,
			new: builder.new,
		}
	}
}

/// Builder for [`SequenceOperation::Restart`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestartSequenceBuilder {
	name: QualifiedName,
	value: i64,
	reverse_value: Option<i64>,
}

impl RestartSequenceBuilder {
	/// Sets the explicit rollback target value.
	#[must_use]
	pub fn with_reverse_value(mut self, reverse_value: i64) -> Self {
		self.reverse_value = Some(reverse_value);
		self
	}
}

impl From<RestartSequenceBuilder> for SequenceOperation {
	fn from(builder: RestartSequenceBuilder) -> Self {
		Self::Restart {
			name: builder.name,
			value: builder.value,
			reverse_value: builder.reverse_value,
		}
	}
}

impl SequenceOperation {
	/// Starts building a [`SequenceOperation::Create`] operation.
	#[must_use]
	pub fn create(definition: SequenceDefinition) -> CreateSequenceBuilder {
		CreateSequenceBuilder { definition }
	}

	/// Starts building a [`SequenceOperation::Alter`] operation.
	#[must_use]
	pub fn alter(old: SequenceDefinition, new: SequenceDefinition) -> AlterSequenceBuilder {
		AlterSequenceBuilder { old, new }
	}

	/// Starts building a [`SequenceOperation::Drop`] operation.
	#[must_use]
	pub fn drop(definition: SequenceDefinition) -> DropSequenceBuilder {
		DropSequenceBuilder { definition }
	}

	/// Starts building a [`SequenceOperation::Rename`] operation.
	#[must_use]
	pub fn rename(
		key: SequenceKey,
		old: QualifiedName,
		new: QualifiedName,
	) -> RenameSequenceBuilder {
		RenameSequenceBuilder { key, old, new }
	}

	/// Starts building a [`SequenceOperation::Ownership`] operation.
	#[must_use]
	pub fn ownership(key: SequenceKey, name: QualifiedName) -> SequenceOwnershipBuilder {
		SequenceOwnershipBuilder {
			key,
			name,
			old: None,
			new: None,
		}
	}

	/// Starts building a [`SequenceOperation::RenameDeclaration`] operation.
	#[must_use]
	pub fn rename_declaration(
		old: SequenceKey,
		new: SequenceKey,
	) -> RenameSequenceDeclarationBuilder {
		RenameSequenceDeclarationBuilder { old, new }
	}

	/// Starts building a [`SequenceOperation::Restart`] operation.
	#[must_use]
	pub fn restart(name: QualifiedName, value: i64) -> RestartSequenceBuilder {
		RestartSequenceBuilder {
			name,
			value,
			reverse_value: None,
		}
	}
}
