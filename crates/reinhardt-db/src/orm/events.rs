//! ORM event listeners.
//!
//! Each registered [`DatabaseConnection`](crate::orm::connection::DatabaseConnection)
//! carries one [`OrmEventRegistry`]. Listeners registered there receive four
//! kinds of events, all dispatched through the connection rather than through
//! thread-local or task-local state:
//!
//! - **Write events** ([`WriteEventListener`]): before and after the ORM
//!   inserts, updates, or deletes one model instance (a *single-instance
//!   write*): `Model::save*` / `delete*`, `Manager::create` / `update` /
//!   `delete` and their `*_with_conn` / `*_with_executor` forms,
//!   `QuerySet::create`, `get_or_create` / `update_or_create`, and each
//!   instance a `Session` flush writes. *Set writes* (`bulk_create`,
//!   `bulk_update`, `QuerySet::update_fields`, and query-based delete) never
//!   emit write events.
//! - **Relation change events** ([`RelationChangeListener`]): before and after
//!   many-to-many links are added, removed, or cleared.
//! - **Transaction events** ([`TransactionEventListener`]): the lifecycle of
//!   transactions the application opens through `atomic*` or the backend
//!   `begin*` methods.
//! - **Flush events** ([`FlushEventListener`]): before and after a `Session`
//!   flush.
//!
//! # Contract
//!
//! - Listeners run in registration order. The first listener that returns an
//!   error stops the rest.
//! - An error from a before event is a *veto*: the write, link change, or
//!   commit does not happen, and the call fails with
//!   [`DatabaseErrorKind::Vetoed`](reinhardt_core::exception::DatabaseErrorKind::Vetoed)
//!   carrying the listener's error as its source.
//! - An after event means the row or link was actually written. Deleting a
//!   missing primary key, an upsert that loses its insert race, and an insert
//!   whose stored row cannot be read back emit no after event.
//! - Write-event and relation-change listeners receive the executor of the
//!   write. When a table has such listeners, the write and the listeners' work
//!   form a *write unit*: they take effect or are undone together, in a
//!   transaction the ORM opens when the caller has none and in a savepoint
//!   inside the caller's transaction otherwise.
//! - A listener's own write through the executor it receives is itself a
//!   single-instance write, so listeners cascade. A cascade nested more than
//!   [`MAX_CASCADE_DEPTH`] levels deep fails.
//! - `after_commit` and `after_rollback` failures are logged; the remaining
//!   listeners still run and the caller receives the transaction's real
//!   outcome.
//!
//! # Examples
//!
//! ```no_run
//! use reinhardt_db::orm::events::{WriteEventContext, WriteEventListener};
//! use reinhardt_db::orm::{DatabaseConnection, Model};
//! use serde_json::Value as JsonValue;
//!
//! struct AuditInserts;
//!
//! #[async_trait::async_trait]
//! impl WriteEventListener for AuditInserts {
//!     async fn after_insert(
//!         &self,
//!         context: &mut WriteEventContext<'_>,
//!         stored: &JsonValue,
//!     ) -> reinhardt_core::exception::Result<()> {
//!         let executor = context.executor();
//!         // Write the audit row through `executor` so it commits or rolls
//!         // back together with the insert.
//!         let _ = (executor, stored);
//!         Ok(())
//!     }
//! }
//!
//! # fn register<M: Model>(connection: DatabaseConnection) -> reinhardt_core::exception::Result<()> {
//! connection.event_registry()?.register_write_listener::<M>(AuditInserts);
//! # Ok(())
//! # }
//! ```

use std::any::Any;
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::RwLock;
use reinhardt_core::exception::{DatabaseError, DatabaseErrorKind, Error, Result};
use serde_json::Value as JsonValue;

use super::Model;
use super::connection::{OrmExecutor, TransactionExecutor};
use super::relationship::RelationshipType;
use super::write_unit::{TransactionExecutorOrm, finish_write_unit};
use crate::backends::events::ConnectionEventHooks;
pub use crate::backends::events::TransactionId;
use crate::backends::transaction_escape::{AtomicScopeDatabase, within_atomic_scope};

/// Identifies one write or one link change.
///
/// The before and after events of the same write share it, so a listener can
/// relate them. It identifies the write, not the row.
pub type WriteId = uuid::Uuid;

/// Identifies one session flush.
pub type FlushId = uuid::Uuid;

/// How many write units a listener cascade may nest before it fails.
pub const MAX_CASCADE_DEPTH: usize = 16;

/// Context of one write event.
pub struct WriteEventContext<'a> {
	table: &'a str,
	primary_key: Option<&'a JsonValue>,
	write_id: WriteId,
	executor: &'a mut (dyn OrmExecutor + 'a),
}

impl<'a> WriteEventContext<'a> {
	/// Returns the table of the model being written.
	pub fn table(&self) -> &str {
		self.table
	}

	/// Returns the primary key of the instance, encoded as JSON.
	///
	/// A composite primary key is an object that maps each key column to its
	/// value.
	///
	/// It is `None` before an insert whose primary key the database generates.
	pub fn primary_key(&self) -> Option<&JsonValue> {
		self.primary_key
	}

	/// Returns the id shared by the before and after events of this write.
	pub fn write_id(&self) -> WriteId {
		self.write_id
	}

	/// Returns the executor of the write.
	///
	/// Work done through it belongs to the write unit, so it takes effect or is
	/// undone together with the write.
	pub fn executor(&mut self) -> &mut (dyn OrmExecutor + 'a) {
		&mut *self.executor
	}
}

