//! Typed JSON key path expressions and containment helpers.
//!
//! [`JsonKeyPath<M>`] builds parameterized JSON path lookups, ordering expressions,
//! and aggregate operands on JSON-backed model fields (`serde_json::Value`,
//! `Json<T>`, `JSONBField`, and their `Option<...>` wrappers).
//!
//! # Missing keys vs. JSON `null` vs. type mismatches
//!
//! Object keys (`.key(name)`) only traverse JSON objects (`object`), and array
//! indexes (`.index(idx)`) only traverse JSON arrays (`array`). Using
//! `.key("0")` on an array, `.index(0)` on an object (even one with key `"0"`),
//! or `.index(0)` on a scalar treats the step as a missing key across
//! PostgreSQL, MySQL, and SQLite.
//!
//! Typed extraction methods (`.as_text()`, `.as_f64()`, `.as_i64()`, `.as_bool()`,
//! `.as_timestamp()`) guard both container types at every path step and the
//! target scalar type at query time, yielding SQL `NULL` for:
//!
//! - a missing key or out-of-bounds array index,
//! - a JSON `null` value at the target path,
//! - a SQL `NULL` JSON column, and
//! - a JSON value whose type does not match the requested scalar type.
//!
//! Calling `.is_null()` on a typed key matches all four cases. Use
//! [`JsonKeyPath::exists`] and [`JsonKeyPath::is_json_null`] to distinguish
//! missing keys from JSON `null`.
//!
//! # Generated SQL expressions and indexing notes
//!
//! Key paths and comparison values are always bound as query parameters (`$1::text[]`
//! on PostgreSQL; JSONPath string `?` on MySQL and SQLite), never interpolated into SQL.
//!
//! ## PostgreSQL (`jsonb` and `json`)
//!
//! In the expressions below, `col` is the JSON operand cast to `jsonb`
//! (`data::jsonb`), so `json` columns work with the `jsonb_*` functions and
//! `@>`. PostgreSQL drops the cast on a `jsonb` column, so the index
//! definitions below still match. A path binds as a text value holding a
//! `text[]` literal, such as `'{"kind"}'`, which every driver can send.
//!
//! Every traversal checks `jsonb_typeof(col) = 'object'` (for `.key()`) or
//! `'array'` (for `.index()`) at each prefix step so key `"0"` cannot match an
//! array element and index `0` cannot match an object member:
//!
//! - `.as_text()`:
//!   `CASE WHEN jsonb_typeof(col) = 'object' AND jsonb_typeof(col #> $1::text[]) = 'string' THEN col #>> $2::text[] END`
//! - `.as_f64()`:
//!   `CASE WHEN jsonb_typeof(col) = 'object' AND jsonb_typeof(col #> $1::text[]) = 'number' AND <magnitude within the normal double precision range> THEN (col #>> $2::text[])::double precision END`
//! - `.as_i64()`:
//!   `CASE WHEN jsonb_typeof(col) = 'object' AND jsonb_typeof(col #> $1::text[]) = 'number' AND (col #>> $2::text[])::numeric = trunc((col #>> $3::text[])::numeric) AND (col #>> $4::text[])::numeric BETWEEN -9223372036854775808 AND 9223372036854775807 THEN (col #>> $5::text[])::numeric::bigint END`
//! - `.as_bool()`:
//!   `CASE WHEN jsonb_typeof(col) = 'object' AND jsonb_typeof(col #> $1::text[]) = 'boolean' THEN (col #>> $2::text[])::boolean END`
//! - `.as_timestamp()`:
//!   `CASE WHEN jsonb_typeof(col) = 'object' AND jsonb_typeof(col #> $1::text[]) = 'string' AND (col #>> $2::text[]) ~ '<rfc3339>' THEN (col #>> $3::text[])::timestamptz END`
//! - `FieldRef::json_contains`:
//!   `col @> $1::jsonb`
//!
//! For equality/containment over multiple keys, create a GIN index:
//!
//! ```sql
//! CREATE INDEX idx_docs_data_gin ON docs USING GIN (data jsonb_path_ops);
//! ```
//!
//! Verified via `EXPLAIN` against PostgreSQL 16 (5,000+ rows): `data @> $1::jsonb`
//! uses `Bitmap Index Scan` on `idx_docs_data_gin`, and custom-plan execution with
//! bound `$1::text[]` / `$2::text[]` parameters can match a B-tree expression index
//! (`Index Scan`) when the `CASE WHEN` expression matches:
//!
//! ```sql
//! CREATE INDEX idx_docs_kind ON docs (
//!     (CASE WHEN jsonb_typeof(data) = 'object'
//!                AND jsonb_typeof(data #> ARRAY['kind']::text[]) = 'string'
//!           THEN data #>> ARRAY['kind']::text[] END)
//! );
//! ```
//!
//! ## MySQL (`JSON`)
//!
//! Every step guards `JSON_TYPE(prefix) = 'OBJECT'` / `'ARRAY'` so MySQL does
//! not autowrap objects or scalars when evaluating `$[n]` array paths:
//!
//! - `.as_text()`:
//!   `CASE WHEN JSON_TYPE(col) = 'OBJECT' AND JSON_TYPE(JSON_EXTRACT(col, ?)) = 'STRING' THEN JSON_UNQUOTE(JSON_EXTRACT(col, ?)) COLLATE utf8mb4_bin END`
//! - `.as_f64()`:
//!   `CASE WHEN JSON_TYPE(col) = 'OBJECT' AND JSON_TYPE(JSON_EXTRACT(col, ?)) IN ('INTEGER', 'UNSIGNED INTEGER', 'DOUBLE', 'DECIMAL') THEN CAST(JSON_UNQUOTE(JSON_EXTRACT(col, ?)) AS DOUBLE) END`
//! - `.as_bool()`:
//!   `CASE WHEN JSON_TYPE(col) = 'OBJECT' AND JSON_TYPE(JSON_EXTRACT(col, ?)) = 'BOOLEAN' THEN (JSON_EXTRACT(col, ?) = true) END`
//! - `FieldRef::json_contains`:
//!   `JSON_CONTAINS(col, ?)`
//!
//! MySQL supports generated columns and functional indexes for fixed paths (queries
//! using bound JSONPath parameters `?` do not match functional indexes on literal paths):
//!
//! ```sql
//! ALTER TABLE docs
//!     ADD COLUMN kind VARCHAR(255) COLLATE utf8mb4_bin
//!     GENERATED ALWAYS AS (
//!         CASE WHEN JSON_TYPE(data) = 'OBJECT'
//!                   AND JSON_TYPE(JSON_EXTRACT(data, '$.kind')) = 'STRING'
//!              THEN JSON_UNQUOTE(JSON_EXTRACT(data, '$.kind')) COLLATE utf8mb4_bin END
//!     ) VIRTUAL,
//!     ADD INDEX idx_docs_kind (kind);
//! ```
//!
//! ## SQLite (JSON1)
//!
//! - `.as_text()`:
//!   `CASE WHEN json_type(col, ?) = 'text' THEN json_extract(col, ?) END`
//! - `.as_f64()`:
//!   `CASE WHEN json_type(col, ?) IN ('integer', 'real') THEN json_extract(col, ?) END`
//! - `.as_bool()`:
//!   `CASE WHEN json_type(col, ?) IN ('true', 'false') THEN json_extract(col, ?) END`
//! - `FieldRef::json_contains`:
//!   `CASE WHEN col IS NULL THEN NULL WHEN <per-leaf checks> THEN 1 ELSE 0 END`
//!
//! `.as_timestamp()` normalizes through SQLite's date functions, which keep
//! millisecond precision: fractional seconds beyond three digits are
//! truncated, so two values that differ only in microseconds compare equal on
//! SQLite but not on PostgreSQL or MySQL.
//!
//! SQLite supports expression indexes for fixed literal paths (queries with bound
//! JSONPath parameters `?` require a literal path to use the expression index):
//!
//! ```sql
//! CREATE INDEX idx_docs_kind ON docs (
//!     CASE WHEN json_type(data, '$."kind"') = 'text'
//!          THEN json_extract(data, '$."kind"') END
//! );
//! ```
//!
//! ### SQLite JSONPath key limitation
//!
//! Bundled SQLite (`<= 3.46.0`) scans quoted `$."..."` path segments only up to
//! the first `"` without handling `\"` escapes. Keys containing `"` without
//! `.`, `[`, or a leading `"` (such as `a"b`) use unquoted `.key` syntax on
//! SQLite and work identically across all backends; however, keys that combine
//! `"` with a leading `"`, `.`, or `[` (such as `"quoted"`, `a."b`, or `a["b`)
//! cannot be represented safely in SQLite `<= 3.46.0` and are rejected with
//! `DatabaseErrorKind::Unsupported` instead of silently addressing a different
//! key. PostgreSQL and MySQL accept all key names.
//!
//! # Examples
//!
//! ```rust
//! use reinhardt_db::orm::expressions::{FieldRef, GeneratedModelField};
//! use reinhardt_db::orm::Model;
//! use serde::{Deserialize, Serialize};
//!
//! #[derive(Clone, Serialize, Deserialize)]
//! struct Document {
//!     id: Option<i64>,
//!     data: serde_json::Value,
//! }
//!
//! #[derive(Clone)]
//! struct DocumentFields;
//!
//! impl reinhardt_db::orm::model::FieldSelector for DocumentFields {
//!     fn with_alias(self, _alias: &str) -> Self {
//!         self
//!     }
//! }
//!
//! impl Model for Document {
//!     type PrimaryKey = i64;
//!     type Fields = DocumentFields;
//!     type Objects = reinhardt_db::orm::Manager<Self>;
//!     fn table_name() -> &'static str { "documents" }
//!     fn new_fields() -> Self::Fields { DocumentFields }
//!     fn primary_key(&self) -> Option<Self::PrimaryKey> { self.id }
//!     fn set_primary_key(&mut self, value: Self::PrimaryKey) { self.id = Some(value); }
//! }
//!
//! // SAFETY: `data` is a `serde_json::Value` column on `Document`.
//! let data_field: FieldRef<Document, serde_json::Value, GeneratedModelField> =
//!     unsafe { FieldRef::from_generated_model_field_with_names("data", "data") };
//!
//! let predicate = data_field.key("amount").as_i64().gt(100_i64);
//! let indexed = data_field.key("items").index(0).key("price").as_f64();
//! let contains = data_field.json_contains(serde_json::json!({"kind": "invoice"}));
//! let ordering = data_field.key("created_at").as_timestamp().desc();
//! let _ = (predicate, indexed, contains, ordering);
//! ```

