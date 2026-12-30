//! SimpleExpr - The core expression AST.
//!
//! This module defines [`SimpleExpr`], which represents SQL expressions as an
//! abstract syntax tree (AST). All expression operations eventually produce
//! a `SimpleExpr`.

use crate::types::{BinOper, ColumnRef, DynIden, UnOper, WindowStatement};
use crate::value::Value;

/// Subquery operators used in SQL expressions
///
/// These operators are used to combine subqueries with other expressions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubQueryOper {
	/// EXISTS (subquery)
	Exists,
	/// NOT EXISTS (subquery)
	NotExists,
	/// IN (subquery)
	In,
	/// NOT IN (subquery)
	NotIn,
	/// ALL (subquery) - used with comparison operators
	All,
	/// ANY (subquery) - used with comparison operators
	Any,
	/// SOME (subquery) - alias for ANY
	Some,
}

/// Temporal truncation unit used by database-side date projections.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemporalTruncKind {
	/// Calendar year.
	Year,
	/// Calendar month.
	Month,
	/// ISO week beginning on Monday.
	Week,
	/// Calendar day.
	Day,
	/// Hour.
	Hour,
	/// Minute.
	Minute,
	/// Second.
	Second,
}

impl TemporalTruncKind {
	/// Return the canonical SQL truncation name.
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Year => "year",
			Self::Month => "month",
			Self::Week => "week",
			Self::Day => "day",
			Self::Hour => "hour",
			Self::Minute => "minute",
			Self::Second => "second",
		}
	}
}

/// Result type requested from a temporal truncation expression.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemporalTruncOutput {
	/// A database date value.
	Date,
	/// A database timestamp value.
	DateTime,
}

/// Time-zone conversion requested before datetime truncation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TemporalTimeZone {
	/// Coordinated Universal Time.
	Utc,
	/// An IANA time-zone name.
	Named(String),
}

