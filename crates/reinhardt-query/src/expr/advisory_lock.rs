//! Typed keys and expressions for PostgreSQL advisory locks.
//!
//! An advisory lock is a lock on an application-chosen key rather than on a
//! table or row. [`AdvisoryKey`] identifies the lock, and
//! [`Func::pg_advisory_xact_lock`](crate::expr::Func::pg_advisory_xact_lock)
//! and its siblings render the transaction-level lock functions. All items here
//! construct and render the same driver-free AST on native and WASM targets
//! (P2 parity).

use std::fmt::Display;

use super::simple_expr::SimpleExpr;
use crate::types::IntoIden;
use crate::value::Value;

/// Namespace prefix reserved for locks taken by Reinhardt itself.
const RESERVED_PREFIX: &[u8] = b"reinhardt.";

/// The feature-owned part of a named [`AdvisoryKey`] (P2 native/WASM parity).
///
/// Declare each namespace once, as a `const`, in the feature that owns the
/// lock. Validation runs in [`AdvisoryNamespace::new`], which is a `const fn`:
/// evaluated in a `const` item, an invalid namespace fails compilation.
///
/// A namespace must be non-empty and must not contain `:`, which separates it
/// from the discriminator, so `("a", "b:c")` and `("a:b", "c")` can never
/// address the same lock. Namespaces starting with `reinhardt.` are reserved
/// for framework locks.
///
/// # Examples
///
/// ```
/// use reinhardt_query::{AdvisoryKey, AdvisoryNamespace};
///
/// const VISIBILITY_GATE: AdvisoryNamespace = AdvisoryNamespace::new("app.visibility_gate");
///
/// let key = AdvisoryKey::named(VISIBILITY_GATE, 42);
/// assert_eq!(VISIBILITY_GATE.as_str(), "app.visibility_gate");
/// assert_eq!(key, AdvisoryKey::named(VISIBILITY_GATE, "42"));
/// ```
///
/// An invalid namespace in a `const` item is a compile error:
///
/// ```compile_fail,E0080
/// use reinhardt_query::AdvisoryNamespace;
///
/// const INVALID: AdvisoryNamespace = AdvisoryNamespace::new("app:gate");
/// ```
///
/// ```compile_fail,E0080
/// use reinhardt_query::AdvisoryNamespace;
///
/// const RESERVED: AdvisoryNamespace = AdvisoryNamespace::new("reinhardt.migrations");
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AdvisoryNamespace(&'static str);

impl AdvisoryNamespace {
	/// Creates a validated advisory lock namespace.
	///
	/// # Panics
	///
	/// Panics if `name` is empty, contains `:`, or starts with the reserved
	/// `reinhardt.` prefix. In a `const` item the panic is a compile error.
	pub const fn new(name: &'static str) -> Self {
		let bytes = name.as_bytes();
		if bytes.is_empty() {
			panic!("advisory lock namespace must not be empty");
		}
		let mut index = 0;
		while index < bytes.len() {
			if bytes[index] == b':' {
				panic!("advisory lock namespace must not contain ':'");
			}
			index += 1;
		}
		if starts_with(bytes, RESERVED_PREFIX) {
			panic!("advisory lock namespaces starting with `reinhardt.` are reserved");
		}
		Self(name)
	}

	/// Returns the namespace text.
	pub const fn as_str(self) -> &'static str {
		self.0
	}
}

const fn starts_with(bytes: &[u8], prefix: &[u8]) -> bool {
	if bytes.len() < prefix.len() {
		return false;
	}
	let mut index = 0;
	while index < prefix.len() {
		if bytes[index] != prefix[index] {
			return false;
		}
		index += 1;
	}
	true
}

