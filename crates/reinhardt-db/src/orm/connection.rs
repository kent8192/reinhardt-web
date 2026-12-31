//! Database connection management
//!
//! This module separates backend ownership from the copyable ORM connection
//! capability. [`DatabaseConnectionLease`] owns the registry lifetime and
//! [`DatabaseConnection`] resolves the backend for each operation.

use async_trait::async_trait;
use futures::StreamExt;
use std::sync::Arc;

use reinhardt_core::exception::{DatabaseError, DatabaseErrorKind, Result};

use super::connection_registry::{self, ConnectionSlot, Generation, RegisteredConnection};
use super::events::{EventScope, OrmEventRegistry};
use super::transaction::AtomicTransaction;
use super::write_unit::WriteUnit;

/// Re-export backends types
pub use crate::backends::connection::DatabaseConnection as BackendsConnection;
use crate::backends::types::DatabaseType;
pub use crate::backends::types::{
	ExecutionContextId, IsolationLevel, QueryResult, QueryValue, Row, RowLockCapabilities,
	RowStream, TransactionExecutor,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
/// Defines possible database backend values.
pub enum DatabaseBackend {
	/// Postgres variant.
	Postgres,
	/// MySql variant.
	MySql,
	/// Sqlite variant.
	Sqlite,
}

impl From<DatabaseType> for DatabaseBackend {
	fn from(database_type: DatabaseType) -> Self {
		match database_type {
			DatabaseType::Postgres => Self::Postgres,
			DatabaseType::Mysql => Self::MySql,
			DatabaseType::Sqlite => Self::Sqlite,
		}
	}
}

/// Query row wrapper for ORM compatibility
#[derive(Debug, PartialEq, serde::Serialize)]
pub struct QueryRow {
	/// The data.
	pub data: serde_json::Value,
	#[serde(skip)]
	json_null_fields: std::collections::HashSet<String>,
	#[serde(skip)]
	native_json_fields: std::collections::HashSet<String>,
	/// Backend carriers, which keep bytes that the JSON bridge base64-encodes.
	#[serde(skip)]
	inner: Option<Row>,
}

/// Model field types whose values are UTF-8 text.
const TEXT_FIELD_TYPES: [&str; 5] = [
	"CharField",
	"TextField",
	"SlugField",
	"EmailField",
	"URLField",
];

/// Returns whether a field stores UTF-8 text.
///
/// Fields without generated storage metadata fall back to their model field type.
fn is_text_field(field: &super::inspection::FieldInfo) -> bool {
	match field.storage_kind {
		Some(kind) => kind == super::DatabaseStorageKind::String,
		None => TEXT_FIELD_TYPES
			.iter()
			.any(|text_type| field.field_type.rsplit('.').next() == Some(*text_type)),
	}
}

/// Model field types whose values are raw bytes.
const BYTE_FIELD_TYPES: [&str; 1] = ["BinaryField"];

/// Returns whether a field stores raw bytes.
///
/// Fields without generated storage metadata fall back to their model field type.
fn is_byte_field(field: &super::inspection::FieldInfo) -> bool {
	match field.storage_kind {
		Some(kind) => kind == super::DatabaseStorageKind::Bytes,
		None => BYTE_FIELD_TYPES
			.iter()
			.any(|byte_type| field.field_type.rsplit('.').next() == Some(*byte_type)),
	}
}

fn float_array_json(values: impl IntoIterator<Item = Option<f64>>) -> serde_json::Value {
	serde_json::Value::Array(
		values
			.into_iter()
			.map(|value| match value {
				None => serde_json::Value::Null,
				Some(value) => serde_json::Number::from_f64(value)
					.map(serde_json::Value::Number)
					// JSON has no non-finite numbers. Strings preserve their distinction
					// from NULL and make floating-point hydration reject the value.
					.unwrap_or_else(|| serde_json::Value::String(value.to_string())),
			})
			.collect(),
	)
}

impl QueryRow {
	/// Creates a new instance.
	pub fn new(data: serde_json::Value) -> Self {
		Self {
			data,
			json_null_fields: std::collections::HashSet::new(),
			native_json_fields: std::collections::HashSet::new(),
			inner: None,
		}
	}

	/// Creates an instance from backend row.
	///
	/// Nullable scalar arrays preserve element positions as JSON nulls and can be
	/// read as `Vec<Option<T>>`. A SQL NULL for the entire array remains distinct
	/// from an empty array.
	///
	/// JSON cannot represent non-finite floating-point numbers. Array elements
	/// containing NaN or infinity are represented as strings, so floating-point
	/// model hydration returns a serialization error and [`Self::get`] returns
	/// `None` instead of silently reading them as NULL elements. Backend [`Row`]
	/// values retain the native floating-point values.
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_db::backends::{QueryValue, Row};
	/// use reinhardt_db::orm::QueryRow;
	///
	/// let mut row = Row::new();
	/// row.insert("items".into(), QueryValue::NullableStringArray(vec![
	///     Some("kept".into()), None,
	/// ]));
	/// let row = QueryRow::from_backend_row(row);
	/// assert_eq!(row.get::<Vec<Option<String>>>("items"),
	///     Some(vec![Some("kept".into()), None]));
	///
	/// let mut row = Row::new();
	/// row.insert("items".into(), QueryValue::NullableDoubleArray(vec![Some(f64::NAN), None]));
	/// let row = QueryRow::from_backend_row(row);
	/// assert!(row.get::<Vec<Option<f64>>>("items").is_none());
	/// ```
	pub fn from_backend_row(row: Row) -> Self {
		// Convert Row to JSON for backward compatibility
		let mut map = serde_json::Map::new();
		let mut json_null_fields = std::collections::HashSet::new();
		let mut native_json_fields = std::collections::HashSet::new();
		for (key, value) in row.data.iter() {
			let json_value = match value.clone() {
				QueryValue::Null => serde_json::Value::Null,
				QueryValue::Bool(b) => serde_json::Value::Bool(b),
				QueryValue::Int32(i) => serde_json::Value::Number(i.into()),
				QueryValue::Int(i) => serde_json::Value::Number(i.into()),
				QueryValue::Uint(i) => serde_json::Value::Number(i.into()),
				QueryValue::Float(f) => serde_json::Number::from_f64(f)
					.map(serde_json::Value::Number)
					.unwrap_or(serde_json::Value::Null),
				QueryValue::String(s) => serde_json::Value::String(s),
				QueryValue::Bytes(b) => {
					// Encode bytes as base64 string
					use base64::Engine;
					serde_json::Value::String(base64::engine::general_purpose::STANDARD.encode(&b))
				}
				QueryValue::Timestamp(dt) => serde_json::Value::String(dt.to_rfc3339()),
				QueryValue::NaiveTimestamp(dt) => {
					serde_json::Value::String(dt.and_utc().to_rfc3339())
				}
				QueryValue::Uuid(u) => serde_json::Value::String(u.to_string()),
				QueryValue::Json(Some(value)) => {
					native_json_fields.insert(key.clone());
					if value.is_null() {
						json_null_fields.insert(key.clone());
					}
					value.as_ref().clone()
				}
				QueryValue::Json(None) => {
					native_json_fields.insert(key.clone());
					serde_json::Value::Null
				}
				#[cfg(feature = "pgvector")]
				QueryValue::Vector(Some(values)) => serde_json::Value::Array(
					values.into_iter().map(serde_json::Value::from).collect(),
				),
				#[cfg(feature = "pgvector")]
				QueryValue::Vector(None) => serde_json::Value::Null,
				QueryValue::StringArray(values) => serde_json::Value::Array(
					values.into_iter().map(serde_json::Value::String).collect(),
				),
				QueryValue::IntArray(values) => serde_json::Value::Array(
					values.into_iter().map(serde_json::Value::from).collect(),
				),
				QueryValue::BigIntArray(values) => serde_json::Value::Array(
					values.into_iter().map(serde_json::Value::from).collect(),
				),
				QueryValue::BoolArray(values) => serde_json::Value::Array(
					values.into_iter().map(serde_json::Value::from).collect(),
				),
				QueryValue::FloatArray(values) => {
					float_array_json(values.into_iter().map(|value| Some(f64::from(value))))
				}
				QueryValue::DoubleArray(values) => float_array_json(values.into_iter().map(Some)),
				QueryValue::UuidArray(values) => serde_json::Value::Array(
					values
						.into_iter()
						.map(|value| serde_json::Value::String(value.to_string()))
						.collect(),
				),
				QueryValue::NullableStringArray(values) => {
					serde_json::to_value(values).expect("nullable arrays serialize")
				}
				QueryValue::NullableIntArray(values) => {
					serde_json::to_value(values).expect("nullable arrays serialize")
				}
				QueryValue::NullableBigIntArray(values) => {
					serde_json::to_value(values).expect("nullable arrays serialize")
				}
				QueryValue::NullableBoolArray(values) => {
					serde_json::to_value(values).expect("nullable arrays serialize")
				}
				QueryValue::NullableFloatArray(values) => {
					float_array_json(values.into_iter().map(|value| value.map(f64::from)))
				}
				QueryValue::NullableDoubleArray(values) => float_array_json(values),
				QueryValue::NullableUuidArray(values) => {
					serde_json::to_value(values).expect("nullable arrays serialize")
				}
				// NOW() should never appear in Row data (it's resolved to actual timestamp in database)
				QueryValue::Now => panic!("QueryValue::Now should not appear in Row data"),
			};
			map.insert(key.clone(), json_value);
		}

		Self {
			data: serde_json::Value::Object(map),
			json_null_fields,
			native_json_fields,
			inner: Some(row),
		}
	}

	pub(crate) fn deserialize_model<M: super::Model>(
		&self,
	) -> std::result::Result<M, super::FieldCodecError> {
		let mut data = self.data.clone();
		if let serde_json::Value::Object(values) = &mut data {
			self.decode_mismatched_carriers::<M>(values)?;
			for field in M::field_metadata()
				.into_iter()
				.filter(|field| field.storage_kind == Some(super::DatabaseStorageKind::DateTime))
			{
				let column = field.db_column.as_deref().unwrap_or(&field.name);
				let Some(serde_json::Value::String(value)) = values.get_mut(column) else {
					continue;
				};
				if chrono::DateTime::parse_from_rfc3339(value).is_err()
					&& chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S%.f").is_ok()
				{
					*value = format!("{}+00:00", value.replace(' ', "T"));
				}
			}
		}
		super::json::deserialize_model_row::<M>(
			data,
			self.json_null_fields.clone(),
			self.native_json_fields.clone(),
		)
	}

	/// Re-encodes the fields whose driver carrier does not match their storage.
	///
	/// Drivers can return a text column as bytes, such as a MySQL `BLOB` or a
	/// PostgreSQL `BYTEA` that backs a character field. The JSON bridge encodes
	/// bytes as base64, which would otherwise hydrate the text field with the
	/// encoding instead of the stored characters. Bytes that are not UTF-8 are
	/// rejected rather than decoded lossily.
	///
	/// In the other direction, the MySQL backend returns stored bytes that
	/// happen to be UTF-8 as text, and SQLite returns a text value stored in a
	/// byte column as text. A byte field would then decode that text as
	/// base64, so its bytes are encoded instead.
	fn decode_mismatched_carriers<M: super::Model>(
		&self,
		values: &mut serde_json::Map<String, serde_json::Value>,
	) -> std::result::Result<(), super::FieldCodecError> {
		use base64::Engine;

		let Some(row) = &self.inner else {
			return Ok(());
		};
		for field in M::field_metadata() {
			let column = field.db_column.as_deref().unwrap_or(&field.name);
			match row.data.get(column) {
				Some(QueryValue::Bytes(bytes)) if is_text_field(&field) => {
					let text = std::str::from_utf8(bytes).map_err(|error| {
						super::FieldCodecError::Serialization(format!(
							"table `{}`, field `{}`, column `{column}`: invalid UTF-8: {error}",
							M::table_name(),
							field.name,
						))
					})?;
					values.insert(
						column.to_owned(),
						serde_json::Value::String(text.to_owned()),
					);
				}
				Some(QueryValue::String(text)) if is_byte_field(&field) => {
					let encoded = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
					values.insert(column.to_owned(), serde_json::Value::String(encoded));
				}
				_ => {}
			}
		}
		Ok(())
	}

	/// Database columns returned as native JSON values.
	pub(crate) fn native_json_fields(&self) -> &std::collections::HashSet<String> {
		&self.native_json_fields
	}

	/// Database columns returned as native JSON null values.
	pub(crate) fn json_null_fields(&self) -> &std::collections::HashSet<String> {
		&self.json_null_fields
	}

	/// Get a value from the row by column name
	///
	/// This method extracts a value from the row's JSON data by key.
	/// Supports common types like i64, f64, bool, and String.
	pub fn get<T: serde::de::DeserializeOwned>(&self, key: &str) -> Option<T> {
		self.data
			.get(key)
			.and_then(|v| serde_json::from_value(v.clone()).ok())
	}
}

#[async_trait]
/// Typed capability for executing ORM statements against one backend.
pub trait OrmExecutor: Send {
	/// Visibility scope for relationship caching. Unknown executors bypass the cache.
	///
	/// The identifier changes after a savepoint rollback.
	fn execution_context_id(&self) -> Option<crate::orm::ExecutionContextId> {
		None
	}

	/// Execute an owned renderer pair with native arguments (native-only, P0).
	///
	/// Native providers preserve the complete codecs; legacy custom providers
	/// default to the raw API only for representable values, with checked ranges.
	async fn execute_generated(
		&mut self,
		built: (String, reinhardt_query::Values),
		context: Option<crate::backends::error::PgvectorOperationKind>,
	) -> Result<QueryResult> {
		let backend = match self.backend() {
			DatabaseBackend::Postgres => DatabaseType::Postgres,
			DatabaseBackend::MySql => DatabaseType::Mysql,
			DatabaseBackend::Sqlite => DatabaseType::Sqlite,
		};
		let (sql, params) = crate::backends::generated::compatibility_arguments(built, backend)?;
		self.execute_with_context(&sql, params, context).await
	}

	/// Execute an owned renderer pair with native arguments (native-only, P0).
	///
	/// Native providers preserve the complete codecs; legacy custom providers
	/// default to the raw API only for representable values, with checked ranges.
	async fn fetch_one_generated(
		&mut self,
		built: (String, reinhardt_query::Values),
		context: Option<crate::backends::error::PgvectorOperationKind>,
	) -> Result<Row> {
		let backend = match self.backend() {
			DatabaseBackend::Postgres => DatabaseType::Postgres,
			DatabaseBackend::MySql => DatabaseType::Mysql,
			DatabaseBackend::Sqlite => DatabaseType::Sqlite,
		};
		let (sql, params) = crate::backends::generated::compatibility_arguments(built, backend)?;
		self.fetch_one_with_context(&sql, params, context).await
	}

	/// Execute an owned renderer pair with native arguments (native-only, P0).
	///
	/// Native providers preserve the complete codecs; legacy custom providers
	/// default to the raw API only for representable values, with checked ranges.
	async fn fetch_all_generated(
		&mut self,
		built: (String, reinhardt_query::Values),
		context: Option<crate::backends::error::PgvectorOperationKind>,
	) -> Result<Vec<Row>> {
		let backend = match self.backend() {
			DatabaseBackend::Postgres => DatabaseType::Postgres,
			DatabaseBackend::MySql => DatabaseType::Mysql,
			DatabaseBackend::Sqlite => DatabaseType::Sqlite,
		};
		let (sql, params) = crate::backends::generated::compatibility_arguments(built, backend)?;
		self.fetch_all_with_context(&sql, params, context).await
	}

	/// Execute an owned renderer pair with native arguments (native-only, P0).
	///
	/// Native providers preserve the complete codecs; legacy custom providers
	/// default to the raw API only for representable values, with checked ranges.
	async fn fetch_optional_generated(
		&mut self,
		built: (String, reinhardt_query::Values),
		context: Option<crate::backends::error::PgvectorOperationKind>,
	) -> Result<Option<Row>> {
		let backend = match self.backend() {
			DatabaseBackend::Postgres => DatabaseType::Postgres,
			DatabaseBackend::MySql => DatabaseType::Mysql,
			DatabaseBackend::Sqlite => DatabaseType::Sqlite,
		};
		let (sql, params) = crate::backends::generated::compatibility_arguments(built, backend)?;
		self.fetch_optional_with_context(&sql, params, context)
			.await
	}

	/// Run generated execution inside the provider's savepoint (native-only, P0).
	///
	/// Native providers preserve the complete codecs; legacy custom providers
	/// default to the raw API only for representable values, with checked ranges.
	async fn execute_generated_in_savepoint(
		&mut self,
		built: (String, reinhardt_query::Values),
		context: Option<crate::backends::error::PgvectorOperationKind>,
	) -> Result<QueryResult> {
		let backend = match self.backend() {
			DatabaseBackend::Postgres => DatabaseType::Postgres,
			DatabaseBackend::MySql => DatabaseType::Mysql,
			DatabaseBackend::Sqlite => DatabaseType::Sqlite,
		};
		let (sql, params) = crate::backends::generated::compatibility_arguments(built, backend)?;
		let result = self.execute_in_savepoint(&sql, params).await;
		if self.backend() == DatabaseBackend::Postgres && self.supports_pgvector_error_hints() {
			result.map_err(|error| {
				crate::backends::error::decorate_error_with_pgvector_context(error, context)
			})
		} else {
			result
		}
	}

	/// Run generated execution inside the provider's savepoint (native-only, P0).
	///
	/// Native providers preserve the complete codecs; legacy custom providers
	/// default to the raw API only for representable values, with checked ranges.
	async fn fetch_all_generated_in_savepoint(
		&mut self,
		built: (String, reinhardt_query::Values),
		context: Option<crate::backends::error::PgvectorOperationKind>,
	) -> Result<Vec<Row>> {
		let backend = match self.backend() {
			DatabaseBackend::Postgres => DatabaseType::Postgres,
			DatabaseBackend::MySql => DatabaseType::Mysql,
			DatabaseBackend::Sqlite => DatabaseType::Sqlite,
		};
		let (sql, params) = crate::backends::generated::compatibility_arguments(built, backend)?;
		let result = self.fetch_all_in_savepoint(&sql, params).await;
		if self.backend() == DatabaseBackend::Postgres && self.supports_pgvector_error_hints() {
			result.map_err(|error| {
				crate::backends::error::decorate_error_with_pgvector_context(error, context)
			})
		} else {
			result
		}
	}

	/// Stream an owned renderer pair with a borrowed cursor (native-only, P0).
	/// Codec errors occur before driver execution and preserve structural context.
	fn fetch_stream_generated<'a>(
		&'a mut self,
		built: (String, reinhardt_query::Values),
		chunk_size: usize,
		context: Option<crate::backends::error::PgvectorOperationKind>,
	) -> Result<RowStream<'a>> {
		let backend = match self.backend() {
			DatabaseBackend::Postgres => DatabaseType::Postgres,
			DatabaseBackend::MySql => DatabaseType::Mysql,
			DatabaseBackend::Sqlite => DatabaseType::Sqlite,
		};
		let (sql, params) = crate::backends::generated::compatibility_arguments(built, backend)?;
		self.fetch_stream_with_context(sql, params, chunk_size, context)
	}

	/// Returns the backend used to generate SQL for this executor.
	fn backend(&self) -> DatabaseBackend;

	/// Returns the event registry this executor's writes dispatch to.
	///
	/// Executors backed by a registered connection return its registry. A
	/// wrapping executor must forward its inner executor's scope; returning
	/// `None` means no write event, relation change event, or flush event is
	/// ever dispatched for work done through this executor.
	fn event_scope(&self) -> Option<super::events::EventScope>;

	/// Opens a write unit for one single-instance write and its listeners.
	///
	/// A pool-backed connection opens a transaction that reports no
	/// transaction events; an executor inside a transaction opens a savepoint.
	/// The ORM calls this only for tables with write-event or relation-change
	/// listeners. A wrapping executor must forward it to its inner executor.
	async fn begin_write_unit(&mut self) -> Result<Box<dyn super::write_unit::WriteUnit + '_>>;

	/// Returns whether contextual pgvector error hints are supported.
	fn supports_pgvector_error_hints(&self) -> bool {
		false
	}

	/// Returns whether PostgreSQL-compatible SQL targets CockroachDB.
	fn is_cockroachdb(&self) -> bool {
		false
	}

	/// Returns whether missing-row reads and duplicate-key recovery observe current data.
	fn supports_get_or_create_race_recovery(&self) -> bool {
		false
	}

	/// Whether propagating an operation failure rolls back the current work.
	fn rolls_back_on_error(&self) -> bool {
		false
	}

	/// Returns the pending outcome for a closure-scoped atomic transaction.
	fn transaction_outcome(&self) -> Option<super::transaction::AtomicTransactionOutcome> {
		None
	}

	/// Dispatch renderer values without discarding their native type.
	#[doc(hidden)]
	async fn execute_generated_with_context(
		&mut self,
		sql: &str,
		values: reinhardt_query::Values,
		context: Option<crate::backends::error::PgvectorOperationKind>,
	) -> Result<QueryResult> {
		let backend = match self.backend() {
			DatabaseBackend::Postgres => "postgres",
			DatabaseBackend::MySql => "mysql",
			DatabaseBackend::Sqlite => "sqlite",
		};
		let params = crate::backends::generated::legacy_values(values, backend)?;
		self.execute_with_context(sql, params, context).await
	}

	/// Dispatch renderer values without discarding their native type.
	#[doc(hidden)]
	async fn fetch_one_generated_with_context(
		&mut self,
		sql: &str,
		values: reinhardt_query::Values,
		context: Option<crate::backends::error::PgvectorOperationKind>,
	) -> Result<Row> {
		let backend = match self.backend() {
			DatabaseBackend::Postgres => "postgres",
			DatabaseBackend::MySql => "mysql",
			DatabaseBackend::Sqlite => "sqlite",
		};
		let params = crate::backends::generated::legacy_values(values, backend)?;
		self.fetch_one_with_context(sql, params, context).await
	}

	/// Dispatch renderer values without discarding their native type.
	#[doc(hidden)]
	async fn fetch_all_generated_with_context(
		&mut self,
		sql: &str,
		values: reinhardt_query::Values,
		context: Option<crate::backends::error::PgvectorOperationKind>,
	) -> Result<Vec<Row>> {
		let backend = match self.backend() {
			DatabaseBackend::Postgres => "postgres",
			DatabaseBackend::MySql => "mysql",
			DatabaseBackend::Sqlite => "sqlite",
		};
		let params = crate::backends::generated::legacy_values(values, backend)?;
		self.fetch_all_with_context(sql, params, context).await
	}

	/// Dispatch an optional generated row with structural operation context.
	#[doc(hidden)]
	async fn fetch_optional_generated_with_context(
		&mut self,
		sql: &str,
		values: reinhardt_query::Values,
		context: Option<crate::backends::error::PgvectorOperationKind>,
	) -> Result<Option<Row>> {
		let backend = match self.backend() {
			DatabaseBackend::Postgres => "postgres",
			DatabaseBackend::MySql => "mysql",
			DatabaseBackend::Sqlite => "sqlite",
		};
		let params = crate::backends::generated::legacy_values(values, backend)?;
		self.fetch_optional_with_context(sql, params, context).await
	}

	/// Executes a SQL statement and preserves backend-specific result metadata.
	async fn execute(&mut self, sql: &str, params: Vec<QueryValue>) -> Result<QueryResult>;

	/// Executes a statement within an executor-provided savepoint when available.
	async fn execute_in_savepoint(
		&mut self,
		sql: &str,
		params: Vec<QueryValue>,
	) -> Result<QueryResult> {
		self.execute(sql, params).await
	}

	/// Executes a SQL statement with structural pgvector operation context.
	async fn execute_with_context(
		&mut self,
		sql: &str,
		params: Vec<QueryValue>,
		context: Option<crate::backends::error::PgvectorOperationKind>,
	) -> Result<QueryResult> {
		let result = self.execute(sql, params).await;
		if self.backend() == DatabaseBackend::Postgres && self.supports_pgvector_error_hints() {
			result.map_err(|error| {
				crate::backends::error::decorate_error_with_pgvector_context(error, context)
			})
		} else {
			result
		}
	}

	/// Fetches one row.
	async fn fetch_one(&mut self, sql: &str, params: Vec<QueryValue>) -> Result<Row>;

	/// Fetches one row with structural pgvector operation context.
	async fn fetch_one_with_context(
		&mut self,
		sql: &str,
		params: Vec<QueryValue>,
		context: Option<crate::backends::error::PgvectorOperationKind>,
	) -> Result<Row> {
		let result = self.fetch_one(sql, params).await;
		if self.backend() == DatabaseBackend::Postgres && self.supports_pgvector_error_hints() {
			result.map_err(|error| {
				crate::backends::error::decorate_error_with_pgvector_context(error, context)
			})
		} else {
			result
		}
	}

	/// Fetches all matching rows.
	async fn fetch_all(&mut self, sql: &str, params: Vec<QueryValue>) -> Result<Vec<Row>>;

	/// Fetches all matching rows inside an executor-provided savepoint when available.
	async fn fetch_all_in_savepoint(
		&mut self,
		sql: &str,
		params: Vec<QueryValue>,
	) -> Result<Vec<Row>> {
		self.fetch_all(sql, params).await
	}

	/// Fetches all matching rows with structural pgvector operation context.
	async fn fetch_all_with_context(
		&mut self,
		sql: &str,
		params: Vec<QueryValue>,
		context: Option<crate::backends::error::PgvectorOperationKind>,
	) -> Result<Vec<Row>> {
		let result = self.fetch_all(sql, params).await;
		if self.backend() == DatabaseBackend::Postgres && self.supports_pgvector_error_hints() {
			result.map_err(|error| {
				crate::backends::error::decorate_error_with_pgvector_context(error, context)
			})
		} else {
			result
		}
	}

	/// Streams matching rows without eager materialization.
	fn fetch_stream<'a>(
		&'a mut self,
		_sql: String,
		_params: Vec<QueryValue>,
		_chunk_size: usize,
	) -> Result<RowStream<'a>> {
		Err(DatabaseError::new(
			DatabaseErrorKind::Unsupported,
			"Row streaming is not supported by this ORM executor",
		)
		.into())
	}

	/// Streams rows with structural pgvector operation context.
	fn fetch_stream_with_context<'a>(
		&'a mut self,
		sql: String,
		params: Vec<QueryValue>,
		chunk_size: usize,
		context: Option<crate::backends::error::PgvectorOperationKind>,
	) -> Result<RowStream<'a>> {
		let decorate =
			self.backend() == DatabaseBackend::Postgres && self.supports_pgvector_error_hints();
		let stream = self.fetch_stream(sql, params, chunk_size)?;
		if decorate {
			Ok(Box::pin(stream.map(move |result| {
				result.map_err(|error| {
					crate::backends::error::decorate_error_with_pgvector_context(error, context)
				})
			})))
		} else {
			Ok(stream)
		}
	}

	/// Fetches an optional row without swallowing backend failures.
	async fn fetch_optional(&mut self, sql: &str, params: Vec<QueryValue>) -> Result<Option<Row>>;

	/// Fetches an optional row with structural pgvector operation context.
	async fn fetch_optional_with_context(
		&mut self,
		sql: &str,
		params: Vec<QueryValue>,
		context: Option<crate::backends::error::PgvectorOperationKind>,
	) -> Result<Option<Row>> {
		let result = self.fetch_optional(sql, params).await;
		if self.backend() == DatabaseBackend::Postgres && self.supports_pgvector_error_hints() {
			result.map_err(|error| {
				crate::backends::error::decorate_error_with_pgvector_context(error, context)
			})
		} else {
			result
		}
	}
}