/// A simple SQL expression.
///
/// This enum represents the AST for SQL expressions. Each variant corresponds
/// to a type of SQL expression that can appear in queries.
///
/// # Example
///
/// ```rust,ignore
/// use reinhardt_query::SimpleExpr;
///
/// // Column reference
/// let col = SimpleExpr::Column(ColumnRef::column("name"));
///
/// // Value literal
/// let val = SimpleExpr::Value(Value::Int(Some(42)));
///
/// // Binary operation (column = 42)
/// let eq = SimpleExpr::Binary(
///     Box::new(col),
///     BinOper::Equal,
///     Box::new(val),
/// );
/// ```
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum SimpleExpr {
	/// A column reference (e.g., `name`, `users.name`, `public.users.name`)
	Column(ColumnRef),

	/// A table-qualified column (legacy format)
	TableColumn(DynIden, DynIden),

	/// A literal value (e.g., `42`, `'hello'`, `TRUE`)
	Value(Value),

	/// A unary operation (e.g., `NOT x`)
	Unary(UnOper, Box<SimpleExpr>),

	/// A binary operation (e.g., `x = y`, `a AND b`, `x + y`)
	Binary(Box<SimpleExpr>, BinOper, Box<SimpleExpr>),

	/// A LIKE expression with an explicit backslash escape character.
	///
	/// Used by `ExprTrait::starts_with`, `ExprTrait::ends_with`, and
	/// `ExprTrait::contains`. Each backend renders the escape literal using
	/// its string syntax. Supports native/WASM behavioral parity (P2).
	LikeWithEscape(Box<SimpleExpr>, Box<SimpleExpr>),

	/// Case-insensitive LIKE with a fixed backslash escape character (P2).
	///
	/// PostgreSQL/CockroachDB use ILIKE; MySQL/SQLite compare LOWER expressions
	/// using LIKE. Case folding follows the backend's locale/collation and LOWER
	/// behavior; SQLite's built-in LOWER folds ASCII only. The pattern is already
	/// escaped and may retain deliberate `%`/`_` wildcards.
	InsensitiveLikeWithEscape(Box<SimpleExpr>, Box<SimpleExpr>),

	/// A function call (e.g., `MAX(x)`, `LOWER(name)`)
	FunctionCall(DynIden, Vec<SimpleExpr>),

	/// A subquery (e.g., `(SELECT ...)`)
	///
	/// The optional operator indicates how the subquery is used:
	/// - `None`: Standalone subquery (e.g., in FROM clause or SELECT list)
	/// - `Some(SubQueryOper)`: Subquery with operator (e.g., IN, EXISTS, ALL)
	SubQuery(Option<SubQueryOper>, Box<crate::query::SelectStatement>),

	/// A tuple of expressions (e.g., `(1, 2, 3)`)
	Tuple(Vec<SimpleExpr>),

	/// A custom SQL expression (e.g., `NOW()`)
	///
	/// # Security Warning
	///
	/// This variant embeds raw SQL directly into the query. Only use with trusted
	/// input or static SQL strings. For dynamic values, use `CustomWithExpr` instead.
	Custom(String),

	/// A custom SQL expression with parameter placeholders
	CustomWithExpr(String, Vec<SimpleExpr>),

	/// A constant (database-specific constant like `TRUE`, `FALSE`, `NULL`)
	Constant(Keyword),

	/// An asterisk (`*`)
	Asterisk,

	/// A CASE WHEN expression
	Case(Box<CaseStatement>),

	/// A PostgreSQL enum type cast (e.g., `expr::type_name`)
	AsEnum(DynIden, Box<SimpleExpr>),

	/// An aliased expression (e.g., `expr AS alias_name`)
	ExprAlias(Box<SimpleExpr>, DynIden),

	/// A CAST expression with an escaped type identifier.
	///
	/// For PostgreSQL, use a lowercase built-in catalog name, such as `text`:
	/// `CAST(x AS "text")`. See [`ExprTrait::cast_as`](super::ExprTrait::cast_as).
	Cast(Box<SimpleExpr>, DynIden),

	/// PostgreSQL's numeric epoch extraction (P2 native/WASM parity).
	///
	/// Checked builders reject other backends instead of substituting a
	/// floating-point function or changing timestamp semantics.
	PgExtractEpoch(Box<SimpleExpr>),

	/// A PostgreSQL transaction-level advisory lock call (P2 native/WASM parity).
	///
	/// Checked builders reject other backends, including CockroachDB, which does
	/// not implement advisory locks.
	PgAdvisoryXactLock(super::advisory_lock::PgAdvisoryXactLock),

	/// A typed backend-specific temporal truncation expression.
	TemporalTrunc {
		/// Source date or datetime expression.
		///
		/// For PostgreSQL [`TemporalTruncOutput::DateTime`] projections, this
		/// expression must produce `TIMESTAMP WITH TIME ZONE`. Convert a
		/// `TIMESTAMP WITHOUT TIME ZONE` expression explicitly before constructing
		/// this variant.
		expr: Box<SimpleExpr>,
		/// Truncation unit.
		kind: TemporalTruncKind,
		/// Time zone applied before truncation for datetime projections.
		time_zone: Option<TemporalTimeZone>,
		/// Projected database value type.
		output: TemporalTruncOutput,
	},

	/// A window function with inline window specification
	///
	/// Represents expressions like:
	/// ```sql
	/// ROW_NUMBER() OVER (PARTITION BY department_id ORDER BY salary DESC)
	/// ```
	Window {
		/// The function expression
		func: Box<SimpleExpr>,
		/// The window specification
		window: WindowStatement,
	},

	/// A window function with named window reference
	///
	/// Represents expressions like:
	/// ```sql
	/// ROW_NUMBER() OVER window_name
	/// ```
	/// where `window_name` is defined in the WINDOW clause.
	WindowNamed {
		/// The function expression
		func: Box<SimpleExpr>,
		/// The window name
		name: DynIden,
	},

	/// MySQL's connection-scoped last insert ID, projected as a signed integer.
	///
	/// `None` reads the ID. `Some(expr)` also assigns the connection's ID. The
	/// signed cast matches an `i64` decoder; callers must reject nonpositive
	/// generated IDs when they require a positive auto-increment key. Checked
	/// builders reject other backends. This expression may mutate connection
	/// state, so MySQL's safe EXPLAIN path rejects it.
	MySqlLastInsertId(Option<Box<SimpleExpr>>),

	/// Cast to the backend's text type: TEXT on PostgreSQL/SQLite, CHAR on MySQL.
	TextCast(Box<SimpleExpr>),

	/// Cast to a signed integer: BIGINT, SIGNED, or INTEGER for the selected backend.
	SignedIntegerCast(Box<SimpleExpr>),

	/// Backend-aware empty JSON object literal/expression suitable for scalar
	/// expressions and `DEFAULT` clauses (`'{}'::jsonb` on PostgreSQL,
	/// `(JSON_OBJECT())` on MySQL, `'{}'` on SQLite).
	EmptyJsonObject,

	/// Backend-aware current Unix epoch timestamp in integer seconds suitable for
	/// scalar expressions and `DEFAULT` clauses
	/// (`CAST(EXTRACT(EPOCH FROM CURRENT_TIMESTAMP) AS BIGINT)` on PostgreSQL,
	/// `(UNIX_TIMESTAMP())` on MySQL, `(CAST(strftime('%s', 'now') AS INTEGER))`
	/// on SQLite).
	CurrentUnixTimestamp,

	/// An explicitly parenthesized expression (P2 native/WASM behavioral parity).
	///
	/// Retains grouping through every backend renderer without custom SQL text.
	Grouped(Box<SimpleExpr>),

	/// Type-guarded JSON key/index extraction projected as a SQL scalar type.
	///
	/// Missing keys, JSON `null`, SQL `NULL` inputs, and type mismatches all
	/// evaluate to SQL `NULL` rather than raising a runtime conversion error.
	JsonExtract {
		/// Source JSON/JSONB expression.
		expr: Box<SimpleExpr>,
		/// Path of object keys and array indexes to traverse.
		path: Vec<JsonPathSegment>,
		/// Scalar SQL type to validate and decode as.
		read_as: JsonReadType,
	},

	/// Whether a JSON key/index path resolves to any value (including JSON `null`).
	JsonExists {
		/// Source JSON/JSONB expression.
		expr: Box<SimpleExpr>,
		/// Path of object keys and array indexes to check.
		path: Vec<JsonPathSegment>,
	},

	/// Whether a JSON key/index path resolves specifically to JSON `null`.
	JsonIsNull {
		/// Source JSON/JSONB expression.
		expr: Box<SimpleExpr>,
		/// Path of object keys and array indexes to check.
		path: Vec<JsonPathSegment>,
	},

	/// JSON object containment predicate with validated scalar leaves.
	///
	/// PostgreSQL renders `@>`, MySQL renders `JSON_CONTAINS`, and SQLite
	/// lowers the entries into a conjunction of per-leaf typed checks.
	JsonContains {
		/// Source JSON/JSONB expression.
		expr: Box<SimpleExpr>,
		/// Flattened path/value pairs representing the containment object.
		entries: Vec<(Vec<JsonPathSegment>, JsonContainsValue)>,
	},

	/// Regular expression match (`~` / `~*` on PostgreSQL, `REGEXP_LIKE` on MySQL).
	///
	/// Checked builders reject SQLite because SQLite has no built-in `REGEXP`.
	Regex {
		/// Left-hand text expression.
		expr: Box<SimpleExpr>,
		/// Regular expression pattern expression.
		pattern: Box<SimpleExpr>,
		/// Whether matching is case-insensitive.
		case_insensitive: bool,
	},
}