use super::expression::node::{ExpressionNode, JoinRequirements};
use super::expression::{ScalarKind, TypedExpression, TypedPredicate};
use crate::orm::{JSONBField, Json};
use chrono::{DateTime, Utc};
use reinhardt_query::prelude::{JsonContainsValue, JsonPathSegment, JsonReadType};
use std::marker::PhantomData;

mod private {
	pub trait Sealed {}
}

/// Sealed marker trait for model field types backed by a JSON/JSONB column.
///
/// Implemented for `serde_json::Value`, `Json<T>`, `JSONBField`, and
/// `Option<T>` where `T: JsonStorage`.
pub trait JsonStorage: private::Sealed {}

impl private::Sealed for serde_json::Value {}
impl JsonStorage for serde_json::Value {}

impl<T> private::Sealed for Json<T> {}
impl<T> JsonStorage for Json<T> {}

impl private::Sealed for JSONBField {}
impl JsonStorage for JSONBField {}

impl<T: JsonStorage> private::Sealed for Option<T> {}
impl<T: JsonStorage> JsonStorage for Option<T> {}

/// A typed path of object keys and array indexes into a JSON column of model `M`.
///
/// Constructed via [`FieldRef::key`](crate::orm::expressions::FieldRef::key) or
/// [`FieldRef::index`](crate::orm::expressions::FieldRef::index). Key segments
/// match only JSON object members and index segments match only JSON array
/// elements; mismatched container kinds evaluate as missing across PostgreSQL,
/// MySQL, and SQLite. Keys are bound as parameters across PostgreSQL, MySQL, and
/// SQLite. Because bundled SQLite (`<= 3.46.0`) cannot represent keys combining
/// `"` with a leading `"`, `.`, or `[` in JSONPath syntax without misparsing,
/// checked SQLite query builds reject those keys with
/// `DatabaseErrorKind::Unsupported`.
#[derive(Debug, Clone)]
pub struct JsonKeyPath<M> {
	target: ExpressionNode,
	joins: JoinRequirements,
	segments: Vec<JsonPathSegment>,
	marker: PhantomData<fn() -> M>,
}