/// Context of one relation change event.
pub struct RelationChangeContext<'a> {
	through_table: &'a str,
	source_key: &'a JsonValue,
	target_key: Option<&'a JsonValue>,
	write_id: WriteId,
	executor: &'a mut (dyn OrmExecutor + 'a),
}

impl<'a> RelationChangeContext<'a> {
	/// Returns the table that stores the relation's links.
	pub fn through_table(&self) -> &str {
		self.through_table
	}

	/// Returns the primary key of the instance that owns the relation.
	pub fn source_key(&self) -> &JsonValue {
		self.source_key
	}

	/// Returns the primary key of the linked instance.
	///
	/// It is `None` for a clear, which removes every link of the source.
	pub fn target_key(&self) -> Option<&JsonValue> {
		self.target_key
	}

	/// Returns the id shared by the before and after events of this change.
	pub fn write_id(&self) -> WriteId {
		self.write_id
	}

	/// Returns the executor of the link change.
	///
	/// Work done through it takes effect or is undone together with the
	/// change.
	pub fn executor(&mut self) -> &mut (dyn OrmExecutor + 'a) {
		&mut *self.executor
	}
}

/// Context of `after_begin` and `before_commit` transaction events.
pub struct TransactionEventContext<'a> {
	transaction_id: TransactionId,
	executor: &'a mut (dyn OrmExecutor + 'a),
}

impl<'a> TransactionEventContext<'a> {
	/// Returns the id of the transaction.
	pub fn transaction_id(&self) -> TransactionId {
		self.transaction_id
	}

	/// Returns the executor of the transaction.
	pub fn executor(&mut self) -> &mut (dyn OrmExecutor + 'a) {
		&mut *self.executor
	}
}

/// Context of one flush event.
pub struct FlushEventContext<'a> {
	flush_id: FlushId,
	executor: &'a mut (dyn OrmExecutor + 'a),
}

impl<'a> FlushEventContext<'a> {
	/// Returns the id shared by the before and after events of this flush.
	pub fn flush_id(&self) -> FlushId {
		self.flush_id
	}

	/// Returns the executor the session flushes through.
	pub fn executor(&mut self) -> &mut (dyn OrmExecutor + 'a) {
		&mut *self.executor
	}
}

/// Receives the write events of one model's table.
///
/// Register it with [`OrmEventRegistry::register_write_listener`]. Every
/// method defaults to doing nothing.
#[async_trait]
pub trait WriteEventListener: Send + Sync + 'static {
	/// Called before an insert with the values about to be written.
	///
	/// An error vetoes the insert.
	async fn before_insert(
		&self,
		_context: &mut WriteEventContext<'_>,
		_values: &JsonValue,
	) -> Result<()> {
		Ok(())
	}

	/// Called after an insert with the values the database stored.
	async fn after_insert(
		&self,
		_context: &mut WriteEventContext<'_>,
		_stored: &JsonValue,
	) -> Result<()> {
		Ok(())
	}

	/// Called before an update with the values about to be written.
	///
	/// An error vetoes the update.
	async fn before_update(
		&self,
		_context: &mut WriteEventContext<'_>,
		_values: &JsonValue,
	) -> Result<()> {
		Ok(())
	}

	/// Called after an update with the values the database stored.
	async fn after_update(
		&self,
		_context: &mut WriteEventContext<'_>,
		_stored: &JsonValue,
	) -> Result<()> {
		Ok(())
	}

	/// Called before a delete.
	///
	/// An error vetoes the delete.
	async fn before_delete(&self, _context: &mut WriteEventContext<'_>) -> Result<()> {
		Ok(())
	}

	/// Called after a delete removed the row.
	async fn after_delete(&self, _context: &mut WriteEventContext<'_>) -> Result<()> {
		Ok(())
	}
}

/// Receives the link changes of one many-to-many relation.
///
/// Register it with [`OrmEventRegistry::register_relation_listener`]. Every
/// method defaults to doing nothing.
#[async_trait]
pub trait RelationChangeListener: Send + Sync + 'static {
	/// Called before one link is added. An error vetoes the addition.
	async fn before_add(&self, _context: &mut RelationChangeContext<'_>) -> Result<()> {
		Ok(())
	}

	/// Called after one link was added.
	async fn after_add(&self, _context: &mut RelationChangeContext<'_>) -> Result<()> {
		Ok(())
	}

	/// Called before one link is removed. An error vetoes the removal.
	async fn before_remove(&self, _context: &mut RelationChangeContext<'_>) -> Result<()> {
		Ok(())
	}

	/// Called after one link was removed.
	async fn after_remove(&self, _context: &mut RelationChangeContext<'_>) -> Result<()> {
		Ok(())
	}

	/// Called before every link of the source is removed. An error vetoes the
	/// clear.
	async fn before_clear(&self, _context: &mut RelationChangeContext<'_>) -> Result<()> {
		Ok(())
	}

	/// Called after every link of the source was removed.
	async fn after_clear(&self, _context: &mut RelationChangeContext<'_>) -> Result<()> {
		Ok(())
	}
}