/// Copyable capability for an ORM database connection.
///
/// A handle remains valid while at least one clone of its originating
/// [`DatabaseConnectionLease`] exists. Operations started after the last lease
/// drops return `DatabaseErrorKind::ConnectionHandleExpired`; operations that
/// already resolved the backend are allowed to finish.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DatabaseConnection {
	context_id: crate::orm::ExecutionContextId,
	slot: ConnectionSlot,
	generation: Generation,
	backend: DatabaseBackend,
}

/// RAII owner that keeps a database connection handle valid.
///
/// Retain this owner in standalone application or server-bootstrap state. The
/// handle returned by [`Self::handle`] may be copied into concurrent operations,
/// but no copied handle extends the lease lifetime.
#[derive(Clone)]
pub struct DatabaseConnectionLease {
	context_id: crate::orm::ExecutionContextId,
	registration: RegisteredConnection,
}

impl DatabaseConnectionLease {
	/// Registers a backend connection and owns its registry lifetime.
	pub fn register(owner: BackendsConnection) -> Result<Self> {
		Ok(Self {
			context_id: ExecutionContextId::next(),
			registration: connection_registry::register(owner)?,
		})
	}

	/// Returns the copyable ORM capability associated with this lease.
	pub fn handle(&self) -> DatabaseConnection {
		let (slot, generation, backend) = self.registration.handle_parts();
		DatabaseConnection {
			context_id: self.context_id,
			slot,
			generation,
			backend,
		}
	}
}

