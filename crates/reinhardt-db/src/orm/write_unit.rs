//! Write units.
//!
//! A write unit groups one single-instance write with the work its
//! write-event listeners do, so they take effect or are undone together.
//! [`OrmExecutor::begin_write_unit`] opens one: a pool-backed connection opens
//! a transaction that reports no transaction events, and an executor that is
//! already inside a transaction opens a savepoint.

use async_trait::async_trait;
use reinhardt_core::exception::Result;

use super::connection::{
	DatabaseBackend, OrmExecutor, QueryResult, QueryValue, Row, RowStream, TransactionExecutor,
};
use super::events::EventScope;
use super::transaction::AtomicTransactionOutcome;
use crate::backends::error::PgvectorOperationKind;

/// A write together with its listeners' work, as one unit of atomicity.
///
/// Dropping a unit without finishing it undoes its work: an owned transaction
/// rolls back, and a savepoint inside a transaction scope poisons that scope
/// so it rolls back instead of committing.
#[async_trait]
pub trait WriteUnit: OrmExecutor {
	/// Keeps the unit's work.
	///
	/// For an owned transaction this commits; for a savepoint it releases the
	/// savepoint, leaving the work to the enclosing transaction.
	async fn commit(self: Box<Self>) -> Result<()>;

	/// Undoes the unit's work.
	async fn rollback(self: Box<Self>) -> Result<()>;
}

/// An executor inside a transaction that can open savepoint write units.
#[async_trait]
pub(crate) trait SavepointHost: OrmExecutor {
	/// Returns a savepoint name unique within the host's transaction.
	fn next_write_unit_savepoint(&mut self) -> Result<String>;

	/// Creates a savepoint.
	async fn create_savepoint(&mut self, name: &str) -> Result<()>;

	/// Releases a savepoint, keeping its work.
	async fn keep_savepoint(&mut self, name: &str) -> Result<()>;

	/// Rolls back to a savepoint and releases it, undoing its work.
	async fn discard_savepoint(&mut self, name: &str) -> Result<()>;

	/// Marks the host's transaction as unusable after a savepoint could not
	/// be finished.
	fn poison(&mut self);
}

/// A write unit backed by a savepoint on a host executor.
pub(crate) struct SavepointWriteUnit<'a, H: SavepointHost + ?Sized> {
	context_id: crate::orm::ExecutionContextId,
	host: &'a mut H,
	savepoint: String,
	scope: Option<EventScope>,
	outcome: Option<AtomicTransactionOutcome>,
	finished: bool,
}

impl<'a, H: SavepointHost + ?Sized> SavepointWriteUnit<'a, H> {
	/// Opens a savepoint on `host` whose writes dispatch to `scope`.
	pub(crate) async fn begin(host: &'a mut H, scope: Option<EventScope>) -> Result<Self> {
		let parent_outcome = host.transaction_outcome();
		Self::begin_with_parent_outcome(host, scope, parent_outcome).await
	}

	async fn begin_with_parent_outcome(
		host: &'a mut H,
		scope: Option<EventScope>,
		parent_outcome: Option<AtomicTransactionOutcome>,
	) -> Result<Self> {
		let savepoint = host.next_write_unit_savepoint()?;
		host.create_savepoint(&savepoint).await?;
		let outcome = parent_outcome
			.as_ref()
			.map(AtomicTransactionOutcome::pending_with_parent);
		Ok(Self {
			context_id: crate::orm::ExecutionContextId::next(),
			host,
			savepoint,
			scope,
			outcome,
			finished: false,
		})
	}
}

impl<H: SavepointHost + ?Sized> Drop for SavepointWriteUnit<'_, H> {
	fn drop(&mut self) {
		// The savepoint cannot be rolled back without awaiting, so the enclosing
		// transaction must not commit the unfinished work.
		if !self.finished {
			self.host.poison();
			if let Some(outcome) = &self.outcome {
				outcome.set_unknown();
			}
		}
	}
}

