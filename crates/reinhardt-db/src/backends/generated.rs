//! Argument codecs for renderer-generated SQL, separate from the public raw API.
//!
//! Values retain their type and order until native SQLx encoding. Encoding errors
//! contain only the backend, type, one-based argument index, and a fixed reason.
//! BigDecimal values use a normalized representation for range checks and encoding.

use reinhardt_query::{Value, Values};

use super::{
	DatabaseError, DatabaseErrorKind, Result,
	types::{DatabaseType, QueryValue},
};

#[cfg(feature = "mysql")]
pub(super) mod mysql;
#[cfg(feature = "postgres")]
pub(super) mod postgres;
#[cfg(feature = "sqlite")]
pub(super) mod sqlite;

pub(super) fn value_type(value: &Value) -> &'static str {
	match value {
		Value::Bool(..) => "Bool",
		Value::TinyInt(..) => "TinyInt",
		Value::SmallInt(..) => "SmallInt",
		Value::Int(..) => "Int",
		Value::BigInt(..) => "BigInt",
		Value::TinyUnsigned(..) => "TinyUnsigned",
		Value::SmallUnsigned(..) => "SmallUnsigned",
		Value::Unsigned(..) => "Unsigned",
		Value::BigUnsigned(..) => "BigUnsigned",
		Value::Float(..) => "Float",
		Value::Double(..) => "Double",
		Value::Char(..) => "Char",
		Value::String(..) => "String",
		Value::Bytes(..) => "Bytes",
		Value::ChronoDate(..) => "ChronoDate",
		Value::ChronoTime(..) => "ChronoTime",
		Value::ChronoDateTime(..) => "ChronoDateTime",
		Value::ChronoDateTimeUtc(..) => "ChronoDateTimeUtc",
		Value::ChronoDateTimeLocal(..) => "ChronoDateTimeLocal",
		Value::ChronoDateTimeWithTimeZone(..) => "ChronoDateTimeWithTimeZone",
		Value::Uuid(..) => "Uuid",
		Value::Json(..) => "Json",
		Value::Decimal(..) => "Decimal",
		Value::BigDecimal(..) => "BigDecimal",
		Value::Array(..) => "Array",
		#[cfg(feature = "pgvector")]
		Value::Vector(..) => "Vector",
	}
}

fn error(
	backend: &str,
	index: usize,
	kind: &str,
	reason: &str,
) -> reinhardt_core::exception::Error {
	DatabaseError::new(
		DatabaseErrorKind::Type,
		format!("cannot encode {kind} argument {index} for {backend}: {reason}"),
	)
	.into()
}

/// Compatibility fallback for external backends implementing only the raw API.
///
/// Native backends bypass this adapter. A legacy backend can receive only values
/// representable without content loss in QueryValue; other values fail closed.
pub(crate) fn legacy_values(values: Values, backend: &str) -> Result<Vec<QueryValue>> {
	values
		.into_iter()
		.enumerate()
		.map(|(offset, value)| {
			let kind = value_type(&value);
			let fail = |reason| error(backend, offset + 1, kind, reason);
			let converted = match value {
				Value::Bool(v) => v.map(QueryValue::Bool),
				Value::TinyInt(v) => v.map(|v| QueryValue::Int(i64::from(v))),
				Value::SmallInt(v) => v.map(|v| QueryValue::Int(i64::from(v))),
				Value::Int(v) => v.map(QueryValue::Int32),
				Value::BigInt(v) => v.map(QueryValue::Int),
				Value::TinyUnsigned(v) => v.map(|v| QueryValue::Int(i64::from(v))),
				Value::SmallUnsigned(v) => v.map(|v| QueryValue::Int(i64::from(v))),
				Value::Unsigned(v) => v.map(|v| QueryValue::Int(i64::from(v))),
				Value::BigUnsigned(v) => v.map(QueryValue::Uint),
				Value::Float(v) => v.map(|v| QueryValue::Float(f64::from(v))),
				Value::Double(v) => v.map(QueryValue::Float),
				Value::Char(v) => v.map(|v| QueryValue::String(v.to_string())),
				Value::String(v) => v.map(|v| QueryValue::String(*v)),
				Value::Bytes(v) => v.map(|v| QueryValue::Bytes(*v)),
				Value::ChronoDateTimeUtc(v) => v.map(|v| QueryValue::Timestamp(*v)),
				Value::ChronoDateTimeLocal(v) => {
					v.map(|v| QueryValue::Timestamp(v.with_timezone(&chrono::Utc)))
				}
				Value::ChronoDateTimeWithTimeZone(v) => {
					v.map(|v| QueryValue::Timestamp(v.with_timezone(&chrono::Utc)))
				}
				Value::Uuid(v) => v.map(|v| QueryValue::Uuid(*v)),
				Value::Array(ty, values) => {
					Some(legacy_array(ty, values.map(|v| *v), backend, offset + 1)?)
				}
				Value::Json(v) => Some(QueryValue::Json(v)),
				Value::ChronoDateTime(v) => v.map(|v| QueryValue::NaiveTimestamp(*v)),
				#[cfg(feature = "pgvector")]
				Value::Vector(v) => Some(QueryValue::Vector(v.map(|v| *v))),
				_ => return Err(fail("type requires a native generated-value codec")),
			};
			Ok(converted.unwrap_or(QueryValue::Null))
		})
		.collect()
}