impl DatabaseConnection {
	fn resolve(self) -> Result<Arc<BackendsConnection>> {
		Ok(connection_registry::resolve(self.slot, self.generation)?)
	}

	/// Returns the event registry of this connection.
	///
	/// Every registered connection has one registry, created when the
	/// connection is registered. Listeners registered on it observe all work
	/// done through this connection, its transactions, and the sessions built
	/// on it.
	///
	/// # Errors
	///
	/// Returns `DatabaseErrorKind::ConnectionHandleExpired` when the lease that
	/// registered the connection has been dropped.
	pub fn event_registry(&self) -> Result<OrmEventRegistry> {
		let owner = self.resolve()?;
		owner
			.event_hooks()
			.cloned()
			.and_then(OrmEventRegistry::from_hooks)
			.ok_or_else(|| {
				DatabaseError::new(
					DatabaseErrorKind::Configuration,
					"The connection was registered without an ORM event registry",
				)
				.into()
			})
	}

	/// Performs the backend operation.
	pub fn backend(&self) -> DatabaseBackend {
		self.backend
	}

	/// Execute a SQL query and return a single row
	pub async fn query_one(&self, sql: &str, params: Vec<QueryValue>) -> Result<QueryRow> {
		let owner = self.resolve()?;
		let row = owner.fetch_one(sql, params).await?;
		Ok(QueryRow::from_backend_row(row))
	}