/// Receives the lifecycle of transactions the application opens.
///
/// Register it with [`OrmEventRegistry::register_transaction_listener`]. A
/// write unit's own transaction emits no transaction events, and neither does
/// a rollback caused by dropping or cancelling a transaction. Every method
/// defaults to doing nothing.
#[async_trait]
pub trait TransactionEventListener: Send + Sync + 'static {
	/// Called after a transaction has begun. An error rolls it back and fails
	/// the call that opened it.
	async fn after_begin(&self, _context: &mut TransactionEventContext<'_>) -> Result<()> {
		Ok(())
	}

	/// Called before a transaction commits. An error vetoes the commit: the
	/// transaction rolls back and the commit fails.
	async fn before_commit(&self, _context: &mut TransactionEventContext<'_>) -> Result<()> {
		Ok(())
	}

	/// Called after a transaction committed. An error is logged and does not
	/// change the outcome.
	async fn after_commit(&self, _transaction_id: TransactionId) -> Result<()> {
		Ok(())
	}

	/// Called after a transaction rolled back. An error is logged and does not
	/// change the outcome.
	///
	/// A transaction whose executor is dropped without being committed or
	/// rolled back, for example because its future was cancelled, is rolled
	/// back without calling this method, since the rollback cannot be awaited.
	async fn after_rollback(&self, _transaction_id: TransactionId) -> Result<()> {
		Ok(())
	}
}

/// Receives the flushes of sessions built on the connection.
///
/// Register it with [`OrmEventRegistry::register_flush_listener`]. Each write
/// inside a flush is its own single-instance write with its own write events;
/// a flush as a whole is not atomic. Every method defaults to doing nothing.
#[async_trait]
pub trait FlushEventListener: Send + Sync + 'static {
	/// Called before a session writes its tracked changes. An error vetoes the
	/// flush before anything is written.
	async fn before_flush(&self, _context: &mut FlushEventContext<'_>) -> Result<()> {
		Ok(())
	}

	/// Called after a session wrote its tracked changes. An error fails the
	/// flush, but the writes have already been made.
	async fn after_flush(&self, _context: &mut FlushEventContext<'_>) -> Result<()> {
		Ok(())
	}
}

/// One write event, with the values it carries.
#[derive(Clone, Copy)]
pub(crate) enum WriteEvent<'v> {
	BeforeInsert(&'v JsonValue),
	AfterInsert(&'v JsonValue),
	BeforeUpdate(&'v JsonValue),
	AfterUpdate(&'v JsonValue),
	BeforeDelete,
	AfterDelete,
}

impl WriteEvent<'_> {
	fn is_before(self) -> bool {
		matches!(
			self,
			Self::BeforeInsert(_) | Self::BeforeUpdate(_) | Self::BeforeDelete
		)
	}
}

/// One relation change event.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RelationEvent {
	BeforeAdd,
	AfterAdd,
	BeforeRemove,
	AfterRemove,
	BeforeClear,
	AfterClear,
}

impl RelationEvent {
	fn is_before(self) -> bool {
		matches!(
			self,
			Self::BeforeAdd | Self::BeforeRemove | Self::BeforeClear
		)
	}
}

/// The listeners registered on one connection.
///
/// Obtain it from
/// [`DatabaseConnection::event_registry`](super::connection::DatabaseConnection::event_registry).
/// Cloning returns another handle to the same registry.
#[derive(Clone, Default)]
pub struct OrmEventRegistry {
	inner: Arc<RegistryInner>,
}

#[derive(Default)]
struct RegistryInner {
	write: RwLock<HashMap<String, Vec<Arc<dyn WriteEventListener>>>>,
	relation: RwLock<HashMap<String, Vec<Arc<dyn RelationChangeListener>>>>,
	transaction: RwLock<Vec<Arc<dyn TransactionEventListener>>>,
	flush: RwLock<Vec<Arc<dyn FlushEventListener>>>,
}

impl fmt::Debug for OrmEventRegistry {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("OrmEventRegistry")
			.field("write_tables", &self.inner.write.read().len())
			.field("relation_tables", &self.inner.relation.read().len())
			.field(
				"transaction_listeners",
				&self.inner.transaction.read().len(),
			)
			.field("flush_listeners", &self.inner.flush.read().len())
			.finish()
	}
}

impl OrmEventRegistry {
	/// Creates an empty registry.
	pub(crate) fn new() -> Self {
		Self::default()
	}

	/// Recovers the registry from the hooks the ORM installed on a connection.
	pub(crate) fn from_hooks(hooks: Arc<dyn ConnectionEventHooks>) -> Option<Self> {
		hooks
			.into_any()
			.downcast::<RegistryInner>()
			.ok()
			.map(|inner| Self { inner })
	}

	/// Returns the registry as connection hooks.
	pub(crate) fn as_hooks(&self) -> Arc<dyn ConnectionEventHooks> {
		self.inner.clone()
	}

	/// Registers a listener for the write events of `M`'s table.
	pub fn register_write_listener<M: Model>(&self, listener: impl WriteEventListener) {
		self.inner
			.write
			.write()
			.entry(M::table_name().to_owned())
			.or_default()
			.push(Arc::new(listener));
	}

	/// Registers a listener for the link changes of `M`'s many-to-many
	/// relation `field`.
	///
	/// # Errors
	///
	/// Returns [`DatabaseErrorKind::Query`] when `M` declares no many-to-many
	/// relation named `field`.
	pub fn register_relation_listener<M: Model>(
		&self,
		field: &str,
		listener: impl RelationChangeListener,
	) -> Result<()> {
		let relation = M::relationship_metadata()
			.into_iter()
			.find(|relation| {
				relation.name == field && relation.relationship_type == RelationshipType::ManyToMany
			})
			.ok_or_else(|| {
				Error::from(
					DatabaseError::new(
						DatabaseErrorKind::Query,
						format!(
							"{} declares no many-to-many relation named `{field}`",
							M::table_name()
						),
					)
					.with_table(M::table_name()),
				)
			})?;
		let through_table = relation
			.through_table
			.unwrap_or_else(|| crate::m2m_naming::default_through_table(M::table_name(), field));
		self.inner
			.relation
			.write()
			.entry(through_table)
			.or_default()
			.push(Arc::new(listener));
		Ok(())
	}

