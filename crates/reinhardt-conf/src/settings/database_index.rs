//! Shared index initialization for SQL settings and audit storage.

use sqlx::AnyPool;
#[cfg(feature = "mysql")]
use sqlx::mysql::MySqlDatabaseError;

/// Return `true` when `error` is MySQL's duplicate-index-name error (`1061`,
/// SQLSTATE `42000`, `ER_DUP_KEYNAME`).
///
/// Works both when `reinhardt-conf/mysql` is enabled (via direct downcast to
/// [`MySqlDatabaseError`]) and when a downstream crate supplies an external
/// MySQL [`AnyPool`] with only `dynamic-database` enabled on `reinhardt-conf`
/// (`MySqlDatabaseError`'s `Display` implementation unconditionally formats its
/// wire error number prefix as `1061 (42000): ...` or `1061: ...`, independent
/// of server message locale).
fn is_mysql_duplicate_index_error(error: &dyn sqlx::error::DatabaseError) -> bool {
	#[cfg(feature = "mysql")]
	if let Some(mysql_error) = error.try_downcast_ref::<MySqlDatabaseError>() {
		return mysql_error.number() == 1061;
	}
	if !matches!(error.code().as_deref(), Some("42000") | None) {
		return false;
	}
	let formatted = error.to_string();
	formatted.starts_with("1061 (42000):") || formatted.starts_with("1061:")
}

/// Execute index DDL, accepting only MySQL's duplicate-index-name error.
///
/// MySQL has no `CREATE INDEX IF NOT EXISTS`. Handling error 1061 after
/// creation also makes concurrent initialization safe without a check/create race.
pub(super) async fn create_index(pool: &AnyPool, sql: &str) -> Result<(), sqlx::Error> {
	match sqlx::query(sql).execute(pool).await {
		Err(sqlx::Error::Database(error)) if is_mysql_duplicate_index_error(&*error) => Ok(()),
		result => result.map(|_| ()),
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use rstest::rstest;
	use std::borrow::Cow;
	use std::fmt;

	#[derive(Debug)]
	struct FakeAnyMySqlError {
		number: u16,
		sql_state: Option<&'static str>,
		message: &'static str,
	}

	impl fmt::Display for FakeAnyMySqlError {
		fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
			if let Some(code) = self.sql_state {
				write!(f, "{} ({}): {}", self.number, code, self.message)
			} else {
				write!(f, "{}: {}", self.number, self.message)
			}
		}
	}

	impl std::error::Error for FakeAnyMySqlError {}

	impl sqlx::error::DatabaseError for FakeAnyMySqlError {
		fn message(&self) -> &str {
			self.message
		}

		fn code(&self) -> Option<Cow<'_, str>> {
			self.sql_state.map(Cow::Borrowed)
		}

		fn as_error(&self) -> &(dyn std::error::Error + Send + Sync + 'static) {
			self
		}

		fn as_error_mut(&mut self) -> &mut (dyn std::error::Error + Send + Sync + 'static) {
			self
		}

		fn into_error(self: Box<Self>) -> Box<dyn std::error::Error + Send + Sync + 'static> {
			self
		}

		fn kind(&self) -> sqlx::error::ErrorKind {
			sqlx::error::ErrorKind::Other
		}
	}

	#[rstest]
	#[case::dup_key_with_state(1061, Some("42000"), "Duplicate key name 'idx'", true)]
	#[case::dup_key_localized_message(1061, Some("42000"), "インデックス名が重複しています", true)]
	#[case::dup_key_without_state(1061, None, "Duplicate key name 'idx'", true)]
	#[case::syntax_error_same_sqlstate(
		1064,
		Some("42000"),
		"You have an error in your SQL syntax",
		false
	)]
	#[case::other_sqlstate(1061, Some("23000"), "Integrity constraint", false)]
	fn recognizes_only_mysql_duplicate_index_1061_without_driver_downcast(
		#[case] number: u16,
		#[case] sql_state: Option<&'static str>,
		#[case] message: &'static str,
		#[case] expected: bool,
	) {
		let err = FakeAnyMySqlError {
			number,
			sql_state,
			message,
		};
		assert_eq!(is_mysql_duplicate_index_error(&err), expected);
	}
}
