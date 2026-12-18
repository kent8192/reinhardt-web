// Copyright 2024-2025 the reinhardt-db authors
//
// Licensed under the Apache License, Version 2.0 (the "License"); you may not use
// this file except in compliance with the License. You may obtain a copy of the
// License at
//
// Unless required by applicable law or agreed to in writing, software distributed under
// the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR CONDITIONS OF ANY
// KIND, either express or implied. See the License for the specific language governing
// permissions and limitations under the License.

//! ORM Session - SQLAlchemy-style database session with identity map and unit of work pattern
//!
//! This module provides a Session object that manages database operations with automatic
//! object tracking, identity mapping, and unit-of-work persistence.
//!
//! A session is built on a [`DatabaseConnection`]. It reads and flushes through
//! that connection, or through a caller-owned [`OrmExecutor`] passed to the
//! `*_with_connection` methods, so a read and the flush that follows it can
//! share one transaction. Rows are decoded from the backend's native values.

use crate::backends::types::{DatabaseType, RowLockCapabilities};
use crate::orm::FieldCodecError;
use crate::orm::connection::{DatabaseBackend, DatabaseConnection, OrmExecutor, QueryRow};
use crate::orm::field_codec::database_value_to_query_value;
use crate::orm::inspection::FieldInfo;
use crate::orm::manager::{
	build_delete_sql_checked, build_insert_sql_checked, build_select_sql_checked,
	build_update_sql_checked, model_query_value,
};
use crate::orm::model::Model;
use crate::orm::query::{OrmQuery, QuerySet};
use reinhardt_query::value::Value as RValue;
use reinhardt_query::{
	Alias, ColumnRef, Expr, ExprTrait, LockType, Query as RQuery, SelectStatement,
};
use serde_json::Value;
use std::any::TypeId;
use std::collections::{BTreeMap, HashMap, HashSet};

/// Session error types
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq)]
pub enum SessionError {
	/// Database error occurred
	DatabaseError(String),
	/// Object not found in session
	ObjectNotFound(String),
	/// Serialization/deserialization error
	SerializationError(String),
	/// Model database field codec error
	FieldCodec(FieldCodecError),
	/// Invalid state
	InvalidState(String),
	/// Flush operation error
	FlushError(String),
}

impl std::fmt::Display for SessionError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self {
			Self::DatabaseError(msg) => write!(f, "Database error: {}", msg),
			Self::ObjectNotFound(msg) => write!(f, "Object not found: {}", msg),
			Self::SerializationError(msg) => write!(f, "Serialization error: {}", msg),
			Self::FieldCodec(error) => write!(f, "Field codec error: {}", error),
			Self::InvalidState(msg) => write!(f, "Invalid state: {}", msg),
			Self::FlushError(msg) => write!(f, "Flush error: {}", msg),
		}
	}
}

impl std::error::Error for SessionError {
	fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
		match self {
			Self::FieldCodec(error) => Some(error),
			_ => None,
		}
	}
}

impl From<FieldCodecError> for SessionError {
	fn from(error: FieldCodecError) -> Self {
		Self::FieldCodec(error)
	}
}

/// Identity map entry storing tracked objects
struct IdentityEntry {
	/// The serialized object data
	data: Value,
	/// Canonical database field data used by type-erased flush processing.
	database_data: BTreeMap<String, crate::orm::DatabaseValue>,
	/// Type ID for runtime type checking
	type_id: TypeId,
	/// Model field metadata used by type-erased flush processing
	field_metadata: Vec<FieldInfo>,
	/// Rust model field name for the primary key.
	primary_key_field: String,
	/// Resolved database column name for the primary key.
	primary_key_column: String,
	/// Physical columns and typed values that identify the tracked row.
	primary_key_filters: Vec<(String, crate::orm::DatabaseValue)>,
	/// Nullable JSON fields whose model value is `None` and must be written as SQL NULL.
	sql_null_json_fields: HashSet<String>,
	/// Database-generated columns that must be omitted from INSERT/UPDATE writes.
	generated_fields: HashSet<String>,
	/// Whether the object must be inserted even when it has an assigned primary key.
	is_new: bool,
	/// Whether the object has been modified
	// Allow dead_code: dirty tracking flag set internally, read by future flush/commit logic
	#[allow(dead_code)]
	is_dirty: bool,
}

/// SQLAlchemy-style ORM session with identity map and unit of work.
///
/// A session tracks objects and writes them with [`Self::flush`], but it does
/// not own a database transaction. Use [`super::DatabaseConnection::atomic`]
/// for atomic ORM operations and discard or recreate a session when tracked
/// state must be abandoned.
#[derive(Clone)]
struct PendingDelete {
	table_name: &'static str,
	primary_key_filters: Vec<(String, crate::orm::DatabaseValue)>,
}

/// SQLAlchemy-style ORM session with identity map and unit of work
///
/// # Examples
///
/// ```no_run
/// use reinhardt_db::orm::session::Session;
/// use reinhardt_db::orm::manager::get_connection;
///
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// let connection = get_connection().await?;
/// let session = Session::new(connection);
///
/// // Session is ready for use
/// # Ok(())
/// # }
/// ```
pub struct Session {
	/// Connection the session reads and flushes through by default.
	connection: DatabaseConnection,
	/// Identity map: tracks objects by type and primary key
	identity_map: HashMap<String, IdentityEntry>,
	/// Set of object keys that have been modified
	dirty_objects: HashSet<String>,
	/// Objects marked for deletion with canonical primary-key carriers.
	deleted_objects: HashMap<String, PendingDelete>,
	/// Whether session is closed
	is_closed: bool,
	/// Counter for generating temporary keys for new objects
	new_object_counter: usize,
	/// Generated IDs from the last flush operation (table_name, generated_id)
	last_generated_ids: Vec<(String, i64)>,
}

impl Session {
	/// Create a new session that reads and flushes through `connection`
	///
	/// # Examples
	///
	/// ```no_run
	/// use reinhardt_db::orm::session::Session;
	/// use reinhardt_db::orm::manager::get_connection;
	///
	/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
	/// let connection = get_connection().await?;
	/// let session = Session::new(connection);
	/// # Ok(())
	/// # }
	/// ```
	pub fn new(connection: DatabaseConnection) -> Self {
		Self {
			connection,
			identity_map: HashMap::new(),
			dirty_objects: HashSet::new(),
			deleted_objects: HashMap::new(),
			is_closed: false,
			new_object_counter: 0,
			last_generated_ids: Vec::new(),
		}
	}