impl<M> JsonKeyPath<M> {
	pub(crate) fn new(
		target: ExpressionNode,
		joins: JoinRequirements,
		first_key: impl Into<String>,
	) -> Self {
		Self {
			target,
			joins,
			segments: vec![JsonPathSegment::Key(first_key.into())],
			marker: PhantomData,
		}
	}

	pub(crate) fn from_index(
		target: ExpressionNode,
		joins: JoinRequirements,
		index: usize,
	) -> Self {
		Self {
			target,
			joins,
			segments: vec![JsonPathSegment::Index(index)],
			marker: PhantomData,
		}
	}

	/// Append an object key segment to this JSON path.
	///
	/// Accepts any runtime key string without character restrictions on
	/// PostgreSQL and MySQL; keys are bound as parameters rather than
	/// interpolated into SQL. SQLite rejects keys combining `"` with a leading
	/// `"`, `.`, or `[` with `DatabaseErrorKind::Unsupported`.
	#[must_use]
	pub fn key(mut self, name: impl Into<String>) -> Self {
		self.segments.push(JsonPathSegment::Key(name.into()));
		self
	}

	/// Append a non-negative zero-based array index segment to this JSON path.
	#[must_use]
	pub fn index(mut self, index: usize) -> Self {
		self.segments.push(JsonPathSegment::Index(index));
		self
	}