	/// Execute a SQL query and return an optional row
	pub async fn query_optional(
		&self,
		sql: &str,
		params: Vec<QueryValue>,
	) -> Result<Option<QueryRow>> {
		let owner = self.resolve()?;
		let row = owner.fetch_optional(sql, params).await?;
		Ok(row.map(QueryRow::from_backend_row))
	}

	/// Execute a SQL statement (INSERT, UPDATE, DELETE, etc.)
	pub async fn execute(&self, sql: &str, params: Vec<QueryValue>) -> Result<u64> {
		let owner = self.resolve()?;
		let result = owner.execute(sql, params).await?;
		Ok(result.rows_affected)
	}

	/// Execute a SQL query and return all rows
	pub async fn query(&self, sql: &str, params: Vec<QueryValue>) -> Result<Vec<QueryRow>> {
		let owner = self.resolve()?;
		let rows = owner.fetch_all(sql, params).await?;
		Ok(rows.into_iter().map(QueryRow::from_backend_row).collect())
	}

	async fn begin_atomic(&self) -> Result<AtomicTransaction> {
		let owner = self.resolve()?;
		let (executor, commit_rolled_back) = owner.begin_tracked().await?;
		Ok(AtomicTransaction::new(executor)
			.on_database(owner.atomic_scope_database())
			.with_commit_rolled_back(commit_rolled_back))
	}