	/// Add an object to the session for tracking
	///
	/// Objects with a primary key will be tracked for UPDATE operations.
	/// Objects without a primary key (None) will be tracked for INSERT operations.
	///
	/// # Examples
	///
	/// ```no_run
	/// use reinhardt_db::orm::session::Session;
	/// use reinhardt_db::orm::Model;
	/// use serde::{Serialize, Deserialize};
	/// use reinhardt_db::orm::manager::get_connection;
	///
	/// #[derive(Serialize, Deserialize, Clone)]
	/// struct User {
	///     id: Option<i64>,
	///     name: String,
	/// }
	///
	/// # #[derive(Clone)]
	/// # struct UserFields;
	/// # impl reinhardt_db::orm::FieldSelector for UserFields {
	/// #     fn with_alias(self, _alias: &str) -> Self { self }
	/// # }
	/// #
	/// impl Model for User {
	///     type PrimaryKey = i64;
	/// #     type Fields = UserFields;
	/// #     type Objects = reinhardt_db::orm::Manager<Self>;
	///     fn table_name() -> &'static str { "users" }
	/// #     fn new_fields() -> Self::Fields { UserFields }
	///     fn primary_key(&self) -> Option<Self::PrimaryKey> { self.id }
	///     fn set_primary_key(&mut self, value: Self::PrimaryKey) { self.id = Some(value); }
	/// }
	///
	/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
	/// let connection = get_connection().await?;
	/// let mut session = Session::new(connection);
	///
	/// // Add existing object with PK (for UPDATE)
	/// let user = User { id: Some(1), name: "Alice".to_string() };
	/// session.add(user).await?;
	///
	/// // Add new object without PK (for INSERT)
	/// let new_user = User { id: None, name: "Bob".to_string() };
	/// session.add(new_user).await?;
	/// # Ok(())
	/// # }
	/// ```
	pub async fn add<T: Model + 'static>(&mut self, obj: T) -> Result<(), SessionError> {
		let is_new = obj.primary_key().is_none()
			|| (T::primary_key_uses_zero_sentinel()
				&& obj
					.primary_key()
					.is_some_and(|primary_key| primary_key.to_string() == "0"));
		self.add_with_state(obj, is_new).await
	}

	/// Add an object as a new row, including objects with an assigned primary key.
	pub async fn add_new<T: Model + 'static>(&mut self, obj: T) -> Result<(), SessionError> {
		self.add_with_state(obj, true).await
	}

	async fn add_with_state<T: Model + 'static>(
		&mut self,
		obj: T,
		is_new: bool,
	) -> Result<(), SessionError> {
		self.check_closed()?;
		let has_generated_primary_key = T::primary_key_uses_zero_sentinel()
			&& obj
				.primary_key()
				.is_some_and(|primary_key| primary_key.to_string() == "0");

		// Generate key based on whether object has a primary key
		let key = match obj.primary_key().filter(|_| !has_generated_primary_key) {
			Some(pk) => {
				// Existing object with PK - use standard key format
				format!("{}:{}", T::table_name(), pk)
			}
			None => {
				// New object without PK - use temporary key format
				let counter = self.new_object_counter;
				self.new_object_counter += 1;
				format!("{}:__new__{}", T::table_name(), counter)
			}
		};

		let data = serde_json::to_value(&obj)
			.map_err(|e| SessionError::SerializationError(e.to_string()))?;
		let database_data = encode_model_database_data(&obj)?;
		let field_metadata = T::field_metadata();
		let primary_key_filters = if obj.primary_key().is_some() && !has_generated_primary_key {
			primary_key_filters_for_model::<T>(&field_metadata, &database_data)?
		} else {
			Vec::new()
		};
		let primary_key_field = T::primary_key_field().to_string();
		let primary_key_column = primary_key_field_info(&field_metadata, T::primary_key_field())
			.and_then(|field| field.db_column.clone())
			.unwrap_or_else(|| primary_key_field.clone());
		let sql_null_json_fields = field_metadata
			.iter()
			.filter(|field| {
				field.nullable && is_structured_field(field) && obj.field_is_none(&field.name)
			})
			.map(|field| field.name.clone())
			.collect();

		self.identity_map.insert(
			key.clone(),
			IdentityEntry {
				data,
				database_data,
				type_id: TypeId::of::<T>(),
				field_metadata,
				primary_key_field,
				primary_key_column,
				primary_key_filters,
				sql_null_json_fields,
				generated_fields: T::generated_field_names()
					.iter()
					.map(|field| (*field).to_string())
					.collect(),
				is_new,
				is_dirty: true,
			},
		);

		self.dirty_objects.insert(key);

		Ok(())
	}

	/// Get an object by primary key
	///
	/// On an identity-map miss, the logical key is encoded with
	/// [`Model::primary_key_database_value`] and bound as a query parameter.
	/// Codec errors are returned before database access; identity-map entries
	/// remain keyed by the logical key.
	///
	/// # Examples
	///
	/// ```no_run
	/// use reinhardt_db::orm::session::Session;
	/// use reinhardt_db::orm::Model;
	/// use serde::{Serialize, Deserialize};
	/// use reinhardt_db::orm::manager::get_connection;
	///
	/// #[derive(Serialize, Deserialize, Clone)]
	/// struct User {
	///     id: Option<i64>,
	///     name: String,
	/// }
	///
	/// # #[derive(Clone)]
	/// # struct UserFields;
	/// # impl reinhardt_db::orm::FieldSelector for UserFields {
	/// #     fn with_alias(self, _alias: &str) -> Self { self }
	/// # }
	/// #
	/// impl Model for User {
	///     type PrimaryKey = i64;
	/// #     type Fields = UserFields;
	/// #     type Objects = reinhardt_db::orm::Manager<Self>;
	///     fn table_name() -> &'static str { "users" }
	/// #     fn new_fields() -> Self::Fields { UserFields }
	///     fn primary_key(&self) -> Option<Self::PrimaryKey> { self.id }
	///     fn set_primary_key(&mut self, value: Self::PrimaryKey) { self.id = Some(value); }
	/// }
	///
	/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
	/// let connection = get_connection().await?;
	/// let mut session = Session::new(connection);
	///
	/// let user: Option<User> = session.get(1).await?;
	/// # Ok(())
	/// # }
	/// ```
	pub async fn get<T: Model + 'static>(
		&mut self,
		id: T::PrimaryKey,
	) -> Result<Option<T>, SessionError> {
		self.check_closed()?;

		let key = format!("{}:{}", T::table_name(), id);

		// Check identity map first
		if let Some(entry) = self.identity_map.get(&key) {
			if entry.type_id != TypeId::of::<T>() {
				return Err(SessionError::InvalidState(
					"Type mismatch in identity map".to_string(),
				));
			}

			let json_null_fields = json_null_fields_for_data(
				&entry.data,
				&entry.field_metadata,
				&entry.sql_null_json_fields,
			);
			let obj: T =
				super::json::deserialize_model_value(entry.data.clone(), &json_null_fields)
					.map_err(|e| SessionError::SerializationError(e.to_string()))?;

			return Ok(Some(obj));
		}

		// Query database if not in identity map
		// Use field_metadata() to build the query and map results
		let field_metadata = T::field_metadata();
		if field_metadata.is_empty() {
			// No field metadata available - model might not use derive(Model) macro
			// Return None as we cannot query without field information
			return Ok(None);
		}

		let pk_field = primary_key_field_info(&field_metadata, T::primary_key_field());
		let pk_column = pk_field
			.and_then(|field| field.db_column.as_deref())
			.unwrap_or_else(|| {
				pk_field.map_or(T::primary_key_field(), |field| field.name.as_str())
			});
		let mut select_query = RQuery::select();
		select_query
			.column(ColumnRef::Asterisk)
			.from(Alias::new(T::table_name()));
		let primary_key = database_value_to_query_value(T::primary_key_database_value(&id)?);
		select_query.and_where(Expr::col(Alias::new(pk_column)).eq(Expr::val(primary_key)));

		let mut connection = self.connection;
		let built = build_select_sql_checked(
			&select_query,
			connection.backend(),
			connection.is_cockroachdb(),
		)
		.map_err(|error| SessionError::DatabaseError(error.to_string()))?;
		let Some(row) = connection
			.fetch_optional_generated(built, None)
			.await
			.map_err(|error| {
				SessionError::DatabaseError(format!("Failed to query database: {error}"))
			})?
		else {
			return Ok(None);
		};
		let row = QueryRow::from_backend_row(row);
		let obj: T = row.deserialize_model().map_err(SessionError::FieldCodec)?;
		let sql_null_json_fields = sql_null_structured_fields(&row, &field_metadata);

		// Add to identity map
		let obj_data = serde_json::to_value(&obj)
			.map_err(|e| SessionError::SerializationError(e.to_string()))?;
		let database_data = encode_model_database_data(&obj)?;
		let primary_key_filters =
			primary_key_filters_for_model::<T>(&field_metadata, &database_data)?;

		self.identity_map.insert(
			key.clone(),
			IdentityEntry {
				data: obj_data,
				database_data,
				type_id: TypeId::of::<T>(),
				field_metadata: field_metadata.clone(),
				primary_key_field: T::primary_key_field().to_string(),
				primary_key_column: primary_key_field_info(&field_metadata, T::primary_key_field())
					.and_then(|field| field.db_column.clone())
					.unwrap_or_else(|| T::primary_key_field().to_string()),
				primary_key_filters,
				sql_null_json_fields,
				generated_fields: T::generated_field_names()
					.iter()
					.map(|field| (*field).to_string())
					.collect(),
				is_new: false,
				is_dirty: false,
			},
		);

		Ok(Some(obj))
	}

	/// Get all objects of a given type from the database
	///
	/// # Examples
	///
	/// ```no_run
	/// use reinhardt_db::orm::session::Session;
	/// use reinhardt_db::orm::Model;
	/// use serde::{Serialize, Deserialize};
	/// use reinhardt_db::orm::manager::get_connection;
	///
	/// #[derive(Serialize, Deserialize, Clone)]
	/// struct User {
	///     id: Option<i64>,
	///     name: String,
	/// }
	///
	/// # #[derive(Clone)]
	/// # struct UserFields;
	/// # impl reinhardt_db::orm::FieldSelector for UserFields {
	/// #     fn with_alias(self, _alias: &str) -> Self { self }
	/// # }
	/// #
	/// impl Model for User {
	///     type PrimaryKey = i64;
	/// #     type Fields = UserFields;
	/// #     type Objects = reinhardt_db::orm::Manager<Self>;
	///     fn table_name() -> &'static str { "users" }
	/// #     fn new_fields() -> Self::Fields { UserFields }
	///     fn primary_key(&self) -> Option<Self::PrimaryKey> { self.id }
	///     fn set_primary_key(&mut self, value: Self::PrimaryKey) { self.id = Some(value); }
	/// }
	///
	/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
	/// let connection = get_connection().await?;
	/// let mut session = Session::new(connection);
	///
	/// let users: Vec<User> = session.list_all().await?;
	/// # Ok(())
	/// # }
	/// ```
	pub async fn list_all<T: Model + 'static>(&self) -> Result<Vec<T>, SessionError> {
		self.list(&QuerySet::<T>::new()).await
	}

	/// Execute a model-shaped [`QuerySet`] through this session's connection.
	///
	/// Unlike the global query-set execution helpers, this method always uses
	/// the connection the session was built on. It is therefore suitable for
	/// request-scoped queries whose connection is selected by the caller.
	pub async fn list<T>(&self, queryset: &QuerySet<T>) -> Result<Vec<T>, SessionError>
	where
		T: Model + serde::de::DeserializeOwned + 'static,
	{
		queryset
			.ensure_not_locking_without_transaction()
			.map_err(|error| SessionError::DatabaseError(error.to_string()))?;
		self.check_closed()?;
		let mut connection = self.connection;
		self.list_with_connection(queryset, &mut connection).await
	}

	/// Execute a model-shaped [`QuerySet`] through a caller-owned executor.
	///
	/// The executor may be a transaction, keeping the read on the same
	/// database transaction as a subsequent [`Self::flush_with_connection`].
	pub async fn list_with_connection<T, E>(
		&self,
		queryset: &QuerySet<T>,
		connection: &mut E,
	) -> Result<Vec<T>, SessionError>
	where
		T: Model + serde::de::DeserializeOwned + 'static,
		E: OrmExecutor + ?Sized,
	{
		self.list_with_connection_inner(queryset, connection, false)
			.await
	}

	/// Execute a model-shaped [`QuerySet`] and lock matching rows until the
	/// caller-owned transaction completes.
	pub async fn list_with_connection_for_update<T, E>(
		&self,
		queryset: &QuerySet<T>,
		connection: &mut E,
	) -> Result<Vec<T>, SessionError>
	where
		T: Model + serde::de::DeserializeOwned + 'static,
		E: OrmExecutor + ?Sized,
	{
		self.list_with_connection_inner(queryset, connection, true)
			.await
	}

	async fn list_with_connection_inner<T, E>(
		&self,
		queryset: &QuerySet<T>,
		connection: &mut E,
		lock_rows: bool,
	) -> Result<Vec<T>, SessionError>
	where
		T: Model + serde::de::DeserializeOwned + 'static,
		E: OrmExecutor + ?Sized,
	{
		self.check_closed()?;
		let fields = T::field_metadata();
		if fields.is_empty() {
			return Ok(Vec::new());
		}
		if queryset.is_empty_result() {
			return Ok(Vec::new());
		}

		let backend = connection.backend();
		let (database_type, capabilities) = match backend {
			DatabaseBackend::Postgres => (DatabaseType::Postgres, RowLockCapabilities::postgres()),
			// The ORM executor does not identify MySQL versus MariaDB or expose
			// the server version. Keep the portable unqualified `FOR UPDATE` form
			// until the connection can report whether explicit lock targets exist.
			DatabaseBackend::MySql => (
				DatabaseType::Mysql,
				RowLockCapabilities {
					targets: false,
					..RowLockCapabilities::mysql()
				},
			),
			DatabaseBackend::Sqlite => (DatabaseType::Sqlite, RowLockCapabilities::unsupported()),
		};
		queryset
			.validate_select_for_update(capabilities, database_type)
			.map_err(|error| SessionError::DatabaseError(error.to_string()))?;
		if lock_rows && !capabilities.update {
			return Err(SessionError::DatabaseError(
				"SELECT FOR UPDATE is not supported by this backend or server version".to_owned(),
			));
		}
		if lock_rows && backend == DatabaseBackend::Postgres && queryset.has_right_join() {
			return Err(SessionError::DatabaseError(
				"SELECT FOR UPDATE does not support RIGHT JOIN mutation scopes on PostgreSQL"
					.to_owned(),
			));
		}
		if lock_rows {
			queryset
				.validate_row_lock_source()
				.map_err(|error| SessionError::DatabaseError(error.to_string()))?;
		}

		let mut locked_queryset = queryset.clone();
		if lock_rows {
			locked_queryset.lock_scope_subqueries();
		}
		let mut statement = locked_queryset
			.build_full_model_select_statement_for_backend(database_type)
			.map_err(|error| SessionError::DatabaseError(error.to_string()))?;
		let root_alias = locked_queryset.root_alias().to_owned();
		if lock_rows {
			if backend == DatabaseBackend::Postgres {
				self.lock_nullable_relation_rows(&locked_queryset, &statement, connection)
					.await?;
			}
			statement.clear_distinct();
			statement.lock(LockType::Update);
			if capabilities.targets {
				let mut lock_tables = vec![Alias::new(root_alias)];
				lock_tables.extend(
					locked_queryset
						.inner_relation_aliases_for_lock()
						.into_iter()
						.map(Alias::new),
				);
				statement.lock_tables(lock_tables);
			}
		}
		let context = super::execution::pgvector_context_for_select(&statement);
		let built = build_select_sql_checked(&statement, backend, connection.is_cockroachdb())
			.map_err(|error| SessionError::DatabaseError(error.to_string()))?;
		let rows = connection
			.fetch_all_generated(built, context)
			.await
			.map_err(|error| SessionError::DatabaseError(error.to_string()))?;
		rows.into_iter()
			.map(|row| {
				QueryRow::from_backend_row(row)
					.deserialize_model::<T>()
					.map_err(SessionError::FieldCodec)
			})
			.collect()
	}

	async fn lock_nullable_relation_rows<T, E>(
		&self,
		queryset: &QuerySet<T>,
		source_statement: &SelectStatement,
		connection: &mut E,
	) -> Result<(), SessionError>
	where
		T: Model + serde::de::DeserializeOwned + 'static,
		E: OrmExecutor + ?Sized,
	{
		for (table, alias, column) in queryset.nullable_filter_relations_for_lock() {
			let mut subquery = source_statement.clone();
			subquery.clear_selects();
			subquery.column((Alias::new(&alias), Alias::new(&column)));

			// Lock nullable relation rows through a single-table statement so the
			// backend never applies FOR UPDATE to the nullable side of an outer join.
			let mut statement = RQuery::select();
			statement
				.column(ColumnRef::table_asterisk(Alias::new(&alias)))
				.from_as(Alias::new(&table), Alias::new(&alias))
				.and_where(
					Expr::col((Alias::new(&alias), Alias::new(&column))).in_subquery(subquery),
				)
				.lock(LockType::Update);
			let built = build_select_sql_checked(
				&statement,
				connection.backend(),
				connection.is_cockroachdb(),
			)
			.map_err(|error| SessionError::DatabaseError(error.to_string()))?;
			connection
				.fetch_all_generated(built, None)
				.await
				.map_err(|error| SessionError::DatabaseError(error.to_string()))?;
		}

		Ok(())
	}

	/// Create a query for the given model type
	///
	/// # Examples
	///
	/// ```no_run
	/// use reinhardt_db::orm::session::Session;
	/// use reinhardt_db::orm::Model;
	/// use serde::{Serialize, Deserialize};
	/// use reinhardt_db::orm::manager::get_connection;
	///
	/// #[derive(Serialize, Deserialize, Clone)]
	/// struct User {
	///     id: Option<i64>,
	///     name: String,
	/// }
	///
	/// # #[derive(Clone)]
	/// # struct UserFields;
	/// # impl reinhardt_db::orm::FieldSelector for UserFields {
	/// #     fn with_alias(self, _alias: &str) -> Self { self }
	/// # }
	/// #
	/// impl Model for User {
	///     type PrimaryKey = i64;
	/// #     type Fields = UserFields;
	/// #     type Objects = reinhardt_db::orm::Manager<Self>;
	///     fn table_name() -> &'static str { "users" }
	/// #     fn new_fields() -> Self::Fields { UserFields }
	///     fn primary_key(&self) -> Option<Self::PrimaryKey> { self.id }
	///     fn set_primary_key(&mut self, value: Self::PrimaryKey) { self.id = Some(value); }
	/// }
	///
	/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
	/// let connection = get_connection().await?;
	/// let session = Session::new(connection);
	///
	/// let query = session.query::<User>();
	/// # Ok(())
	/// # }
	/// ```
	pub fn query<T: Model>(&self) -> OrmQuery {
		OrmQuery::new()
	}

	/// Flush all pending changes to the database
	///
	/// # Examples
	///
	/// ```no_run
	/// use reinhardt_db::orm::session::Session;
	/// use reinhardt_db::orm::manager::get_connection;
	///
	/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
	/// let connection = get_connection().await?;
	/// let mut session = Session::new(connection);
	///
	/// // Add/modify objects...
	/// session.flush().await?;
	/// # Ok(())
	/// # }
	/// ```
	pub async fn flush(&mut self) -> Result<(), SessionError> {
		self.check_closed()?;
		let mut connection = self.connection;
		self.flush_with_connection(&mut connection).await
	}

	/// Flush tracked changes through a caller-owned executor.
	///
	/// The executor may be a transaction, keeping the writes on the same
	/// database transaction as a preceding [`Self::list_with_connection`].
	pub async fn flush_with_connection<E>(&mut self, connection: &mut E) -> Result<(), SessionError>
	where
		E: OrmExecutor,
	{
		self.check_closed()?;

		// Clear any previously generated IDs
		self.last_generated_ids.clear();

		let backend = connection.backend();
		let is_cockroachdb = connection.is_cockroachdb();

		// Process dirty objects (INSERT/UPDATE)
		for key in &self.dirty_objects.clone() {
			if let Some(entry) = self.identity_map.get(key) {
				// Parse the identity key to get table name and primary key
				let Some((table_name, _identity)) = key.split_once(':') else {
					continue;
				};
				let primary_key_field = entry.primary_key_field.clone();
				let primary_key_column = entry.primary_key_column.clone();

				{
					let obj = &entry.database_data;
					if !entry.is_new {
						// UPDATE existing record
						let mut update_stmt =
							RQuery::update().table(Alias::new(table_name)).to_owned();
						let mut has_update_values = false;

						// Set all columns except primary key and auto-managed datetime fields
						for (col_name, col_value) in obj {
							if col_name == &primary_key_field {
								continue;
							}
							let field_info = find_field_info(&entry.field_metadata, col_name);
							let column_name = flush_column_name(col_name, field_info);
							if should_skip_flush_column(col_name, column_name, field_info) {
								continue;
							}
							if entry.generated_fields.contains(col_name) {
								continue;
							}
							// Skip null auto-managed datetime fields to let database defaults remain.
							if matches!(col_value, crate::orm::DatabaseValue::Null)
								&& is_auto_managed_datetime_column(col_name, column_name)
							{
								continue;
							}
							update_stmt.value(
								Alias::new(column_name),
								model_query_value(col_value.clone(), Some(backend))?,
							);
							has_update_values = true;
						}

						if !has_update_values {
							continue;
						}

						// Add WHERE clauses for every primary-key component.
						for (column, value) in &entry.primary_key_filters {
							update_stmt.and_where(
								Expr::col(Alias::new(column))
									.eq(Expr::val(database_value_to_query_value(value.clone()))),
							);
						}

						let built = build_update_sql_checked(&update_stmt, backend, is_cockroachdb)
							.map_err(|error| SessionError::FlushError(error.to_string()))?;
						execute_flush_statement(connection, built).await?;
					} else {
						// INSERT new record
						let mut insert_stmt = RQuery::insert()
							.into_table(Alias::new(table_name))
							.to_owned();

						let mut columns = Vec::new();
						let mut values_vec: Vec<RValue> = Vec::new();

						for (col_name, col_value) in obj {
							let field_info = find_field_info(&entry.field_metadata, col_name);
							let column_name = flush_column_name(col_name, field_info);
							let is_assigned_primary_key = entry
								.primary_key_filters
								.iter()
								.any(|(column, _)| column == column_name);
							if (col_name == &primary_key_field
								|| should_skip_flush_column(col_name, column_name, field_info))
								&& !is_assigned_primary_key
							{
								continue;
							}
							if entry.generated_fields.contains(col_name) {
								continue;
							}
							// Skip null datetime fields to let database DEFAULT apply
							// (e.g., created_at, updated_at with DEFAULT CURRENT_TIMESTAMP)
							if matches!(col_value, crate::orm::DatabaseValue::Null)
								&& is_auto_managed_datetime_column(col_name, column_name)
							{
								continue;
							}
							columns.push(Alias::new(column_name));
							values_vec.push(model_query_value(col_value.clone(), Some(backend))?);
						}

						if columns.is_empty() {
							return Err(SessionError::FlushError(format!(
								"Cannot insert {table_name} because no writable fields remain after filtering generated and defaulted columns"
							)));
						}

						insert_stmt.columns(columns);
						insert_stmt.values(values_vec).map_err(|e| {
							SessionError::FlushError(format!(
								"Failed to build INSERT values: {}",
								e
							))
						})?;

						// Add RETURNING clause for PostgreSQL to get generated ID
						if backend == DatabaseBackend::Postgres {
							insert_stmt.returning_col(Alias::new(&primary_key_column));
						}

						let built = build_insert_sql_checked(&insert_stmt, backend, is_cockroachdb)
							.map_err(|error| SessionError::FlushError(error.to_string()))?;

						// Execute and get generated ID if available
						if backend == DatabaseBackend::Postgres {
							let row = connection
								.fetch_one_generated(built, None)
								.await
								.map_err(|error| SessionError::FlushError(error.to_string()))?;
							// Extract the generated ID
							let generated_id: i64 = QueryRow::from_backend_row(row)
								.get(&primary_key_column)
								.ok_or_else(|| {
									SessionError::FlushError(format!(
										"Failed to extract ID from column {primary_key_column}"
									))
								})?;

							// Track the generated ID for retrieval after flush
							self.last_generated_ids
								.push((table_name.to_string(), generated_id));

							// Update the identity map
							self.update_identity_map_with_generated_id(
								key,
								table_name,
								&primary_key_field,
								generated_id,
							)?;
						} else {
							execute_flush_statement(connection, built).await?;
						}
					}
				}
			}
		}

		self.dirty_objects.clear();

		// Process deleted objects (DELETE)
		for (key, pending) in self.deleted_objects.clone() {
			// Build DELETE statement
			let mut delete_stmt = RQuery::delete()
				.from_table(Alias::new(pending.table_name))
				.to_owned();

			for (column, value) in &pending.primary_key_filters {
				delete_stmt.and_where(
					Expr::col(Alias::new(column))
						.eq(Expr::val(database_value_to_query_value(value.clone()))),
				);
			}

			let built = build_delete_sql_checked(&delete_stmt, backend, is_cockroachdb)
				.map_err(|error| SessionError::FlushError(error.to_string()))?;
			execute_flush_statement(connection, built).await?;

			// Remove from identity map
			self.identity_map.remove(&key);
		}

		self.deleted_objects.clear();

		Ok(())
	}

	/// Update identity map with generated ID from RETURNING clause
	///
	/// This method is called after executing an INSERT with RETURNING clause
	/// to update the identity map entry with the generated primary key value.
	///
	/// # Arguments
	///
	/// * `old_key` - The current identity key (e.g., "table_name:null")
	/// * `table_name` - The name of the table
	/// * `generated_id` - The generated primary key value from the database
	fn update_identity_map_with_generated_id(
		&mut self,
		old_key: &str,
		table_name: &str,
		primary_key_field: &str,
		generated_id: i64,
	) -> Result<(), SessionError> {
		if let Some(mut entry) = self.identity_map.remove(old_key) {
			// JSON update
			if let Some(obj) = entry.data.as_object_mut() {
				obj.insert(
					primary_key_field.to_string(),
					serde_json::Value::from(generated_id),
				);
			}
			entry.database_data.insert(
				primary_key_field.to_string(),
				crate::orm::DatabaseValue::I64(generated_id),
			);
			entry.primary_key_filters = vec![(
				entry.primary_key_column.clone(),
				crate::orm::DatabaseValue::I64(generated_id),
			)];

			entry.is_new = false;
			entry.is_dirty = false;
			let new_key = format!("{}:{}", table_name, generated_id);
			self.identity_map.insert(new_key, entry);
			self.dirty_objects.remove(old_key);

			Ok(())
		} else {
			Err(SessionError::InvalidState(
				"Entry not found in identity map".to_string(),
			))
		}
	}

	/// Get the IDs generated during the last flush operation
	///
	/// Returns a slice of (table_name, generated_id) tuples for all objects
	/// that were inserted with auto-generated primary keys during the last flush.
	///
	/// # Examples
	///
	/// ```no_run
	/// use reinhardt_db::orm::session::Session;
	/// use reinhardt_db::orm::manager::get_connection;
	///
	/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
	/// let connection = get_connection().await?;
	/// let mut session = Session::new(connection);
	///
	/// // ... add objects and flush ...
	///
	/// // Get the generated IDs
	/// for (table_name, id) in session.get_generated_ids() {
	///     println!("Generated ID {} for table {}", id, table_name);
	/// }
	/// # Ok(())
	/// # }
	/// ```
	pub fn get_generated_ids(&self) -> &[(String, i64)] {
		&self.last_generated_ids
	}

	/// Close the session
	///
	/// # Examples
	///
	/// ```no_run
	/// use reinhardt_db::orm::session::Session;
	/// use reinhardt_db::orm::manager::get_connection;
	///
	/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
	/// let connection = get_connection().await?;
	/// let mut session = Session::new(connection);
	///
	/// session.close().await?;
	/// # Ok(())
	/// # }
	/// ```
	pub async fn close(mut self) -> Result<(), SessionError> {
		if self.is_closed {
			return Ok(());
		}

		self.is_closed = true;
		Ok(())
	}

	/// Delete an object from the session
	///
	/// # Examples
	///
	/// ```no_run
	/// use reinhardt_db::orm::session::Session;
	/// use reinhardt_db::orm::Model;
	/// use serde::{Serialize, Deserialize};
	/// use reinhardt_db::orm::manager::get_connection;
	///
	/// #[derive(Serialize, Deserialize, Clone)]
	/// struct User {
	///     id: Option<i64>,
	///     name: String,
	/// }
	///
	/// # #[derive(Clone)]
	/// # struct UserFields;
	/// # impl reinhardt_db::orm::FieldSelector for UserFields {
	/// #     fn with_alias(self, _alias: &str) -> Self { self }
	/// # }
	/// #
	/// impl Model for User {
	///     type PrimaryKey = i64;
	/// #     type Fields = UserFields;
	/// #     type Objects = reinhardt_db::orm::Manager<Self>;
	///     fn table_name() -> &'static str { "users" }
	/// #     fn new_fields() -> Self::Fields { UserFields }
	///     fn primary_key(&self) -> Option<Self::PrimaryKey> { self.id }
	///     fn set_primary_key(&mut self, value: Self::PrimaryKey) { self.id = Some(value); }
	/// }
	///
	/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
	/// let connection = get_connection().await?;
	/// let mut session = Session::new(connection);
	///
	/// let user = User { id: Some(1), name: "Alice".to_string() };
	/// session.delete(user).await?;
	/// # Ok(())
	/// # }
	/// ```
	pub async fn delete<T: Model + 'static>(&mut self, obj: T) -> Result<(), SessionError> {
		self.check_closed()?;

		let pk = obj
			.primary_key()
			.ok_or_else(|| SessionError::InvalidState("Object has no primary key".to_string()))?;

		let key = format!("{}:{}", T::table_name(), pk);
		let field_metadata = T::field_metadata();
		let database_data = obj.encode_database_fields()?;
		let primary_key_filters =
			primary_key_filters_for_model::<T>(&field_metadata, &database_data)?;

		// Mark for deletion
		self.deleted_objects.insert(
			key.clone(),
			PendingDelete {
				table_name: T::table_name(),
				primary_key_filters,
			},
		);

		// Remove from dirty set if present
		self.dirty_objects.remove(&key);

		Ok(())
	}

	/// Check if the session is closed
	fn check_closed(&self) -> Result<(), SessionError> {
		if self.is_closed {
			Err(SessionError::InvalidState("Session is closed".to_string()))
		} else {
			Ok(())
		}
	}

	/// Get the number of objects in the identity map
	///
	/// # Examples
	///
	/// ```no_run
	/// use reinhardt_db::orm::session::Session;
	/// use reinhardt_db::orm::manager::get_connection;
	///
	/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
	/// let connection = get_connection().await?;
	/// let session = Session::new(connection);
	///
	/// let count = session.identity_count();
	/// # Ok(())
	/// # }
	/// ```
	pub fn identity_count(&self) -> usize {
		self.identity_map.len()
	}

	/// Get the number of dirty objects
	///
	/// # Examples
	///
	/// ```no_run
	/// use reinhardt_db::orm::session::Session;
	/// use reinhardt_db::orm::manager::get_connection;
	///
	/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
	/// let connection = get_connection().await?;
	/// let session = Session::new(connection);
	///
	/// let count = session.dirty_count();
	/// # Ok(())
	/// # }
	/// ```
	pub fn dirty_count(&self) -> usize {
		self.dirty_objects.len()
	}

	/// Check if session is closed
	///
	/// # Examples
	///
	/// ```no_run
	/// use reinhardt_db::orm::session::Session;
	/// use reinhardt_db::orm::manager::get_connection;
	///
	/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
	/// let connection = get_connection().await?;
	/// let session = Session::new(connection);
	///
	/// let closed = session.is_closed();
	/// # Ok(())
	/// # }
	/// ```
	pub fn is_closed(&self) -> bool {
		self.is_closed
	}
}