fn legacy_array(
	ty: reinhardt_query::ArrayType,
	values: Option<Vec<Value>>,
	backend: &str,
	index: usize,
) -> Result<QueryValue> {
	use super::types::array_query_value;
	use reinhardt_query::ArrayType;
	let fail = || {
		error(
			backend,
			index,
			"Array",
			"array element does not match declared element type",
		)
	};
	macro_rules! array {
		($variant:ident, $convert:expr, $full:ident, $nullable:ident) => {{
			let values = values
				.map(|values| {
					values
						.into_iter()
						.map(|value| match value {
							Value::Int(None) => Ok(None),
							Value::$variant(value) => Ok(value.map($convert)),
							_ => Err(fail()),
						})
						.collect::<Result<Vec<_>>>()
				})
				.transpose()?;
			Ok(array_query_value(
				values,
				QueryValue::$full,
				QueryValue::$nullable,
			))
		}};
	}
	match ty {
		ArrayType::String => array!(String, |value| *value, StringArray, NullableStringArray),
		ArrayType::Int => array!(Int, |value| value, IntArray, NullableIntArray),
		ArrayType::BigInt => array!(BigInt, |value| value, BigIntArray, NullableBigIntArray),
		ArrayType::Bool => array!(Bool, |value| value, BoolArray, NullableBoolArray),
		ArrayType::Float => array!(Float, |value| value, FloatArray, NullableFloatArray),
		ArrayType::Double => array!(Double, |value| value, DoubleArray, NullableDoubleArray),
		ArrayType::Uuid => array!(Uuid, |value| *value, UuidArray, NullableUuidArray),
		_ => Err(error(
			backend,
			index,
			"Array",
			"type requires a native generated-value codec",
		)),
	}
}

pub(super) fn backend_name(backend: super::types::DatabaseType) -> &'static str {
	match backend {
		super::types::DatabaseType::Postgres => "postgres",
		super::types::DatabaseType::Mysql => "mysql",
		super::types::DatabaseType::Sqlite => "sqlite",
	}
}

/// Check native numeric and temporal limits before SQLx encoding, including
/// each element of a typed array. SQLx's encoders alone do not enforce every
/// server precision limit.
#[cfg(any(feature = "postgres", feature = "mysql"))]
fn validate_value(value: &Value, backend: &str, index: usize) -> Result<()> {
	if let Some(reason) = codec_loss(value, backend) {
		return Err(error(backend, index, value_type(value), reason));
	}
	Ok(())
}

// PostgreSQL and MySQL temporal codecs store microseconds. Normalize at the
// binding boundary so ORM-generated clocks and explicit timestamps share the
// same contract. Keep leap seconds intact for validation instead of hiding them.
#[cfg(any(feature = "postgres", feature = "mysql"))]
fn normalize_temporal_precision(value: &mut Value) {
	use chrono::Timelike;
	macro_rules! truncate {
		($value:expr) => {{
			let nanos = $value.nanosecond();
			if nanos < 1_000_000_000 {
				**$value -= chrono::Duration::nanoseconds(i64::from(nanos % 1_000));
			}
		}};
	}
	match value {
		Value::ChronoTime(Some(value)) => truncate!(value),
		Value::ChronoDateTime(Some(value)) => truncate!(value),
		Value::ChronoDateTimeUtc(Some(value)) => truncate!(value),
		Value::ChronoDateTimeLocal(Some(value)) => truncate!(value),
		Value::ChronoDateTimeWithTimeZone(Some(value)) => truncate!(value),
		Value::Array(_, Some(values)) => {
			for value in values.iter_mut() {
				normalize_temporal_precision(value);
			}
		}
		_ => {}
	}
}

#[cfg(any(feature = "postgres", feature = "mysql"))]
fn codec_loss(value: &Value, backend: &str) -> Option<&'static str> {
	use chrono::Timelike;
	let nanos = match value {
		Value::ChronoTime(Some(v)) => v.nanosecond(),
		Value::ChronoDateTime(Some(v)) => v.nanosecond(),
		Value::ChronoDateTimeUtc(Some(v)) => v.nanosecond(),
		Value::ChronoDateTimeLocal(Some(v)) => v.nanosecond(),
		Value::ChronoDateTimeWithTimeZone(Some(v)) => v.nanosecond(),
		Value::Array(_, Some(values)) => {
			return values.iter().find_map(|value| codec_loss(value, backend));
		}
		Value::BigDecimal(Some(decimal)) => {
			// Zero and redundant trailing digits do not enlarge the numeric value.
			let decimal = decimal.normalized();
			let scale = decimal.fractional_digit_count();
			let fractional = u64::try_from(scale).unwrap_or(0);
			let integer = if scale < 0 {
				decimal.digits().saturating_add(scale.unsigned_abs())
			} else {
				decimal.digits().saturating_sub(fractional)
			};
			return match backend {
				// PostgreSQL NUMERIC: 131072 integral and 16383 fractional digits.
				"postgres" if integer > 131_072 || fractional > 16_383 => {
					Some("decimal exceeds PostgreSQL numeric range")
				}
				// MySQL DECIMAL: at most 65 total digits and a scale of 30.
				"mysql" if integer.saturating_add(fractional) > 65 || fractional > 30 => {
					Some("decimal exceeds MySQL precision or scale")
				}
				_ => None,
			};
		}
		Value::Float(Some(value)) if backend == "mysql" && !value.is_finite() => {
			return Some("non-finite floats are unsupported");
		}
		Value::Double(Some(value)) if backend == "mysql" && !value.is_finite() => {
			return Some("non-finite floats are unsupported");
		}
		_ => return None,
	};
	if nanos >= 1_000_000_000 {
		Some("leap seconds are unsupported")
	} else if nanos % 1_000 != 0 {
		Some("sub-microsecond precision is unsupported")
	} else {
		None
	}
}