	async fn begin_atomic_write(&self) -> Result<AtomicTransaction> {
		let owner = self.resolve()?;
		let (executor, commit_rolled_back) = owner.begin_write_tracked().await?;
		Ok(AtomicTransaction::new_write(executor)
			.on_database(owner.atomic_scope_database())
			.with_commit_rolled_back(commit_rolled_back))
	}

	async fn begin_atomic_with_isolation(
		&self,
		level: super::transaction::IsolationLevel,
	) -> Result<AtomicTransaction> {
		let owner = self.resolve()?;
		let (executor, commit_rolled_back) = owner
			.begin_with_isolation_tracked(level.to_backends_level())
			.await?;
		Ok(AtomicTransaction::new(executor)
			.on_database(owner.atomic_scope_database())
			.with_commit_rolled_back(commit_rolled_back))
	}

	/// Takes a PostgreSQL session-level advisory lock, waiting until it is granted.
	///
	/// See [`BackendsConnection::session_advisory_lock`] and
	/// [`AdvisoryLockGuard`](crate::backends::AdvisoryLockGuard) for the guard,
	/// backend support, and errors.
	#[cfg(feature = "postgres")]
	pub async fn session_advisory_lock(
		&self,
		key: &crate::backends::AdvisoryKey,
		mode: crate::backends::AdvisoryLockMode,
	) -> Result<crate::backends::AdvisoryLockGuard> {
		self.resolve()?.session_advisory_lock(key, mode).await
	}

	/// Takes a PostgreSQL session-level advisory lock only if it is free right now.
	///
	/// See [`BackendsConnection::try_session_advisory_lock`].
	#[cfg(feature = "postgres")]
	pub async fn try_session_advisory_lock(
		&self,
		key: &crate::backends::AdvisoryKey,
		mode: crate::backends::AdvisoryLockMode,
	) -> Result<Option<crate::backends::AdvisoryLockGuard>> {
		self.resolve()?.try_session_advisory_lock(key, mode).await
	}

	/// Waits up to `timeout` for a PostgreSQL session-level advisory lock.
	///
	/// See [`BackendsConnection::session_advisory_lock_timeout`].
	#[cfg(feature = "postgres")]
	pub async fn session_advisory_lock_timeout(
		&self,
		key: &crate::backends::AdvisoryKey,
		mode: crate::backends::AdvisoryLockMode,
		timeout: std::time::Duration,
	) -> Result<Option<crate::backends::AdvisoryLockGuard>> {
		self.resolve()?
			.session_advisory_lock_timeout(key, mode, timeout)
			.await
	}

	/// Runs a closure inside one dedicated transaction connection.
	///
	/// Successful callbacks commit the transaction. Callback errors roll it back,
	/// while a rollback failure takes precedence over the callback error.
	///
	/// The closure is an atomic scope. Work that should join the transaction
	/// must go through the transaction it receives, for example the
	/// `*_with_conn(transaction, ..)` forms. Work in the same task that reaches
	/// this database through the pool instead, such as `Manager::create` or a
	/// handle captured before this call, is a transaction escape: it is not
	/// rolled back with the transaction and can wait on the transaction's own
	/// locks. Escapes are handled by the process-wide
	/// [`TransactionEscapePolicy`](crate::backends::TransactionEscapePolicy),
	/// which logs them by default; wrap deliberate out-of-transaction work in
	/// [`independent`](crate::backends::independent).
	pub async fn atomic<F, T, E>(&self, f: F) -> std::result::Result<T, E>
	where
		F: for<'txn> std::ops::AsyncFnOnce(
				&'txn mut AtomicTransaction,
			) -> std::result::Result<T, E>,
		E: std::error::Error + From<reinhardt_core::exception::Error>,
	{
		let transaction = self.begin_atomic().await.map_err(E::from)?;
		transaction.run(f).await
	}

	/// Runs a closure in a transaction that acquires write intent before reading.
	pub async fn atomic_write<F, T, E>(&self, f: F) -> std::result::Result<T, E>
	where
		F: for<'txn> std::ops::AsyncFnOnce(
				&'txn mut AtomicTransaction,
			) -> std::result::Result<T, E>,
		E: std::error::Error + From<reinhardt_core::exception::Error>,
	{
		let transaction = self.begin_atomic_write().await.map_err(E::from)?;
		transaction.run(f).await
	}

	/// Runs a closure inside one dedicated transaction at the requested isolation level.
	pub async fn atomic_with_isolation<F, T, E>(
		&self,
		level: super::transaction::IsolationLevel,
		f: F,
	) -> std::result::Result<T, E>
	where
		F: for<'txn> std::ops::AsyncFnOnce(
				&'txn mut AtomicTransaction,
			) -> std::result::Result<T, E>,
		E: std::error::Error + From<reinhardt_core::exception::Error>,
	{
		let transaction = self
			.begin_atomic_with_isolation(level)
			.await
			.map_err(E::from)?;
		transaction.run(f).await
	}
}

#[async_trait]
impl OrmExecutor for DatabaseConnection {
	fn execution_context_id(&self) -> Option<crate::orm::ExecutionContextId> {
		self.resolve().ok().map(|_| self.context_id)
	}