	/// Registers a listener for the lifecycle of transactions the application
	/// opens on the connection.
	pub fn register_transaction_listener(&self, listener: impl TransactionEventListener) {
		self.inner.transaction.write().push(Arc::new(listener));
	}

	/// Registers a listener for the flushes of sessions built on the
	/// connection.
	pub fn register_flush_listener(&self, listener: impl FlushEventListener) {
		self.inner.flush.write().push(Arc::new(listener));
	}

	/// Returns whether `table` has write-event listeners.
	pub(crate) fn has_write_listeners(&self, table: &str) -> bool {
		self.inner
			.write
			.read()
			.get(table)
			.is_some_and(|listeners| !listeners.is_empty())
	}

	/// Returns whether the relation stored in `through_table` has listeners.
	pub(crate) fn has_relation_listeners(&self, through_table: &str) -> bool {
		self.inner
			.relation
			.read()
			.get(through_table)
			.is_some_and(|listeners| !listeners.is_empty())
	}

	/// Returns whether any flush listener is registered.
	pub(crate) fn has_flush_listeners(&self) -> bool {
		!self.inner.flush.read().is_empty()
	}

	/// Delivers one write event to `table`'s listeners in registration order.
	///
	/// An error from a before event is returned as a veto.
	pub(crate) async fn dispatch_write(
		&self,
		event: WriteEvent<'_>,
		table: &str,
		primary_key: Option<&JsonValue>,
		write_id: WriteId,
		executor: &mut dyn OrmExecutor,
	) -> Result<()> {
		let listeners = self
			.inner
			.write
			.read()
			.get(table)
			.cloned()
			.unwrap_or_default();
		for listener in listeners {
			let mut context = WriteEventContext {
				table,
				primary_key,
				write_id,
				executor: &mut *executor,
			};
			let result = match event {
				WriteEvent::BeforeInsert(values) => {
					listener.before_insert(&mut context, values).await
				}
				WriteEvent::AfterInsert(stored) => {
					listener.after_insert(&mut context, stored).await
				}
				WriteEvent::BeforeUpdate(values) => {
					listener.before_update(&mut context, values).await
				}
				WriteEvent::AfterUpdate(stored) => {
					listener.after_update(&mut context, stored).await
				}
				WriteEvent::BeforeDelete => listener.before_delete(&mut context).await,
				WriteEvent::AfterDelete => listener.after_delete(&mut context).await,
			};
			if let Err(error) = result {
				return Err(if event.is_before() {
					vetoed(table, error)
				} else {
					error
				});
			}
		}
		Ok(())
	}

	/// Delivers one relation change event to the relation's listeners in
	/// registration order.
	///
	/// An error from a before event is returned as a veto.
	pub(crate) async fn dispatch_relation(
		&self,
		event: RelationEvent,
		through_table: &str,
		source_key: &JsonValue,
		target_key: Option<&JsonValue>,
		write_id: WriteId,
		executor: &mut dyn OrmExecutor,
	) -> Result<()> {
		let listeners = self
			.inner
			.relation
			.read()
			.get(through_table)
			.cloned()
			.unwrap_or_default();
		for listener in listeners {
			let mut context = RelationChangeContext {
				through_table,
				source_key,
				target_key,
				write_id,
				executor: &mut *executor,
			};
			let result = match event {
				RelationEvent::BeforeAdd => listener.before_add(&mut context).await,
				RelationEvent::AfterAdd => listener.after_add(&mut context).await,
				RelationEvent::BeforeRemove => listener.before_remove(&mut context).await,
				RelationEvent::AfterRemove => listener.after_remove(&mut context).await,
				RelationEvent::BeforeClear => listener.before_clear(&mut context).await,
				RelationEvent::AfterClear => listener.after_clear(&mut context).await,
			};
			if let Err(error) = result {
				return Err(if event.is_before() {
					vetoed(through_table, error)
				} else {
					error
				});
			}
		}
		Ok(())
	}

	/// Delivers a before-flush event. An error is returned as a veto.
	pub(crate) async fn dispatch_before_flush(
		&self,
		flush_id: FlushId,
		executor: &mut dyn OrmExecutor,
	) -> Result<()> {
		let listeners = self.inner.flush.read().clone();
		for listener in listeners {
			let mut context = FlushEventContext {
				flush_id,
				executor: &mut *executor,
			};
			listener
				.before_flush(&mut context)
				.await
				.map_err(vetoed_flush)?;
		}
		Ok(())
	}

	/// Delivers an after-flush event.
	pub(crate) async fn dispatch_after_flush(
		&self,
		flush_id: FlushId,
		executor: &mut dyn OrmExecutor,
	) -> Result<()> {
		let listeners = self.inner.flush.read().clone();
		for listener in listeners {
			let mut context = FlushEventContext {
				flush_id,
				executor: &mut *executor,
			};
			listener.after_flush(&mut context).await?;
		}
		Ok(())
	}
}