#[cfg(test)]
mod tests;

fn compatibility_error(
	backend: DatabaseType,
	index: usize,
	kind: &str,
	reason: &str,
) -> DatabaseError {
	let backend = match backend {
		DatabaseType::Postgres => "postgres/custom",
		DatabaseType::Mysql => "mysql/custom",
		DatabaseType::Sqlite => "sqlite/custom",
	};
	DatabaseError::new(
		DatabaseErrorKind::Type,
		format!("cannot encode {kind} argument {index} for {backend}: {reason}"),
	)
}

/// Bridge generated values into an existing custom backend's raw parameter API.
/// Native SQLx implementations bypass this bridge and preserve their full codecs.
pub(crate) fn compatibility_arguments(
	built: (String, Values),
	backend: DatabaseType,
) -> Result<(String, Vec<QueryValue>)> {
	let (sql, values) = built;
	let mut arguments = Vec::with_capacity(values.0.len());
	for (offset, value) in values.into_iter().enumerate() {
		let index = offset + 1;
		let unsupported = |kind| {
			compatibility_error(
				backend,
				index,
				kind,
				"custom backend must implement generated execution for this value type",
			)
		};
		let argument = match value {
			Value::Json(value) => QueryValue::Json(value),
			#[cfg(feature = "pgvector")]
			Value::Vector(value) => QueryValue::Vector(value.map(|value| *value)),
			Value::Array(element_type, values) => {
				let backend = match backend {
					DatabaseType::Postgres => "postgres/custom",
					DatabaseType::Mysql => "mysql/custom",
					DatabaseType::Sqlite => "sqlite/custom",
				};
				legacy_array(element_type, values.map(|values| *values), backend, index)?
			}
			Value::ChronoDate(..) => return Err(unsupported("ChronoDate").into()),
			Value::ChronoTime(..) => return Err(unsupported("ChronoTime").into()),
			Value::Decimal(..) => return Err(unsupported("Decimal").into()),
			Value::BigDecimal(..) => return Err(unsupported("BigDecimal").into()),
			value if value.is_null() => QueryValue::Null,
			Value::Bool(Some(value)) => QueryValue::Bool(value),
			Value::TinyInt(Some(value)) => QueryValue::Int(i64::from(value)),
			Value::SmallInt(Some(value)) => QueryValue::Int(i64::from(value)),
			Value::Int(Some(value)) => QueryValue::Int32(value),
			Value::BigInt(Some(value)) => QueryValue::Int(value),
			Value::TinyUnsigned(Some(value)) => QueryValue::Int(i64::from(value)),
			Value::SmallUnsigned(Some(value)) => QueryValue::Int(i64::from(value)),
			Value::Unsigned(Some(value)) => QueryValue::Int(i64::from(value)),
			Value::BigUnsigned(Some(value)) => QueryValue::Uint(value),
			Value::Float(Some(value)) => QueryValue::Float(f64::from(value)),
			Value::Double(Some(value)) => QueryValue::Float(value),
			Value::Char(Some(value)) => QueryValue::String(value.to_string()),
			Value::String(Some(value)) => QueryValue::String(*value),
			Value::Bytes(Some(value)) => QueryValue::Bytes(*value),
			Value::ChronoDateTimeUtc(Some(value)) => QueryValue::Timestamp(*value),
			Value::ChronoDateTimeLocal(Some(value)) => {
				QueryValue::Timestamp(value.with_timezone(&chrono::Utc))
			}
			Value::ChronoDateTimeWithTimeZone(Some(value)) => {
				QueryValue::Timestamp(value.with_timezone(&chrono::Utc))
			}
			Value::ChronoDateTime(Some(value)) => QueryValue::NaiveTimestamp(*value),
			Value::Uuid(Some(value)) => QueryValue::Uuid(*value),
			// NULL variants are handled by is_null() above. Keeping this catch-all
			// avoids feature-unified variants becoming a debug/string fallback.
			_ => return Err(unsupported("Value").into()),
		};
		arguments.push(argument);
	}
	Ok((sql, arguments))
}

/// Build an unnamed query after removing potentially incompatible named statements.
#[cfg(feature = "postgres")]
pub(crate) async fn uncached_postgres_query<'q>(
	connection: &mut sqlx::PgConnection,
	sql: &'q str,
	arguments: sqlx::postgres::PgArguments,
) -> std::result::Result<
	sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments>,
	sqlx::Error,
> {
	use sqlx::Connection;
	if connection.cached_statements_size() > 0 {
		connection.clear_cached_statements().await?;
	}
	// Workaround: https://github.com/kent8192/reinhardt-web/issues/6533
	// SQLx 0.8 reuses SQL-only cache entries before checking parameter types or
	// persistence. Clear existing entries above and keep generated queries unnamed.
	// Remove this bypass after a validated driver keys or invalidates by argument type.
	// The replacement is sqlx::query_with(sql, arguments) with its default persistence.
	Ok(sqlx::query_with(sql, arguments).persistent(false))
}