	fn event_scope(&self) -> Option<EventScope> {
		let owner = self.resolve().ok()?;
		EventScope::from_hooks(owner.event_hooks().cloned(), 0)
			.map(|scope| scope.with_atomic_scope_database(owner.atomic_scope_database()))
	}

	async fn begin_write_unit(&mut self) -> Result<Box<dyn WriteUnit + '_>> {
		let owner = self.resolve()?;
		let executor = owner.begin_write_unreported().await?;
		// The unit is nested one level inside this connection's scope.
		Ok(Box::new(
			AtomicTransaction::new_write_unit(executor, 1)
				.on_database(owner.atomic_scope_database()),
		))
	}

	async fn execute_generated(
		&mut self,
		built: (String, reinhardt_query::Values),
		context: Option<crate::backends::error::PgvectorOperationKind>,
	) -> Result<QueryResult> {
		let (sql, values) = built;
		let values = super::execution::prepare_generated_values(values, self.backend())?;
		self.resolve()?
			.execute_generated((sql, values), context)
			.await
	}

	async fn fetch_one_generated(
		&mut self,
		built: (String, reinhardt_query::Values),
		context: Option<crate::backends::error::PgvectorOperationKind>,
	) -> Result<Row> {
		let (sql, values) = built;
		let values = super::execution::prepare_generated_values(values, self.backend())?;
		self.resolve()?
			.fetch_one_generated((sql, values), context)
			.await
	}

	async fn fetch_all_generated(
		&mut self,
		built: (String, reinhardt_query::Values),
		context: Option<crate::backends::error::PgvectorOperationKind>,
	) -> Result<Vec<Row>> {
		let (sql, values) = built;
		let values = super::execution::prepare_generated_values(values, self.backend())?;
		self.resolve()?
			.fetch_all_generated((sql, values), context)
			.await
	}

	async fn fetch_optional_generated(
		&mut self,
		built: (String, reinhardt_query::Values),
		context: Option<crate::backends::error::PgvectorOperationKind>,
	) -> Result<Option<Row>> {
		let (sql, values) = built;
		let values = super::execution::prepare_generated_values(values, self.backend())?;
		self.resolve()?
			.fetch_optional_generated((sql, values), context)
			.await
	}

	async fn execute_generated_in_savepoint(
		&mut self,
		built: (String, reinhardt_query::Values),
		context: Option<crate::backends::error::PgvectorOperationKind>,
	) -> Result<QueryResult> {
		OrmExecutor::execute_generated(self, built, context).await
	}

	async fn fetch_all_generated_in_savepoint(
		&mut self,
		built: (String, reinhardt_query::Values),
		context: Option<crate::backends::error::PgvectorOperationKind>,
	) -> Result<Vec<Row>> {
		OrmExecutor::fetch_all_generated(self, built, context).await
	}

	fn fetch_stream_generated<'a>(
		&'a mut self,
		built: (String, reinhardt_query::Values),
		chunk_size: usize,
		context: Option<crate::backends::error::PgvectorOperationKind>,
	) -> Result<RowStream<'a>> {
		let (sql, values) = built;
		let values = super::execution::prepare_generated_values(values, self.backend())?;
		let built = (sql, values);
		let owner = self.resolve()?;
		if !owner.supports_row_streaming() {
			return Err(DatabaseError::new(
				DatabaseErrorKind::Unsupported,
				"Row streaming is not supported by this database backend",
			)
			.into());
		}
		// Capture the resolved lease before returning; cursor creation borrows that
		// owner inside the stream and errors become items before driver execution.
		Ok(Box::pin(async_stream::stream! {
			let mut rows = match owner.fetch_stream_generated(built, chunk_size, context) {
				Ok(rows) => rows,
				Err(error) => { yield Err(error); return; }
			};
			while let Some(row) = rows.next().await { yield row; }
		}))
	}

	async fn fetch_optional_generated_with_context(
		&mut self,
		sql: &str,
		values: reinhardt_query::Values,
		context: Option<crate::backends::error::PgvectorOperationKind>,
	) -> Result<Option<Row>> {
		Ok(self
			.fetch_all_generated_with_context(sql, values, context)
			.await?
			.into_iter()
			.next())
	}

	async fn execute_generated_with_context(
		&mut self,
		sql: &str,
		values: reinhardt_query::Values,
		context: Option<crate::backends::error::PgvectorOperationKind>,
	) -> Result<QueryResult> {
		let values = super::execution::prepare_generated_values(values, self.backend())?;
		let owner = self.resolve()?;
		let result = owner
			.execute_generated((sql.to_owned(), values), context)
			.await;
		if self.backend() == DatabaseBackend::Postgres && self.supports_pgvector_error_hints() {
			result.map_err(|error| {
				crate::backends::error::decorate_error_with_pgvector_context(error, context)
			})
		} else {
			result
		}
	}

	async fn fetch_one_generated_with_context(
		&mut self,
		sql: &str,
		values: reinhardt_query::Values,
		context: Option<crate::backends::error::PgvectorOperationKind>,
	) -> Result<Row> {
		let values = super::execution::prepare_generated_values(values, self.backend())?;
		let owner = self.resolve()?;
		let result = owner
			.fetch_one_generated((sql.to_owned(), values), context)
			.await;
		if self.backend() == DatabaseBackend::Postgres && self.supports_pgvector_error_hints() {
			result.map_err(|error| {
				crate::backends::error::decorate_error_with_pgvector_context(error, context)
			})
		} else {
			result
		}
	}

	async fn fetch_all_generated_with_context(
		&mut self,
		sql: &str,
		values: reinhardt_query::Values,
		context: Option<crate::backends::error::PgvectorOperationKind>,
	) -> Result<Vec<Row>> {
		let values = super::execution::prepare_generated_values(values, self.backend())?;
		let owner = self.resolve()?;
		let result = owner
			.fetch_all_generated((sql.to_owned(), values), context)
			.await;
		if self.backend() == DatabaseBackend::Postgres && self.supports_pgvector_error_hints() {
			result.map_err(|error| {
				crate::backends::error::decorate_error_with_pgvector_context(error, context)
			})
		} else {
			result
		}
	}

	fn backend(&self) -> DatabaseBackend {
		self.resolve()
			.map(|owner| DatabaseBackend::from(owner.database_type()))
			.unwrap_or_else(|_| DatabaseConnection::backend(self))
	}

	fn supports_pgvector_error_hints(&self) -> bool {
		self.resolve()
			.is_ok_and(|owner| owner.supports_pgvector_error_hints())
	}

	fn is_cockroachdb(&self) -> bool {
		self.resolve().is_ok_and(|owner| owner.is_cockroachdb())
	}

	fn supports_get_or_create_race_recovery(&self) -> bool {
		true
	}

	async fn execute(&mut self, sql: &str, params: Vec<QueryValue>) -> Result<QueryResult> {
		let owner = self.resolve()?;
		owner.execute(sql, params).await
	}

	async fn execute_with_context(
		&mut self,
		sql: &str,
		params: Vec<QueryValue>,
		context: Option<crate::backends::error::PgvectorOperationKind>,
	) -> Result<QueryResult> {
		let owner = self.resolve()?;
		owner.execute_with_context(sql, params, context).await
	}

	async fn fetch_one(&mut self, sql: &str, params: Vec<QueryValue>) -> Result<Row> {
		let owner = self.resolve()?;
		owner.fetch_one(sql, params).await
	}

	async fn fetch_one_with_context(
		&mut self,
		sql: &str,
		params: Vec<QueryValue>,
		context: Option<crate::backends::error::PgvectorOperationKind>,
	) -> Result<Row> {
		let owner = self.resolve()?;
		owner.fetch_one_with_context(sql, params, context).await
	}

	async fn fetch_all(&mut self, sql: &str, params: Vec<QueryValue>) -> Result<Vec<Row>> {
		let owner = self.resolve()?;
		owner.fetch_all(sql, params).await
	}

	async fn fetch_all_with_context(
		&mut self,
		sql: &str,
		params: Vec<QueryValue>,
		context: Option<crate::backends::error::PgvectorOperationKind>,
	) -> Result<Vec<Row>> {
		let owner = self.resolve()?;
		owner.fetch_all_with_context(sql, params, context).await
	}

	fn fetch_stream<'a>(
		&'a mut self,
		sql: String,
		params: Vec<QueryValue>,
		chunk_size: usize,
	) -> Result<RowStream<'a>> {
		self.fetch_stream_with_context(sql, params, chunk_size, None)
	}

	fn fetch_stream_with_context<'a>(
		&'a mut self,
		sql: String,
		params: Vec<QueryValue>,
		chunk_size: usize,
		context: Option<crate::backends::error::PgvectorOperationKind>,
	) -> Result<RowStream<'a>> {
		let owner = self.resolve()?;
		if !owner.supports_row_streaming() {
			return Err(DatabaseError::new(
				DatabaseErrorKind::Unsupported,
				"Row streaming is not supported by this database backend",
			)
			.into());
		}
		Ok(Box::pin(async_stream::stream! {
			let rows = owner.fetch_stream_with_context(sql, params, chunk_size, context);
			let mut rows = match rows {
				Ok(rows) => rows,
				Err(error) => {
					yield Err(error);
					return;
				}
			};
			while let Some(row) = rows.next().await {
				yield row;
			}
		}))
	}

	async fn fetch_optional(&mut self, sql: &str, params: Vec<QueryValue>) -> Result<Option<Row>> {
		let owner = self.resolve()?;
		owner.fetch_optional(sql, params).await
	}

	async fn fetch_optional_with_context(
		&mut self,
		sql: &str,
		params: Vec<QueryValue>,
		context: Option<crate::backends::error::PgvectorOperationKind>,
	) -> Result<Option<Row>> {
		let owner = self.resolve()?;
		owner
			.fetch_optional_with_context(sql, params, context)
			.await
	}
}