impl RegistryInner {
	fn transaction_listeners(&self) -> Vec<Arc<dyn TransactionEventListener>> {
		self.transaction.read().clone()
	}
}

#[async_trait]
impl ConnectionEventHooks for RegistryInner {
	fn into_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync> {
		self
	}

	async fn after_begin(
		&self,
		transaction_id: TransactionId,
		executor: &mut dyn TransactionExecutor,
	) -> crate::backends::error::Result<()> {
		let mut executor = TransactionExecutorOrm::new(executor);
		for listener in self.transaction_listeners() {
			let mut context = TransactionEventContext {
				transaction_id,
				executor: &mut executor,
			};
			// Only before events veto; the transaction has already begun, so the
			// listener's error is returned as it is after rolling back.
			listener.after_begin(&mut context).await?;
		}
		Ok(())
	}

	async fn before_commit(
		&self,
		transaction_id: TransactionId,
		executor: &mut dyn TransactionExecutor,
	) -> crate::backends::error::Result<()> {
		let mut executor = TransactionExecutorOrm::new(executor);
		for listener in self.transaction_listeners() {
			let mut context = TransactionEventContext {
				transaction_id,
				executor: &mut executor,
			};
			listener
				.before_commit(&mut context)
				.await
				.map_err(|error| vetoed_commit(transaction_id, error))?;
		}
		Ok(())
	}

	async fn after_commit(&self, transaction_id: TransactionId) {
		for listener in self.transaction_listeners() {
			if let Err(error) = listener.after_commit(transaction_id).await {
				tracing::error!(
					%transaction_id,
					%error,
					"after_commit listener failed; the transaction stays committed"
				);
			}
		}
	}

	async fn after_rollback(&self, transaction_id: TransactionId) {
		for listener in self.transaction_listeners() {
			if let Err(error) = listener.after_rollback(transaction_id).await {
				tracing::error!(
					%transaction_id,
					%error,
					"after_rollback listener failed; the transaction stays rolled back"
				);
			}
		}
	}
}

fn vetoed(table: &str, error: Error) -> Error {
	DatabaseError::new(
		DatabaseErrorKind::Vetoed,
		format!("An event listener for `{table}` vetoed the operation: {error}"),
	)
	.with_table(table)
	.with_source(error)
	.into()
}

fn vetoed_flush(error: Error) -> Error {
	DatabaseError::new(
		DatabaseErrorKind::Vetoed,
		format!("A flush event listener vetoed the flush: {error}"),
	)
	.with_source(error)
	.into()
}

fn vetoed_commit(transaction_id: TransactionId, error: Error) -> Error {
	DatabaseError::new(
		DatabaseErrorKind::Vetoed,
		format!(
			"A transaction event listener vetoed the commit of transaction {transaction_id}: \
			 {error}"
		),
	)
	.with_source(error)
	.into()
}

/// The event registry an executor dispatches to, and how deeply the current
/// write is nested inside listener cascades.
///
/// Every [`OrmExecutor`] returns one from
/// [`OrmExecutor::event_scope`]; a wrapping executor forwards its inner
/// executor's scope.
#[derive(Clone, Debug)]
pub struct EventScope {
	registry: OrmEventRegistry,
	depth: usize,
	atomic_scope_database: Option<AtomicScopeDatabase>,
}

impl EventScope {
	pub(crate) fn new(registry: OrmEventRegistry, depth: usize) -> Self {
		Self {
			registry,
			depth,
			atomic_scope_database: None,
		}
	}

	/// Builds the scope of an executor whose connection carries `hooks`.
	pub(crate) fn from_hooks(
		hooks: Option<Arc<dyn ConnectionEventHooks>>,
		depth: usize,
	) -> Option<Self> {
		hooks
			.and_then(OrmEventRegistry::from_hooks)
			.map(|registry| Self::new(registry, depth))
	}

	/// Associates the owning database so write-unit listeners run inside its
	/// transaction-escape atomic scope.
	pub(crate) fn with_atomic_scope_database(mut self, database: AtomicScopeDatabase) -> Self {
		self.atomic_scope_database = Some(database);
		self
	}

	pub(crate) fn atomic_scope_database(&self) -> Option<AtomicScopeDatabase> {
		self.atomic_scope_database.clone()
	}

	/// Returns the registry events are dispatched to.
	pub fn registry(&self) -> &OrmEventRegistry {
		&self.registry
	}

	/// Returns the scope of a write unit opened inside this scope.
	pub(crate) fn nested(&self) -> Self {
		Self {
			registry: self.registry.clone(),
			depth: self.depth + 1,
			atomic_scope_database: self.atomic_scope_database.clone(),
		}
	}

	/// Fails when opening another write unit would exceed
	/// [`MAX_CASCADE_DEPTH`].
	pub(crate) fn ensure_can_nest(&self, table: &str) -> Result<()> {
		if self.depth >= MAX_CASCADE_DEPTH {
			return Err(DatabaseError::new(
				DatabaseErrorKind::Transaction,
				format!(
					"Event listener cascade on `{table}` exceeded {MAX_CASCADE_DEPTH} nested writes"
				),
			)
			.with_table(table)
			.into());
		}
		Ok(())
	}
}

/// The event state of one single-instance write on a table with write-event
/// listeners.
pub(crate) struct ListenedWrite {
	scope: EventScope,
	table: &'static str,
	write_id: WriteId,
}