#[cfg(test)]
mod compatibility_tests {
	use super::*;
	use crate::backends::backend::DatabaseBackend;
	use crate::backends::types::{QueryResult, Row, RowStream, TransactionExecutor};
	use futures::StreamExt;
	use rstest::rstest;
	use std::sync::{Arc, Mutex};

	type CapturedCalls = Arc<Mutex<Vec<(String, Vec<QueryValue>)>>>;

	struct CustomBackend {
		calls: CapturedCalls,
	}
	struct CustomTransaction(CustomBackend);

	#[async_trait::async_trait]
	impl TransactionExecutor for CustomTransaction {
		fn event_hooks(
			&self,
		) -> Option<std::sync::Arc<dyn crate::backends::events::ConnectionEventHooks>> {
			None
		}

		async fn execute(&mut self, sql: &str, params: Vec<QueryValue>) -> Result<QueryResult> {
			self.0.execute(sql, params).await
		}
		async fn fetch_one(&mut self, sql: &str, params: Vec<QueryValue>) -> Result<Row> {
			self.0.fetch_one(sql, params).await
		}
		async fn fetch_all(&mut self, sql: &str, params: Vec<QueryValue>) -> Result<Vec<Row>> {
			self.0.fetch_all(sql, params).await
		}
		async fn fetch_optional(
			&mut self,
			sql: &str,
			params: Vec<QueryValue>,
		) -> Result<Option<Row>> {
			self.0.fetch_optional(sql, params).await
		}
		fn fetch_stream<'a>(
			&'a mut self,
			sql: String,
			params: Vec<QueryValue>,
			chunk_size: usize,
		) -> Result<RowStream<'a>> {
			self.0.fetch_stream(sql, params, chunk_size)
		}
		async fn commit(self: Box<Self>) -> Result<()> {
			Ok(())
		}
		async fn rollback(self: Box<Self>) -> Result<()> {
			Ok(())
		}
	}

	#[async_trait::async_trait]
	impl DatabaseBackend for CustomBackend {
		fn database_type(&self) -> DatabaseType {
			DatabaseType::Postgres
		}
		fn placeholder(&self, index: usize) -> String {
			format!("${index}")
		}
		fn supports_returning(&self) -> bool {
			true
		}
		fn supports_on_conflict(&self) -> bool {
			true
		}
		async fn execute(&self, sql: &str, params: Vec<QueryValue>) -> Result<QueryResult> {
			self.calls.lock().unwrap().push((sql.to_owned(), params));
			Ok(QueryResult {
				rows_affected: 1,
				last_insert_id: Some(7),
			})
		}
		async fn fetch_one(&self, sql: &str, params: Vec<QueryValue>) -> Result<Row> {
			self.calls.lock().unwrap().push((sql.to_owned(), params));
			let mut row = Row::new();
			row.insert("id".to_owned(), QueryValue::Int(7));
			Ok(row)
		}
		async fn fetch_all(&self, sql: &str, params: Vec<QueryValue>) -> Result<Vec<Row>> {
			Ok(vec![self.fetch_one(sql, params).await?])
		}
		async fn fetch_optional(&self, sql: &str, params: Vec<QueryValue>) -> Result<Option<Row>> {
			Ok(Some(self.fetch_one(sql, params).await?))
		}
		async fn begin(&self) -> Result<Box<dyn TransactionExecutor>> {
			Ok(Box::new(CustomTransaction(CustomBackend {
				calls: self.calls.clone(),
			})))
		}
		fn fetch_stream<'a>(
			&'a self,
			sql: String,
			params: Vec<QueryValue>,
			_chunk_size: usize,
		) -> Result<RowStream<'a>> {
			self.calls.lock().unwrap().push((sql, params));
			let mut row = Row::new();
			row.insert("id".to_owned(), QueryValue::Int(7));
			Ok(Box::pin(futures::stream::once(async move { Ok(row) })))
		}
		fn as_any(&self) -> &dyn std::any::Any {
			self
		}
	}

	#[rstest]
	#[case(0)]
	#[case(i64::MAX as u64 + 1)]
	#[case(u64::MAX)]
	fn custom_backend_bridge_preserves_unsigned_values(#[case] value: u64) {
		// Arrange
		let built = (
			"SELECT ?".to_owned(),
			Values(vec![Value::BigUnsigned(Some(value))]),
		);
		// Act
		let (sql, arguments) = compatibility_arguments(built, DatabaseType::Mysql).unwrap();
		// Assert
		assert_eq!(sql, "SELECT ?");
		assert_eq!(arguments, vec![QueryValue::Uint(value)]);
	}

	fn compatibility_parameter_cases(arrays: bool) -> (Vec<Value>, Vec<QueryValue>) {
		if !arrays {
			return (
				vec![
					Value::Int(Some(7)),
					Value::String(Some(Box::new("quoted' payload".to_owned()))),
				],
				vec![
					QueryValue::Int32(7),
					QueryValue::String("quoted' payload".to_owned()),
				],
			);
		}
		use reinhardt_query::ArrayType;
		let mut values = Vec::new();
		let mut expected = Vec::new();
		values.extend([
			Value::Array(
				ArrayType::String,
				Some(Box::new(vec![Value::String(Some(Box::new(
					"quoted' payload".to_owned(),
				)))])),
			),
			Value::Array(
				ArrayType::String,
				Some(Box::new(vec![
					Value::String(Some(Box::new("quoted' payload".to_owned()))),
					Value::String(None),
					Value::Int(None),
				])),
			),
			Value::Array(ArrayType::String, Some(Box::new(Vec::new()))),
			Value::Array(ArrayType::String, None),
		]);
		expected.extend([
			QueryValue::StringArray(vec!["quoted' payload".to_owned()]),
			QueryValue::NullableStringArray(vec![Some("quoted' payload".to_owned()), None, None]),
			QueryValue::StringArray(Vec::new()),
			QueryValue::Null,
		]);
		values.extend([
			Value::Array(ArrayType::Int, Some(Box::new(vec![Value::Int(Some(7))]))),
			Value::Array(
				ArrayType::Int,
				Some(Box::new(vec![
					Value::Int(Some(7)),
					Value::Int(None),
					Value::Int(None),
				])),
			),
			Value::Array(ArrayType::Int, Some(Box::new(Vec::new()))),
			Value::Array(ArrayType::Int, None),
		]);
		expected.extend([
			QueryValue::IntArray(vec![7]),
			QueryValue::NullableIntArray(vec![Some(7), None, None]),
			QueryValue::IntArray(Vec::new()),
			QueryValue::Null,
		]);
		values.extend([
			Value::Array(
				ArrayType::BigInt,
				Some(Box::new(vec![Value::BigInt(Some(i64::MAX))])),
			),
			Value::Array(
				ArrayType::BigInt,
				Some(Box::new(vec![
					Value::BigInt(Some(i64::MAX)),
					Value::BigInt(None),
					Value::Int(None),
				])),
			),
			Value::Array(ArrayType::BigInt, Some(Box::new(Vec::new()))),
			Value::Array(ArrayType::BigInt, None),
		]);
		expected.extend([
			QueryValue::BigIntArray(vec![i64::MAX]),
			QueryValue::NullableBigIntArray(vec![Some(i64::MAX), None, None]),
			QueryValue::BigIntArray(Vec::new()),
			QueryValue::Null,
		]);
		values.extend([
			Value::Array(
				ArrayType::Bool,
				Some(Box::new(vec![Value::Bool(Some(true))])),
			),
			Value::Array(
				ArrayType::Bool,
				Some(Box::new(vec![
					Value::Bool(Some(true)),
					Value::Bool(None),
					Value::Int(None),
				])),
			),
			Value::Array(ArrayType::Bool, Some(Box::new(Vec::new()))),
			Value::Array(ArrayType::Bool, None),
		]);
		expected.extend([
			QueryValue::BoolArray(vec![true]),
			QueryValue::NullableBoolArray(vec![Some(true), None, None]),
			QueryValue::BoolArray(Vec::new()),
			QueryValue::Null,
		]);
		values.extend([
			Value::Array(
				ArrayType::Float,
				Some(Box::new(vec![Value::Float(Some(1.25))])),
			),
			Value::Array(
				ArrayType::Float,
				Some(Box::new(vec![
					Value::Float(Some(1.25)),
					Value::Float(None),
					Value::Int(None),
				])),
			),
			Value::Array(ArrayType::Float, Some(Box::new(Vec::new()))),
			Value::Array(ArrayType::Float, None),
		]);
		expected.extend([
			QueryValue::FloatArray(vec![1.25]),
			QueryValue::NullableFloatArray(vec![Some(1.25), None, None]),
			QueryValue::FloatArray(Vec::new()),
			QueryValue::Null,
		]);
		values.extend([
			Value::Array(
				ArrayType::Double,
				Some(Box::new(vec![Value::Double(Some(2.5))])),
			),
			Value::Array(
				ArrayType::Double,
				Some(Box::new(vec![
					Value::Double(Some(2.5)),
					Value::Double(None),
					Value::Int(None),
				])),
			),
			Value::Array(ArrayType::Double, Some(Box::new(Vec::new()))),
			Value::Array(ArrayType::Double, None),
		]);
		expected.extend([
			QueryValue::DoubleArray(vec![2.5]),
			QueryValue::NullableDoubleArray(vec![Some(2.5), None, None]),
			QueryValue::DoubleArray(Vec::new()),
			QueryValue::Null,
		]);
		values.extend([
			Value::Array(
				ArrayType::Uuid,
				Some(Box::new(vec![Value::Uuid(Some(Box::new(
					uuid::Uuid::nil(),
				)))])),
			),
			Value::Array(
				ArrayType::Uuid,
				Some(Box::new(vec![
					Value::Uuid(Some(Box::new(uuid::Uuid::nil()))),
					Value::Uuid(None),
					Value::Int(None),
				])),
			),
			Value::Array(ArrayType::Uuid, Some(Box::new(Vec::new()))),
			Value::Array(ArrayType::Uuid, None),
		]);
		expected.extend([
			QueryValue::UuidArray(vec![uuid::Uuid::nil()]),
			QueryValue::NullableUuidArray(vec![Some(uuid::Uuid::nil()), None, None]),
			QueryValue::UuidArray(Vec::new()),
			QueryValue::Null,
		]);
		(values, expected)
	}

	fn compatibility_query(arrays: bool) -> ((String, Values), Vec<QueryValue>) {
		use reinhardt_query::prelude::{Alias, Expr, PostgresQueryBuilder, Query};
		let (values, expected) = compatibility_parameter_cases(arrays);
		let mut statement = Query::select();
		// Explicit placeholders retain typed NULL arguments instead of rendering
		// them as SQL literals before the custom-provider bridge can observe them.
		for index in 0..values.len() {
			statement.expr_as(
				Expr::cust(format!("${}", index + 1)),
				Alias::new(format!("argument_{index}")),
			);
		}
		let (sql, _) = PostgresQueryBuilder
			.build_select_checked(&statement)
			.unwrap();
		((sql, Values(values)), expected)
	}

	#[rstest]
	#[tokio::test]
	async fn existing_custom_backend_works_without_implementing_new_generated_methods(
		#[values(false, true)] arrays: bool,
	) {
		// Arrange: this provider implements only the pre-existing required raw methods.
		let calls: CapturedCalls = Arc::new(Mutex::new(Vec::new()));
		let connection = crate::backends::DatabaseConnection::new(Arc::new(CustomBackend {
			calls: calls.clone(),
		}));
		let (pair, expected) = compatibility_query(arrays);
		let sql = pair.0.clone();
		let built = || pair.clone();
		// Act
		let result = connection.execute_generated(built(), None).await.unwrap();
		let one = connection.fetch_one_generated(built(), None).await.unwrap();
		let all = connection.fetch_all_generated(built(), None).await.unwrap();
		let optional = connection
			.fetch_optional_generated(built(), None)
			.await
			.unwrap();
		let failed = connection
			.execute_generated(
				(
					"private SQL".to_owned(),
					Values(vec![Value::ChronoDate(None)]),
				),
				None,
			)
			.await;
		// Assert: metadata, row shapes and exact pairs reach the original raw seam.
		assert_eq!(result.rows_affected, 1);
		assert_eq!(result.last_insert_id, Some(7));
		assert_eq!(one.get::<i64>("id").unwrap(), 7);
		assert_eq!(all, [one.clone()]);
		assert_eq!(optional, Some(one));
		assert_eq!(
			failed.unwrap_err().database_kind(),
			Some(DatabaseErrorKind::Type)
		);
		assert_eq!(*calls.lock().unwrap(), vec![(sql.to_owned(), expected); 4]);
	}

	#[rstest]
	#[tokio::test]
	async fn existing_custom_transaction_and_stream_defaults_preserve_raw_parameters(
		#[values(false, true)] arrays: bool,
	) {
		// Arrange: no generated methods are implemented by this legacy provider.
		let calls: CapturedCalls = Arc::new(Mutex::new(Vec::new()));
		let connection = crate::backends::DatabaseConnection::new(Arc::new(CustomBackend {
			calls: calls.clone(),
		}));
		let (pair, expected) = compatibility_query(arrays);
		let sql = pair.0.clone();
		let built = || pair.clone();
		let mut transaction = connection.begin().await.unwrap();
		// Act
		let result = transaction.execute_generated(built(), None).await.unwrap();
		let row = transaction
			.fetch_one_generated(built(), None)
			.await
			.unwrap();
		assert_eq!(
			transaction
				.fetch_all_generated(built(), None)
				.await
				.unwrap(),
			vec![row.clone()]
		);
		assert_eq!(
			transaction
				.fetch_optional_generated(built(), None)
				.await
				.unwrap(),
			Some(row.clone())
		);
		{
			let mut stream = transaction
				.fetch_stream_generated(built(), 1, None)
				.unwrap();
			assert_eq!(stream.next().await.unwrap().unwrap(), row);
			assert!(stream.next().await.is_none());
		}
		let error = transaction
			.execute_generated(
				(
					"private SQL".to_owned(),
					Values(vec![Value::ChronoDate(None)]),
				),
				None,
			)
			.await
			.unwrap_err();
		transaction.rollback().await.unwrap();
		{
			let mut stream = connection.fetch_stream_generated(built(), 1, None).unwrap();
			assert_eq!(
				stream
					.next()
					.await
					.unwrap()
					.unwrap()
					.get::<i64>("id")
					.unwrap(),
				7
			);
		}
		// Assert: failed encoding never reaches the raw provider.
		assert_eq!(result.rows_affected, 1);
		assert_eq!(result.last_insert_id, Some(7));
		assert_eq!(error.database_kind(), Some(DatabaseErrorKind::Type));
		assert_eq!(*calls.lock().unwrap(), vec![(sql.to_owned(), expected); 6]);
	}

	#[rstest]
	fn custom_bridge_preserves_pair_order_and_unsigned_values() {
		// Arrange
		let sql = "SELECT ? AS amount, ? AS name";
		let built = (
			sql.to_owned(),
			Values(vec![
				Value::Int(Some(7)),
				Value::String(Some(Box::new("quoted' payload".to_owned()))),
			]),
		);
		// Act
		let (actual, values) = compatibility_arguments(built, DatabaseType::Sqlite).unwrap();
		// Assert
		assert_eq!(actual, sql);
		assert_eq!(
			values,
			[
				QueryValue::Int32(7),
				QueryValue::String("quoted' payload".to_owned())
			]
		);
		let unsigned = compatibility_arguments(
			(
				"private SQL".to_owned(),
				Values(vec![
					Value::String(Some(Box::new("private payload".to_owned()))),
					Value::BigUnsigned(Some(u64::MAX)),
				]),
			),
			DatabaseType::Mysql,
		)
		.unwrap();
		assert_eq!(
			unsigned,
			(
				"private SQL".into(),
				vec![
					QueryValue::String("private payload".into()),
					QueryValue::Uint(u64::MAX)
				]
			)
		);
	}

	#[rstest]
	#[case(
		Value::Decimal(Some(Box::new(rust_decimal::Decimal::new(12345, 4)))),
		"Decimal"
	)]
	#[case(Value::Array(reinhardt_query::ArrayType::Int, Some(Box::new(vec![Value::String(Some(Box::new("wrong element type".into())))]))), "Array")]
	fn custom_bridge_rejects_unrepresentable_types_without_stringifying(
		#[case] value: Value,
		#[case] kind: &str,
	) {
		// Act
		let error = compatibility_arguments(
			("private SQL".to_owned(), Values(vec![value])),
			DatabaseType::Postgres,
		)
		.unwrap_err();
		// Assert
		assert_eq!(error.database_kind(), Some(DatabaseErrorKind::Type));
		let message = error.to_string();
		assert!(message.contains(&format!("{kind} argument 1 for postgres/custom")));
		assert!(!message.contains("private SQL"));
		assert!(!message.contains("12345"));
	}
}