#[async_trait]
impl<H: SavepointHost + ?Sized> WriteUnit for SavepointWriteUnit<'_, H> {
	async fn commit(mut self: Box<Self>) -> Result<()> {
		let result = self.host.keep_savepoint(&self.savepoint).await;
		if result.is_ok() {
			self.finished = true;
			if let Some(outcome) = &self.outcome {
				outcome.set_committed();
			}
		} else if let Some(outcome) = &self.outcome {
			outcome.set_unknown();
		}
		result
	}

	async fn rollback(mut self: Box<Self>) -> Result<()> {
		let result = self.host.discard_savepoint(&self.savepoint).await;
		if result.is_ok() {
			self.finished = true;
			if let Some(outcome) = &self.outcome {
				outcome.set_rolled_back();
			}
		} else if let Some(outcome) = &self.outcome {
			outcome.set_unknown();
		}
		result
	}
}

#[async_trait]
impl<H: SavepointHost + ?Sized> OrmExecutor for SavepointWriteUnit<'_, H> {
	fn execution_context_id(&self) -> Option<crate::orm::ExecutionContextId> {
		Some(self.context_id)
	}

	fn event_scope(&self) -> Option<EventScope> {
		self.scope.clone()
	}

	async fn begin_write_unit(&mut self) -> Result<Box<dyn WriteUnit + '_>> {
		let scope = self.scope.as_ref().map(EventScope::nested);
		let parent_outcome = self.outcome.clone();
		Ok(Box::new(
			SavepointWriteUnit::begin_with_parent_outcome(&mut *self.host, scope, parent_outcome)
				.await?,
		))
	}

	async fn execute_generated(
		&mut self,
		built: (String, reinhardt_query::Values),
		context: Option<PgvectorOperationKind>,
	) -> Result<QueryResult> {
		self.host.execute_generated(built, context).await
	}

	async fn fetch_one_generated(
		&mut self,
		built: (String, reinhardt_query::Values),
		context: Option<PgvectorOperationKind>,
	) -> Result<Row> {
		self.host.fetch_one_generated(built, context).await
	}

	async fn fetch_all_generated(
		&mut self,
		built: (String, reinhardt_query::Values),
		context: Option<PgvectorOperationKind>,
	) -> Result<Vec<Row>> {
		self.host.fetch_all_generated(built, context).await
	}

	async fn fetch_optional_generated(
		&mut self,
		built: (String, reinhardt_query::Values),
		context: Option<PgvectorOperationKind>,
	) -> Result<Option<Row>> {
		self.host.fetch_optional_generated(built, context).await
	}

	async fn execute_generated_in_savepoint(
		&mut self,
		built: (String, reinhardt_query::Values),
		context: Option<PgvectorOperationKind>,
	) -> Result<QueryResult> {
		self.host
			.execute_generated_in_savepoint(built, context)
			.await
	}

	async fn fetch_all_generated_in_savepoint(
		&mut self,
		built: (String, reinhardt_query::Values),
		context: Option<PgvectorOperationKind>,
	) -> Result<Vec<Row>> {
		self.host
			.fetch_all_generated_in_savepoint(built, context)
			.await
	}

	fn fetch_stream_generated<'s>(
		&'s mut self,
		built: (String, reinhardt_query::Values),
		chunk_size: usize,
		context: Option<PgvectorOperationKind>,
	) -> Result<RowStream<'s>> {
		self.host.fetch_stream_generated(built, chunk_size, context)
	}

	fn backend(&self) -> DatabaseBackend {
		self.host.backend()
	}

	fn supports_pgvector_error_hints(&self) -> bool {
		self.host.supports_pgvector_error_hints()
	}

	fn is_cockroachdb(&self) -> bool {
		self.host.is_cockroachdb()
	}

	fn supports_get_or_create_race_recovery(&self) -> bool {
		self.host.supports_get_or_create_race_recovery()
	}

	fn rolls_back_on_error(&self) -> bool {
		self.host.rolls_back_on_error()
	}

	fn transaction_outcome(&self) -> Option<AtomicTransactionOutcome> {
		self.outcome.clone()
	}

	async fn execute_generated_with_context(
		&mut self,
		sql: &str,
		values: reinhardt_query::Values,
		context: Option<PgvectorOperationKind>,
	) -> Result<QueryResult> {
		self.host
			.execute_generated_with_context(sql, values, context)
			.await
	}

	async fn fetch_one_generated_with_context(
		&mut self,
		sql: &str,
		values: reinhardt_query::Values,
		context: Option<PgvectorOperationKind>,
	) -> Result<Row> {
		self.host
			.fetch_one_generated_with_context(sql, values, context)
			.await
	}

	async fn fetch_all_generated_with_context(
		&mut self,
		sql: &str,
		values: reinhardt_query::Values,
		context: Option<PgvectorOperationKind>,
	) -> Result<Vec<Row>> {
		self.host
			.fetch_all_generated_with_context(sql, values, context)
			.await
	}

	async fn fetch_optional_generated_with_context(
		&mut self,
		sql: &str,
		values: reinhardt_query::Values,
		context: Option<PgvectorOperationKind>,
	) -> Result<Option<Row>> {
		self.host
			.fetch_optional_generated_with_context(sql, values, context)
			.await
	}

	async fn execute(&mut self, sql: &str, params: Vec<QueryValue>) -> Result<QueryResult> {
		self.host.execute(sql, params).await
	}

	async fn execute_in_savepoint(
		&mut self,
		sql: &str,
		params: Vec<QueryValue>,
	) -> Result<QueryResult> {
		self.host.execute_in_savepoint(sql, params).await
	}

	async fn execute_with_context(
		&mut self,
		sql: &str,
		params: Vec<QueryValue>,
		context: Option<PgvectorOperationKind>,
	) -> Result<QueryResult> {
		self.host.execute_with_context(sql, params, context).await
	}

	async fn fetch_one(&mut self, sql: &str, params: Vec<QueryValue>) -> Result<Row> {
		self.host.fetch_one(sql, params).await
	}

	async fn fetch_one_with_context(
		&mut self,
		sql: &str,
		params: Vec<QueryValue>,
		context: Option<PgvectorOperationKind>,
	) -> Result<Row> {
		self.host.fetch_one_with_context(sql, params, context).await
	}

	async fn fetch_all(&mut self, sql: &str, params: Vec<QueryValue>) -> Result<Vec<Row>> {
		self.host.fetch_all(sql, params).await
	}

	async fn fetch_all_in_savepoint(
		&mut self,
		sql: &str,
		params: Vec<QueryValue>,
	) -> Result<Vec<Row>> {
		self.host.fetch_all_in_savepoint(sql, params).await
	}

	async fn fetch_all_with_context(
		&mut self,
		sql: &str,
		params: Vec<QueryValue>,
		context: Option<PgvectorOperationKind>,
	) -> Result<Vec<Row>> {
		self.host.fetch_all_with_context(sql, params, context).await
	}

	fn fetch_stream<'s>(
		&'s mut self,
		sql: String,
		params: Vec<QueryValue>,
		chunk_size: usize,
	) -> Result<RowStream<'s>> {
		self.host.fetch_stream(sql, params, chunk_size)
	}

	fn fetch_stream_with_context<'s>(
		&'s mut self,
		sql: String,
		params: Vec<QueryValue>,
		chunk_size: usize,
		context: Option<PgvectorOperationKind>,
	) -> Result<RowStream<'s>> {
		self.host
			.fetch_stream_with_context(sql, params, chunk_size, context)
	}

	async fn fetch_optional(&mut self, sql: &str, params: Vec<QueryValue>) -> Result<Option<Row>> {
		self.host.fetch_optional(sql, params).await
	}

	async fn fetch_optional_with_context(
		&mut self,
		sql: &str,
		params: Vec<QueryValue>,
		context: Option<PgvectorOperationKind>,
	) -> Result<Option<Row>> {
		self.host
			.fetch_optional_with_context(sql, params, context)
			.await
	}
}

