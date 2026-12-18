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
//!
//! A flush writes each tracked object through its model's manager,
//! [`Model::objects`], so manager hooks and write events run exactly as they
//! do for [`Model::save`] and [`Model::delete`]. Flush listeners registered on
//! the connection observe the flush as a whole.

use crate::backends::types::{DatabaseType, RowLockCapabilities};
use crate::orm::connection::{DatabaseBackend, DatabaseConnection, OrmExecutor, QueryRow};
use crate::orm::custom_manager::{CreateWithConnOutcome, CustomManager};
use crate::orm::events::FlushId;
use crate::orm::field_codec::database_value_to_query_value;
use crate::orm::manager::{build_select_sql_checked, primary_key_is_unset};
use crate::orm::model::Model;
use crate::orm::query::{OrmQuery, QuerySet};
use crate::orm::{DatabaseValue, FieldCodecError};
use reinhardt_core::exception::{DatabaseError, DatabaseErrorKind, Error};
use reinhardt_query::{
	Alias, ColumnRef, Expr, ExprTrait, LockType, Query as RQuery, SelectStatement,
};
use std::any::Any;
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;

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
	/// A flush write or flush listener failed with a classified database error.
	///
	/// A listener veto is reported with [`DatabaseErrorKind::Vetoed`].
	Database {
		/// Driver-independent classification of the failure.
		kind: DatabaseErrorKind,
		/// Description of the failure.
		message: String,
	},
}

impl SessionError {
	/// Converts the failure of a flush write or flush listener.
	fn from_flush(error: Error) -> Self {
		match error {
			Error::Database(error) => Self::Database {
				kind: error.kind(),
				message: error.to_string(),
			},
			error => Self::FlushError(error.to_string()),
		}
	}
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
			Self::Database { message, .. } => write!(f, "Database error: {}", message),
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

/// Future of a write that a tracked model runs through its manager.
type WriteFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The result of inserting a tracked model.
enum InsertOutcome {
	/// The row was inserted; holds the model as stored.
	Inserted(Box<dyn TrackedModel>),
	/// Nothing was inserted.
	NotInserted(Error),
	/// The row was inserted, but reloading it failed.
	InsertedNotLoaded(Error),
}

/// A model the session tracks, with its type erased so that one identity map
/// holds every model type.
///
/// Writes go through the model's manager, [`Model::objects`], so manager hooks
/// and write events run as they do for [`Model::save`] and [`Model::delete`].
trait TrackedModel: Send + Sync {
	/// Returns the model for downcasting to its concrete type.
	fn as_any(&self) -> &dyn Any;

	/// Returns the identity-map key, or `None` while the primary key is unassigned.
	fn identity_key(&self) -> Option<String>;

	/// Returns the primary key when it is stored as a 32- or 64-bit integer.
	fn integer_primary_key(&self) -> Option<i64>;

	/// Inserts the model and returns it as stored.
	fn insert<'a>(&'a self, executor: &'a mut dyn OrmExecutor) -> WriteFuture<'a, InsertOutcome>;

	/// Updates the model's row and returns the model as stored.
	fn update<'a>(
		&'a self,
		executor: &'a mut dyn OrmExecutor,
	) -> WriteFuture<'a, reinhardt_core::exception::Result<Box<dyn TrackedModel>>>;

	/// Deletes the model's row.
	fn delete<'a>(
		&'a self,
		executor: &'a mut dyn OrmExecutor,
	) -> WriteFuture<'a, reinhardt_core::exception::Result<()>>;
}

struct Tracked<T>(T);