impl ListenedWrite {
	/// Starts a write on `table` through `executor`.
	///
	/// Returns `None` when the table has no write-event listeners, in which
	/// case the write runs without events or a write unit.
	pub(crate) fn begin<E: OrmExecutor + ?Sized>(
		executor: &E,
		table: &'static str,
	) -> Result<Option<Self>> {
		let Some(scope) = executor.event_scope() else {
			return Ok(None);
		};
		if !scope.registry().has_write_listeners(table) {
			return Ok(None);
		}
		scope.ensure_can_nest(table)?;
		Ok(Some(Self {
			scope,
			table,
			write_id: WriteId::now_v7(),
		}))
	}

	/// Starts the next write of the same operation, on the same table and
	/// scope, with its own write id.
	pub(crate) fn next_write(&self) -> Self {
		Self {
			scope: self.scope.clone(),
			table: self.table,
			write_id: WriteId::now_v7(),
		}
	}

	/// Returns the table being written.
	pub(crate) fn table(&self) -> &'static str {
		self.table
	}

	/// Delivers one event of this write to the table's listeners.
	pub(crate) async fn dispatch(
		&self,
		event: WriteEvent<'_>,
		primary_key: Option<&JsonValue>,
		executor: &mut dyn OrmExecutor,
	) -> Result<()> {
		within_atomic_scope(
			self.scope.atomic_scope_database(),
			self.scope.registry().dispatch_write(
				event,
				self.table,
				primary_key,
				self.write_id,
				executor,
			),
		)
		.await
	}
}

/// A kind of many-to-many link change.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum LinkChange {
	/// Adds one link.
	Add,
	/// Removes one link.
	Remove,
	/// Removes every link of the source.
	Clear,
}

/// What a unique violation from a link change statement means.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DuplicateLink {
	/// The violation is an error and is returned.
	Rejected,
	/// The link already exists, so the statement changed nothing.
	Unchanged,
}

/// Runs one many-to-many link change statement through `executor`.
///
/// When the relation stored in `through_table` has listeners, the change's
/// before event, the statement, and its after event run as one write unit,
/// and `keys` supplies the source and target keys the events carry. The after
/// event is sent only when the statement changed a link, so removing or
/// clearing links that do not exist sends just the before event.
pub(crate) async fn execute_link_change<E, K>(
	executor: &mut E,
	through_table: &str,
	change: LinkChange,
	keys: K,
	statement: (String, reinhardt_query::Values),
	duplicate: DuplicateLink,
) -> Result<()>
where
	E: OrmExecutor + ?Sized,
	K: FnOnce() -> Result<(JsonValue, Option<JsonValue>)>,
{
	let Some(listened) = ListenedLinkChange::begin(&*executor, through_table, change)? else {
		run_link_statement(executor, statement, duplicate).await?;
		return Ok(());
	};
	let (source_key, target_key) = keys()?;
	let mut unit = executor.begin_write_unit().await?;
	let result = listened
		.run(
			&source_key,
			target_key.as_ref(),
			statement,
			duplicate,
			&mut *unit,
		)
		.await;
	finish_write_unit(unit, through_table, result).await
}

/// Runs a link change statement and returns how many links it changed.
async fn run_link_statement<E: OrmExecutor + ?Sized>(
	executor: &mut E,
	statement: (String, reinhardt_query::Values),
	duplicate: DuplicateLink,
) -> Result<u64> {
	match executor.execute_generated(statement, None).await {
		Ok(result) => Ok(result.rows_affected),
		Err(error)
			if duplicate == DuplicateLink::Unchanged
				&& error.database_kind() == Some(DatabaseErrorKind::UniqueViolation) =>
		{
			Ok(0)
		}
		Err(error) => Err(error),
	}
}

/// The event state of one link change on a relation with listeners.
struct ListenedLinkChange<'t> {
	scope: EventScope,
	through_table: &'t str,
	change: LinkChange,
	write_id: WriteId,
}

impl<'t> ListenedLinkChange<'t> {
	/// Starts a link change on the relation stored in `through_table`.
	///
	/// Returns `None` when the relation has no listeners.
	fn begin<E: OrmExecutor + ?Sized>(
		executor: &E,
		through_table: &'t str,
		change: LinkChange,
	) -> Result<Option<Self>> {
		let Some(scope) = executor.event_scope() else {
			return Ok(None);
		};
		if !scope.registry().has_relation_listeners(through_table) {
			return Ok(None);
		}
		scope.ensure_can_nest(through_table)?;
		Ok(Some(Self {
			scope,
			through_table,
			change,
			write_id: WriteId::now_v7(),
		}))
	}

	/// Sends the before event, runs the statement, and sends the after event
	/// when the statement changed a link.
	async fn run(
		&self,
		source_key: &JsonValue,
		target_key: Option<&JsonValue>,
		statement: (String, reinhardt_query::Values),
		duplicate: DuplicateLink,
		unit: &mut dyn OrmExecutor,
	) -> Result<()> {
		let (before, after) = match self.change {
			LinkChange::Add => (RelationEvent::BeforeAdd, RelationEvent::AfterAdd),
			LinkChange::Remove => (RelationEvent::BeforeRemove, RelationEvent::AfterRemove),
			LinkChange::Clear => (RelationEvent::BeforeClear, RelationEvent::AfterClear),
		};
		self.dispatch(before, source_key, target_key, unit).await?;
		if run_link_statement(unit, statement, duplicate).await? > 0 {
			self.dispatch(after, source_key, target_key, unit).await?;
		}
		Ok(())
	}