/// Injectable implementation for DatabaseConnection
///
/// A `DatabaseConnection` handle must be registered in the DI context while its
/// `DatabaseConnectionLease` remains owned by server bootstrap.
///
/// # Example
///
/// ```rust,no_run
/// use reinhardt_db::{backends::DatabaseConnection as BackendsConnection, orm::DatabaseConnectionLease};
/// use reinhardt_di::InjectionContext;
///
/// # async fn example() {
/// let owner = BackendsConnection::connect_postgres("postgres://localhost/mydb").await.unwrap();
/// let lease = DatabaseConnectionLease::register(owner).unwrap();
/// let db = lease.handle();
///
/// // Then register it in the DI context as a singleton
/// let singleton_scope = reinhardt_di::SingletonScope::new();
/// let ctx = InjectionContext::builder(singleton_scope)
///     .singleton(db)
///     .build();
/// # }
/// ```
#[cfg(feature = "di")]
#[async_trait]
impl reinhardt_di::Injectable for DatabaseConnection {
	async fn inject(ctx: &reinhardt_di::InjectionContext) -> reinhardt_di::DiResult<Self> {
		if let Some(conn) = ctx.get_singleton::<Self>() {
			return Ok(*conn);
		}

		if let Some(conn) = ctx.get_request::<Self>() {
			return Ok(*conn);
		}

		Err(reinhardt_di::DiError::NotRegistered {
			type_name: std::any::type_name::<Self>().to_string(),
			hint: "Server bootstrap must register a DatabaseConnectionLease and inject its \
			       DatabaseConnection handle with InjectionContextBuilder::singleton()."
				.to_string(),
		})
	}

	async fn inject_uncached(ctx: &reinhardt_di::InjectionContext) -> reinhardt_di::DiResult<Self> {
		Self::inject(ctx).await
	}
}

#[cfg(test)]
mod tests {
	use std::sync::Arc;

	use async_trait::async_trait;
	use reinhardt_core::exception::Result;

	use super::{
		BackendsConnection, DatabaseBackend, DatabaseConnection, DatabaseConnectionLease,
		OrmExecutor, QueryRow,
	};
	use crate::backends::backend::DatabaseBackend as BackendsDatabaseBackend;
	use crate::backends::types::{DatabaseType, QueryResult, QueryValue, Row, TransactionExecutor};

	struct TestBackend;

	#[rstest::rstest]
	#[case(i32::MIN)]
	#[case(i32::MAX)]
	fn backend_int32_rows_preserve_json_numbers(#[case] value: i32) {
		// Arrange
		let mut row = Row::new();
		row.insert("value".to_owned(), QueryValue::from(value));

		// Act
		let query_row = QueryRow::from_backend_row(row);

		// Assert
		assert_eq!(query_row.data, serde_json::json!({"value": value}));
		assert_eq!(query_row.get::<i32>("value"), Some(value));
	}