/// Runs one flush statement through the flush executor.
async fn execute_flush_statement<E>(
	connection: &mut E,
	built: (String, reinhardt_query::Values),
) -> Result<(), SessionError>
where
	E: OrmExecutor + ?Sized,
{
	connection
		.execute_generated(built, None)
		.await
		.map_err(|error| SessionError::FlushError(error.to_string()))?;
	Ok(())
}

/// Returns the nullable structured fields that `row` holds as SQL `NULL`
/// rather than as a JSON `null` value.
fn sql_null_structured_fields(row: &QueryRow, field_metadata: &[FieldInfo]) -> HashSet<String> {
	field_metadata
		.iter()
		.filter(|field| field.nullable && is_structured_field(field))
		.filter(|field| {
			let column = field.db_column_name();
			matches!(row.get::<Value>(column), Some(Value::Null))
				&& !row.json_null_fields().contains(column)
		})
		.map(|field| field.name.clone())
		.collect()
}

fn find_field_info<'a>(field_metadata: &'a [FieldInfo], field_name: &str) -> Option<&'a FieldInfo> {
	field_metadata.iter().find(|field| field.name == field_name)
}

fn primary_key_field_info<'a>(
	field_metadata: &'a [FieldInfo],
	model_primary_key_field: &str,
) -> Option<&'a FieldInfo> {
	field_metadata
		.iter()
		.find(|field| field.primary_key)
		.or_else(|| find_field_info(field_metadata, model_primary_key_field))
}