/// The value that identifies an advisory lock (P2 native/WASM parity).
///
/// Two lock requests conflict only when their keys are equal.
///
/// - A named key ([`AdvisoryKey::named`], [`AdvisoryKey::namespace`]) is the
///   text `<namespace>:<discriminator>` (or `<namespace>`) hashed by PostgreSQL
///   with `hashtextextended(text, 0)` into the 64-bit key space. Hand-written
///   SQL that locks on the same expression addresses the same lock.
///   `hashtextextended` requires PostgreSQL 11 or newer.
/// - [`AdvisoryKey::from_i64`] and [`AdvisoryKey::pair`] exist for locks already
///   established under fixed numbers. New locks should use a named key.
///   A pair lives in a separate key space from the other two forms.
///
/// # Examples
///
/// ```
/// use reinhardt_query::{AdvisoryKey, AdvisoryNamespace};
///
/// const DRIVE_JOB: AdvisoryNamespace = AdvisoryNamespace::new("drive-job");
///
/// let per_job = AdvisoryKey::named(DRIVE_JOB, 7);
/// let whole_namespace = AdvisoryKey::namespace(DRIVE_JOB);
/// let legacy = AdvisoryKey::from_i64(74_003_201);
/// let legacy_pair = AdvisoryKey::pair(71_003_202, 42);
///
/// assert_ne!(per_job, whole_namespace);
/// assert_ne!(legacy, legacy_pair);
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AdvisoryKey(AdvisoryKeyRepr);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum AdvisoryKeyRepr {
	Named(String),
	Integer(i64),
	Pair(i32, i32),
}

impl AdvisoryKey {
	/// Creates a named key for one lock instance within `namespace`.
	///
	/// The discriminator is formatted with [`Display`], so values that format
	/// identically (for example `42` and `"42"`) address the same lock.
	pub fn named(namespace: AdvisoryNamespace, discriminator: impl Display) -> Self {
		Self(AdvisoryKeyRepr::Named(format!(
			"{}:{discriminator}",
			namespace.as_str()
		)))
	}

	/// Creates a named key that covers the namespace as a whole.
	pub fn namespace(namespace: AdvisoryNamespace) -> Self {
		Self(AdvisoryKeyRepr::Named(namespace.as_str().to_owned()))
	}

	/// Creates a key from one fixed 64-bit number.
	pub const fn from_i64(key: i64) -> Self {
		Self(AdvisoryKeyRepr::Integer(key))
	}

	/// Creates a key from two fixed 32-bit numbers.
	pub const fn pair(key1: i32, key2: i32) -> Self {
		Self(AdvisoryKeyRepr::Pair(key1, key2))
	}

	/// Returns the advisory lock function arguments that address this key.
	pub(crate) fn arguments(&self) -> Vec<SimpleExpr> {
		match &self.0 {
			AdvisoryKeyRepr::Named(text) => vec![SimpleExpr::FunctionCall(
				"hashtextextended".into_iden(),
				vec![
					SimpleExpr::Value(Value::String(Some(Box::new(text.clone())))),
					SimpleExpr::Value(Value::BigInt(Some(0))),
				],
			)],
			AdvisoryKeyRepr::Integer(key) => vec![SimpleExpr::Value(Value::BigInt(Some(*key)))],
			AdvisoryKeyRepr::Pair(key1, key2) => vec![
				SimpleExpr::Value(Value::Int(Some(*key1))),
				SimpleExpr::Value(Value::Int(Some(*key2))),
			],
		}
	}

	/// Returns the advisory lock function arguments for framework crates.
	///
	/// `reinhardt-db` builds session-level lock calls from these arguments for
	/// its lock guard. Session-level functions are deliberately not public
	/// expressions, so this method is not part of the public API.
	#[doc(hidden)]
	pub fn __lock_arguments(&self) -> Vec<SimpleExpr> {
		self.arguments()
	}
}

/// PostgreSQL transaction-level advisory lock function selected by a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PgAdvisoryXactLockFunction {
	Lock,
	LockShared,
	TryLock,
	TryLockShared,
}