/// A single segment in a JSON key or array-index path.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum JsonPathSegment {
	/// Object key segment.
	Key(String),
	/// Non-negative zero-based array element index segment.
	Index(usize),
}

/// Target SQL scalar type for type-guarded JSON extraction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JsonReadType {
	/// JSON string decoded as SQL text.
	Text,
	/// JSON number decoded as IEEE 754 `f64`.
	Float64,
	/// JSON number with zero fractional part decoded as `i64`.
	Int64,
	/// JSON boolean decoded as SQL boolean.
	Bool,
	/// RFC 3339 JSON string normalized to UTC timestamp.
	Timestamp,
}

/// Scalar leaf value (or empty object marker) for [`SimpleExpr::JsonContains`].
#[derive(Debug, Clone, PartialEq)]
pub enum JsonContainsValue {
	/// JSON `null`.
	Null,
	/// JSON boolean.
	Bool(bool),
	/// Signed 64-bit integer.
	Int(i64),
	/// Unsigned 64-bit integer.
	UInt(u64),
	/// 64-bit floating-point number.
	Float(f64),
	/// JSON string.
	String(String),
	/// Empty JSON object `{}`.
	EmptyObject,
}

/// Format a slice of [`JsonPathSegment`]s into an RFC 9535 / SQL JSONPath string
/// suitable for MySQL and SQLite (`$` followed by `."<escaped>"` and `[n]`).
#[must_use]
pub fn format_json_path(segments: &[JsonPathSegment]) -> String {
	use std::fmt::Write;
	let mut path = String::from("$");
	for segment in segments {
		match segment {
			JsonPathSegment::Key(key) => {
				path.push_str(".\"");
				for ch in key.chars() {
					match ch {
						'\\' => path.push_str("\\\\"),
						'"' => path.push_str("\\\""),
						// MySQL parses a quoted member as a JSON string, which
						// cannot hold raw control characters.
						c if u32::from(c) < 0x20 => {
							let _ = write!(path, "\\u{:04x}", u32::from(c));
						}
						_ => path.push(ch),
					}
				}
				path.push('"');
			}
			JsonPathSegment::Index(index) => {
				let _ = write!(path, "[{index}]");
			}
		}
	}
	path
}

