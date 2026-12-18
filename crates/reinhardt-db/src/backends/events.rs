//! Connection-scoped event hooks.
//!
//! A [`DatabaseConnection`](crate::backends::connection::DatabaseConnection) can carry one
//! set of [`ConnectionEventHooks`]. Every transaction the connection opens
//! through [`begin`](crate::backends::connection::DatabaseConnection::begin) and its
//! variants reports its lifecycle to those hooks, and every executor the
//! connection hands out exposes them through
//! [`TransactionExecutor::event_hooks`](crate::backends::types::TransactionExecutor::event_hooks).
//!
//! The ORM installs its event registry here, so the registry follows the
//! connection into every transaction instead of living in ambient
//! thread-local or task-local state.

use std::any::Any;
use std::sync::Arc;

use super::error::Result;
use super::types::TransactionExecutor;

/// Identifies one transaction for the lifetime of its lifecycle events.
pub type TransactionId = uuid::Uuid;

/// Receives the lifecycle of the transactions opened through a connection.
///
/// Transactions that the ORM opens internally around a single write do not
/// report to these hooks; only transactions an application opens do.
/// A rollback that happens because a transaction executor is dropped without
/// being committed or rolled back is not reported either, because it cannot
/// be awaited.
#[async_trait::async_trait]
pub trait ConnectionEventHooks: Send + Sync + 'static {
	/// Returns these hooks as [`Any`] so the layer that installed them can
	/// recover its concrete type.
	fn into_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync>;

	/// Called after a transaction has begun.
	///
	/// An error rolls the transaction back and fails the call that opened it.
	async fn after_begin(
		&self,
		transaction_id: TransactionId,
		executor: &mut dyn TransactionExecutor,
	) -> Result<()>;

	/// Called before a transaction commits.
	///
	/// An error rolls the transaction back instead of committing it and is
	/// returned from the commit.
	async fn before_commit(
		&self,
		transaction_id: TransactionId,
		executor: &mut dyn TransactionExecutor,
	) -> Result<()>;

	/// Called after a transaction has committed.
	///
	/// The commit has already happened, so implementations report their own
	/// failures instead of returning them.
	async fn after_commit(&self, transaction_id: TransactionId);

	/// Called after a transaction has been rolled back explicitly, including a
	/// rollback caused by a failing [`Self::before_commit`].
	///
	/// The rollback has already happened, so implementations report their own
	/// failures instead of returning them.
	async fn after_rollback(&self, transaction_id: TransactionId);
}