impl<T: Model + 'static> TrackedModel for Tracked<T> {
	fn as_any(&self) -> &dyn Any {
		&self.0
	}

	fn identity_key(&self) -> Option<String> {
		self.0
			.primary_key()
			.filter(|primary_key| !primary_key_is_unset::<T>(primary_key))
			.map(|primary_key| identity_key::<T>(&primary_key))
	}

	fn integer_primary_key(&self) -> Option<i64> {
		let primary_key = self.0.primary_key()?;
		match T::primary_key_database_value(&primary_key).ok()? {
			DatabaseValue::I32(value) => Some(i64::from(value)),
			DatabaseValue::I64(value) => Some(value),
			_ => None,
		}
	}

	fn insert<'a>(&'a self, executor: &'a mut dyn OrmExecutor) -> WriteFuture<'a, InsertOutcome> {
		Box::pin(async move {
			let manager = T::objects();
			match manager.create_with_conn_outcome(executor, &self.0).await {
				CreateWithConnOutcome::Created(stored) => {
					InsertOutcome::Inserted(Box::new(Tracked(stored)))
				}
				CreateWithConnOutcome::FailedBeforeInsert(error) => {
					InsertOutcome::NotInserted(error)
				}
				CreateWithConnOutcome::FailedAfterInsert(error) => {
					InsertOutcome::InsertedNotLoaded(error)
				}
			}
		})
	}

	fn update<'a>(
		&'a self,
		executor: &'a mut dyn OrmExecutor,
	) -> WriteFuture<'a, reinhardt_core::exception::Result<Box<dyn TrackedModel>>> {
		Box::pin(async move {
			let manager = T::objects();
			let stored = manager.update_with_conn(executor, &self.0).await?;
			Ok(Box::new(Tracked(stored)) as Box<dyn TrackedModel>)
		})
	}

	fn delete<'a>(
		&'a self,
		executor: &'a mut dyn OrmExecutor,
	) -> WriteFuture<'a, reinhardt_core::exception::Result<()>> {
		Box::pin(async move {
			let primary_key = self.0.primary_key().ok_or_else(|| {
				Error::from(DatabaseError::new(
					DatabaseErrorKind::Query,
					"Cannot delete model without primary key",
				))
			})?;
			let manager = T::objects();
			manager.delete_with_conn(executor, primary_key).await
		})
	}
}

/// Returns the identity-map key of the `T` row with `primary_key`.
fn identity_key<T: Model>(primary_key: &T::PrimaryKey) -> String {
	format!("{}:{}", T::table_name(), primary_key)
}

/// A tracked model that the next flush inserts or updates.
#[derive(Clone)]
struct PendingWrite {
	/// Identity-map key of the model.
	key: String,
	/// Table of the model.
	table: &'static str,
	/// How the next flush writes the model.
	kind: PendingWriteKind,
}

#[derive(Clone, Copy)]
enum PendingWriteKind {
	/// Insert a new row; `generated_primary_key` is set when the database
	/// assigns the primary key.
	Insert { generated_primary_key: bool },
	/// Update the existing row.
	Update,
}

/// A model whose row the next flush deletes.
struct PendingDelete {
	/// Identity-map key of the model.
	key: String,
	model: Box<dyn TrackedModel>,
}

/// How a failed flush write leaves its model.
enum WriteFailure {
	/// The model stays pending, so the next flush retries the write.
	Pending(SessionError),
	/// The row may have been written, so the model is no longer tracked.
	Untracked(SessionError),
}

