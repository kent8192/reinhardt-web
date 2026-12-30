//! Connection pool management for serializers
//!
//! This module provides connection pool integration for ORM operations
//! in serializers, enabling efficient database access in high-concurrency scenarios.

#[cfg(feature = "postgres")]
use super::SerializerError;
#[cfg(feature = "postgres")]
use reinhardt_db::pool::ConnectionPool;
use reinhardt_db::pool::PoolConfig;
#[cfg(feature = "postgres")]
use std::sync::{Arc, RwLock};

/// Global connection pool manager
///
/// Provides a singleton pattern for managing PostgreSQL database connection pools
/// across the serializer subsystem.
///
/// # Deprecation
///
/// `ConnectionPoolManager` is hardcoded to a global `sqlx::Postgres` pool and
/// has no framework callers. It is deprecated starting in `0.4.0-alpha.24` and
/// scheduled for removal after at least one published alpha release (no earlier
/// than `0.4.0-alpha.25` / before `0.4.0-rc.1`).
///
/// Choose the replacement that matches your access pattern:
///
/// 1. **Ordinary ORM / database queries**: inject
///    [`reinhardt_db::backends::DatabaseConnection`] via `#[inject]`.
/// 2. **Exclusive checked-out pooled connections with acquire timeout and
///    return-on-drop semantics** (matching `ConnectionPoolManager::acquire()`):
///    pass `Arc<reinhardt_db::pool::ConnectionPool<sqlx::Postgres>>` and call
///    `pool.acquire().await`.
///
/// # Migration Examples
///
/// ```rust,no_run
/// # use std::sync::Arc;
/// # use std::time::Duration;
/// # async fn migrate() -> Result<(), Box<dyn std::error::Error>> {
/// use reinhardt_db::pool::{ConnectionPool, PoolConfig};
///
/// // Option 1 (recommended for most handlers/serializers):
/// // inject `reinhardt_db::backends::DatabaseConnection` via `#[inject]`.
///
/// // Option 2 (when an exclusive checked-out pooled connection is required):
/// let config = PoolConfig::default()
///     .with_max_connections(10)
///     .with_acquire_timeout(Duration::from_secs(5));
/// let pool = Arc::new(ConnectionPool::new_postgres("postgresql://...", config).await?);
/// let _conn = pool.acquire().await?; // returns to pool automatically on drop
/// # Ok(())
/// # }
/// ```
#[cfg(feature = "postgres")]
#[deprecated(
	since = "0.4.0-alpha.24",
	note = "Use `reinhardt_db::backends::DatabaseConnection` via DI (`#[inject]`) for ordinary queries, or pass `Arc<reinhardt_db::pool::ConnectionPool<sqlx::Postgres>>` directly when exclusive checked-out connections with acquire timeout are required. Scheduled for removal after at least one published alpha release."
)]
pub struct ConnectionPoolManager {
	pool: Option<Arc<ConnectionPool<sqlx::Postgres>>>,
}

#[cfg(feature = "postgres")]
#[allow(deprecated)] // Trait impl for deprecated ConnectionPoolManager until removal.
impl std::fmt::Debug for ConnectionPoolManager {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("ConnectionPoolManager")
			.field("pool", &"<ConnectionPool>")
			.finish()
	}
}

#[cfg(feature = "postgres")]
#[allow(deprecated)] // Inherent methods for deprecated ConnectionPoolManager until removal.
impl ConnectionPoolManager {
	/// Create a new connection pool manager
	pub fn new() -> Self {
		Self { pool: None }
	}

