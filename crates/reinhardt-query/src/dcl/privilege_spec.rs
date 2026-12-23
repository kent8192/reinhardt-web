//! A privilege as listed in a GRANT or REVOKE statement

use super::{Grantee, ObjectType, Privilege};
use crate::types::{DynIden, IntoIden};

/// A privilege in a GRANT or REVOKE list, optionally limited to columns
///
/// Without a column list the entry is a table privilege, which covers every
/// column of the table, including columns added later. With a column list it
/// is a column privilege, which covers only the listed columns.
///
/// # Examples
///
/// ```
/// use reinhardt_query::dcl::{Privilege, PrivilegeSpec};
///
/// let table = PrivilegeSpec::from(Privilege::Select);
/// assert!(table.columns().is_none());
///
/// let column = PrivilegeSpec::on_columns(Privilege::Update, ["label", "heartbeat_at"]);
/// assert_eq!(column.privilege(), Privilege::Update);
/// assert_eq!(column.columns().map(|columns| columns.len()), Some(2));
/// ```
#[derive(Debug, Clone)]
pub struct PrivilegeSpec {
	privilege: Privilege,
	columns: Option<Vec<DynIden>>,
}

impl PrivilegeSpec {
	/// Create a table privilege
	pub fn table(privilege: Privilege) -> Self {
		Self {
			privilege,
			columns: None,
		}
	}

	/// Create a column privilege limited to `columns`
	///
	/// An empty column list is kept as given so that validation can reject it
	/// instead of silently widening the entry to a table privilege.
	pub fn on_columns<I, C>(privilege: Privilege, columns: I) -> Self
	where
		I: IntoIterator<Item = C>,
		C: IntoIden,
	{
		Self {
			privilege,
			columns: Some(columns.into_iter().map(IntoIden::into_iden).collect()),
		}
	}

	/// The privilege of this entry
	pub fn privilege(&self) -> Privilege {
		self.privilege
	}

	/// The column list, or `None` for a table privilege
	pub fn columns(&self) -> Option<&[DynIden]> {
		self.columns.as_deref()
	}

	/// Whether this entry is a column privilege
	pub fn is_column_privilege(&self) -> bool {
		self.columns.is_some()
	}

	/// Check this entry against the object type of its statement
	pub(crate) fn validate_for_object(&self, object_type: ObjectType) -> Result<(), String> {
		if !self.privilege.is_valid_for_object(object_type) {
			return Err(format!(
				"Privilege {:?} is not valid for object type {:?}",
				self.privilege, object_type
			));
		}
		let Some(columns) = &self.columns else {
			return Ok(());
		};
		if object_type != ObjectType::Table {
			return Err(format!(
				"Column privileges are only valid on tables, not {:?}",
				object_type
			));
		}
		if !matches!(
			self.privilege,
			Privilege::Select | Privilege::Insert | Privilege::Update | Privilege::References
		) {
			return Err(format!(
				"Privilege {:?} cannot be limited to columns; only SELECT, INSERT, UPDATE and REFERENCES can",
				self.privilege
			));
		}
		if columns.is_empty() {
			return Err(format!(
				"Column privilege {:?} must list at least one column",
				self.privilege
			));
		}
		for column in columns {
			super::validate_name(&column.to_string(), "Column name")?;
		}
		Ok(())
	}
}

impl From<Privilege> for PrivilegeSpec {
	fn from(privilege: Privilege) -> Self {
		Self::table(privilege)
	}
}

/// Validate a GRANT or REVOKE privilege list against its objects
pub(crate) fn validate_privilege_list(
	privileges: &[PrivilegeSpec],
	object_type: ObjectType,
	object_count: usize,
) -> Result<(), String> {
	for privilege in privileges {
		privilege.validate_for_object(object_type)?;
	}
	if object_count > 1 && privileges.iter().any(PrivilegeSpec::is_column_privilege) {
		return Err("A statement with column privileges must target exactly one table".to_string());
	}
	Ok(())
}

/// Validate object names, grantees, and an optional `GRANTED BY` grantor.
pub(crate) fn validate_objects_and_grantees(
	objects: &[DynIden],
	grantees: &[Grantee],
	granted_by: Option<&Grantee>,
) -> Result<(), String> {
	for object in objects {
		super::validate_name(&object.to_string(), "Object name")?;
	}
	for grantee in grantees {
		match grantee {
			Grantee::Role(name) => super::validate_name(name, "Grantee name")?,
			Grantee::User(user, host) => {
				super::validate_name(user, "Grantee username")?;
				super::validate_name(host, "Grantee hostname")?;
			}
			Grantee::Public
			| Grantee::CurrentRole
			| Grantee::CurrentUser
			| Grantee::SessionUser => {}
		}
	}
	if let Some(grantor) = granted_by {
		match grantor {
			Grantee::Public => {
				return Err("GRANTED BY cannot be PUBLIC".to_string());
			}
			Grantee::Role(name) => super::validate_name(name, "Grantor name")?,
			Grantee::User(user, host) => {
				super::validate_name(user, "Grantor username")?;
				super::validate_name(host, "Grantor hostname")?;
			}
			Grantee::CurrentRole | Grantee::CurrentUser | Grantee::SessionUser => {}
		}
	}
	Ok(())
}