fn encode_model_database_data<T: Model>(
	model: &T,
) -> Result<BTreeMap<String, crate::orm::DatabaseValue>, SessionError> {
	model
		.encode_database_fields()
		.map_err(SessionError::FieldCodec)
}

fn primary_key_filters_for_model<T: Model>(
	field_metadata: &[FieldInfo],
	database_data: &BTreeMap<String, crate::orm::DatabaseValue>,
) -> Result<Vec<(String, crate::orm::DatabaseValue)>, SessionError> {
	let field_names = T::composite_primary_key()
		.map(|key| key.fields().to_vec())
		.unwrap_or_else(|| vec![T::primary_key_field().to_owned()]);

	field_names
		.into_iter()
		.map(|field_name| {
			let value = database_data
				.get(&field_name)
				.filter(|value| !matches!(value, crate::orm::DatabaseValue::Null))
				.cloned()
				.ok_or_else(|| {
					SessionError::FieldCodec(FieldCodecError::Serialization(format!(
						"encoded {} fields must contain a non-null primary key '{}'",
						T::table_name(),
						field_name
					)))
				})?;
			let column =
				flush_column_name(&field_name, find_field_info(field_metadata, &field_name))
					.to_owned();
			Ok((column, value))
		})
		.collect()
}

fn flush_column_name<'a>(field_name: &'a str, field_info: Option<&'a FieldInfo>) -> &'a str {
	field_info
		.and_then(|field| field.db_column.as_deref())
		.unwrap_or(field_name)
}

fn should_skip_flush_column(
	_field_name: &str,
	_column_name: &str,
	field_info: Option<&FieldInfo>,
) -> bool {
	field_info.map(|field| field.primary_key).unwrap_or(false)
		|| field_info
			.map(|field| {
				field.attributes.contains_key("relation_managed")
					&& !field.attributes.contains_key("fk_id_field")
			})
			.unwrap_or(false)
}

fn is_auto_managed_datetime_column(field_name: &str, column_name: &str) -> bool {
	field_name == "created_at"
		|| field_name == "updated_at"
		|| field_name.ends_with("_date")
		|| field_name.ends_with("_time")
		|| field_name.ends_with("_at")
		|| column_name == "created_at"
		|| column_name == "updated_at"
		|| column_name.ends_with("_date")
		|| column_name.ends_with("_time")
		|| column_name.ends_with("_at")
}

fn is_json_field_type(field_type: &str) -> bool {
	super::json::is_json_field_type(field_type)
}

fn is_array_field(field: &FieldInfo) -> bool {
	field.storage_kind != Some(crate::orm::DatabaseStorageKind::Bytes)
		&& field.field_type.contains("ArrayField")
}

fn is_hstore_field(field: &FieldInfo) -> bool {
	field.field_type.contains("HStoreField")
}

fn is_vector_field(field: &FieldInfo) -> bool {
	field.field_type.contains("VectorField")
}

fn is_json_or_array_field(field: &FieldInfo) -> bool {
	field.storage_kind != Some(crate::orm::DatabaseStorageKind::Bytes)
		&& (is_json_field_type(&field.field_type) || is_array_field(field))
}

fn is_structured_field(field: &FieldInfo) -> bool {
	is_json_or_array_field(field) || is_hstore_field(field) || is_vector_field(field)
}