/// SQLAlchemy-style ORM session with identity map and unit of work.
///
/// A session tracks objects and writes them with [`Self::flush`], but it does
/// not own a database transaction. Use [`DatabaseConnection::atomic`] with
/// [`Self::flush_with_connection`] for atomic writes, and discard or recreate
/// a session when tracked state must be abandoned.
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
	/// Identity map: tracked models by table and primary key.
	identity_map: HashMap<String, Box<dyn TrackedModel>>,
	/// Models to insert or update, in the order they were added.
	pending_writes: VecDeque<PendingWrite>,
	/// Models to delete, in the order they were deleted.
	pending_deletes: VecDeque<PendingDelete>,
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
			pending_writes: VecDeque::new(),
			pending_deletes: VecDeque::new(),
			is_closed: false,
			new_object_counter: 0,
			last_generated_ids: Vec::new(),
		}
	}

	/// Add an object to the session for tracking
	///
	/// Objects with a primary key will be tracked for UPDATE operations.
	/// Objects without a primary key (None) will be tracked for INSERT operations.
	/// The object's fields are encoded here, so a field codec error is returned
	/// before the object is tracked.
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
		let is_new = obj
			.primary_key()
			.is_none_or(|primary_key| primary_key_is_unset::<T>(&primary_key));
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
		obj.encode_database_fields()?;

		let tracked = Tracked(obj);
		let assigned_key = tracked.identity_key();
		let kind = if is_new {
			PendingWriteKind::Insert {
				generated_primary_key: assigned_key.is_none(),
			}
		} else {
			PendingWriteKind::Update
		};
		let key = assigned_key.unwrap_or_else(|| {
			let counter = self.new_object_counter;
			self.new_object_counter += 1;
			format!("{}:__new__{}", T::table_name(), counter)
		});

		self.identity_map.insert(key.clone(), Box::new(tracked));
		match self
			.pending_writes
			.iter_mut()
			.find(|pending| pending.key == key)
		{
			Some(pending) => pending.kind = kind,
			None => self.pending_writes.push_back(PendingWrite {
				key,
				table: T::table_name(),
				kind,
			}),
		}

		Ok(())
	}

	/// Get an object by primary key
	///
	/// On an identity-map miss, the logical key is encoded with
	/// [`Model::primary_key_database_values`] and bound as query parameters.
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

		let key = identity_key::<T>(&id);

		// Check identity map first
		if let Some(tracked) = self.identity_map.get(&key) {
			return tracked
				.as_any()
				.downcast_ref::<T>()
				.cloned()
				.map(Some)
				.ok_or_else(|| {
					SessionError::InvalidState("Type mismatch in identity map".to_string())
				});
		}

		if T::field_metadata().is_empty() {
			// Without field metadata, typically a model that does not use the
			// model macro, a row cannot be decoded into the model.
			return Ok(None);
		}

		let mut select_query = RQuery::select();
		select_query
			.column(ColumnRef::Asterisk)
			.from(Alias::new(T::table_name()));
		for (column, value) in T::primary_key_database_values(&id)? {
			select_query.and_where(
				Expr::col(Alias::new(column)).eq(Expr::val(database_value_to_query_value(value))),
			);
		}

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
		let obj: T = QueryRow::from_backend_row(row)
			.deserialize_model()
			.map_err(SessionError::FieldCodec)?;

		self.identity_map
			.insert(key, Box::new(Tracked(obj.clone())));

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
	/// Inserts and updates run first, in the order the objects were added,
	/// then deletes, in the order they were requested. Each write goes through
	/// the model's manager and is its own write unit, so a flush as a whole is
	/// not atomic. When a write fails, the writes before it stay written and
	/// the next flush does not repeat them; the failed write and the writes
	/// after it stay pending. Use [`Self::flush_with_connection`] inside
	/// [`DatabaseConnection::atomic`] to commit every write together.
	///
	/// An insert whose row was written but could not be reloaded, which can
	/// happen on MySQL, is no longer tracked, and its error is returned.
	///
	/// Flush listeners receive `before_flush` before the first write and
	/// `after_flush` after the last one. A `before_flush` error vetoes the
	/// flush and is returned as [`SessionError::Database`] with
	/// [`DatabaseErrorKind::Vetoed`]. A flush with nothing pending notifies
	/// no listener.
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
	/// See [`Self::flush`] for the order of the writes and how a failure
	/// leaves them.
	pub async fn flush_with_connection<E>(&mut self, connection: &mut E) -> Result<(), SessionError>
	where
		E: OrmExecutor,
	{
		self.check_closed()?;
		self.last_generated_ids.clear();
		if self.pending_writes.is_empty() && self.pending_deletes.is_empty() {
			return Ok(());
		}

		let executor: &mut dyn OrmExecutor = connection;
		let flush_listeners = executor
			.event_scope()
			.map(|scope| scope.registry().clone())
			.filter(|registry| registry.has_flush_listeners());
		let flush_id = FlushId::now_v7();
		if let Some(registry) = &flush_listeners {
			registry
				.dispatch_before_flush(flush_id, executor)
				.await
				.map_err(SessionError::from_flush)?;
		}

		while let Some(pending) = self.pending_writes.front().cloned() {
			match self.flush_write(&pending, executor).await {
				Ok(()) => {
					self.pending_writes.pop_front();
				}
				Err(WriteFailure::Pending(error)) => return Err(error),
				Err(WriteFailure::Untracked(error)) => {
					self.pending_writes.pop_front();
					return Err(error);
				}
			}
		}

		while let Some(pending) = self.pending_deletes.front() {
			pending
				.model
				.delete(executor)
				.await
				.map_err(SessionError::from_flush)?;
			self.identity_map.remove(&pending.key);
			self.pending_deletes.pop_front();
		}

		if let Some(registry) = &flush_listeners {
			registry
				.dispatch_after_flush(flush_id, executor)
				.await
				.map_err(SessionError::from_flush)?;
		}

		Ok(())
	}

	/// Inserts or updates one pending model and tracks it as stored.
	async fn flush_write(
		&mut self,
		pending: &PendingWrite,
		executor: &mut dyn OrmExecutor,
	) -> Result<(), WriteFailure> {
		let Some(model) = self.identity_map.get(&pending.key) else {
			return Err(WriteFailure::Untracked(SessionError::InvalidState(
				format!("pending object {} is not in the identity map", pending.key),
			)));
		};

		let stored = match pending.kind {
			PendingWriteKind::Insert {
				generated_primary_key,
			} => match model.insert(executor).await {
				InsertOutcome::Inserted(stored) => {
					if generated_primary_key && let Some(id) = stored.integer_primary_key() {
						self.last_generated_ids.push((pending.table.to_owned(), id));
					}
					stored
				}
				InsertOutcome::NotInserted(error) => {
					return Err(WriteFailure::Pending(SessionError::from_flush(error)));
				}
				InsertOutcome::InsertedNotLoaded(error) => {
					self.identity_map.remove(&pending.key);
					return Err(WriteFailure::Untracked(SessionError::from_flush(error)));
				}
			},
			PendingWriteKind::Update => model
				.update(executor)
				.await
				.map_err(|error| WriteFailure::Pending(SessionError::from_flush(error)))?,
		};

		self.identity_map.remove(&pending.key);
		let key = stored.identity_key().unwrap_or_else(|| pending.key.clone());
		self.identity_map.insert(key, stored);
		Ok(())
	}

	/// Get the IDs generated during the last flush operation
	///
	/// Returns a `(table_name, generated_id)` tuple for each object the last
	/// flush inserted without an assigned primary key, when the database
	/// stores that key as a 32- or 64-bit integer.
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
	/// The next flush deletes the object's row through its model's manager.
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
		T::primary_key_database_values(&pk)?;

		let key = identity_key::<T>(&pk);
		self.pending_writes.retain(|pending| pending.key != key);
		let model: Box<dyn TrackedModel> = Box::new(Tracked(obj));
		match self
			.pending_deletes
			.iter_mut()
			.find(|pending| pending.key == key)
		{
			Some(pending) => pending.model = model,
			None => self.pending_deletes.push_back(PendingDelete { key, model }),
		}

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

	/// Get the number of objects waiting to be inserted or updated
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
		self.pending_writes.len()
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