/// Presents a borrowed [`TransactionExecutor`] as an [`OrmExecutor`].
///
/// The `*_with_executor` write APIs and transaction event listeners use it so
/// the ORM's single-instance write path, including write events, also covers
/// executors the caller manages directly.
pub(crate) struct TransactionExecutorOrm<'a> {
	inner: &'a mut (dyn TransactionExecutor + 'a),
	savepoint_sequence: u64,
}

impl<'a> TransactionExecutorOrm<'a> {
	pub(crate) fn new(inner: &'a mut (dyn TransactionExecutor + 'a)) -> Self {
		Self {
			inner,
			savepoint_sequence: 0,
		}
	}

	/// Keeps the work behind `savepoint` when `result` succeeded and undoes it
	/// otherwise.
	async fn finish_savepoint<T: Send>(&mut self, savepoint: &str, result: Result<T>) -> Result<T> {
		let finish = if result.is_ok() {
			TransactionExecutor::release_savepoint(self.inner, savepoint).await
		} else {
			self.discard_savepoint(savepoint).await
		};
		match (result, finish) {
			(Ok(value), Ok(())) => Ok(value),
			(Ok(_), Err(error)) | (Err(error), _) => Err(error),
		}
	}
}

#[async_trait]
impl SavepointHost for TransactionExecutorOrm<'_> {
	fn next_write_unit_savepoint(&mut self) -> Result<String> {
		let sequence = self.savepoint_sequence;
		self.savepoint_sequence += 1;
		// The caller may also create savepoints on this transaction, so the name
		// carries a per-adapter random component in addition to the sequence.
		Ok(format!(
			"reinhardt_write_unit_{}_{sequence}",
			uuid::Uuid::now_v7().simple()
		))
	}

	async fn create_savepoint(&mut self, name: &str) -> Result<()> {
		TransactionExecutor::savepoint(self.inner, name).await
	}

	async fn keep_savepoint(&mut self, name: &str) -> Result<()> {
		TransactionExecutor::release_savepoint(self.inner, name).await
	}

	async fn discard_savepoint(&mut self, name: &str) -> Result<()> {
		TransactionExecutor::rollback_to_savepoint(self.inner, name).await?;
		TransactionExecutor::release_savepoint(self.inner, name).await
	}

	fn poison(&mut self) {
		// The caller owns the borrowed transaction and its lifecycle, so there is
		// no scope state here to mark. The `*_with_executor` APIs document that a
		// cancelled write must be followed by a rollback.
		tracing::error!(
			"A write on a caller-owned transaction executor was cancelled inside its write \
			 unit; its savepoint stays open, so roll the transaction back instead of \
			 committing it"
		);
	}
}