fn json_null_fields_for_data(
	data: &Value,
	field_metadata: &[FieldInfo],
	sql_null_json_fields: &HashSet<String>,
) -> HashSet<String> {
	let Some(values) = data.as_object() else {
		return HashSet::new();
	};
	field_metadata
		.iter()
		.filter(|field| {
			field.nullable
				&& is_structured_field(field)
				&& values.get(&field.name).map(Value::is_null).unwrap_or(false)
				&& !sql_null_json_fields.contains(&field.name)
		})
		.map(|field| field.name.clone())
		.collect()
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::backends::types::QueryValue;
	use crate::orm::Manager;
	use crate::orm::fields::{BigIntegerField, CharField, Field, IntegerField};
	use crate::orm::json::Json;
	use crate::orm::query::{Filter, FilterOperator, FilterValue};
	use crate::orm::test_connection::TestConnection;
	use rstest::*;
	use serde::{Deserialize, Serialize};
	use std::collections::HashMap;

	#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
	struct TestUser {
		id: Option<i64>,
		name: String,
		email: String,
	}

	#[derive(Debug, Clone)]
	struct TestUserFields;

	impl crate::orm::model::FieldSelector for TestUserFields {
		fn with_alias(self, _alias: &str) -> Self {
			self
		}
	}

	impl Model for TestUser {
		type PrimaryKey = i64;
		type Fields = TestUserFields;
		type Objects = Manager<Self>;

		fn table_name() -> &'static str {
			"users"
		}

		fn primary_key(&self) -> Option<Self::PrimaryKey> {
			self.id
		}

		fn set_primary_key(&mut self, value: Self::PrimaryKey) {
			self.id = Some(value);
		}

		fn primary_key_field() -> &'static str {
			"id"
		}

		fn new_fields() -> Self::Fields {
			TestUserFields
		}

		fn field_metadata() -> Vec<FieldInfo> {
			vec![
				test_field_info("id", "reinhardt.orm.models.BigIntegerField", false, true),
				test_field_info("name", "reinhardt.orm.models.CharField", false, false),
				test_field_info("email", "reinhardt.orm.models.CharField", false, false),
			]
		}
	}

	#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
	struct WideIntegerModel {
		id: i64,
		name: String,
		optional_wide: Option<i64>,
		count: i32,
		optional_count: Option<i32>,
	}

	impl Model for WideIntegerModel {
		type PrimaryKey = i64;
		type Fields = TestUserFields;
		type Objects = Manager<Self>;

		fn table_name() -> &'static str {
			"wide_integers"
		}

		fn primary_key(&self) -> Option<Self::PrimaryKey> {
			Some(self.id)
		}

		fn set_primary_key(&mut self, value: Self::PrimaryKey) {
			self.id = value;
		}

		fn new_fields() -> Self::Fields {
			TestUserFields
		}

		fn field_metadata() -> Vec<FieldInfo> {
			let mut id = BigIntegerField::new();
			id.base.primary_key = true;
			id.set_attributes_from_name("id");
			let mut name = CharField::new(255);
			name.set_attributes_from_name("name");
			let mut optional_wide = BigIntegerField::new();
			optional_wide.base.null = true;
			optional_wide.set_attributes_from_name("optional_wide");
			let mut count = IntegerField::new();
			count.set_attributes_from_name("count");
			let mut optional_count = IntegerField::new();
			optional_count.base.null = true;
			optional_count.set_attributes_from_name("optional_count");
			vec![
				FieldInfo::from_field(&id),
				FieldInfo::from_field(&name),
				FieldInfo::from_field(&optional_wide),
				FieldInfo::from_field(&count),
				FieldInfo::from_field(&optional_count),
			]
		}
	}

	#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
	struct QuotedTableModel {
		id: i64,
		name: String,
	}

	impl Model for QuotedTableModel {
		type PrimaryKey = i64;
		type Fields = TestUserFields;
		type Objects = Manager<Self>;

		fn table_name() -> &'static str {
			"session\"quoted`"
		}

		fn new_fields() -> Self::Fields {
			TestUserFields
		}

		fn primary_key(&self) -> Option<Self::PrimaryKey> {
			Some(self.id)
		}

		fn set_primary_key(&mut self, value: Self::PrimaryKey) {
			self.id = value;
		}

		fn field_metadata() -> Vec<FieldInfo> {
			let mut name = test_field_info("name", "reinhardt.orm.models.CharField", false, false);
			name.db_column = Some("name\"quoted`".into());
			vec![
				test_field_info("id", "reinhardt.orm.models.BigIntegerField", false, true),
				name,
			]
		}
	}

	#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
	struct BooleanListModel {
		id: i64,
		enabled: Option<bool>,
	}

	impl Model for BooleanListModel {
		type PrimaryKey = i64;
		type Fields = TestUserFields;
		type Objects = Manager<Self>;

		fn table_name() -> &'static str {
			"boolean_list_models"
		}

		fn new_fields() -> Self::Fields {
			TestUserFields
		}

		fn primary_key(&self) -> Option<Self::PrimaryKey> {
			Some(self.id)
		}

		fn set_primary_key(&mut self, value: Self::PrimaryKey) {
			self.id = value;
		}

		fn field_metadata() -> Vec<FieldInfo> {
			vec![
				test_field_info("id", "reinhardt.orm.models.BigIntegerField", false, true),
				test_field_info("enabled", "reinhardt.orm.models.BooleanField", true, false),
			]
		}
	}

	#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
	struct JsonScalarModel {
		id: Option<i64>,
		external_id: String,
		name_json: Json<String>,
		flag_json: Json<bool>,
		optional_json: Option<Json<serde_json::Value>>,
		publish_date: Option<String>,
	}

	#[derive(Debug, Clone)]
	struct JsonScalarModelFields;

	impl crate::orm::model::FieldSelector for JsonScalarModelFields {
		fn with_alias(self, _alias: &str) -> Self {
			self
		}
	}

	impl Model for JsonScalarModel {
		type PrimaryKey = i64;
		type Fields = JsonScalarModelFields;
		type Objects = Manager<Self>;

		fn table_name() -> &'static str {
			"json_scalar_models"
		}

		fn primary_key(&self) -> Option<Self::PrimaryKey> {
			self.id
		}

		fn set_primary_key(&mut self, value: Self::PrimaryKey) {
			self.id = Some(value);
		}

		fn primary_key_field() -> &'static str {
			"id"
		}

		fn new_fields() -> Self::Fields {
			JsonScalarModelFields
		}

		fn field_metadata() -> Vec<FieldInfo> {
			vec![
				test_field_info("id", "reinhardt.orm.models.BigIntegerField", false, true),
				test_field_info(
					"external_id",
					"reinhardt.orm.models.CharField",
					false,
					false,
				),
				test_field_info("name_json", "reinhardt.orm.models.JsonField", false, false),
				test_field_info("flag_json", "reinhardt.orm.models.JsonField", false, false),
				test_field_info(
					"optional_json",
					"reinhardt.orm.models.JsonField",
					true,
					false,
				),
				test_field_info(
					"publish_date",
					"reinhardt.orm.models.CharField",
					true,
					false,
				),
			]
		}

		fn field_is_none(&self, field_name: &str) -> bool {
			match field_name {
				"id" => self.id.is_none(),
				"optional_json" => self.optional_json.is_none(),
				"publish_date" => self.publish_date.is_none(),
				_ => false,
			}
		}
	}

	#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
	struct ArraySessionModel {
		id: Option<i64>,
		tags: Vec<String>,
	}

	#[derive(Debug, Clone)]
	struct ArraySessionModelFields;

	impl crate::orm::model::FieldSelector for ArraySessionModelFields {
		fn with_alias(self, _alias: &str) -> Self {
			self
		}
	}

	impl Model for ArraySessionModel {
		type PrimaryKey = i64;
		type Fields = ArraySessionModelFields;
		type Objects = Manager<Self>;

		fn table_name() -> &'static str {
			"array_session_models"
		}

		fn primary_key(&self) -> Option<Self::PrimaryKey> {
			self.id
		}

		fn set_primary_key(&mut self, value: Self::PrimaryKey) {
			self.id = Some(value);
		}

		fn primary_key_field() -> &'static str {
			"id"
		}

		fn new_fields() -> Self::Fields {
			ArraySessionModelFields
		}

		fn field_metadata() -> Vec<FieldInfo> {
			vec![
				test_field_info("id", "reinhardt.orm.models.BigIntegerField", false, true),
				typed_test_field_info(
					"tags",
					"reinhardt.orm.models.ArrayField",
					crate::orm::DatabaseStorageKind::Json,
				),
			]
		}
	}

	#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
	struct TemporalSessionModel {
		id: Option<i64>,
		published_on: chrono::NaiveDate,
		starts_at: chrono::NaiveTime,
		published_at: chrono::DateTime<chrono::Utc>,
	}

	#[derive(Debug, Clone)]
	struct TemporalSessionModelFields;

	impl crate::orm::model::FieldSelector for TemporalSessionModelFields {
		fn with_alias(self, _alias: &str) -> Self {
			self
		}
	}

	impl Model for TemporalSessionModel {
		type PrimaryKey = i64;
		type Fields = TemporalSessionModelFields;
		type Objects = Manager<Self>;

		fn table_name() -> &'static str {
			"temporal_session_models"
		}

		fn primary_key(&self) -> Option<Self::PrimaryKey> {
			self.id
		}

		fn set_primary_key(&mut self, value: Self::PrimaryKey) {
			self.id = Some(value);
		}

		fn primary_key_field() -> &'static str {
			"id"
		}

		fn new_fields() -> Self::Fields {
			TemporalSessionModelFields
		}

		fn field_metadata() -> Vec<FieldInfo> {
			vec![
				test_field_info("id", "reinhardt.orm.models.BigIntegerField", false, true),
				typed_test_field_info(
					"published_on",
					"reinhardt.orm.models.DateField",
					crate::orm::DatabaseStorageKind::Date,
				),
				typed_test_field_info(
					"starts_at",
					"reinhardt.orm.models.TimeField",
					crate::orm::DatabaseStorageKind::Time,
				),
				typed_test_field_info(
					"published_at",
					"reinhardt.orm.models.DateTimeField",
					crate::orm::DatabaseStorageKind::DateTime,
				),
			]
		}
	}

	#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
	struct DecimalSessionModel {
		id: Option<i64>,
		amount: rust_decimal::Decimal,
	}

	#[derive(Debug, Clone)]
	struct DecimalSessionModelFields;

	impl crate::orm::model::FieldSelector for DecimalSessionModelFields {
		fn with_alias(self, _alias: &str) -> Self {
			self
		}
	}

	impl Model for DecimalSessionModel {
		type PrimaryKey = i64;
		type Fields = DecimalSessionModelFields;
		type Objects = Manager<Self>;

		fn table_name() -> &'static str {
			"decimal_session_models"
		}

		fn primary_key(&self) -> Option<Self::PrimaryKey> {
			self.id
		}

		fn set_primary_key(&mut self, value: Self::PrimaryKey) {
			self.id = Some(value);
		}

		fn primary_key_field() -> &'static str {
			"id"
		}

		fn new_fields() -> Self::Fields {
			DecimalSessionModelFields
		}

		fn field_metadata() -> Vec<FieldInfo> {
			vec![
				test_field_info("id", "reinhardt.orm.models.BigIntegerField", false, true),
				typed_test_field_info(
					"amount",
					"reinhardt.orm.models.DecimalField",
					crate::orm::DatabaseStorageKind::Decimal,
				),
			]
		}
	}

	fn test_field_info(
		name: &str,
		field_type: &str,
		nullable: bool,
		primary_key: bool,
	) -> FieldInfo {
		FieldInfo {
			name: name.to_string(),
			field_type: field_type.to_string(),
			storage_kind: None,
			domain: None,
			nullable,
			primary_key,
			unique: false,
			blank: false,
			editable: true,
			default: None,
			db_default: None,
			db_column: None,
			choices: None,
			attributes: HashMap::new(),
		}
	}

	fn typed_test_field_info(
		name: &str,
		field_type: &str,
		storage_kind: crate::orm::DatabaseStorageKind,
	) -> FieldInfo {
		let mut field = test_field_info(name, field_type, false, false);
		field.storage_kind = Some(storage_kind);
		field
	}

	#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
	struct CodecSessionModel<const ALIASED: bool> {
		id: i64,
		name: String,
	}

	impl<const ALIASED: bool> Model for CodecSessionModel<ALIASED> {
		type PrimaryKey = i64;
		type Fields = TestUserFields;
		type Objects = Manager<Self>;

		fn table_name() -> &'static str {
			"codec_session_models"
		}

		fn new_fields() -> Self::Fields {
			TestUserFields
		}

		fn primary_key(&self) -> Option<i64> {
			Some(self.id - 100)
		}

		fn set_primary_key(&mut self, value: i64) {
			self.id = value + 100;
		}

		fn primary_key_database_value(
			value: &i64,
		) -> Result<crate::orm::DatabaseValue, FieldCodecError> {
			if *value < 0 {
				return Err(FieldCodecError::Serialization(
					"negative logical key".to_owned(),
				));
			}
			Ok(crate::orm::DatabaseValue::I64(value + 100))
		}

		fn field_metadata() -> Vec<FieldInfo> {
			let mut id = test_field_info("id", "BigIntegerField", false, true);
			id.storage_kind = Some(crate::orm::DatabaseStorageKind::I64);
			if ALIASED {
				id.db_column = Some("stored_id".to_owned());
			}
			vec![id, test_field_info("name", "CharField", false, false)]
		}
	}

	#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
	struct TextCodecSessionModel {
		id: String,
	}

	impl Model for TextCodecSessionModel {
		type PrimaryKey = String;
		type Fields = TestUserFields;
		type Objects = Manager<Self>;

		fn table_name() -> &'static str {
			"text_codec_session_models"
		}

		fn new_fields() -> Self::Fields {
			TestUserFields
		}

		fn primary_key(&self) -> Option<String> {
			self.id.strip_prefix("stored:").map(str::to_owned)
		}

		fn set_primary_key(&mut self, value: String) {
			self.id = format!("stored:{value}");
		}

		fn primary_key_database_value(
			value: &String,
		) -> Result<crate::orm::DatabaseValue, FieldCodecError> {
			Ok(crate::orm::DatabaseValue::String(format!("stored:{value}")))
		}

		fn field_metadata() -> Vec<FieldInfo> {
			vec![test_field_info("id", "CharField", false, true)]
		}
	}

	#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
	struct DefaultTextSessionModel<const QUALIFIED: bool> {
		id: String,
	}

	impl<const QUALIFIED: bool> Model for DefaultTextSessionModel<QUALIFIED> {
		type PrimaryKey = String;
		type Fields = TestUserFields;
		type Objects = Manager<Self>;

		fn table_name() -> &'static str {
			"default_text_session_models"
		}

		fn new_fields() -> Self::Fields {
			TestUserFields
		}

		fn primary_key(&self) -> Option<String> {
			Some(self.id.clone())
		}

		fn set_primary_key(&mut self, value: String) {
			self.id = value;
		}

		fn field_metadata() -> Vec<FieldInfo> {
			let field_type = if QUALIFIED {
				"reinhardt.orm.models.CharField"
			} else {
				"CharField"
			};
			vec![test_field_info("id", field_type, false, true)]
		}
	}

	#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
	struct GeneratedOnlyUser {
		id: Option<i64>,
		full_name: String,
	}

	#[derive(Debug, Clone)]
	struct GeneratedOnlyUserFields;

	impl crate::orm::model::FieldSelector for GeneratedOnlyUserFields {
		fn with_alias(self, _alias: &str) -> Self {
			self
		}
	}

	impl Model for GeneratedOnlyUser {
		type PrimaryKey = i64;
		type Fields = GeneratedOnlyUserFields;
		type Objects = Manager<Self>;

		fn table_name() -> &'static str {
			"generated_only_users"
		}

		fn primary_key(&self) -> Option<Self::PrimaryKey> {
			self.id
		}

		fn set_primary_key(&mut self, value: Self::PrimaryKey) {
			self.id = Some(value);
		}

		fn primary_key_field() -> &'static str {
			"id"
		}

		fn new_fields() -> Self::Fields {
			GeneratedOnlyUserFields
		}

		fn generated_field_names() -> &'static [&'static str] {
			&["full_name"]
		}
	}

	/// Opens an isolated in-memory SQLite database and applies `schema`.
	///
	/// The returned connection owns the database; keep it alive for the test.
	async fn sqlite_database(schema: &[&str]) -> TestConnection {
		let connection = TestConnection::connect("sqlite::memory:")
			.await
			.expect("in-memory SQLite database should open");
		for statement in schema {
			execute(&connection, statement).await;
		}
		connection
	}

	fn session_on(connection: &TestConnection) -> Session {
		Session::new(DatabaseConnection::clone(connection))
	}

	async fn execute(connection: &TestConnection, sql: &str) {
		connection
			.execute(sql, Vec::new())
			.await
			.expect("test statement should run");
	}

	async fn query_rows(connection: &TestConnection, sql: &str) -> Vec<QueryRow> {
		connection
			.query(sql, Vec::new())
			.await
			.expect("test query should run")
	}

	const USERS_TABLE: &str =
		"CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT NOT NULL, email TEXT NOT NULL)";
	const WIDE_INTEGERS_TABLE: &str = "CREATE TABLE wide_integers (id INTEGER PRIMARY KEY, \
		 name TEXT NOT NULL, optional_wide INTEGER, count INTEGER NOT NULL, optional_count INTEGER)";
	const JSON_SCALAR_TABLE: &str = "CREATE TABLE json_scalar_models (id INTEGER PRIMARY KEY, \
		 external_id TEXT NOT NULL, name_json TEXT NOT NULL, flag_json TEXT NOT NULL, \
		 optional_json TEXT NULL, publish_date TEXT NULL)";
	const TEMPORAL_TABLE: &str = "CREATE TABLE temporal_session_models (id INTEGER PRIMARY KEY, \
		 published_on TEXT NOT NULL, starts_at TEXT NOT NULL, published_at TEXT NOT NULL)";

	async fn insert_wide_integer_model(connection: &TestConnection, model: &WideIntegerModel) {
		let optional = |value: Option<i64>| value.map_or(QueryValue::Null, QueryValue::Int);
		connection
			.execute(
				"INSERT INTO wide_integers (id, name, optional_wide, count, optional_count) \
				 VALUES (?, ?, ?, ?, ?)",
				vec![
					QueryValue::Int(model.id),
					QueryValue::String(model.name.clone()),
					optional(model.optional_wide),
					QueryValue::Int(i64::from(model.count)),
					optional(model.optional_count.map(i64::from)),
				],
			)
			.await
			.expect("wide integer row should insert");
	}

	#[rstest]
	#[case::positive_wide(1_i64 << 40)]
	#[case::negative_wide(-(1_i64 << 40))]
	#[case::maximum(i64::MAX)]
	#[case::minimum(i64::MIN)]
	#[case::small(7)]
	#[tokio::test]
	async fn session_integer_readers_preserve_wide_values(
		#[case] id: i64,
		#[values(false, true)] nullable_values: bool,
	) {
		// Arrange
		let connection = sqlite_database(&[WIDE_INTEGERS_TABLE]).await;
		let expected = WideIntegerModel {
			id,
			name: "Wide integer".to_owned(),
			optional_wide: nullable_values.then_some(id),
			count: i32::MAX,
			optional_count: nullable_values.then_some(i32::MIN),
		};
		insert_wide_integer_model(&connection, &expected).await;
		let mut session = session_on(&connection);

		// Act
		let control = session.list(&QuerySet::<WideIntegerModel>::new()).await;
		let fetched = session.get::<WideIntegerModel>(id).await;
		let all = session.list_all::<WideIntegerModel>().await;

		// Assert
		assert_eq!(control.unwrap(), vec![expected.clone()]);
		assert_eq!(fetched.unwrap(), Some(expected.clone()));
		assert_eq!(all.unwrap(), vec![expected.clone()]);
		assert_eq!(
			session.get::<WideIntegerModel>(id).await.unwrap(),
			Some(expected)
		);
		assert_eq!(session.get::<WideIntegerModel>(0).await.unwrap(), None);
	}

	#[rstest]
	#[case::nullable_wide("optional_wide")]
	#[case::required_narrow("count")]
	#[case::nullable_narrow("optional_count")]
	#[tokio::test]
	async fn session_integer_decode_errors_are_not_null(#[case] column: &str) {
		// Arrange
		let connection = sqlite_database(&[WIDE_INTEGERS_TABLE]).await;
		let model = WideIntegerModel {
			id: 7,
			name: "Invalid integer".to_owned(),
			optional_wide: Some(7),
			count: 7,
			optional_count: Some(7),
		};
		insert_wide_integer_model(&connection, &model).await;
		// SQLite permits text in an integer-affinity column.
		execute(
			&connection,
			&format!("UPDATE wide_integers SET {column} = 'invalid integer' WHERE id = 7"),
		)
		.await;
		let mut session = session_on(&connection);

		// Act
		let error = session.get::<WideIntegerModel>(model.id).await.unwrap_err();

		// Assert
		assert!(
			matches!(
				error,
				SessionError::FieldCodec(FieldCodecError::Serialization(_))
			),
			"text in {column} must fail decoding instead of reading as NULL: {error:?}"
		);
		assert_eq!(session.identity_count(), 0);
	}

	#[rstest]
	#[tokio::test]
	async fn session_reads_utf8_bytes_of_a_text_field_as_text() {
		// Arrange: SQLite returns a BLOB value as bytes even in a text field.
		let connection = sqlite_database(&[USERS_TABLE]).await;
		execute(
			&connection,
			"INSERT INTO users (id, name, email) VALUES (1, CAST('名前 ok' AS BLOB), 'a@example.com')",
		)
		.await;
		let mut session = session_on(&connection);

		// Act
		let user = session.get::<TestUser>(1).await.unwrap();

		// Assert: the stored characters, not their base64 encoding.
		assert_eq!(
			user,
			Some(TestUser {
				id: Some(1),
				name: "名前 ok".to_owned(),
				email: "a@example.com".to_owned(),
			})
		);
	}

	#[rstest]
	#[tokio::test]
	async fn session_rejects_text_field_bytes_that_are_not_utf8() {
		// Arrange
		let connection = sqlite_database(&[USERS_TABLE]).await;
		execute(
			&connection,
			"INSERT INTO users (id, name, email) VALUES (1, X'FFFE', 'a@example.com')",
		)
		.await;
		let mut session = session_on(&connection);

		// Act
		let error = session.get::<TestUser>(1).await.unwrap_err();

		// Assert
		let SessionError::FieldCodec(FieldCodecError::Serialization(message)) = &error else {
			panic!("invalid UTF-8 must fail decoding: {error:?}");
		};
		assert!(
			message.starts_with("table `users`, field `name`, column `name`: invalid UTF-8"),
			"{message}"
		);
		assert_eq!(session.identity_count(), 0);
	}

	#[rstest]
	#[tokio::test]
	async fn list_all_reads_quoted_table_names() {
		// Arrange
		let connection = sqlite_database(&[
			"CREATE TABLE \"session\"\"quoted`\" (id INTEGER PRIMARY KEY, \"name\"\"quoted`\" TEXT NOT NULL)",
			"INSERT INTO \"session\"\"quoted`\" (id, \"name\"\"quoted`\") VALUES (1, 'valid')",
		])
		.await;
		let mut session = session_on(&connection);
		let expected = QuotedTableModel {
			id: 1,
			name: "valid".into(),
		};
		let control = session
			.get::<QuotedTableModel>(1)
			.await
			.expect("typed get should read the quoted table");
		assert_eq!(control, Some(expected.clone()));

		// Act
		let rows = session
			.list_all::<QuotedTableModel>()
			.await
			.expect("list_all should read the same quoted table as get");

		// Assert
		assert_eq!(rows, vec![expected]);
	}

	#[rstest]
	#[tokio::test]
	async fn list_all_preserves_nullable_boolean_values() {
		// Arrange
		let connection = sqlite_database(&[
			"CREATE TABLE boolean_list_models (id INTEGER PRIMARY KEY, enabled BOOLEAN)",
			"INSERT INTO boolean_list_models VALUES (1, 0), (2, 1), (3, NULL)",
		])
		.await;
		let session = session_on(&connection);

		// Act
		let mut rows = session
			.list_all::<BooleanListModel>()
			.await
			.expect("boolean rows should retain all three states");
		rows.sort_by_key(|row| row.id);

		// Assert
		assert_eq!(
			rows,
			vec![
				BooleanListModel {
					id: 1,
					enabled: Some(false)
				},
				BooleanListModel {
					id: 2,
					enabled: Some(true)
				},
				BooleanListModel {
					id: 3,
					enabled: None
				},
			]
		);
	}

	#[rstest]
	#[case::logical_column(false)]
	#[case::physical_column(true)]
	#[tokio::test]
	async fn get_uses_primary_key_codec(#[case] aliased: bool) {
		if aliased {
			exercise_primary_key_codec::<true>().await;
		} else {
			exercise_primary_key_codec::<false>().await;
		}
	}

	async fn exercise_primary_key_codec<const ALIASED: bool>() {
		// Arrange: the stored-value control uses a different Session from get.
		let column = if ALIASED { "stored_id" } else { "id" };
		let connection = sqlite_database(&[
			&format!(
				"CREATE TABLE codec_session_models ({column} INTEGER PRIMARY KEY, name TEXT NOT NULL)"
			),
			"INSERT INTO codec_session_models VALUES (105, 'stored row')",
		])
		.await;
		let expected = CodecSessionModel::<ALIASED> {
			id: 105,
			name: "stored row".to_owned(),
		};
		let control = session_on(&connection);
		assert_eq!(
			control
				.list(&QuerySet::<CodecSessionModel<ALIASED>>::new())
				.await
				.unwrap(),
			vec![expected.clone()]
		);
		let mut session = session_on(&connection);

		// Act
		let actual = session.get::<CodecSessionModel<ALIASED>>(5).await.unwrap();

		// Assert: logical keys select encoded keys and remain identity-map keys.
		assert_eq!(actual, Some(expected.clone()));
		assert_eq!(session.identity_count(), 1);
		assert_eq!(
			session.get::<CodecSessionModel<ALIASED>>(6).await.unwrap(),
			None
		);
		assert_eq!(session.identity_count(), 1);
		execute(&connection, "DELETE FROM codec_session_models").await;
		assert_eq!(
			session.get::<CodecSessionModel<ALIASED>>(5).await.unwrap(),
			Some(expected)
		);
	}

	#[rstest]
	#[tokio::test]
	async fn get_uses_default_primary_key_codec() {
		// Arrange
		let connection = sqlite_database(&[
			USERS_TABLE,
			"INSERT INTO users VALUES (5, 'default key', 'default@example.com')",
		])
		.await;
		let mut session = session_on(&connection);

		// Act
		let actual = session.get::<TestUser>(5).await.unwrap();

		// Assert
		assert_eq!(
			actual,
			Some(TestUser {
				id: Some(5),
				name: "default key".to_owned(),
				email: "default@example.com".to_owned(),
			})
		);
	}

	#[rstest]
	#[case::leading_zeroes("005")]
	#[case::positive_sign("+005")]
	#[case::negative_sign("-005")]
	#[tokio::test]
	async fn get_preserves_default_text_primary_keys(
		#[values(false, true)] qualified: bool,
		#[case] key: &str,
	) {
		if qualified {
			exercise_default_text_primary_key::<true>(key).await;
		} else {
			exercise_default_text_primary_key::<false>(key).await;
		}
	}

	async fn exercise_default_text_primary_key<const QUALIFIED: bool>(key: &str) {
		// Arrange
		let connection =
			sqlite_database(&["CREATE TABLE default_text_session_models (id TEXT PRIMARY KEY)"])
				.await;
		for stored_key in [key, "5"] {
			connection
				.execute(
					"INSERT INTO default_text_session_models (id) VALUES (?)",
					vec![QueryValue::String(stored_key.to_owned())],
				)
				.await
				.expect("text key row should insert");
		}
		let expected = DefaultTextSessionModel::<QUALIFIED> { id: key.to_owned() };
		let control = session_on(&connection);
		assert_eq!(
			control
				.list(
					&QuerySet::<DefaultTextSessionModel<QUALIFIED>>::new().filter(Filter::new(
						"id",
						FilterOperator::Eq,
						key.into(),
					))
				)
				.await
				.unwrap(),
			vec![expected.clone()]
		);
		let mut session = session_on(&connection);

		// Act
		let actual = session
			.get::<DefaultTextSessionModel<QUALIFIED>>(key.to_owned())
			.await
			.unwrap();

		// Assert
		assert_eq!(actual, Some(expected));
		assert_eq!(session.identity_count(), 1);
		assert_eq!(
			session
				.get::<DefaultTextSessionModel<QUALIFIED>>("5".to_owned())
				.await
				.unwrap(),
			Some(DefaultTextSessionModel::<QUALIFIED> { id: "5".to_owned() })
		);
		assert_eq!(session.identity_count(), 2);
	}

	#[rstest]
	#[tokio::test]
	async fn get_propagates_primary_key_codec_error() {
		// Arrange: the table does not exist, so any database access would fail
		// with a different error than the codec's.
		let connection = sqlite_database(&[]).await;
		let mut session = session_on(&connection);

		// Act
		let error = session
			.get::<CodecSessionModel<false>>(-1)
			.await
			.unwrap_err();

		// Assert
		assert_eq!(
			error,
			SessionError::FieldCodec(FieldCodecError::Serialization(
				"negative logical key".to_owned()
			))
		);
		assert_eq!(session.identity_count(), 0);
	}

	#[rstest]
	#[case::numeric_text("005")]
	#[case::sql_metacharacters("key' OR 1=1 -- ? $1 雪")]
	#[tokio::test]
	async fn get_uses_text_primary_key_codec(#[case] logical_key: &str) {
		// Arrange
		let connection =
			sqlite_database(&["CREATE TABLE text_codec_session_models (id TEXT PRIMARY KEY)"])
				.await;
		let expected = TextCodecSessionModel {
			id: format!("stored:{logical_key}"),
		};
		for key in [expected.id.as_str(), "unrelated"] {
			connection
				.execute(
					"INSERT INTO text_codec_session_models VALUES (?)",
					vec![QueryValue::String(key.to_owned())],
				)
				.await
				.expect("text codec row should insert");
		}
		let mut session = session_on(&connection);

		// Act
		let actual = session
			.get::<TextCodecSessionModel>(logical_key.to_owned())
			.await
			.unwrap();

		// Assert
		assert_eq!(actual, Some(expected));
		assert_eq!(session.identity_count(), 1);
	}

	#[rstest]
	#[tokio::test]
	async fn list_executes_queryset_filters_on_the_session_connection() {
		// Arrange
		let connection = sqlite_database(&[
			USERS_TABLE,
			"INSERT INTO users (id, name, email) VALUES \
			 (1, 'outside', 'outside@example.com'), (2, 'inside', 'inside@example.com')",
		])
		.await;
		let session = session_on(&connection);
		let queryset = QuerySet::<TestUser>::new()
			.filter(Filter::new(
				"id",
				FilterOperator::Eq,
				FilterValue::Integer(2),
			))
			.limit(1);

		// Act
		let users = session
			.list(&queryset)
			.await
			.expect("session list should execute the queryset");

		// Assert
		assert_eq!(
			users,
			vec![TestUser {
				id: Some(2),
				name: "inside".to_owned(),
				email: "inside@example.com".to_owned(),
			}]
		);
	}

	#[rstest]
	#[tokio::test]
	async fn list_returns_empty_without_querying_none_queryset() {
		// Arrange
		let connection = sqlite_database(&[]).await;
		let session = session_on(&connection);

		// Act
		let users = session
			.list(&QuerySet::<TestUser>::new().none())
			.await
			.expect("none queryset should not access the missing table");

		// Assert
		assert_eq!(users, Vec::<TestUser>::new());
	}

	#[rstest]
	#[tokio::test]
	async fn list_with_connection_for_update_rejects_unsupported_backend() {
		// Arrange
		let connection = sqlite_database(&[USERS_TABLE]).await;
		let session = session_on(&connection);
		let mut executor = DatabaseConnection::clone(&connection);

		// Act
		let result = session
			.list_with_connection_for_update(&QuerySet::<TestUser>::new(), &mut executor)
			.await;

		// Assert
		assert_eq!(
			result,
			Err(SessionError::DatabaseError(
				"SELECT FOR UPDATE is not supported by this backend or server version".to_owned(),
			))
		);
	}

	#[rstest]
	#[tokio::test]
	async fn list_with_connection_reads_inside_a_caller_transaction() {
		// Arrange
		let connection = sqlite_database(&[USERS_TABLE]).await;
		let session = session_on(&connection);

		// Act
		let users = connection
			.atomic(async |transaction| {
				transaction
					.execute_generated(
						(
							"INSERT INTO users VALUES (3, 'pending', 'pending@example.com')"
								.to_owned(),
							reinhardt_query::Values(Vec::new()),
						),
						None,
					)
					.await?;
				session
					.list_with_connection(&QuerySet::<TestUser>::new(), transaction)
					.await
					.map_err(|error| {
						reinhardt_core::exception::Error::from(
							reinhardt_core::exception::DatabaseError::new(
								reinhardt_core::exception::DatabaseErrorKind::Query,
								error.to_string(),
							),
						)
					})
			})
			.await
			.expect("the read should see the transaction's uncommitted row");

		// Assert
		assert_eq!(
			users,
			vec![TestUser {
				id: Some(3),
				name: "pending".to_owned(),
				email: "pending@example.com".to_owned(),
			}]
		);
	}

	#[rstest]
	#[tokio::test]
	async fn list_preserves_temporal_field_precision() {
		// Arrange
		let connection = sqlite_database(&[
			TEMPORAL_TABLE,
			"INSERT INTO temporal_session_models (id, published_on, starts_at, published_at) \
			 VALUES (1, '2026-07-18', '08:09:10.123456', '2026-07-18T08:09:10.123456Z')",
		])
		.await;
		let mut session = session_on(&connection);
		let expected = TemporalSessionModel {
			id: Some(1),
			published_on: chrono::NaiveDate::from_ymd_opt(2026, 7, 18)
				.expect("date should be valid"),
			starts_at: chrono::NaiveTime::from_hms_micro_opt(8, 9, 10, 123_456)
				.expect("time should be valid"),
			published_at: chrono::DateTime::parse_from_rfc3339("2026-07-18T08:09:10.123456Z")
				.expect("timestamp should be valid")
				.with_timezone(&chrono::Utc),
		};

		// Act
		let listed = session
			.list(&QuerySet::<TemporalSessionModel>::new())
			.await
			.expect("session list should preserve temporal values");
		let loaded = session
			.get::<TemporalSessionModel>(1)
			.await
			.expect("session get should succeed");

		// Assert
		assert_eq!(listed, vec![expected.clone()]);
		assert_eq!(loaded, Some(expected));
	}

	#[rstest]
	#[tokio::test]
	async fn test_session_hydrates_array_fields() {
		// Arrange
		let connection = sqlite_database(&[
			"CREATE TABLE array_session_models (id INTEGER PRIMARY KEY, tags TEXT NOT NULL)",
			"INSERT INTO array_session_models (id, tags) VALUES (1, '[\"alpha\",\"beta\"]')",
		])
		.await;
		let mut session = session_on(&connection);
		let expected = ArraySessionModel {
			id: Some(1),
			tags: vec!["alpha".to_string(), "beta".to_string()],
		};

		// Act
		let loaded = session
			.get::<ArraySessionModel>(1)
			.await
			.expect("session get should succeed");
		let all = session
			.list_all::<ArraySessionModel>()
			.await
			.expect("session list_all should succeed");

		// Assert
		assert_eq!(loaded, Some(expected.clone()));
		assert_eq!(all, vec![expected]);
	}

	#[rstest]
	#[tokio::test]
	async fn test_session_hydrates_decimal_fields() {
		// Arrange
		let connection = sqlite_database(&[
			"CREATE TABLE decimal_session_models (id INTEGER PRIMARY KEY, amount TEXT NOT NULL)",
			"INSERT INTO decimal_session_models (id, amount) VALUES (1, '9007199254740993.01')",
		])
		.await;
		let mut session = session_on(&connection);
		let expected = DecimalSessionModel {
			id: Some(1),
			amount: rust_decimal::Decimal::new(900_719_925_474_099_301, 2),
		};

		// Act
		let loaded = session
			.get::<DecimalSessionModel>(1)
			.await
			.expect("session get should succeed");
		let all = session
			.list_all::<DecimalSessionModel>()
			.await
			.expect("session list_all should succeed");

		// Assert
		assert_eq!(loaded, Some(expected.clone()));
		assert_eq!(all, vec![expected]);
	}

	#[rstest]
	#[tokio::test]
	async fn test_session_creation() {
		// Arrange
		let connection = sqlite_database(&[]).await;

		// Act
		let session = session_on(&connection);

		// Assert
		assert!(!session.is_closed());
		assert_eq!(session.identity_count(), 0);
		assert_eq!(session.dirty_count(), 0);
	}

	#[rstest]
	#[tokio::test]
	async fn test_session_add_object() {
		// Arrange
		let connection = sqlite_database(&[]).await;
		let mut session = session_on(&connection);
		let user = TestUser {
			id: Some(1),
			name: "Alice".to_string(),
			email: "alice@example.com".to_string(),
		};

		// Act
		session.add(user).await.unwrap();

		// Assert
		assert_eq!(session.identity_count(), 1);
		assert_eq!(session.dirty_count(), 1);
	}

	#[rstest]
	#[tokio::test]
	async fn test_session_get_from_identity_map() {
		// Arrange: no users table, so the object can only come from the identity map.
		let connection = sqlite_database(&[]).await;
		let mut session = session_on(&connection);
		let user = TestUser {
			id: Some(1),
			name: "Bob".to_string(),
			email: "bob@example.com".to_string(),
		};
		session.add(user.clone()).await.unwrap();

		// Act
		let retrieved: Option<TestUser> = session.get(1).await.unwrap();

		// Assert
		assert_eq!(retrieved, Some(user));
	}

	#[rstest]
	#[tokio::test]
	async fn test_session_flush_clears_dirty() {
		// Arrange
		let connection = sqlite_database(&[
			USERS_TABLE,
			"INSERT INTO users VALUES (1, 'Before', 'before@example.com')",
		])
		.await;
		let mut session = session_on(&connection);
		session
			.add(TestUser {
				id: Some(1),
				name: "Charlie".to_string(),
				email: "charlie@example.com".to_string(),
			})
			.await
			.unwrap();
		assert_eq!(session.dirty_count(), 1);

		// Act
		session.flush().await.unwrap();

		// Assert
		assert_eq!(session.dirty_count(), 0);
		assert_eq!(session.identity_count(), 1);
		let rows = query_rows(&connection, "SELECT name FROM users WHERE id = 1").await;
		assert_eq!(rows[0].get::<String>("name").as_deref(), Some("Charlie"));
	}

	#[rstest]
	#[tokio::test]
	async fn test_session_flush_generated_only_update_is_noop() {
		// Arrange: no table, so any UPDATE statement would fail.
		let connection = sqlite_database(&[]).await;
		let mut session = session_on(&connection);
		session
			.add(GeneratedOnlyUser {
				id: Some(7),
				full_name: "Computed".to_string(),
			})
			.await
			.unwrap();
		assert_eq!(session.dirty_count(), 1);

		// Act
		session.flush().await.unwrap();

		// Assert
		assert_eq!(session.dirty_count(), 0);
	}

	#[rstest]
	#[tokio::test]
	async fn test_session_flush_generated_only_insert_errors() {
		// Arrange
		let connection = sqlite_database(&[]).await;
		let mut session = session_on(&connection);
		session
			.add(GeneratedOnlyUser {
				id: None,
				full_name: "Computed".to_string(),
			})
			.await
			.unwrap();

		// Act
		let error = session
			.flush()
			.await
			.expect_err("generated-only insert should fail before rendering empty SQL");

		// Assert
		assert_eq!(
			error.to_string(),
			"Flush error: Cannot insert generated_only_users because no writable fields remain after filtering generated and defaulted columns"
		);
	}

	#[rstest]
	#[tokio::test]
	async fn test_session_delete_object() {
		// Arrange
		let connection = sqlite_database(&[
			USERS_TABLE,
			"INSERT INTO users VALUES (1, 'Dave', 'dave@example.com')",
		])
		.await;
		let mut session = session_on(&connection);
		let user = TestUser {
			id: Some(1),
			name: "Dave".to_string(),
			email: "dave@example.com".to_string(),
		};

		// Act
		session.delete(user).await.unwrap();
		session.flush().await.unwrap();

		// Assert
		let retrieved: Option<TestUser> = session.get(1).await.unwrap();
		assert_eq!(retrieved, None);
		assert!(
			query_rows(&connection, "SELECT id FROM users")
				.await
				.is_empty()
		);
	}

	#[rstest]
	#[tokio::test]
	async fn test_session_close() {
		// Arrange
		let connection = sqlite_database(&[]).await;
		let session = session_on(&connection);
		assert!(!session.is_closed());

		// Act
		let result = session.close().await;

		// Assert
		assert_eq!(result, Ok(()));
	}

	#[rstest]
	#[tokio::test]
	async fn test_session_multiple_objects() {
		// Arrange
		let connection = sqlite_database(&[]).await;
		let mut session = session_on(&connection);

		// Act
		for i in 1..=5 {
			session
				.add(TestUser {
					id: Some(i),
					name: format!("User{}", i),
					email: format!("user{}@example.com", i),
				})
				.await
				.unwrap();
		}

		// Assert
		assert_eq!(session.identity_count(), 5);
		assert_eq!(session.dirty_count(), 5);
	}

	#[rstest]
	#[tokio::test]
	async fn test_session_delete_removes_from_dirty() {
		// Arrange
		let connection = sqlite_database(&[]).await;
		let mut session = session_on(&connection);
		let user = TestUser {
			id: Some(1),
			name: "Henry".to_string(),
			email: "henry@example.com".to_string(),
		};
		session.add(user.clone()).await.unwrap();
		assert_eq!(session.dirty_count(), 1);

		// Act
		session.delete(user).await.unwrap();

		// Assert
		assert_eq!(session.dirty_count(), 0);
	}

	#[rstest]
	#[tokio::test]
	async fn test_session_add_without_pk_succeeds() {
		// Arrange
		let connection = sqlite_database(&[]).await;
		let mut session = session_on(&connection);
		let user = TestUser {
			id: None,
			name: "NewUser".to_string(),
			email: "newuser@example.com".to_string(),
		};

		// Act
		let result = session.add(user).await;

		// Assert
		assert_eq!(result, Ok(()));
		assert_eq!(session.dirty_count(), 1);
	}

	#[test]
	fn test_session_error_database_error_display() {
		let err = SessionError::DatabaseError("connection failed".to_string());
		assert_eq!(err.to_string(), "Database error: connection failed");
	}

	#[test]
	fn test_session_error_object_not_found_display() {
		let err = SessionError::ObjectNotFound("user:123".to_string());
		assert_eq!(err.to_string(), "Object not found: user:123");
	}

	#[test]
	fn test_session_error_serialization_error_display() {
		let err = SessionError::SerializationError("invalid json".to_string());
		assert_eq!(err.to_string(), "Serialization error: invalid json");
	}

	#[test]
	fn test_session_error_invalid_state_display() {
		let err = SessionError::InvalidState("session closed".to_string());
		assert_eq!(err.to_string(), "Invalid state: session closed");
	}

	#[test]
	fn test_session_error_flush_error_display() {
		let err = SessionError::FlushError("failed to write".to_string());
		assert_eq!(err.to_string(), "Flush error: failed to write");
	}

	#[test]
	fn test_session_error_is_std_error() {
		let err: Box<dyn std::error::Error> =
			Box::new(SessionError::DatabaseError("test".to_string()));
		assert_eq!(err.to_string(), "Database error: test");
	}

	#[test]
	fn test_should_skip_flush_column_keeps_regular_id_suffix_fields() {
		let field = test_field_info(
			"external_id",
			"reinhardt.orm.models.CharField",
			false,
			false,
		);

		assert!(!super::should_skip_flush_column(
			"external_id",
			"external_id",
			Some(&field)
		));
	}

	#[test]
	fn test_should_skip_flush_column_skips_relation_managed_fields() {
		let mut field = test_field_info(
			"author_id",
			"reinhardt.orm.models.IntegerField",
			false,
			false,
		);
		field.attributes.insert(
			"relation_managed".to_string(),
			crate::orm::fields::FieldKwarg::Bool(true),
		);

		assert!(super::should_skip_flush_column(
			"author_id",
			"author_id",
			Some(&field)
		));
	}

	#[test]
	fn test_should_skip_flush_column_keeps_relation_id_storage_fields() {
		let mut field = test_field_info(
			"author_id",
			"reinhardt.orm.models.IntegerField",
			false,
			false,
		);
		field.attributes.insert(
			"relation_managed".to_string(),
			crate::orm::fields::FieldKwarg::Bool(true),
		);
		field.attributes.insert(
			"fk_id_field".to_string(),
			crate::orm::fields::FieldKwarg::Bool(true),
		);

		assert!(!super::should_skip_flush_column(
			"author_id",
			"author_id",
			Some(&field)
		));
	}

	#[rstest]
	#[tokio::test]
	async fn test_session_flush_insert_new_object_without_pk() {
		// Arrange
		let connection = sqlite_database(&[USERS_TABLE]).await;
		let mut session = session_on(&connection);
		session
			.add(TestUser {
				id: None,
				name: "NewUser".to_string(),
				email: "newuser@example.com".to_string(),
			})
			.await
			.unwrap();

		// Act
		session.flush().await.unwrap();

		// Assert
		assert_eq!(session.dirty_count(), 0);
		let rows = query_rows(&connection, "SELECT name FROM users").await;
		assert_eq!(rows.len(), 1);
		assert_eq!(rows[0].get::<String>("name").as_deref(), Some("NewUser"));
	}

	#[rstest]
	#[tokio::test]
	async fn test_session_flush_roundtrips_scalar_json_fields() {
		// Arrange
		let connection = sqlite_database(&[JSON_SCALAR_TABLE]).await;
		let mut session = session_on(&connection);
		session
			.add(JsonScalarModel {
				id: None,
				external_id: "external-1".to_string(),
				name_json: Json::new("draft".to_string()),
				flag_json: Json::new(true),
				optional_json: Some(Json::new(serde_json::json!({ "stage": "draft" }))),
				publish_date: Some("2026-07-01".to_string()),
			})
			.await
			.unwrap();

		// Act
		session.flush().await.unwrap();

		// Assert
		let rows = query_rows(
			&connection,
			"SELECT external_id, name_json, flag_json, optional_json, publish_date \
			 FROM json_scalar_models WHERE id = 1",
		)
		.await;
		let stored = &rows[0];
		assert_eq!(
			stored.get::<String>("external_id").as_deref(),
			Some("external-1")
		);
		assert_eq!(
			stored.get::<String>("name_json").as_deref(),
			Some("\"draft\"")
		);
		assert_eq!(stored.get::<String>("flag_json").as_deref(), Some("true"));
		assert_eq!(
			stored.get::<String>("optional_json").as_deref(),
			Some("{\"stage\":\"draft\"}")
		);
		assert_eq!(
			stored.get::<String>("publish_date").as_deref(),
			Some("2026-07-01")
		);

		let loaded: JsonScalarModel = session.get(1).await.unwrap().unwrap();
		assert_eq!(loaded.name_json.as_inner(), "draft");
		assert!(*loaded.flag_json.as_inner());
		assert_eq!(loaded.external_id, "external-1");
		assert_eq!(
			loaded.optional_json.unwrap().as_inner(),
			&serde_json::json!({ "stage": "draft" })
		);
		assert_eq!(loaded.publish_date.as_deref(), Some("2026-07-01"));
	}

	#[rstest]
	#[tokio::test]
	async fn test_session_flush_updates_nullable_json_and_id_suffix_fields() {
		// Arrange
		let connection = sqlite_database(&[
			JSON_SCALAR_TABLE,
			"INSERT INTO json_scalar_models \
			 (id, external_id, name_json, flag_json, optional_json, publish_date) \
			 VALUES (1, 'external-1', '\"draft\"', 'true', '{\"stage\":\"draft\"}', '2026-07-01')",
		])
		.await;
		let mut session = session_on(&connection);
		session
			.add(JsonScalarModel {
				id: Some(1),
				external_id: "external-2".to_string(),
				name_json: Json::new("revised".to_string()),
				flag_json: Json::new(false),
				optional_json: None,
				publish_date: Some("2026-07-08".to_string()),
			})
			.await
			.unwrap();

		// Act
		session.flush().await.unwrap();

		// Assert
		let rows = query_rows(
			&connection,
			"SELECT external_id, name_json, flag_json, optional_json, publish_date \
			 FROM json_scalar_models WHERE id = 1",
		)
		.await;
		let stored = &rows[0];
		assert_eq!(
			stored.get::<String>("external_id").as_deref(),
			Some("external-2")
		);
		assert_eq!(
			stored.get::<String>("name_json").as_deref(),
			Some("\"revised\"")
		);
		assert_eq!(stored.get::<String>("flag_json").as_deref(), Some("false"));
		assert_eq!(stored.get::<Option<String>>("optional_json"), Some(None));
		assert_eq!(
			stored.get::<String>("publish_date").as_deref(),
			Some("2026-07-08")
		);
	}

	#[rstest]
	#[tokio::test]
	async fn test_session_preserves_json_null_distinct_from_sql_null() {
		// Arrange
		let connection = sqlite_database(&[JSON_SCALAR_TABLE]).await;
		let mut session = session_on(&connection);
		for (external_id, optional_json) in [
			("json-null", Some(Json::new(serde_json::Value::Null))),
			("sql-null", None),
		] {
			session
				.add(JsonScalarModel {
					id: None,
					external_id: external_id.to_string(),
					name_json: Json::new("draft".to_string()),
					flag_json: Json::new(true),
					optional_json,
					publish_date: None,
				})
				.await
				.unwrap();
		}

		// Act
		session.flush().await.unwrap();

		// Assert
		let rows = query_rows(
			&connection,
			"SELECT external_id, optional_json FROM json_scalar_models",
		)
		.await;
		let stored = |external_id: &str| {
			rows.iter()
				.find(|row| row.get::<String>("external_id").as_deref() == Some(external_id))
				.expect("stored row should exist")
				.get::<Option<String>>("optional_json")
		};
		assert_eq!(stored("json-null"), Some(Some("null".to_owned())));
		assert_eq!(stored("sql-null"), Some(None));

		let reader = session_on(&connection);
		let loaded = reader.list_all::<JsonScalarModel>().await.unwrap();
		let loaded_optional = |external_id: &str| {
			loaded
				.iter()
				.find(|model| model.external_id == external_id)
				.expect("loaded model should exist")
				.optional_json
				.clone()
		};
		assert_eq!(
			loaded_optional("json-null").map(|json| json.as_inner().clone()),
			Some(serde_json::Value::Null)
		);
		assert_eq!(loaded_optional("sql-null"), None);
	}
}