#[cfg(test)]
mod tests {
	use super::*;
	use crate::backends::types::QueryValue;
	use crate::orm::Manager;
	use crate::orm::events::{
		FlushEventContext, FlushEventListener, WriteEventContext, WriteEventListener,
	};
	use crate::orm::fields::{BigIntegerField, CharField, Field, IntegerField};
	use crate::orm::inspection::FieldInfo;
	use crate::orm::json::Json;
	use crate::orm::query::{Filter, FilterOperator, FilterValue};
	use crate::orm::test_connection::TestConnection;
	use async_trait::async_trait;
	use rstest::*;
	use serde::{Deserialize, Serialize};
	use serde_json::Value;
	use std::collections::HashMap;
	use std::sync::{Arc, Mutex};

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
	struct ByteSessionModel {
		id: i64,
		payload: Vec<u8>,
	}

	impl Model for ByteSessionModel {
		type PrimaryKey = i64;
		type Fields = TestUserFields;
		type Objects = Manager<Self>;

		fn table_name() -> &'static str {
			"byte_session_models"
		}

		fn new_fields() -> Self::Fields {
			TestUserFields
		}

		fn primary_key(&self) -> Option<i64> {
			Some(self.id)
		}

		fn set_primary_key(&mut self, value: i64) {
			self.id = value;
		}