	/// Match rows where this JSON path resolves to any value, including JSON `null`.
	pub fn exists(self) -> TypedPredicate<M> {
		TypedPredicate::from_node(
			ExpressionNode::JsonExists {
				target: Box::new(self.target),
				path: self.segments,
			},
			self.joins,
		)
	}

	/// Match rows where this JSON path resolves specifically to JSON `null`.
	pub fn is_json_null(self) -> TypedPredicate<M> {
		TypedPredicate::from_node(
			ExpressionNode::JsonIsNull {
				target: Box::new(self.target),
				path: self.segments,
			},
			self.joins,
		)
	}

	/// Read this JSON path as a SQL text scalar (`String`).
	///
	/// Non-string JSON values, JSON `null`, missing keys, and SQL `NULL` columns
	/// yield SQL `NULL`.
	pub fn as_text(self) -> TypedExpression<M, String, ScalarKind> {
		self.extract(JsonReadType::Text)
	}

	/// Read this JSON path as a 64-bit floating-point scalar (`f64`).
	///
	/// Non-numeric JSON values, JSON `null`, missing keys, and SQL `NULL`
	/// columns yield SQL `NULL`. On PostgreSQL, whose `jsonb` numbers are
	/// arbitrary-precision, a number outside the normal `f64` range also
	/// yields SQL `NULL` instead of failing the query.
	pub fn as_f64(self) -> TypedExpression<M, f64, ScalarKind> {
		self.extract(JsonReadType::Float64)
	}

	/// Read this JSON path as a 64-bit integer scalar (`i64`).
	///
	/// Numbers with zero fractional part (`1` and `1.0`) decode as `1`; fractional
	/// values (`1.5`), non-numeric JSON values, JSON `null`, missing keys, and
	/// SQL `NULL` columns yield SQL `NULL`.
	pub fn as_i64(self) -> TypedExpression<M, i64, ScalarKind> {
		self.extract(JsonReadType::Int64)
	}

	/// Read this JSON path as a boolean scalar (`bool`).
	///
	/// Only JSON `true` and `false` match; other types, JSON `null`, missing
	/// keys, and SQL `NULL` columns yield SQL `NULL`.
	pub fn as_bool(self) -> TypedExpression<M, bool, ScalarKind> {
		self.extract(JsonReadType::Bool)
	}

	/// Read this JSON path as a UTC timestamp scalar (`DateTime<Utc>`).
	///
	/// Only JSON strings matching RFC 3339 (`YYYY-MM-DDTHH:MM:SS[.frac](Z|±HH:MM)`)
	/// with valid calendar dates are accepted and normalized to UTC; all other
	/// values yield SQL `NULL`. SQLite keeps millisecond precision only; see the
	/// module documentation.
	pub fn as_timestamp(self) -> TypedExpression<M, DateTime<Utc>, ScalarKind> {
		self.extract(JsonReadType::Timestamp)
	}

	fn extract<R>(self, read_as: JsonReadType) -> TypedExpression<M, R, ScalarKind> {
		TypedExpression::from_parts(
			ExpressionNode::JsonExtract {
				target: Box::new(self.target),
				path: self.segments,
				read_as,
			},
			self.joins,
		)
	}
}

pub(crate) fn compile_contains_entries(
	value: serde_json::Value,
) -> std::result::Result<Vec<(Vec<JsonPathSegment>, JsonContainsValue)>, String> {
	let serde_json::Value::Object(map) = value else {
		return Err("JSON containment requires a JSON object value".to_owned());
	};
	let mut entries = Vec::new();
	if map.is_empty() {
		return Ok(entries);
	}
	collect_object_entries(map, &mut Vec::new(), &mut entries)?;
	Ok(entries)
}