#[async_trait]
impl OrmExecutor for TransactionExecutorOrm<'_> {
	fn execution_context_id(&self) -> Option<crate::orm::ExecutionContextId> {
		self.inner.execution_context_id()
	}

	fn event_scope(&self) -> Option<EventScope> {
		EventScope::from_hooks(self.inner.event_hooks(), 0)
	}

	async fn begin_write_unit(&mut self) -> Result<Box<dyn WriteUnit + '_>> {
		let scope = self.event_scope().map(|scope| scope.nested());
		Ok(Box::new(SavepointWriteUnit::begin(self, scope).await?))
	}

	async fn execute_generated(
		&mut self,
		built: (String, reinhardt_query::Values),
		context: Option<PgvectorOperationKind>,
	) -> Result<QueryResult> {
		let (sql, values) = built;
		let values = super::execution::prepare_generated_values(values, self.backend())?;
		TransactionExecutor::execute_generated(self.inner, (sql, values), context).await
	}

	async fn fetch_one_generated(
		&mut self,
		built: (String, reinhardt_query::Values),
		context: Option<PgvectorOperationKind>,
	) -> Result<Row> {
		let (sql, values) = built;
		let values = super::execution::prepare_generated_values(values, self.backend())?;
		TransactionExecutor::fetch_one_generated(self.inner, (sql, values), context).await
	}

	async fn fetch_all_generated(
		&mut self,
		built: (String, reinhardt_query::Values),
		context: Option<PgvectorOperationKind>,
	) -> Result<Vec<Row>> {
		let (sql, values) = built;
		let values = super::execution::prepare_generated_values(values, self.backend())?;
		TransactionExecutor::fetch_all_generated(self.inner, (sql, values), context).await
	}

	async fn fetch_optional_generated(
		&mut self,
		built: (String, reinhardt_query::Values),
		context: Option<PgvectorOperationKind>,
	) -> Result<Option<Row>> {
		let (sql, values) = built;
		let values = super::execution::prepare_generated_values(values, self.backend())?;
		TransactionExecutor::fetch_optional_generated(self.inner, (sql, values), context).await
	}

	async fn execute_generated_in_savepoint(
		&mut self,
		built: (String, reinhardt_query::Values),
		context: Option<PgvectorOperationKind>,
	) -> Result<QueryResult> {
		let savepoint = self.next_write_unit_savepoint()?;
		self.create_savepoint(&savepoint).await?;
		let (sql, values) = built;
		let values = super::execution::prepare_generated_values(values, self.backend())?;
		let result =
			TransactionExecutor::execute_generated(self.inner, (sql, values), context).await;
		self.finish_savepoint(&savepoint, result).await
	}

	async fn fetch_all_generated_in_savepoint(
		&mut self,
		built: (String, reinhardt_query::Values),
		context: Option<PgvectorOperationKind>,
	) -> Result<Vec<Row>> {
		let savepoint = self.next_write_unit_savepoint()?;
		self.create_savepoint(&savepoint).await?;
		let (sql, values) = built;
		let values = super::execution::prepare_generated_values(values, self.backend())?;
		let result =
			TransactionExecutor::fetch_all_generated(self.inner, (sql, values), context).await;
		self.finish_savepoint(&savepoint, result).await
	}

	fn fetch_stream_generated<'s>(
		&'s mut self,
		built: (String, reinhardt_query::Values),
		chunk_size: usize,
		context: Option<PgvectorOperationKind>,
	) -> Result<RowStream<'s>> {
		let (sql, values) = built;
		let values = super::execution::prepare_generated_values(values, self.backend())?;
		TransactionExecutor::fetch_stream_generated(self.inner, (sql, values), chunk_size, context)
	}

	fn backend(&self) -> DatabaseBackend {
		DatabaseBackend::from(TransactionExecutor::backend(self.inner))
	}

	fn supports_pgvector_error_hints(&self) -> bool {
		TransactionExecutor::supports_pgvector_error_hints(self.inner)
	}

	fn is_cockroachdb(&self) -> bool {
		TransactionExecutor::is_cockroachdb(self.inner)
	}

	fn rolls_back_on_error(&self) -> bool {
		true
	}

	async fn execute_generated_with_context(
		&mut self,
		sql: &str,
		values: reinhardt_query::Values,
		context: Option<PgvectorOperationKind>,
	) -> Result<QueryResult> {
		let values = super::execution::prepare_generated_values(values, self.backend())?;
		TransactionExecutor::execute_generated_with_context(self.inner, sql, values, context).await
	}

	async fn fetch_one_generated_with_context(
		&mut self,
		sql: &str,
		values: reinhardt_query::Values,
		context: Option<PgvectorOperationKind>,
	) -> Result<Row> {
		let values = super::execution::prepare_generated_values(values, self.backend())?;
		TransactionExecutor::fetch_one_generated_with_context(self.inner, sql, values, context)
			.await
	}

	async fn fetch_all_generated_with_context(
		&mut self,
		sql: &str,
		values: reinhardt_query::Values,
		context: Option<PgvectorOperationKind>,
	) -> Result<Vec<Row>> {
		let values = super::execution::prepare_generated_values(values, self.backend())?;
		TransactionExecutor::fetch_all_generated_with_context(self.inner, sql, values, context)
			.await
	}

	async fn fetch_optional_generated_with_context(
		&mut self,
		sql: &str,
		values: reinhardt_query::Values,
		context: Option<PgvectorOperationKind>,
	) -> Result<Option<Row>> {
		Ok(
			OrmExecutor::fetch_all_generated_with_context(self, sql, values, context)
				.await?
				.into_iter()
				.next(),
		)
	}

	async fn execute(&mut self, sql: &str, params: Vec<QueryValue>) -> Result<QueryResult> {
		TransactionExecutor::execute(self.inner, sql, params).await
	}

	async fn execute_in_savepoint(
		&mut self,
		sql: &str,
		params: Vec<QueryValue>,
	) -> Result<QueryResult> {
		let savepoint = self.next_write_unit_savepoint()?;
		self.create_savepoint(&savepoint).await?;
		let result = TransactionExecutor::execute(self.inner, sql, params).await;
		self.finish_savepoint(&savepoint, result).await
	}

	async fn execute_with_context(
		&mut self,
		sql: &str,
		params: Vec<QueryValue>,
		context: Option<PgvectorOperationKind>,
	) -> Result<QueryResult> {
		TransactionExecutor::execute_with_context(self.inner, sql, params, context).await
	}

	async fn fetch_one(&mut self, sql: &str, params: Vec<QueryValue>) -> Result<Row> {
		TransactionExecutor::fetch_one(self.inner, sql, params).await
	}

	async fn fetch_one_with_context(
		&mut self,
		sql: &str,
		params: Vec<QueryValue>,
		context: Option<PgvectorOperationKind>,
	) -> Result<Row> {
		TransactionExecutor::fetch_one_with_context(self.inner, sql, params, context).await
	}

	async fn fetch_all(&mut self, sql: &str, params: Vec<QueryValue>) -> Result<Vec<Row>> {
		TransactionExecutor::fetch_all(self.inner, sql, params).await
	}

	async fn fetch_all_in_savepoint(
		&mut self,
		sql: &str,
		params: Vec<QueryValue>,
	) -> Result<Vec<Row>> {
		let savepoint = self.next_write_unit_savepoint()?;
		self.create_savepoint(&savepoint).await?;
		let result = TransactionExecutor::fetch_all(self.inner, sql, params).await;
		self.finish_savepoint(&savepoint, result).await
	}

	async fn fetch_all_with_context(
		&mut self,
		sql: &str,
		params: Vec<QueryValue>,
		context: Option<PgvectorOperationKind>,
	) -> Result<Vec<Row>> {
		TransactionExecutor::fetch_all_with_context(self.inner, sql, params, context).await
	}

	fn fetch_stream<'s>(
		&'s mut self,
		sql: String,
		params: Vec<QueryValue>,
		chunk_size: usize,
	) -> Result<RowStream<'s>> {
		TransactionExecutor::fetch_stream(self.inner, sql, params, chunk_size)
	}

	fn fetch_stream_with_context<'s>(
		&'s mut self,
		sql: String,
		params: Vec<QueryValue>,
		chunk_size: usize,
		context: Option<PgvectorOperationKind>,
	) -> Result<RowStream<'s>> {
		TransactionExecutor::fetch_stream_with_context(self.inner, sql, params, chunk_size, context)
	}

	async fn fetch_optional(&mut self, sql: &str, params: Vec<QueryValue>) -> Result<Option<Row>> {
		TransactionExecutor::fetch_optional(self.inner, sql, params).await
	}

	async fn fetch_optional_with_context(
		&mut self,
		sql: &str,
		params: Vec<QueryValue>,
		context: Option<PgvectorOperationKind>,
	) -> Result<Option<Row>> {
		TransactionExecutor::fetch_optional_with_context(self.inner, sql, params, context).await
	}
}