#[cfg(all(test, feature = "postgres"))]
mod postgres_cache_tests {
	use super::uncached_postgres_query;
	use futures::StreamExt;
	use reinhardt_query::{
		ColumnDef, Expr, ExprTrait, Iden, IntoIden, Order, PostgresQueryBuilder, Query,
		QueryBuilder, QueryStatementBuilder, SimpleExpr,
	};
	use reinhardt_testkit::fixtures::{ContainerAsync, GenericImage, postgres_container};
	use rstest::{fixture, rstest};
	use sqlx::{Arguments, Connection, Row};
	use std::sync::Arc;

	#[derive(Debug, Iden)]
	enum CachedRows {
		Table,
		Value,
	}

	#[derive(Debug, Iden)]
	enum CacheProbe {
		Input,
		CachedWidth,
		NativeType,
		UnreadRows,
	}

	struct PostgresFixture {
		// Drop the dedicated connection and shared pool before their database container.
		connection: sqlx::PgConnection,
		_pool: Arc<sqlx::PgPool>,
		_container: ContainerAsync<GenericImage>,
	}

	#[fixture]
	async fn postgres_fixture(
		#[future] postgres_container: (
			ContainerAsync<GenericImage>,
			Arc<sqlx::PgPool>,
			u16,
			String,
		),
	) -> PostgresFixture {
		let (container, pool, _port, url) = postgres_container.await;
		PostgresFixture {
			connection: sqlx::PgConnection::connect(&url).await.unwrap(),
			_pool: pool,
			_container: container,
		}
	}

	#[rstest]
	#[case::int4_to_int8(true, 1_i64 << 40, "bigint")]
	#[case::int8_to_int4(false, 8, "integer")]
	#[tokio::test]
	async fn uncached_query_preserves_native_signature(
		#[future] postgres_fixture: PostgresFixture,
		#[case] wide: bool,
		#[case] expected: i64,
		#[case] native_type: &str,
	) {
		// Arrange: the same SQL already has the opposite integer signature cached.
		let mut fixture = postgres_fixture.await;
		let connection = &mut fixture.connection;
		// A subquery lets both projections inspect the same single native parameter.
		let input = Query::select().expr_as(7_i32, CachedRows::Value).to_owned();
		let (sql, _) = Query::select()
			.expr_as(
				Expr::col((CacheProbe::Input, CachedRows::Value)).cast_as_signed_integer(),
				CacheProbe::CachedWidth,
			)
			.expr_as(
				SimpleExpr::FunctionCall(
					"pg_typeof".into_iden(),
					vec![Expr::col((CacheProbe::Input, CachedRows::Value)).into()],
				)
				.cast_as_text(),
				CacheProbe::NativeType,
			)
			.from_subquery(input, CacheProbe::Input)
			.build(PostgresQueryBuilder);
		let seed = if wide {
			sqlx::query(&sql).bind(7_i32)
		} else {
			sqlx::query(&sql).bind(7_i64)
		};
		let row = seed.fetch_one(&mut *connection).await.unwrap();
		assert_eq!(row.get::<i64, _>("cached_width"), 7);
		assert_eq!(
			row.get::<String, _>("native_type"),
			if wide { "integer" } else { "bigint" }
		);
		assert!(connection.cached_statements_size() > 0);
		if wide {
			let error = sqlx::query(&sql)
				.bind(expected)
				.persistent(false)
				.fetch_one(&mut *connection)
				.await
				.unwrap_err();
			assert_eq!(
				error.as_database_error().unwrap().code().as_deref(),
				Some("22P03")
			);
		}
		let mut arguments = sqlx::postgres::PgArguments::default();
		if wide {
			arguments.add(expected).unwrap();
		} else {
			arguments.add(i32::try_from(expected).unwrap()).unwrap();
		}

		// Act: clear the incompatible statement on the same dedicated connection.
		let row = uncached_postgres_query(connection, &sql, arguments)
			.await
			.unwrap()
			.fetch_one(&mut *connection)
			.await
			.unwrap();

		// Assert: retain the native width and full value without caching the query.
		assert_eq!(row.get::<i64, _>("cached_width"), expected);
		assert_eq!(row.get::<String, _>("native_type"), native_type);
		assert_eq!(connection.cached_statements_size(), 0);
		let row = sqlx::query(&sql)
			.bind(9_i32)
			.fetch_one(&mut *connection)
			.await
			.unwrap();
		assert_eq!(row.get::<i64, _>("cached_width"), 9);
		assert_eq!(row.get::<String, _>("native_type"), "integer");
		assert!(connection.cached_statements_size() > 0);
	}

	#[rstest]
	#[tokio::test]
	async fn dropping_partial_unnamed_stream_allows_cached_connection_reuse(
		#[future] postgres_fixture: PostgresFixture,
	) {
		// Arrange: three rows ensure dropping after the first row leaves unread rows.
		let mut fixture = postgres_fixture.await;
		let connection = &mut fixture.connection;
		let mut unread_rows = Query::select().expr(Expr::constant_true()).to_owned();
		for _ in 0..2 {
			unread_rows.union_all(Query::select().expr(Expr::constant_true()).to_owned());
		}
		let (sql, _) = Query::select()
			.expr_as(
				Expr::val(7_i32).cast_as_signed_integer(),
				CacheProbe::CachedWidth,
			)
			.from_subquery(unread_rows, CacheProbe::UnreadRows)
			.build(PostgresQueryBuilder);
		let seeded = sqlx::query(&sql)
			.bind(7_i32)
			.fetch_all(&mut *connection)
			.await
			.unwrap();
		assert_eq!(seeded.len(), 3);
		assert!(connection.cached_statements_size() > 0);
		let mut arguments = sqlx::postgres::PgArguments::default();
		arguments.add(1_i64 << 40).unwrap();

		// Act: drop a partially consumed stream while retaining its connection guard.
		{
			let mut rows = uncached_postgres_query(connection, &sql, arguments)
				.await
				.unwrap()
				.fetch(&mut *connection);
			let row = rows.next().await.unwrap().unwrap();
			assert_eq!(row.get::<i64, _>("cached_width"), 1_i64 << 40);
		}

		// Assert: the original INT4 query can drain pending messages and cache again.
		assert_eq!(connection.cached_statements_size(), 0);
		let rows = sqlx::query(&sql)
			.bind(8_i32)
			.fetch_all(&mut *connection)
			.await
			.unwrap();
		assert_eq!(rows.len(), 3);
		for row in rows {
			assert_eq!(row.get::<i64, _>("cached_width"), 8);
		}
		assert!(connection.cached_statements_size() > 0);
	}

	#[rstest]
	#[case::commit(true)]
	#[case::rollback(false)]
	#[tokio::test]
	async fn uncached_query_keeps_transaction_changes_on_its_connection(
		#[future] postgres_fixture: PostgresFixture,
		#[case] commit: bool,
	) {
		// Arrange: the fixture's disposable database owns the table and its cleanup.
		let mut fixture = postgres_fixture.await;
		let connection = &mut fixture.connection;
		let table = Query::create_table()
			.table(CachedRows::Table.into_iden())
			.col(ColumnDef::new(CachedRows::Value).big_integer())
			.to_owned();
		let (create, _) = PostgresQueryBuilder.build_create_table(&table);
		sqlx::query(&create)
			.execute(&mut *connection)
			.await
			.unwrap();
		let mut transaction = connection.begin().await.unwrap();
		let (sql, _) = Query::insert()
			.into_table(CachedRows::Table.into_iden())
			.columns([CachedRows::Value])
			.values_panic([7_i32])
			.build(PostgresQueryBuilder);
		assert_eq!(
			sqlx::query(&sql)
				.bind(7_i32)
				.execute(&mut *transaction)
				.await
				.unwrap()
				.rows_affected(),
			1
		);
		assert!(transaction.cached_statements_size() > 0);
		let mut arguments = sqlx::postgres::PgArguments::default();
		arguments.add(1_i64 << 40).unwrap();

		// Act: execute the INT8 INSERT without replacing or ending the transaction.
		assert_eq!(
			uncached_postgres_query(&mut transaction, &sql, arguments)
				.await
				.unwrap()
				.execute(&mut *transaction)
				.await
				.unwrap()
				.rows_affected(),
			1
		);
		let (select, _) = Query::select()
			.column(CachedRows::Value)
			.from(CachedRows::Table.into_iden())
			.order_by(CachedRows::Value, Order::Asc)
			.build(PostgresQueryBuilder);
		let values: Vec<i64> = sqlx::query_scalar(&select)
			.fetch_all(&mut *transaction)
			.await
			.unwrap();
		assert_eq!(values, [7, 1_i64 << 40]);
		if commit {
			transaction.commit().await.unwrap();
		} else {
			transaction.rollback().await.unwrap();
		}

		// Assert: both INSERTs share the enclosing transaction's commit/rollback result.
		let values: Vec<i64> = sqlx::query_scalar(&select)
			.fetch_all(&mut *connection)
			.await
			.unwrap();
		if commit {
			assert_eq!(values, [7, 1_i64 << 40]);
		} else {
			assert!(values.is_empty());
		}
	}
}