	async fn dispatch(
		&self,
		event: RelationEvent,
		source_key: &JsonValue,
		target_key: Option<&JsonValue>,
		executor: &mut dyn OrmExecutor,
	) -> Result<()> {
		within_atomic_scope(
			self.scope.atomic_scope_database(),
			self.scope.registry().dispatch_relation(
				event,
				self.through_table,
				source_key,
				target_key,
				self.write_id,
				executor,
			),
		)
		.await
	}
}

/// Encodes a model as the values a write event carries.
pub(crate) fn model_values<M: Model>(model: &M) -> Result<JsonValue> {
	serde_json::to_value(model).map_err(|error| {
		Error::from(
			DatabaseError::new(DatabaseErrorKind::Serialization, error.to_string())
				.with_table(M::table_name()),
		)
	})
}

/// Encodes a primary key the way write events carry it: a single key as its
/// value, a composite key as an object of key columns.
pub(crate) fn primary_key_value<M: Model>(primary_key: &M::PrimaryKey) -> Result<JsonValue> {
	let encode = || -> std::result::Result<JsonValue, super::FieldCodecError> {
		let mut values = M::primary_key_database_values(primary_key)?;
		if values.len() == 1
			&& let Some((_, value)) = values.pop()
		{
			return value.into_json_value();
		}
		values
			.into_iter()
			.map(|(column, value)| Ok((column, value.into_json_value()?)))
			.collect::<std::result::Result<serde_json::Map<_, _>, _>>()
			.map(JsonValue::Object)
	};
	encode().map_err(|error| {
		Error::from(
			DatabaseError::new(DatabaseErrorKind::Serialization, error.to_string())
				.with_table(M::table_name()),
		)
	})
}

/// Dependency injection support for [`OrmEventRegistry`].
///
/// The registry is resolved from the injected
/// [`DatabaseConnection`](super::connection::DatabaseConnection).
#[cfg(feature = "di")]
mod di_support {
	use super::OrmEventRegistry;
	use crate::orm::connection::DatabaseConnection;
	use async_trait::async_trait;
	use reinhardt_di::{DiError, DiResult, Injectable, InjectionContext};

	#[async_trait]
	impl Injectable for OrmEventRegistry {
		async fn inject(ctx: &InjectionContext) -> DiResult<Self> {
			let connection = DatabaseConnection::inject(ctx).await?;
			connection
				.event_registry()
				.map_err(|error| DiError::NotRegistered {
					type_name: std::any::type_name::<Self>().to_string(),
					hint: format!("The injected DatabaseConnection has no event registry: {error}"),
				})
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::backends::{QueryResult, QueryValue, Row};
	use crate::orm::connection::DatabaseBackend;
	use crate::orm::write_unit::WriteUnit;
	use rstest::rstest;
	use serde_json::json;
	use std::sync::Mutex;

	struct NullExecutor;

	#[async_trait]
	impl OrmExecutor for NullExecutor {
		fn backend(&self) -> DatabaseBackend {
			DatabaseBackend::Sqlite
		}

		fn event_scope(&self) -> Option<EventScope> {
			None
		}

		async fn begin_write_unit(&mut self) -> Result<Box<dyn WriteUnit + '_>> {
			Err(DatabaseError::new(DatabaseErrorKind::Unsupported, "no write units").into())
		}

		async fn execute(&mut self, _sql: &str, _params: Vec<QueryValue>) -> Result<QueryResult> {
			Ok(QueryResult {
				rows_affected: 0,
				last_insert_id: None,
			})
		}

		async fn fetch_one(&mut self, _sql: &str, _params: Vec<QueryValue>) -> Result<Row> {
			Err(DatabaseError::new(DatabaseErrorKind::Query, "no rows").into())
		}

		async fn fetch_all(&mut self, _sql: &str, _params: Vec<QueryValue>) -> Result<Vec<Row>> {
			Ok(Vec::new())
		}

		async fn fetch_optional(
			&mut self,
			_sql: &str,
			_params: Vec<QueryValue>,
		) -> Result<Option<Row>> {
			Ok(None)
		}
	}

	struct Recorder {
		name: &'static str,
		log: Arc<Mutex<Vec<String>>>,
		fail_before_insert: bool,
		fail_after_insert: bool,
	}

	impl Recorder {
		fn new(name: &'static str, log: &Arc<Mutex<Vec<String>>>) -> Self {
			Self {
				name,
				log: log.clone(),
				fail_before_insert: false,
				fail_after_insert: false,
			}
		}

		fn record(&self, event: &str, context: &WriteEventContext<'_>) {
			self.log.lock().unwrap().push(format!(
				"{}:{event}:{}:{}",
				self.name,
				context.table(),
				context.write_id()
			));
		}
	}

	#[async_trait]
	impl WriteEventListener for Recorder {
		async fn before_insert(
			&self,
			context: &mut WriteEventContext<'_>,
			_values: &JsonValue,
		) -> Result<()> {
			self.record("before_insert", context);
			if self.fail_before_insert {
				return Err(Error::Validation(format!("{} refuses", self.name)));
			}
			Ok(())
		}

		async fn after_insert(
			&self,
			context: &mut WriteEventContext<'_>,
			_stored: &JsonValue,
		) -> Result<()> {
			self.record("after_insert", context);
			if self.fail_after_insert {
				return Err(Error::Validation(format!("{} failed", self.name)));
			}
			Ok(())
		}
	}