impl PgAdvisoryXactLockFunction {
	fn name(self) -> &'static str {
		match self {
			Self::Lock => "pg_advisory_xact_lock",
			Self::LockShared => "pg_advisory_xact_lock_shared",
			Self::TryLock => "pg_try_advisory_xact_lock",
			Self::TryLockShared => "pg_try_advisory_xact_lock_shared",
		}
	}
}

/// A PostgreSQL transaction-level advisory lock function call (P2 native/WASM parity).
///
/// Built by [`Func::pg_advisory_xact_lock`](crate::expr::Func::pg_advisory_xact_lock)
/// and its siblings. The lock is released when the transaction that evaluates
/// the call ends; there is no unlock function. Checked builders reject the call
/// on every backend except PostgreSQL.
#[derive(Debug, Clone)]
pub struct PgAdvisoryXactLock {
	function: PgAdvisoryXactLockFunction,
	arguments: Vec<SimpleExpr>,
}

impl PgAdvisoryXactLock {
	pub(crate) fn new(function: PgAdvisoryXactLockFunction, key: &AdvisoryKey) -> Self {
		Self {
			function,
			arguments: key.arguments(),
		}
	}

	/// Returns the PostgreSQL function name.
	pub(crate) fn function_name(&self) -> &'static str {
		self.function.name()
	}

	/// Returns the key arguments, including any bound values.
	pub(crate) fn arguments(&self) -> &[SimpleExpr] {
		&self.arguments
	}

	/// Returns the key arguments for structural value rewriting.
	pub(crate) fn arguments_mut(&mut self) -> &mut Vec<SimpleExpr> {
		&mut self.arguments
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::QueryBuildError;
	use crate::prelude::{
		CockroachDBQueryBuilder, ExprTrait, Func, MySqlQueryBuilder, PostgresQueryBuilder, Query,
		QueryStatementBuilder, SqliteQueryBuilder, Values,
	};
	use rstest::rstest;

	const GATE: AdvisoryNamespace = AdvisoryNamespace::new("app.visibility_gate");

	fn named_text(text: &str) -> Value {
		Value::String(Some(Box::new(text.to_owned())))
	}

	#[rstest]
	#[case::named(
		AdvisoryKey::named(GATE, 42),
		"SELECT pg_advisory_xact_lock(hashtextextended($1, $2))",
		vec![named_text("app.visibility_gate:42"), Value::BigInt(Some(0))],
	)]
	#[case::namespace(
		AdvisoryKey::namespace(GATE),
		"SELECT pg_advisory_xact_lock(hashtextextended($1, $2))",
		vec![named_text("app.visibility_gate"), Value::BigInt(Some(0))],
	)]
	#[case::integer(
		AdvisoryKey::from_i64(74_003_201),
		"SELECT pg_advisory_xact_lock($1)",
		vec![Value::BigInt(Some(74_003_201))],
	)]
	#[case::pair(
		AdvisoryKey::pair(71_003_202, -3),
		"SELECT pg_advisory_xact_lock($1, $2)",
		vec![Value::Int(Some(71_003_202)), Value::Int(Some(-3))],
	)]
	fn key_forms_bind_their_arguments(
		#[case] key: AdvisoryKey,
		#[case] expected_sql: &str,
		#[case] expected_values: Vec<Value>,
	) {
		// Arrange
		let statement = Query::select()
			.expr(Func::pg_advisory_xact_lock(&key))
			.take();

		// Act
		let (sql, values) = PostgresQueryBuilder
			.build_select_checked(&statement)
			.unwrap();

		// Assert
		assert_eq!(sql, expected_sql);
		assert_eq!(values, Values(expected_values));
	}

	#[rstest]
	#[case::lock(Func::pg_advisory_xact_lock, "pg_advisory_xact_lock")]
	#[case::lock_shared(Func::pg_advisory_xact_lock_shared, "pg_advisory_xact_lock_shared")]
	#[case::try_lock(Func::pg_try_advisory_xact_lock, "pg_try_advisory_xact_lock")]
	#[case::try_lock_shared(
		Func::pg_try_advisory_xact_lock_shared,
		"pg_try_advisory_xact_lock_shared"
	)]
	fn functions_render_inline_with_the_hand_written_key_expression(
		#[case] function: fn(&AdvisoryKey) -> SimpleExpr,
		#[case] name: &str,
	) {
		// Arrange
		let statement = Query::select()
			.expr(function(&AdvisoryKey::named(GATE, "it's")))
			.take();

		// Act
		let sql = statement.to_string(PostgresQueryBuilder);

		// Assert: inline rendering matches `hashtextextended('<text>', 0)` as written by hand.
		assert_eq!(
			sql,
			format!("SELECT {name}(hashtextextended('app.visibility_gate:it''s', 0))")
		);
	}

	#[rstest]
	fn checked_builders_reject_other_backends() {
		// Arrange
		let statement = Query::select()
			.expr(Func::pg_try_advisory_xact_lock(&AdvisoryKey::from_i64(1)))
			.take();

		// Act
		let results = [
			("MySQL", MySqlQueryBuilder.build_select_checked(&statement)),
			(
				"SQLite",
				SqliteQueryBuilder.build_select_checked(&statement),
			),
			(
				"CockroachDB",
				CockroachDBQueryBuilder::new().build_select_checked(&statement),
			),
		];

		// Assert
		for (backend, result) in results {
			assert_eq!(
				result,
				Err(QueryBuildError::UnsupportedBackendFeature {
					feature: "PostgreSQL advisory locks",
					backend,
				})
			);
		}
	}

	#[rstest]
	fn value_mapping_visits_key_arguments() {
		// Arrange
		let statement = Query::select()
			.expr(Func::pg_advisory_xact_lock(&AdvisoryKey::named(GATE, 1)))
			.take();

		// Act
		let mapped = statement
			.try_map_value_expressions(|value| {
				Ok::<_, std::convert::Infallible>(SimpleExpr::Value(value.clone()).cast_as("text"))
			})
			.unwrap();
		let (sql, _) = PostgresQueryBuilder.build_select_checked(&mapped).unwrap();

		// Assert
		assert_eq!(
			sql,
			"SELECT pg_advisory_xact_lock(hashtextextended(CAST($1 AS \"text\"), CAST($2 AS \"text\")))"
		);
	}

	#[rstest]
	fn named_keys_with_equal_text_are_equal() {
		// Act / Assert
		assert_eq!(AdvisoryKey::named(GATE, 7), AdvisoryKey::named(GATE, "7"));
		assert_ne!(AdvisoryKey::named(GATE, 7), AdvisoryKey::namespace(GATE));
		assert_ne!(AdvisoryKey::from_i64(1), AdvisoryKey::pair(0, 1));
	}

	#[rstest]
	#[case::empty("", "advisory lock namespace must not be empty")]
	#[case::separator("app:gate", "advisory lock namespace must not contain ':'")]
	#[case::reserved(
		"reinhardt.migrations",
		"advisory lock namespaces starting with `reinhardt.` are reserved"
	)]
	fn runtime_construction_rejects_invalid_namespaces(
		#[case] name: &'static str,
		#[case] message: &str,
	) {
		// Act
		let panic = std::panic::catch_unwind(|| AdvisoryNamespace::new(name))
			.expect_err("invalid namespace must panic");

		// Assert
		assert_eq!(panic.downcast_ref::<&str>(), Some(&message));
	}

	#[rstest]
	#[case::framework_word("reinhardtish")]
	#[case::single_character("r")]
	fn namespaces_resembling_the_reserved_prefix_are_allowed(#[case] name: &'static str) {
		// Act
		let namespace = AdvisoryNamespace::new(name);

		// Assert
		assert_eq!(namespace.as_str(), name);
	}
}