fn collect_object_entries(
	map: serde_json::Map<String, serde_json::Value>,
	prefix: &mut Vec<JsonPathSegment>,
	out: &mut Vec<(Vec<JsonPathSegment>, JsonContainsValue)>,
) -> std::result::Result<(), String> {
	for (key, value) in map {
		prefix.push(JsonPathSegment::Key(key));
		match value {
			serde_json::Value::Object(nested) => {
				if nested.is_empty() {
					out.push((prefix.clone(), JsonContainsValue::EmptyObject));
				} else {
					collect_object_entries(nested, prefix, out)?;
				}
			}
			serde_json::Value::Array(_) => {
				return Err(
					"JSON containment does not support array values; only scalar leaves and nested objects are allowed"
						.to_owned(),
				);
			}
			serde_json::Value::Null => out.push((prefix.clone(), JsonContainsValue::Null)),
			serde_json::Value::Bool(b) => out.push((prefix.clone(), JsonContainsValue::Bool(b))),
			serde_json::Value::String(s) => {
				out.push((prefix.clone(), JsonContainsValue::String(s)));
			}
			serde_json::Value::Number(n) => {
				let leaf = if let Some(i) = n.as_i64() {
					JsonContainsValue::Int(i)
				} else if let Some(u) = n.as_u64() {
					JsonContainsValue::UInt(u)
				} else if let Some(f) = n.as_f64() {
					JsonContainsValue::Float(f)
				} else {
					return Err("JSON containment encountered a non-finite number".to_owned());
				};
				out.push((prefix.clone(), leaf));
			}
		}
		prefix.pop();
	}
	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::orm::field_codec::DatabaseStorageKind;
	use crate::orm::query_fields::expression::compiler::compile_expression;
	use crate::orm::query_fields::expression::node::RootColumnOperand;
	use crate::orm::relations::RelationJoinGraph;
	use reinhardt_query::QueryBuilder;
	use reinhardt_query::prelude::{
		MySqlQueryBuilder, PostgresQueryBuilder, Query, QueryStatementBuilder, SqliteQueryBuilder,
	};
	use rstest::rstest;
	use serde_json::json;

	#[derive(Clone)]
	struct TestDoc;

	fn json_target() -> ExpressionNode {
		ExpressionNode::RootColumn(RootColumnOperand {
			logical_name: "data".to_owned(),
			physical_column: "data".to_owned(),
			storage_kind: DatabaseStorageKind::Json,
		})
	}

	fn json_path(key: &str) -> JsonKeyPath<TestDoc> {
		JsonKeyPath::new(json_target(), JoinRequirements::default(), key)
	}

	#[rstest]
	#[case("simple")]
	#[case("a'b")]
	#[case(r#"a"b"#)]
	#[case(r"a\b")]
	#[case("$.x")]
	#[case("a.b")]
	#[case("")]
	fn json_key_path_binds_malicious_keys_as_parameters(#[case] key_name: &str) {
		// Arrange
		let expr = json_path(key_name).as_text().eq("expected");
		let stored = expr.expression.expect("predicate should encode");
		let graph = RelationJoinGraph::new("docs");
		let mut stmt = Query::select();
		stmt.from("docs").and_where(
			compile_expression(&stored, "docs", &graph).expect("predicate should compile"),
		);

		// Act
		let (pg_sql, pg_values) = stmt.build(PostgresQueryBuilder);
		let (mysql_sql, mysql_values) = stmt.build(MySqlQueryBuilder);
		let (sqlite_sql, sqlite_values) = stmt.build(SqliteQueryBuilder);

		// Assert: key name is never interpolated into SQL on any backend
		assert!(!pg_sql.contains("a'b") && !pg_sql.contains("$.x") && !pg_sql.contains("a.b"));
		assert!(!mysql_sql.contains("a'b") && !mysql_sql.contains("$.x"));
		assert!(!sqlite_sql.contains("a'b") && !sqlite_sql.contains("$.x"));
		let escaped_key = key_name.replace('\\', "\\\\").replace('"', "\\\"");
		let expected_path = format!("{{\"{escaped_key}\"}}");
		assert!(matches!(
			pg_values.0.first(),
			Some(reinhardt_query::Value::String(Some(s))) if s.as_str() == expected_path
		));
		assert!(matches!(
			mysql_values.0.last(),
			Some(reinhardt_query::Value::String(Some(s))) if s.as_str() == "expected"
		));
		assert!(matches!(
			sqlite_values.0.last(),
			Some(reinhardt_query::Value::String(Some(s))) if s.as_str() == "expected"
		));
	}

	#[rstest]
	#[case(json!([1, 2, 3]))]
	#[case(json!({"nested": [1, 2]}))]
	#[case(json!("scalar"))]
	#[case(json!(42))]
	#[case(json!(null))]
	fn contains_rejects_arrays_and_non_objects(#[case] input: serde_json::Value) {
		// Act
		let result = compile_contains_entries(input);

		// Assert
		assert!(result.is_err());
	}

	#[rstest]
	fn contains_accepts_nested_objects_with_scalar_leaves() {
		// Arrange
		let input = json!({
			"kind": "invoice",
			"meta": {
				"count": 3,
				"verified": true,
				"note": null,
				"empty": {}
			}
		});

		// Act
		let entries = compile_contains_entries(input).expect("scalar object should be valid");

		// Assert
		assert_eq!(entries.len(), 5);
	}

	#[derive(Clone, serde::Serialize, serde::Deserialize)]
	struct UnitDoc {
		id: Option<i64>,
		title: String,
		data: serde_json::Value,
		opt_data: Option<serde_json::Value>,
		typed: crate::orm::Json<serde_json::Value>,
		jsonb: crate::orm::JSONBField,
	}

	#[derive(Clone)]
	struct UnitDocFields;

	impl crate::orm::model::FieldSelector for UnitDocFields {
		fn with_alias(self, _alias: &str) -> Self {
			self
		}
	}

	impl crate::orm::Model for UnitDoc {
		type PrimaryKey = i64;
		type Fields = UnitDocFields;
		type Objects = crate::orm::Manager<Self>;
		fn table_name() -> &'static str {
			"unit_docs"
		}
		fn new_fields() -> Self::Fields {
			UnitDocFields
		}
		fn primary_key(&self) -> Option<Self::PrimaryKey> {
			self.id
		}
		fn set_primary_key(&mut self, value: Self::PrimaryKey) {
			self.id = Some(value);
		}
	}

	fn unit_field<T>(
		name: &'static str,
	) -> crate::orm::expressions::FieldRef<UnitDoc, T, crate::orm::expressions::GeneratedModelField>
	{
		// SAFETY: UnitDoc test fixture defines each column matching its field type.
		unsafe {
			crate::orm::expressions::FieldRef::from_generated_model_field_with_names(name, name)
		}
	}

	#[rstest]
	fn field_ref_json_contains_supports_all_json_storage_types_and_preserves_scalar_contains() {
		// Arrange
		let title_field = unit_field::<String>("title");
		let value_field = unit_field::<serde_json::Value>("data");
		let opt_value_field = unit_field::<Option<serde_json::Value>>("opt_data");
		let json_field = unit_field::<crate::orm::Json<serde_json::Value>>("typed");
		let jsonb_field = unit_field::<crate::orm::JSONBField>("jsonb");

		// Act
		let title_filter: crate::orm::query::Filter = title_field.contains("rust");
		let legacy_json_filter: crate::orm::query::Filter =
			value_field.contains(json!({"kind": "legacy"}));
		let value_pred: TypedPredicate<UnitDoc> = value_field.json_contains(json!({"kind": "a"}));
		let opt_pred: TypedPredicate<UnitDoc> = opt_value_field.json_contains(json!({"kind": "b"}));
		let json_pred: TypedPredicate<UnitDoc> = json_field.json_contains(json!({"kind": "c"}));
		let jsonb_pred: TypedPredicate<UnitDoc> = jsonb_field.json_contains(json!({"kind": "d"}));

		// Assert
		assert_eq!(title_filter.field, "title");
		assert_eq!(legacy_json_filter.field, "data");
		assert!(value_pred.expression.is_ok());
		assert!(opt_pred.expression.is_ok());
		assert!(json_pred.expression.is_ok());
		assert!(jsonb_pred.expression.is_ok());
	}

	#[rstest]
	#[case(
		"contains",
		"100%_\\x",
		"LIKE $3 ESCAPE '\\'",
		"LIKE ? ESCAPE 0x5C",
		"LIKE ? ESCAPE '\\'",
		"%100\\%\\_\\\\x%"
	)]
	#[case(
		"icontains",
		"100%_\\x",
		"ILIKE $3 ESCAPE '\\'",
		"LOWER(",
		"LOWER(",
		"%100\\%\\_\\\\x%"
	)]
	#[case(
		"startswith",
		"a%b_c\\",
		"LIKE $3 ESCAPE '\\'",
		"LIKE ? ESCAPE 0x5C",
		"LIKE ? ESCAPE '\\'",
		"a\\%b\\_c\\\\%"
	)]
	#[case(
		"endswith",
		"a%b_c\\",
		"LIKE $3 ESCAPE '\\'",
		"LIKE ? ESCAPE 0x5C",
		"LIKE ? ESCAPE '\\'",
		"%a\\%b\\_c\\\\"
	)]
	#[case(
		"iexact",
		"a%b_c\\",
		"ILIKE $3 ESCAPE '\\'",
		"LOWER(",
		"LOWER(",
		"a\\%b\\_c\\\\"
	)]
	fn typed_string_lookups_escape_like_metacharacters_and_bind_patterns(
		#[case] op: &str,
		#[case] input: &str,
		#[case] pg_frag: &str,
		#[case] mysql_frag: &str,
		#[case] sqlite_frag: &str,
		#[case] expected_bound: &str,
	) {
		// Arrange
		let expr = unit_field::<serde_json::Value>("data")
			.key("kind")
			.as_text();
		let predicate = match op {
			"contains" => expr.contains(input),
			"icontains" => expr.icontains(input),
			"startswith" => expr.startswith(input),
			"endswith" => expr.endswith(input),
			"iexact" => expr.iexact(input),
			_ => unreachable!(),
		};
		let qs = crate::orm::query::QuerySet::<UnitDoc>::new().filter(predicate);
		let stmt = qs.build_select_statement().expect("query builds");

		// Act
		let (pg_sql, pg_values) = PostgresQueryBuilder
			.build_select_checked(&stmt)
			.expect("pg builds");
		let (mysql_sql, mysql_values) = MySqlQueryBuilder
			.build_select_checked(&stmt)
			.expect("mysql builds");
		let (sqlite_sql, sqlite_values) = SqliteQueryBuilder
			.build_select_checked(&stmt)
			.expect("sqlite builds");

		// Assert
		assert!(pg_sql.contains(pg_frag), "pg_sql: {pg_sql}");
		assert!(mysql_sql.contains(mysql_frag), "mysql_sql: {mysql_sql}");
		assert!(sqlite_sql.contains(sqlite_frag), "sqlite_sql: {sqlite_sql}");
		assert_eq!(
			pg_values.0.last(),
			Some(&reinhardt_query::Value::String(Some(Box::new(
				expected_bound.to_owned()
			))))
		);
		assert_eq!(
			mysql_values.0.last(),
			Some(&reinhardt_query::Value::String(Some(Box::new(
				expected_bound.to_owned()
			))))
		);
		assert_eq!(
			sqlite_values.0.last(),
			Some(&reinhardt_query::Value::String(Some(Box::new(
				expected_bound.to_owned()
			))))
		);
	}

	#[rstest]
	fn empty_is_in_and_not_in_compile_to_false_and_true() {
		// Arrange
		let key = unit_field::<serde_json::Value>("data")
			.key("kind")
			.as_text();
		let empty_in = crate::orm::query::QuerySet::<UnitDoc>::new()
			.filter(key.clone().is_in(Vec::<String>::new()));
		let empty_not_in =
			crate::orm::query::QuerySet::<UnitDoc>::new().filter(key.not_in(Vec::<String>::new()));

		// Act
		let in_sql = empty_in.to_sql().expect("empty is_in compiles");
		let not_in_sql = empty_not_in.to_sql().expect("empty not_in compiles");

		// Assert
		assert!(in_sql.ends_with("WHERE FALSE"), "in_sql: {in_sql}");
		assert!(
			not_in_sql.ends_with("WHERE TRUE"),
			"not_in_sql: {not_in_sql}"
		);
	}

	#[rstest]
	fn typed_json_key_ordering_defaults_to_nulls_last_and_supports_override() {
		// Arrange
		let key = unit_field::<serde_json::Value>("data")
			.key("amount")
			.as_f64();
		let default_desc =
			crate::orm::query::QuerySet::<UnitDoc>::new().order_by(key.clone().desc());
		let explicit_first =
			crate::orm::query::QuerySet::<UnitDoc>::new().order_by(key.asc().nulls_first());

		// Act
		let desc_stmt = default_desc.build_select_statement().expect("builds");
		let first_stmt = explicit_first.build_select_statement().expect("builds");
		let (pg_desc, _) = PostgresQueryBuilder.build_select(&desc_stmt);
		let (mysql_desc, _) = MySqlQueryBuilder.build_select(&desc_stmt);
		let (pg_first, _) = PostgresQueryBuilder.build_select(&first_stmt);
		let (mysql_first, _) = MySqlQueryBuilder.build_select(&first_stmt);

		// Assert
		assert!(pg_desc.ends_with("DESC NULLS LAST"), "pg_desc: {pg_desc}");
		assert!(
			mysql_desc.contains("IS NULL) ASC, CASE WHEN"),
			"mysql_desc: {mysql_desc}"
		);
		assert!(
			pg_first.ends_with("ASC NULLS FIRST"),
			"pg_first: {pg_first}"
		);
		assert!(
			mysql_first.contains("IS NULL) DESC, CASE WHEN"),
			"mysql_first: {mysql_first}"
		);
	}

	#[rstest]
	fn group_by_expr_groups_and_aggregates_typed_json_keys() {
		// Arrange
		let data = unit_field::<serde_json::Value>("data");
		let kind = data.key("kind").as_text();
		let tier = data.key("tier").as_text();
		let amount = data.key("amount").as_f64();

		let qs = crate::orm::query::QuerySet::<UnitDoc>::new()
			.group_by_expr(kind.clone())
			.group_by_expr(tier.clone())
			.select_expr("kind", kind)
			.select_expr("tier", tier)
			.annotate(
				crate::orm::func::sum(amount)
					.label("total")
					.expect("valid label"),
			)
			.expect("valid annotation");

		// Act
		let stmt = qs.build_select_statement().expect("grouped query builds");
		let (sql, values) = PostgresQueryBuilder.build_select(&stmt);

		// Assert
		assert!(!sql.contains("SELECT *"), "sql should not select *: {sql}");
		assert!(sql.contains(r#"AS "kind""#), "sql: {sql}");
		assert!(sql.contains(r#"AS "tier""#), "sql: {sql}");
		assert!(sql.contains(r#"SUM(CASE WHEN"#), "sql: {sql}");
		assert!(
			sql.contains(
				r#"GROUP BY "unit_docs"."__reinhardt_grp_0", "unit_docs"."__reinhardt_grp_1""#
			),
			"sql: {sql}"
		);
		// 2 path params in inner kind + 2 in inner tier + 5 in the outer SUM,
		// whose f64 read also checks the PostgreSQL double precision range = 9
		assert_eq!(values.0.len(), 9);
	}

	#[rstest]
	fn json_contains_array_validation_error_surfaces_on_query_compile() {
		// Arrange
		let data = unit_field::<serde_json::Value>("data");
		let qs = crate::orm::query::QuerySet::<UnitDoc>::new()
			.filter(data.json_contains(json!({"tags": ["a", "b"]})));

		// Act
		let err = qs.to_sql().expect_err("array containment must fail");

		// Assert
		assert!(matches!(
			err,
			reinhardt_core::exception::Error::Validation(_)
		));
	}

	#[rstest]
	#[case(r#""quoted""#)]
	#[case(r#"a."b"#)]
	#[case(r#"a["b"#)]
	fn sqlite_checked_build_rejects_ambiguous_quoted_keys(#[case] key_name: &str) {
		// Arrange
		let data = unit_field::<serde_json::Value>("data");
		let key_qs = crate::orm::query::QuerySet::<UnitDoc>::new()
			.filter(data.key(key_name).as_text().eq("v"));
		let contains_qs = crate::orm::query::QuerySet::<UnitDoc>::new()
			.filter(data.json_contains(json!({key_name: "v"})));

		// Act
		let key_stmt = key_qs.build_select_statement().expect("AST builds");
		let contains_stmt = contains_qs.build_select_statement().expect("AST builds");

		// Assert
		PostgresQueryBuilder
			.build_select_checked(&key_stmt)
			.expect("PG key");
		MySqlQueryBuilder
			.build_select_checked(&key_stmt)
			.expect("MySQL key");
		let key_err = SqliteQueryBuilder
			.build_select_checked(&key_stmt)
			.expect_err("SQLite key must reject");
		let contains_err = SqliteQueryBuilder
			.build_select_checked(&contains_stmt)
			.expect_err("SQLite json_contains must reject");
		assert!(matches!(
			key_err,
			reinhardt_query::QueryBuildError::UnsupportedBackendFeature {
				backend: "SQLite",
				..
			}
		));
		assert!(matches!(
			contains_err,
			reinhardt_query::QueryBuildError::UnsupportedBackendFeature {
				backend: "SQLite",
				..
			}
		));
	}

	#[rstest]
	fn grouped_json_query_keeps_composite_key_distinct_rejection() {
		// Arrange: grouping by a JSON key moves related columns into a derived
		// table, which must not hide the composite-key DISTINCT rejection.
		let step = crate::orm::relations::RelationStep {
			name: "lines".into(),
			source_table: "unit_docs".into(),
			target_table: "unit_lines".into(),
			source_column: "id".into(),
			target_column: "doc_id".into(),
			shared_columns: Default::default(),
			default_join_kind: crate::orm::relations::RelationJoinKind::Inner,
			multiplicity: crate::orm::relations::RelationMultiplicity::Multiple,
		};
		let distinct_lines = ExpressionNode::Aggregate {
			operation: crate::orm::query_fields::expression::operand::AggregateOperation::Count,
			operand: Box::new(ExpressionNode::RelatedColumn(
				crate::orm::query_fields::expression::node::RelatedColumnOperand {
					relation_steps: vec![step.clone()],
					terminal_column: "doc_id".to_owned(),
					storage_kind: DatabaseStorageKind::I64,
					composite_primary_key: true,
				},
			)),
			distinct: true,
			output_kind: None,
		};
		let count = TypedExpression::<
			UnitDoc,
			i64,
			crate::orm::query_fields::expression::AggregateKind,
		>::from_parts(
			distinct_lines,
			JoinRequirements::from_relation_steps(vec![step]),
		);
		let kind = unit_field::<serde_json::Value>("data")
			.key("kind")
			.as_text();
		let qs = crate::orm::query::QuerySet::<UnitDoc>::new()
			.group_by_expr(kind.clone())
			.select_expr("kind", kind)
			.annotate(count.label("line_count").expect("valid label"))
			.expect("valid annotation");

		// Act
		let error = qs
			.build_select_statement()
			.expect_err("composite-key DISTINCT must be rejected");

		// Assert
		assert_eq!(
			error.database_error().expect("database error").message(),
			"COUNT(DISTINCT relation) does not support composite primary keys on PostgreSQL, MySQL, and SQLite"
		);
	}
}
