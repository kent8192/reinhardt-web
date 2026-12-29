//! Connection pooling with advanced lifecycle management
//!
//! This module provides SQLAlchemy-inspired connection pooling with
//! dependency injection support and event-driven lifecycle hooks.

pub mod config;
pub mod di_support;
pub mod errors;
pub mod events;
pub mod manager;
pub mod pool;

pub use config::{PoolConfig, PoolOptions};
#[cfg(feature = "mysql")]
pub use di_support::MySqlPool;
#[cfg(feature = "postgres")]
pub use di_support::PostgresPool;
#[cfg(feature = "sqlite")]
pub use di_support::SqlitePool;
pub use di_support::{DatabaseService, DatabaseUrl};
pub use errors::{PoolError, PoolResult};
pub use events::{PoolEvent, PoolEventListener};
pub use manager::PoolManager;
pub use pool::{ConnectionPool, PooledConnection};