	#[rstest::rstest]
	#[case::nullable_real(
		QueryValue::NullableFloatArray(vec![Some(f32::NAN), None, Some(f32::INFINITY), Some(f32::NEG_INFINITY), Some(1.5)]),
		serde_json::json!(["NaN", null, "inf", "-inf", 1.5]),
	)]
	#[case::nullable_double(
		QueryValue::NullableDoubleArray(vec![Some(f64::NAN), None, Some(f64::INFINITY), Some(f64::NEG_INFINITY), Some(1.5)]),
		serde_json::json!(["NaN", null, "inf", "-inf", 1.5]),
	)]
	#[case::real(
		QueryValue::FloatArray(vec![f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1.5]),
		serde_json::json!(["NaN", "inf", "-inf", 1.5]),
	)]
	#[case::double(
		QueryValue::DoubleArray(vec![f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 1.5]),
		serde_json::json!(["NaN", "inf", "-inf", 1.5]),
	)]
	fn non_finite_array_elements_do_not_become_json_null(
		#[case] value: QueryValue,
		#[case] expected: serde_json::Value,
	) {
		// Arrange
		let mut row = Row::new();
		row.insert("items".to_owned(), value);

		// Act
		let query_row = QueryRow::from_backend_row(row);

		// Assert
		assert_eq!(query_row.data["items"], expected);
		assert_eq!(query_row.get::<Vec<Option<f32>>>("items"), None);
		assert_eq!(query_row.get::<Vec<Option<f64>>>("items"), None);
	}

	#[test]
	#[cfg(feature = "pgvector")]
	fn backend_vector_rows_preserve_numeric_json_arrays() {
		let mut row = Row::new();
		row.insert(
			"embedding".to_owned(),
			QueryValue::Vector(Some(vec![1.0, 2.0, 3.0])),
		);

		let query_row = QueryRow::from_backend_row(row);

		assert_eq!(
			query_row.data["embedding"],
			serde_json::json!([1.0, 2.0, 3.0])
		);
	}

	#[async_trait]
	impl BackendsDatabaseBackend for TestBackend {
		fn database_type(&self) -> DatabaseType {
			DatabaseType::Sqlite
		}

		fn supports_pgvector_error_hints(&self) -> bool {
			true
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

		async fn execute(&self, _sql: &str, _params: Vec<QueryValue>) -> Result<QueryResult> {
			unreachable!()
		}

		async fn fetch_one(&self, _sql: &str, _params: Vec<QueryValue>) -> Result<Row> {
			unreachable!()
		}

		async fn fetch_all(&self, _sql: &str, _params: Vec<QueryValue>) -> Result<Vec<Row>> {
			unreachable!()
		}

		async fn fetch_optional(
			&self,
			_sql: &str,
			_params: Vec<QueryValue>,
		) -> Result<Option<Row>> {
			unreachable!()
		}

		async fn begin(&self) -> Result<Box<dyn TransactionExecutor>> {
			unreachable!()
		}

		fn as_any(&self) -> &dyn std::any::Any {
			self
		}
	}

	fn mock_backends_connection() -> BackendsConnection {
		BackendsConnection::new(Arc::new(TestBackend))
	}

	fn assert_connection_traits<T: Copy + Clone + Send + Sync + 'static>() {}

	fn consume_connection(_connection: DatabaseConnection) {}

	#[test]
	fn database_connection_is_a_copy_capability() {
		assert_connection_traits::<DatabaseConnection>();

		let lease = DatabaseConnectionLease::register(mock_backends_connection()).unwrap();
		let connection = lease.handle();
		consume_connection(connection);
		consume_connection(connection);
	}

	#[test]
	fn database_connection_reports_inner_backend_and_pgvector_capability() {
		let lease = DatabaseConnectionLease::register(mock_backends_connection()).unwrap();
		let connection = lease.handle();

		assert_eq!(OrmExecutor::backend(&connection), DatabaseBackend::Sqlite);
		assert!(OrmExecutor::supports_pgvector_error_hints(&connection));
	}

	#[test]
	fn test_database_backend_converts_each_database_type() {
		assert_eq!(
			DatabaseBackend::from(DatabaseType::Postgres),
			DatabaseBackend::Postgres
		);
		assert_eq!(
			DatabaseBackend::from(DatabaseType::Mysql),
			DatabaseBackend::MySql
		);
		assert_eq!(
			DatabaseBackend::from(DatabaseType::Sqlite),
			DatabaseBackend::Sqlite
		);
	}

	#[test]
	fn query_row_decodes_naive_timestamps_as_utc_rfc3339() {
		let timestamp = chrono::NaiveDate::from_ymd_opt(2026, 7, 29)
			.expect("the fixture date must be valid")
			.and_hms_opt(12, 34, 56)
			.expect("the fixture time must be valid");
		let mut backend_row = Row::new();
		backend_row.insert("applied".to_string(), QueryValue::NaiveTimestamp(timestamp));

		let row = QueryRow::from_backend_row(backend_row);

		assert_eq!(
			row.get::<chrono::DateTime<chrono::Utc>>("applied"),
			Some(timestamp.and_utc())
		);
	}

	#[cfg(feature = "sqlite")]
	#[tokio::test]
	async fn test_error_kind_for_missing_sqlite_column() {
		let owner = BackendsConnection::connect_sqlite("sqlite::memory:")
			.await
			.expect("the in-memory SQLite database must connect");
		let lease = DatabaseConnectionLease::register(owner).unwrap();
		let connection = lease.handle();
		connection
			.execute("CREATE TABLE records (id INTEGER PRIMARY KEY)", vec![])
			.await
			.expect("the fixture table must be created");

		let Err(error) = connection
			.query("SELECT missing_column FROM records", vec![])
			.await
		else {
			panic!("querying a missing column must fail");
		};

		assert_eq!(
			error.database_kind(),
			Some(crate::backends::DatabaseErrorKind::Query)
		);
	}

	#[cfg(feature = "sqlite")]
	#[tokio::test]
	async fn test_orm_executor_preserves_sqlite_query_result_metadata() {
		let owner = BackendsConnection::connect_sqlite("sqlite::memory:")
			.await
			.expect("the in-memory SQLite database must connect");
		let lease = DatabaseConnectionLease::register(owner).unwrap();
		let mut connection = lease.handle();

		let create_result = OrmExecutor::execute(
			&mut connection,
			"CREATE TABLE records (id INTEGER PRIMARY KEY, name TEXT NOT NULL)",
			vec![],
		)
		.await
		.expect("the fixture table must be created");
		assert_eq!(create_result.last_insert_id, None);

		let insert_result = OrmExecutor::execute(
			&mut connection,
			"INSERT INTO records (name) VALUES ('first')",
			vec![],
		)
		.await
		.expect("the fixture row must be inserted");

		assert_eq!(OrmExecutor::backend(&connection), DatabaseBackend::Sqlite);
		assert_eq!(insert_result.rows_affected, 1);
		assert_eq!(insert_result.last_insert_id, None);
	}

	#[cfg(feature = "sqlite")]
	#[tokio::test]
	async fn atomic_write_commits_success_and_rolls_back_failure() {
		let owner = BackendsConnection::connect_sqlite("sqlite::memory:")
			.await
			.expect("the in-memory SQLite database must connect");
		let lease = DatabaseConnectionLease::register(owner).unwrap();
		let connection = lease.handle();
		connection
			.execute(
				"CREATE TABLE records (id INTEGER PRIMARY KEY, name TEXT NOT NULL)",
				vec![],
			)
			.await
			.expect("create atomic-write fixture");

		connection
			.atomic_write(async |transaction| {
				assert!(transaction.has_write_intent());
				OrmExecutor::execute(
					transaction,
					"INSERT INTO records (name) VALUES (?)",
					vec![QueryValue::String("committed".to_owned())],
				)
				.await?;
				Ok::<_, reinhardt_core::exception::Error>(())
			})
			.await
			.expect("commit successful atomic write");
		let error = connection
			.atomic_write(async |transaction| {
				OrmExecutor::execute(
					transaction,
					"INSERT INTO records (name) VALUES (?)",
					vec![QueryValue::String("rolled back".to_owned())],
				)
				.await?;
				Err::<(), _>(reinhardt_core::exception::Error::Validation(
					"rollback requested".to_owned(),
				))
			})
			.await
			.expect_err("roll back failed atomic write");

		assert!(matches!(
			error,
			reinhardt_core::exception::Error::Validation(_)
		));
		let rows = connection
			.query("SELECT name FROM records ORDER BY id", vec![])
			.await
			.expect("read committed atomic-write rows");
		assert_eq!(rows.len(), 1);
		assert_eq!(rows[0].get::<String>("name").as_deref(), Some("committed"));
	}

	#[cfg(feature = "sqlite")]
	#[tokio::test]
	async fn test_query_optional_preserves_sqlite_backend_errors() {
		let owner = BackendsConnection::connect_sqlite("sqlite::memory:")
			.await
			.expect("the in-memory SQLite database must connect");
		let lease = DatabaseConnectionLease::register(owner).unwrap();
		let mut connection = lease.handle();
		OrmExecutor::execute(
			&mut connection,
			"CREATE TABLE records (id INTEGER PRIMARY KEY)",
			vec![],
		)
		.await
		.expect("the fixture table must be created");

		let error = match connection
			.query_optional("SELECT missing_column FROM records", vec![])
			.await
		{
			Err(error) => error,
			Ok(_) => panic!("an invalid optional query must preserve its backend error"),
		};

		assert_eq!(
			error.database_kind(),
			Some(crate::backends::DatabaseErrorKind::Query)
		);
	}
}