	/// Get the global instance
	fn instance() -> &'static RwLock<ConnectionPoolManager> {
		static INSTANCE: once_cell::sync::Lazy<RwLock<ConnectionPoolManager>> =
			once_cell::sync::Lazy::new(|| RwLock::new(ConnectionPoolManager::new()));
		&INSTANCE
	}

	/// Set the connection pool
	///
	/// # Examples
	///
	/// ```ignore
	/// let pool = ConnectionPool::new_postgres(url, config).await?;
	/// ConnectionPoolManager::set_pool(Arc::new(pool));
	/// ```
	pub fn set_pool(pool: Arc<ConnectionPool<sqlx::Postgres>>) {
		let instance = Self::instance();
		let mut manager = instance.write().expect("Failed to acquire write lock");
		manager.pool = Some(pool);
	}

	/// Get the current connection pool
	pub fn get_pool() -> Option<Arc<ConnectionPool<sqlx::Postgres>>> {
		let instance = Self::instance();
		let manager = instance.read().expect("Failed to acquire read lock");
		manager.pool.clone()
	}

	/// Acquire a connection from the pool
	///
	/// # Errors
	///
	/// Returns an error if:
	/// - The pool is not initialized
	/// - Failed to acquire a connection (timeout, pool exhausted, etc.)
	///
	/// # Examples
	///
	/// ```ignore
	/// let conn = ConnectionPoolManager::acquire().await?;
	/// // Use the connection...
	/// // Connection is automatically returned to pool when dropped
	/// ```
	pub async fn acquire()
	-> Result<reinhardt_db::pool::PooledConnection<sqlx::Postgres>, SerializerError> {
		let pool = Self::get_pool().ok_or_else(|| SerializerError::Other {
			message: "Connection pool not initialized".to_string(),
		})?;

		pool.acquire().await.map_err(|e| SerializerError::Other {
			message: format!("Failed to acquire connection from pool: {}", e),
		})
	}

	/// Check if the pool is initialized
	pub fn is_initialized() -> bool {
		Self::get_pool().is_some()
	}

	/// Clear the connection pool
	///
	/// Useful for testing or reconfiguration scenarios.
	pub fn clear() {
		let instance = Self::instance();
		let mut manager = instance.write().expect("Failed to acquire write lock");
		manager.pool = None;
	}
}

#[cfg(feature = "postgres")]
#[allow(deprecated)] // Default impl for deprecated ConnectionPoolManager until removal.
impl Default for ConnectionPoolManager {
	fn default() -> Self {
		Self::new()
	}
}

/// Helper function to create a default pool configuration
///
/// # Deprecation
///
/// Deprecated starting in `0.4.0-alpha.24`. Construct
/// [`reinhardt_db::pool::PoolConfig::default()`] directly instead.
///
/// # Migration Example
///
/// ```rust
/// use reinhardt_db::pool::PoolConfig;
///
/// let config = PoolConfig::default()
///     .with_max_connections(10)
///     .with_min_connections(1);
/// assert_eq!(config.max_connections, 10);
/// assert_eq!(config.min_connections, 1);
/// ```
#[deprecated(
	since = "0.4.0-alpha.24",
	note = "Construct `reinhardt_db::pool::PoolConfig::default()` directly (or inject `DatabaseConnection` via DI for ordinary queries). Scheduled for removal after at least one published alpha release."
)]
pub fn default_pool_config() -> PoolConfig {
	PoolConfig::default()
}

#[cfg(test)]
#[allow(deprecated)] // Exercises deprecated ConnectionPoolManager and default_pool_config until removal.
mod tests {
	use super::*;

	#[cfg(feature = "postgres")]
	#[test]
	fn test_pool_manager_not_initialized() {
		// Clear any existing pool
		ConnectionPoolManager::clear();

		// Should return false when not initialized
		assert!(!ConnectionPoolManager::is_initialized());
	}

	#[test]
	fn test_default_pool_config() {
		let config = default_pool_config();
		assert_eq!(config.max_connections, 10);
		assert_eq!(config.min_connections, 1);
	}

	#[cfg(feature = "postgres")]
	#[test]
	fn test_pool_manager_creation() {
		let manager = ConnectionPoolManager::new();
		let _ = manager; // Use the manager to suppress warning
	}

	#[cfg(feature = "postgres")]
	#[test]
	fn test_pool_manager_default() {
		let manager = ConnectionPoolManager::default();
		let _ = manager;
	}
}