pub(crate) fn is_unsupported_sqlite_json_key(key: &str) -> bool {
	key.contains('"') && (key.starts_with('"') || key.contains('.') || key.contains('['))
}

pub(crate) fn has_unsupported_sqlite_json_path(segments: &[JsonPathSegment]) -> bool {
	segments.iter().any(
		|segment| matches!(segment, JsonPathSegment::Key(key) if is_unsupported_sqlite_json_key(key)),
	)
}

/// SQL keywords that can appear as constants.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keyword {
	/// SQL NULL
	Null,
	/// SQL TRUE
	True,
	/// SQL FALSE
	False,
	/// SQL DEFAULT
	Default,
	/// SQL CURRENT_TIMESTAMP
	CurrentTimestamp,
	/// SQL CURRENT_DATE
	CurrentDate,
	/// SQL CURRENT_TIME
	CurrentTime,
}

impl Keyword {
	/// Returns the SQL representation of this keyword.
	#[must_use]
	pub fn as_str(&self) -> &'static str {
		match self {
			Self::Null => "NULL",
			Self::True => "TRUE",
			Self::False => "FALSE",
			Self::Default => "DEFAULT",
			Self::CurrentTimestamp => "CURRENT_TIMESTAMP",
			Self::CurrentDate => "CURRENT_DATE",
			Self::CurrentTime => "CURRENT_TIME",
		}
	}
}

/// A CASE WHEN statement.
///
/// Represents SQL CASE expressions:
/// ```sql
/// CASE
///     WHEN condition1 THEN result1
///     WHEN condition2 THEN result2
///     ELSE default_result
/// END
/// ```
#[derive(Debug, Clone, Default)]
pub struct CaseStatement {
	/// The WHEN conditions and their THEN results
	pub when_clauses: Vec<(SimpleExpr, SimpleExpr)>,
	/// The ELSE result (optional)
	pub else_clause: Option<SimpleExpr>,
}

impl CaseStatement {
	/// Create a new empty CASE statement.
	pub fn new() -> Self {
		Self::default()
	}

	/// Add a WHEN clause.
	#[must_use]
	pub fn when<C, R>(mut self, condition: C, result: R) -> Self
	where
		C: Into<SimpleExpr>,
		R: Into<SimpleExpr>,
	{
		self.when_clauses.push((condition.into(), result.into()));
		self
	}

	/// Set the ELSE clause.
	#[must_use]
	pub fn else_result<E>(mut self, result: E) -> Self
	where
		E: Into<SimpleExpr>,
	{
		self.else_clause = Some(result.into());
		self
	}
}

impl SimpleExpr {
	/// Create a binary operation expression.
	pub fn binary(self, op: crate::types::BinOper, right: SimpleExpr) -> Self {
		Self::Binary(Box::new(self), op, Box::new(right))
	}
}

// Conversion implementations

impl From<Value> for SimpleExpr {
	fn from(v: Value) -> Self {
		Self::Value(v)
	}
}

impl From<ColumnRef> for SimpleExpr {
	fn from(c: ColumnRef) -> Self {
		Self::Column(c)
	}
}

impl From<bool> for SimpleExpr {
	fn from(b: bool) -> Self {
		Self::Value(Value::Bool(Some(b)))
	}
}

impl From<i32> for SimpleExpr {
	fn from(i: i32) -> Self {
		Self::Value(Value::Int(Some(i)))
	}
}

impl From<i64> for SimpleExpr {
	fn from(i: i64) -> Self {
		Self::Value(Value::BigInt(Some(i)))
	}
}

impl From<f32> for SimpleExpr {
	fn from(f: f32) -> Self {
		Self::Value(Value::Float(Some(f)))
	}
}