		fn field_metadata() -> Vec<FieldInfo> {
			vec![
				test_field_info("id", "BigIntegerField", false, true),
				typed_test_field_info(
					"payload",
					"BinaryField",
					crate::orm::DatabaseStorageKind::Bytes,
				),
			]
		}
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

	fn test_user(id: Option<i64>, name: &str) -> TestUser {
		TestUser {
			id,
			name: name.to_owned(),
			email: format!("{}@example.com", name.to_lowercase()),
		}
	}

	/// A user whose manager prefixes the name on save and refuses to delete
	/// rows named `keep`.
	#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
	struct HookedUser {
		id: Option<i64>,
		name: String,
		email: String,
	}

	#[derive(Default)]
	struct HookedUserManager;

	impl CustomManager for HookedUserManager {
		type Model = HookedUser;

		fn new() -> Self {
			Self
		}

		fn before_save(&self, model: &mut HookedUser) -> reinhardt_core::exception::Result<()> {
			model.name = format!("hooked-{}", model.name);
			Ok(())
		}

		fn before_delete(&self, model: &HookedUser) -> reinhardt_core::exception::Result<()> {
			if model.name == "keep" {
				return Err(
					DatabaseError::new(DatabaseErrorKind::Query, "rows named keep stay").into(),
				);
			}
			Ok(())
		}
	}

	impl Model for HookedUser {
		type PrimaryKey = i64;
		type Fields = TestUserFields;
		type Objects = HookedUserManager;

		fn table_name() -> &'static str {
			"users"
		}

		fn primary_key(&self) -> Option<Self::PrimaryKey> {
			self.id
		}

		fn set_primary_key(&mut self, value: Self::PrimaryKey) {
			self.id = Some(value);
		}

		fn new_fields() -> Self::Fields {
			TestUserFields
		}