	fn register(registry: &OrmEventRegistry, table: &str, listener: Recorder) {
		registry
			.inner
			.write
			.write()
			.entry(table.to_owned())
			.or_default()
			.push(Arc::new(listener));
	}

	#[rstest]
	#[tokio::test]
	async fn write_listeners_run_in_registration_order_for_their_table() {
		// Arrange
		let registry = OrmEventRegistry::new();
		let log = Arc::new(Mutex::new(Vec::new()));
		register(&registry, "articles", Recorder::new("first", &log));
		register(&registry, "articles", Recorder::new("second", &log));
		register(&registry, "authors", Recorder::new("other", &log));
		let write_id = WriteId::nil();
		let values = json!({"title": "Hello"});

		// Act
		registry
			.dispatch_write(
				WriteEvent::BeforeInsert(&values),
				"articles",
				None,
				write_id,
				&mut NullExecutor,
			)
			.await
			.unwrap();

		// Assert
		assert_eq!(
			*log.lock().unwrap(),
			vec![
				format!("first:before_insert:articles:{write_id}"),
				format!("second:before_insert:articles:{write_id}"),
			]
		);
	}

	#[rstest]
	#[tokio::test]
	async fn before_event_error_is_a_veto_and_stops_later_listeners() {
		// Arrange
		let registry = OrmEventRegistry::new();
		let log = Arc::new(Mutex::new(Vec::new()));
		let mut refusing = Recorder::new("refusing", &log);
		refusing.fail_before_insert = true;
		register(&registry, "articles", refusing);
		register(&registry, "articles", Recorder::new("later", &log));
		let values = json!({});

		// Act
		let error = registry
			.dispatch_write(
				WriteEvent::BeforeInsert(&values),
				"articles",
				None,
				WriteId::nil(),
				&mut NullExecutor,
			)
			.await
			.unwrap_err();

		// Assert
		let database_error = error.database_error().expect("veto is a database error");
		assert_eq!(database_error.kind(), DatabaseErrorKind::Vetoed);
		assert_eq!(database_error.table(), Some("articles"));
		let source = std::error::Error::source(database_error)
			.and_then(|source| source.downcast_ref::<Error>())
			.expect("veto keeps the listener error as its source");
		assert_eq!(
			source.to_string(),
			Error::Validation("refusing refuses".into()).to_string()
		);
		assert_eq!(log.lock().unwrap().len(), 1);
	}

	#[rstest]
	#[tokio::test]
	async fn after_event_error_is_returned_unchanged() {
		// Arrange
		let registry = OrmEventRegistry::new();
		let log = Arc::new(Mutex::new(Vec::new()));
		let mut failing = Recorder::new("failing", &log);
		failing.fail_after_insert = true;
		register(&registry, "articles", failing);
		let stored = json!({"id": 1});

		// Act
		let error = registry
			.dispatch_write(
				WriteEvent::AfterInsert(&stored),
				"articles",
				Some(&json!(1)),
				WriteId::nil(),
				&mut NullExecutor,
			)
			.await
			.unwrap_err();

		// Assert
		assert!(matches!(error, Error::Validation(ref message) if message == "failing failed"));
	}

	#[rstest]
	fn registry_round_trips_through_connection_hooks() {
		// Arrange
		let registry = OrmEventRegistry::new();
		let log = Arc::new(Mutex::new(Vec::new()));
		register(&registry, "articles", Recorder::new("first", &log));

		// Act
		let recovered = OrmEventRegistry::from_hooks(registry.as_hooks()).unwrap();

		// Assert
		assert!(recovered.has_write_listeners("articles"));
		assert!(!recovered.has_write_listeners("authors"));
	}

	struct CountingTransactionListener {
		commits: Arc<Mutex<Vec<&'static str>>>,
		name: &'static str,
		fail_after_commit: bool,
	}

	#[async_trait]
	impl TransactionEventListener for CountingTransactionListener {
		async fn after_commit(&self, _transaction_id: TransactionId) -> Result<()> {
			self.commits.lock().unwrap().push(self.name);
			if self.fail_after_commit {
				return Err(Error::Internal("outbox unavailable".into()));
			}
			Ok(())
		}
	}

	#[rstest]
	#[tokio::test]
	async fn after_commit_failure_does_not_stop_later_listeners() {
		// Arrange
		let registry = OrmEventRegistry::new();
		let commits = Arc::new(Mutex::new(Vec::new()));
		registry.register_transaction_listener(CountingTransactionListener {
			commits: commits.clone(),
			name: "failing",
			fail_after_commit: true,
		});
		registry.register_transaction_listener(CountingTransactionListener {
			commits: commits.clone(),
			name: "later",
			fail_after_commit: false,
		});

		// Act
		registry.as_hooks().after_commit(TransactionId::nil()).await;

		// Assert
		assert_eq!(*commits.lock().unwrap(), vec!["failing", "later"]);
	}

	#[rstest]
	fn cascade_depth_limit_is_enforced() {
		// Arrange
		let at_limit = EventScope::new(OrmEventRegistry::new(), MAX_CASCADE_DEPTH);
		let below_limit = EventScope::new(OrmEventRegistry::new(), MAX_CASCADE_DEPTH - 1);

		// Act
		let refused = at_limit.ensure_can_nest("articles");
		let allowed = below_limit.ensure_can_nest("articles");

		// Assert
		assert_eq!(
			refused
				.unwrap_err()
				.database_error()
				.map(DatabaseError::kind),
			Some(DatabaseErrorKind::Transaction)
		);
		assert!(allowed.is_ok());
	}
}