impl From<f64> for SimpleExpr {
	fn from(f: f64) -> Self {
		Self::Value(Value::Double(Some(f)))
	}
}

impl From<&str> for SimpleExpr {
	fn from(s: &str) -> Self {
		Self::Value(Value::String(Some(Box::new(s.to_string()))))
	}
}

impl From<String> for SimpleExpr {
	fn from(s: String) -> Self {
		Self::Value(Value::String(Some(Box::new(s))))
	}
}

impl From<Keyword> for SimpleExpr {
	fn from(k: Keyword) -> Self {
		Self::Constant(k)
	}
}

impl From<CaseStatement> for SimpleExpr {
	fn from(case: CaseStatement) -> Self {
		Self::Case(Box::new(case))
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use rstest::rstest;

	#[rstest]
	fn test_simple_expr_from_value() {
		let expr: SimpleExpr = Value::Int(Some(42)).into();
		assert!(matches!(expr, SimpleExpr::Value(Value::Int(Some(42)))));
	}

	#[rstest]
	fn test_simple_expr_from_bool() {
		let expr: SimpleExpr = true.into();
		assert!(matches!(expr, SimpleExpr::Value(Value::Bool(Some(true)))));
	}

	#[rstest]
	fn test_simple_expr_from_i32() {
		let expr: SimpleExpr = 42i32.into();
		assert!(matches!(expr, SimpleExpr::Value(Value::Int(Some(42)))));
	}

	#[rstest]
	fn test_simple_expr_from_str() {
		let expr: SimpleExpr = "hello".into();
		if let SimpleExpr::Value(Value::String(Some(s))) = expr {
			assert_eq!(*s, "hello");
		} else {
			panic!("Expected String value");
		}
	}

	#[rstest]
	fn test_simple_expr_column() {
		let col = ColumnRef::column("name");
		let expr: SimpleExpr = col.into();
		assert!(matches!(expr, SimpleExpr::Column(_)));
	}

	#[rstest]
	fn test_keyword_as_str() {
		assert_eq!(Keyword::Null.as_str(), "NULL");
		assert_eq!(Keyword::True.as_str(), "TRUE");
		assert_eq!(Keyword::False.as_str(), "FALSE");
		assert_eq!(Keyword::Default.as_str(), "DEFAULT");
		assert_eq!(Keyword::CurrentTimestamp.as_str(), "CURRENT_TIMESTAMP");
		assert_eq!(Keyword::CurrentDate.as_str(), "CURRENT_DATE");
		assert_eq!(Keyword::CurrentTime.as_str(), "CURRENT_TIME");
	}

	#[rstest]
	fn test_simple_expr_from_float_and_keyword() {
		let float: SimpleExpr = 1.5f32.into();
		assert!(
			matches!(float, SimpleExpr::Value(Value::Float(Some(value))) if (value - 1.5).abs() < f32::EPSILON)
		);
		let double: SimpleExpr = 2.5f64.into();
		assert!(
			matches!(double, SimpleExpr::Value(Value::Double(Some(value))) if (value - 2.5).abs() < f64::EPSILON)
		);
		let keyword: SimpleExpr = Keyword::Default.into();
		assert!(matches!(keyword, SimpleExpr::Constant(Keyword::Default)));
	}

	#[rstest]
	fn test_case_statement_builder() {
		let case = CaseStatement::new()
			.when(true, 1i32)
			.when(false, 0i32)
			.else_result(-1i32);

		assert_eq!(case.when_clauses.len(), 2);
		assert!(case.else_clause.is_some());
	}

	#[rstest]
	fn test_simple_expr_binary() {
		let left = SimpleExpr::Column(ColumnRef::column("age"));
		let right = SimpleExpr::Value(Value::Int(Some(18)));
		let binary =
			SimpleExpr::Binary(Box::new(left), BinOper::GreaterThanOrEqual, Box::new(right));

		assert!(matches!(
			binary,
			SimpleExpr::Binary(_, BinOper::GreaterThanOrEqual, _)
		));
	}

	#[rstest]
	fn test_simple_expr_unary() {
		let inner = SimpleExpr::Value(Value::Bool(Some(true)));
		let unary = SimpleExpr::Unary(UnOper::Not, Box::new(inner));

		assert!(matches!(unary, SimpleExpr::Unary(UnOper::Not, _)));
	}
}