		fn field_metadata() -> Vec<FieldInfo> {
			TestUser::field_metadata()
		}
	}

	type EventLog = Arc<Mutex<Vec<String>>>;

	/// Records `TestUser` write events and vetoes the insert of the user named
	/// in `veto` while it is set.
	struct UserWrites {
		log: EventLog,
		veto: Arc<Mutex<Option<String>>>,
	}

	impl UserWrites {
		fn new(log: EventLog) -> Self {
			Self {
				log,
				veto: Arc::default(),
			}
		}
	}

	#[async_trait]
	impl WriteEventListener for UserWrites {
		async fn before_insert(
			&self,
			_context: &mut WriteEventContext<'_>,
			values: &Value,
		) -> reinhardt_core::exception::Result<()> {
			let name = values["name"].as_str().unwrap_or_default();
			if self.veto.lock().unwrap().as_deref() == Some(name) {
				return Err(reinhardt_core::exception::Error::Validation(format!(
					"{name} is not allowed"
				)));
			}
			self.log
				.lock()
				.unwrap()
				.push(format!("before_insert:{name}"));
			Ok(())
		}

		async fn before_update(
			&self,
			_context: &mut WriteEventContext<'_>,
			values: &Value,
		) -> reinhardt_core::exception::Result<()> {
			let name = values["name"].as_str().unwrap_or_default();
			self.log
				.lock()
				.unwrap()
				.push(format!("before_update:{name}"));
			Ok(())
		}

		async fn before_delete(
			&self,
			context: &mut WriteEventContext<'_>,
		) -> reinhardt_core::exception::Result<()> {
			let primary_key = context.primary_key().map(Value::to_string);
			self.log
				.lock()
				.unwrap()
				.push(format!("before_delete:{}", primary_key.unwrap_or_default()));
			Ok(())
		}
	}

	/// Records flush events, and vetoes every flush when `veto` is set.
	struct Flushes {
		log: EventLog,
		veto: bool,
	}

	#[async_trait]
	impl FlushEventListener for Flushes {
		async fn before_flush(
			&self,
			context: &mut FlushEventContext<'_>,
		) -> reinhardt_core::exception::Result<()> {
			if self.veto {
				return Err(reinhardt_core::exception::Error::Validation(
					"flushes are closed".to_owned(),
				));
			}
			self.log
				.lock()
				.unwrap()
				.push(format!("before_flush:{}", context.flush_id()));
			Ok(())
		}

		async fn after_flush(
			&self,
			context: &mut FlushEventContext<'_>,
		) -> reinhardt_core::exception::Result<()> {
			self.log
				.lock()
				.unwrap()
				.push(format!("after_flush:{}", context.flush_id()));
			Ok(())
		}
	}

	async fn user_names(connection: &TestConnection) -> Vec<String> {
		query_rows(connection, "SELECT name FROM users ORDER BY id")
			.await
			.iter()
			.map(|row| row.get::<String>("name").unwrap())
			.collect()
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
	const GENERATED_ONLY_USERS_TABLE: &str =
		"CREATE TABLE generated_only_users (id INTEGER PRIMARY KEY, full_name TEXT NOT NULL)";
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
	#[case::base64_alphabet("abcd")]
	#[case::multibyte("名前")]
	#[tokio::test]
	async fn session_reads_text_stored_in_a_byte_field_as_its_bytes(#[case] stored: &str) {
		// Arrange: SQLite returns a text value as text even in a BLOB column.
		let connection = sqlite_database(&[
			"CREATE TABLE byte_session_models (id INTEGER PRIMARY KEY, payload BLOB NOT NULL)",
		])
		.await;
		connection
			.execute(
				"INSERT INTO byte_session_models (id, payload) VALUES (1, ?)",
				vec![QueryValue::String(stored.to_owned())],
			)
			.await
			.unwrap();
		let mut session = session_on(&connection);

		// Act
		let model = session.get::<ByteSessionModel>(1).await.unwrap();

		// Assert: the stored bytes, not a base64 decoding of the text.
		assert_eq!(
			model,
			Some(ByteSessionModel {
				id: 1,
				payload: stored.as_bytes().to_vec(),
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
	async fn update_without_writable_fields_tracks_the_stored_row() {
		// Arrange: the generated column is never written, so the stored value wins.
		let connection = sqlite_database(&[
			GENERATED_ONLY_USERS_TABLE,
			"INSERT INTO generated_only_users VALUES (7, 'Stored')",
		])
		.await;
		let mut session = session_on(&connection);
		session
			.add(GeneratedOnlyUser {
				id: Some(7),
				full_name: "Computed".to_string(),
			})
			.await
			.unwrap();

		// Act
		session.flush().await.unwrap();

		// Assert
		assert_eq!(session.dirty_count(), 0);
		let tracked: Option<GeneratedOnlyUser> = session.get(7).await.unwrap();
		assert_eq!(
			tracked,
			Some(GeneratedOnlyUser {
				id: Some(7),
				full_name: "Stored".to_string(),
			})
		);
	}

	#[rstest]
	#[tokio::test]
	async fn update_of_a_missing_row_fails_and_stays_pending() {
		// Arrange
		let connection = sqlite_database(&[USERS_TABLE]).await;
		let mut session = session_on(&connection);
		session.add(test_user(Some(1), "Ghost")).await.unwrap();

		// Act
		let error = session
			.flush()
			.await
			.expect_err("an update must match its row");

		// Assert
		assert!(matches!(error, SessionError::Database { .. }), "{error:?}");
		assert_eq!(session.dirty_count(), 1);
		assert!(
			query_rows(&connection, "SELECT id FROM users")
				.await
				.is_empty()
		);
	}

	#[rstest]
	#[tokio::test]
	async fn update_writes_null_to_timestamp_named_columns() {
		// Arrange
		let connection = sqlite_database(&[
			JSON_SCALAR_TABLE,
			"INSERT INTO json_scalar_models \
			 (id, external_id, name_json, flag_json, optional_json, publish_date) \
			 VALUES (1, 'external-1', '\"draft\"', 'true', NULL, '2026-07-01')",
		])
		.await;
		let mut session = session_on(&connection);
		session
			.add(JsonScalarModel {
				id: Some(1),
				external_id: "external-1".to_string(),
				name_json: Json::new("draft".to_string()),
				flag_json: Json::new(true),
				optional_json: None,
				publish_date: None,
			})
			.await
			.unwrap();

		// Act
		session.flush().await.unwrap();

		// Assert
		let rows = query_rows(
			&connection,
			"SELECT publish_date FROM json_scalar_models WHERE id = 1",
		)
		.await;
		assert_eq!(rows[0].get::<Option<String>>("publish_date"), Some(None));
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
			error,
			SessionError::Database {
				kind: DatabaseErrorKind::Query,
				message: "Cannot create generated_only_users because no writable fields remain after filtering generated and defaulted columns".to_owned(),
			}
		);
		assert_eq!(session.dirty_count(), 1);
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

	#[rstest]
	#[tokio::test]
	async fn flush_writes_through_the_model_manager() {
		// Arrange
		let connection = sqlite_database(&[USERS_TABLE]).await;
		let mut session = session_on(&connection);
		session
			.add(HookedUser {
				id: None,
				name: "Ivy".to_owned(),
				email: "ivy@example.com".to_owned(),
			})
			.await
			.unwrap();

		// Act
		session.flush().await.unwrap();

		// Assert: the manager hook ran, and the session tracks the stored row
		// even after the row is gone from the database.
		assert_eq!(user_names(&connection).await, ["hooked-Ivy"]);
		execute(&connection, "DELETE FROM users").await;
		let tracked: Option<HookedUser> = session.get(1).await.unwrap();
		assert_eq!(
			tracked,
			Some(HookedUser {
				id: Some(1),
				name: "hooked-Ivy".to_owned(),
				email: "ivy@example.com".to_owned(),
			})
		);
	}

	#[rstest]
	#[tokio::test]
	async fn a_manager_refusing_a_delete_keeps_the_row() {
		// Arrange
		let connection = sqlite_database(&[
			USERS_TABLE,
			"INSERT INTO users VALUES (1, 'keep', 'keep@example.com')",
		])
		.await;
		let mut session = session_on(&connection);
		session
			.delete(HookedUser {
				id: Some(1),
				name: "keep".to_owned(),
				email: "keep@example.com".to_owned(),
			})
			.await
			.unwrap();

		// Act
		let error = session
			.flush()
			.await
			.expect_err("the manager refuses the delete");

		// Assert
		assert_eq!(
			error,
			SessionError::Database {
				kind: DatabaseErrorKind::Query,
				message: "rows named keep stay".to_owned(),
			}
		);
		assert_eq!(user_names(&connection).await, ["keep"]);
	}

	#[rstest]
	#[tokio::test]
	async fn flush_runs_writes_in_request_order_inside_flush_events() {
		// Arrange
		let connection = sqlite_database(&[
			USERS_TABLE,
			"INSERT INTO users VALUES (1, 'Old', 'old@example.com')",
			"INSERT INTO users VALUES (2, 'Gone', 'gone@example.com')",
		])
		.await;
		let log = EventLog::default();
		let registry = connection.event_registry().unwrap();
		registry.register_write_listener::<TestUser>(UserWrites::new(log.clone()));
		registry.register_flush_listener(Flushes {
			log: log.clone(),
			veto: false,
		});
		let mut session = session_on(&connection);
		session.delete(test_user(Some(2), "Gone")).await.unwrap();
		for name in ["Cy", "Ann", "Bo"] {
			session.add(test_user(None, name)).await.unwrap();
		}
		session.add(test_user(Some(1), "New")).await.unwrap();

		// Act
		session.flush().await.unwrap();

		// Assert: inserts and updates in the order they were added, then deletes.
		let log = log.lock().unwrap().clone();
		let flush_id = log[0]
			.strip_prefix("before_flush:")
			.expect("the flush starts with before_flush")
			.to_owned();
		assert_eq!(
			log,
			[
				format!("before_flush:{flush_id}"),
				"before_insert:Cy".to_owned(),
				"before_insert:Ann".to_owned(),
				"before_insert:Bo".to_owned(),
				"before_update:New".to_owned(),
				"before_delete:2".to_owned(),
				format!("after_flush:{flush_id}"),
			]
		);
		assert_eq!(user_names(&connection).await, ["New", "Cy", "Ann", "Bo"]);
	}

	#[rstest]
	#[tokio::test]
	async fn a_flush_with_nothing_pending_notifies_no_flush_listener() {
		// Arrange
		let connection = sqlite_database(&[]).await;
		let log = EventLog::default();
		connection
			.event_registry()
			.unwrap()
			.register_flush_listener(Flushes {
				log: log.clone(),
				veto: false,
			});
		let mut session = session_on(&connection);

		// Act
		session.flush().await.unwrap();

		// Assert
		assert!(log.lock().unwrap().is_empty());
	}

	#[rstest]
	#[tokio::test]
	async fn a_before_flush_veto_writes_nothing() {
		// Arrange
		let connection = sqlite_database(&[USERS_TABLE]).await;
		connection
			.event_registry()
			.unwrap()
			.register_flush_listener(Flushes {
				log: EventLog::default(),
				veto: true,
			});
		let mut session = session_on(&connection);
		session.add(test_user(None, "Dan")).await.unwrap();

		// Act
		let error = session.flush().await.expect_err("the flush is vetoed");

		// Assert
		assert!(
			matches!(
				error,
				SessionError::Database {
					kind: DatabaseErrorKind::Vetoed,
					..
				}
			),
			"{error:?}"
		);
		assert_eq!(session.dirty_count(), 1);
		assert!(user_names(&connection).await.is_empty());
	}

	#[rstest]
	#[tokio::test]
	async fn a_vetoed_write_stays_pending_and_earlier_writes_are_not_repeated() {
		// Arrange: the first flush writes Ann, then the listener vetoes Bo.
		let connection = sqlite_database(&[USERS_TABLE]).await;
		let listener = UserWrites::new(EventLog::default());
		let veto = listener.veto.clone();
		*veto.lock().unwrap() = Some("Bo".to_owned());
		connection
			.event_registry()
			.unwrap()
			.register_write_listener::<TestUser>(listener);
		let mut session = session_on(&connection);
		for name in ["Ann", "Bo"] {
			session.add(test_user(None, name)).await.unwrap();
		}
		let error = session.flush().await.expect_err("Bo is vetoed");
		assert!(
			matches!(
				error,
				SessionError::Database {
					kind: DatabaseErrorKind::Vetoed,
					..
				}
			),
			"{error:?}"
		);
		assert_eq!(session.dirty_count(), 1);
		*veto.lock().unwrap() = None;

		// Act
		session.flush().await.unwrap();

		// Assert
		assert_eq!(session.dirty_count(), 0);
		assert_eq!(user_names(&connection).await, ["Ann", "Bo"]);
	}

	#[rstest]
	#[tokio::test]
	async fn generated_ids_cover_only_database_assigned_keys() {
		// Arrange
		let connection = sqlite_database(&[USERS_TABLE]).await;
		let mut session = session_on(&connection);
		session.add(test_user(None, "Ann")).await.unwrap();
		session.add_new(test_user(Some(10), "Bo")).await.unwrap();

		// Act
		session.flush().await.unwrap();

		// Assert
		assert_eq!(session.get_generated_ids(), [("users".to_owned(), 1)]);
		assert_eq!(user_names(&connection).await, ["Ann", "Bo"]);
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