/// Keeps a unit's work when `result` succeeded and undoes it otherwise.
pub(crate) async fn finish_write_unit<T>(
	unit: Box<dyn WriteUnit + '_>,
	table: &str,
	result: Result<T>,
) -> Result<T> {
	match result {
		Ok(value) => {
			unit.commit().await?;
			Ok(value)
		}
		Err(error) => Err(rollback_after(unit, table, error).await),
	}
}

/// Rolls back a unit after `error` and returns `error`.
///
/// A failed rollback is logged: the unit's owned transaction is still dropped
/// without committing, and a savepoint unit poisons its enclosing scope.
pub(crate) async fn rollback_after(
	unit: Box<dyn WriteUnit + '_>,
	table: &str,
	error: reinhardt_core::exception::Error,
) -> reinhardt_core::exception::Error {
	rollback_reporting(unit, table, error).await.0
}

/// Rolls back a unit after `error`, returning `error` and whether the unit's
/// work was undone.
pub(crate) async fn rollback_reporting(
	unit: Box<dyn WriteUnit + '_>,
	table: &str,
	error: reinhardt_core::exception::Error,
) -> (reinhardt_core::exception::Error, bool) {
	match unit.rollback().await {
		Ok(()) => (error, true),
		Err(rollback_error) => {
			tracing::error!(
				table,
				%error,
				%rollback_error,
				"Rolling back a write unit after a failed write also failed"
			);
			(error, false)
		}
	}
}
