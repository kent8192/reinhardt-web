//! Token storage backends for authentication
//!
//! Provides persistent storage for authentication tokens including
//! database and Redis backends.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;

/// Token storage error
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenStorageError {
	/// Token not found
	NotFound,
	/// Token expired
	Expired,
	/// Storage error
	StorageError(String),
	/// Invalid token format
	InvalidFormat,
}

impl std::fmt::Display for TokenStorageError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self {
			TokenStorageError::NotFound => write!(f, "Token not found"),
			TokenStorageError::Expired => write!(f, "Token expired"),
			TokenStorageError::StorageError(msg) => write!(f, "Storage error: {}", msg),
			TokenStorageError::InvalidFormat => write!(f, "Invalid token format"),
		}
	}
}

impl std::error::Error for TokenStorageError {}

/// Result type for token storage operations
pub type TokenStorageResult<T> = Result<T, TokenStorageError>;

/// Stored token information
///
/// # Examples
///
/// ```
/// use reinhardt_auth::StoredToken;
///
/// let token = StoredToken {
///     token: "abc123".to_string(),
///     user_id: 42,
///     expires_at: None,
///     metadata: Default::default(),
/// };
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredToken {
	/// The token value
	pub token: String,
	/// Associated user ID
	pub user_id: i64,
	/// Expiration timestamp (Unix timestamp in seconds)
	pub expires_at: Option<i64>,
	/// Additional metadata
	pub metadata: HashMap<String, String>,
}

impl StoredToken {
	/// Create a new stored token
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_auth::StoredToken;
	///
	/// let token = StoredToken::new("abc123", 42);
	/// assert_eq!(token.token(), "abc123");
	/// assert_eq!(token.user_id(), 42);
	/// ```
	pub fn new(token: impl Into<String>, user_id: i64) -> Self {
		Self {
			token: token.into(),
			user_id,
			expires_at: None,
			metadata: HashMap::new(),
		}
	}

	/// Set the expiration timestamp
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_auth::StoredToken;
	///
	/// let token = StoredToken::new("abc123", 42)
	///     .with_expiration(1234567890);
	/// assert_eq!(token.expires_at(), Some(1234567890));
	/// ```
	pub fn with_expiration(mut self, expires_at: i64) -> Self {
		self.expires_at = Some(expires_at);
		self
	}

	/// Add metadata to the token
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_auth::StoredToken;
	///
	/// let token = StoredToken::new("abc123", 42)
	///     .with_metadata("device", "mobile");
	/// ```
	pub fn with_metadata(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
		self.metadata.insert(key.into(), value.into());
		self
	}

	/// Get the token value
	pub fn token(&self) -> &str {
		&self.token
	}

	/// Get the user ID
	pub fn user_id(&self) -> i64 {
		self.user_id
	}

	/// Get the expiration timestamp
	pub fn expires_at(&self) -> Option<i64> {
		self.expires_at
	}

	/// Check if the token is expired
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_auth::StoredToken;
	///
	/// let token = StoredToken::new("abc123", 42)
	///     .with_expiration(1234567890);
	///
	/// // Check against a specific timestamp
	/// assert!(token.is_expired(2000000000));
	/// assert!(!token.is_expired(1000000000));
	/// ```
	pub fn is_expired(&self, current_time: i64) -> bool {
		if let Some(expires_at) = self.expires_at {
			current_time >= expires_at
		} else {
			false
		}
	}

	/// Get metadata value
	pub fn get_metadata(&self, key: &str) -> Option<&str> {
		self.metadata.get(key).map(|s| s.as_str())
	}
}

/// Token storage backend trait
///
/// Defines the interface for token storage implementations.
#[async_trait]
pub trait TokenStorage: Send + Sync {
	/// Store a token
	async fn store(&self, token: StoredToken) -> TokenStorageResult<()>;

	/// Retrieve a token by its value
	async fn get(&self, token: &str) -> TokenStorageResult<StoredToken>;

	/// Retrieve all tokens for a user
	async fn get_user_tokens(&self, user_id: i64) -> TokenStorageResult<Vec<StoredToken>>;

	/// Delete a token
	async fn delete(&self, token: &str) -> TokenStorageResult<()>;

	/// Delete all tokens for a user
	async fn delete_user_tokens(&self, user_id: i64) -> TokenStorageResult<()>;

	/// Delete expired tokens
	async fn cleanup_expired(&self, current_time: i64) -> TokenStorageResult<usize>;
}

/// In-memory token storage
///
/// Simple in-memory storage for development and testing.
/// Not recommended for production use.
///
/// # Examples
///
/// ```
/// use reinhardt_auth::InMemoryTokenStorage;
///
/// let storage = InMemoryTokenStorage::new();
/// ```
#[derive(Debug, Clone)]
pub struct InMemoryTokenStorage {
	tokens: Arc<RwLock<HashMap<String, StoredToken>>>,
}

impl InMemoryTokenStorage {
	/// Create a new in-memory token storage
	///
	/// # Examples
	///
	/// ```
	/// use reinhardt_auth::InMemoryTokenStorage;
	///
	/// let storage = InMemoryTokenStorage::new();
	/// ```
	pub fn new() -> Self {
		Self {
			tokens: Arc::new(RwLock::new(HashMap::new())),
		}
	}

	/// Get the number of stored tokens
	///
	/// # Examples
	///
	/// ```
	/// # tokio_test::block_on(async {
	/// use reinhardt_auth::InMemoryTokenStorage;
	///
	/// let storage = InMemoryTokenStorage::new();
	/// assert_eq!(storage.len().await, 0);
	/// # });
	/// ```
	pub async fn len(&self) -> usize {
		self.tokens.read().await.len()
	}

	/// Check if storage is empty
	///
	/// # Examples
	///
	/// ```
	/// # tokio_test::block_on(async {
	/// use reinhardt_auth::InMemoryTokenStorage;
	///
	/// let storage = InMemoryTokenStorage::new();
	/// assert!(storage.is_empty().await);
	/// # });
	/// ```
	pub async fn is_empty(&self) -> bool {
		self.tokens.read().await.is_empty()
	}

	/// Clear all tokens
	///
	/// # Examples
	///
	/// ```
	/// # tokio_test::block_on(async {
	/// use reinhardt_auth::InMemoryTokenStorage;
	///
	/// let storage = InMemoryTokenStorage::new();
	/// storage.clear().await;
	/// assert!(storage.is_empty().await);
	/// # });
	/// ```
	pub async fn clear(&self) {
		self.tokens.write().await.clear();
	}
}

impl Default for InMemoryTokenStorage {
	fn default() -> Self {
		Self::new()
	}
}

#[async_trait]
impl TokenStorage for InMemoryTokenStorage {
	async fn store(&self, token: StoredToken) -> TokenStorageResult<()> {
		let mut tokens = self.tokens.write().await;
		tokens.insert(token.token.clone(), token);
		Ok(())
	}

	async fn get(&self, token: &str) -> TokenStorageResult<StoredToken> {
		let tokens = self.tokens.read().await;
		tokens
			.get(token)
			.cloned()
			.ok_or(TokenStorageError::NotFound)
	}

	async fn get_user_tokens(&self, user_id: i64) -> TokenStorageResult<Vec<StoredToken>> {
		let tokens = self.tokens.read().await;
		let user_tokens: Vec<StoredToken> = tokens
			.values()
			.filter(|t| t.user_id == user_id)
			.cloned()
			.collect();
		Ok(user_tokens)
	}

	async fn delete(&self, token: &str) -> TokenStorageResult<()> {
		let mut tokens = self.tokens.write().await;
		tokens.remove(token);
		Ok(())
	}

	async fn delete_user_tokens(&self, user_id: i64) -> TokenStorageResult<()> {
		let mut tokens = self.tokens.write().await;
		tokens.retain(|_, t| t.user_id != user_id);
		Ok(())
	}

	async fn cleanup_expired(&self, current_time: i64) -> TokenStorageResult<usize> {
		let mut tokens = self.tokens.write().await;
		let before_count = tokens.len();
		tokens.retain(|_, t| !t.is_expired(current_time));
		let removed = before_count - tokens.len();
		Ok(removed)
	}
}

// Database-backed token storage implementation supporting PostgreSQL, MySQL, and SQLite.
#[cfg(all(
	feature = "database",
	any(feature = "postgres", feature = "mysql", feature = "sqlite")
))]
mod database_storage {
	use super::*;
	#[cfg(feature = "postgres")]
	use crate::database_query::prepare;
	#[cfg(feature = "mysql")]
	use crate::database_query::prepare_mysql;
	#[cfg(feature = "sqlite")]
	use crate::database_query::prepare_sqlite;
	use reinhardt_db::backends::{DatabaseConnection, DatabaseType};
	#[cfg(feature = "mysql")]
	use reinhardt_query::prelude::MySqlQueryBuilder;
	#[cfg(feature = "sqlite")]
	use reinhardt_query::prelude::SqliteQueryBuilder;
	use reinhardt_query::prelude::{
		Alias, ColumnDef, DeleteStatement, Expr, ExprTrait, Iden, InsertStatement, IntoIden,
		IntoValue, OnConflict, Query, QueryBuilder, QueryStatementBuilder, SelectStatement,
	};
	#[cfg(feature = "postgres")]
	use reinhardt_query::prelude::{Func, PostgresQueryBuilder};
	#[cfg(feature = "mysql")]
	use sqlx::MySqlPool;
	#[cfg(feature = "postgres")]
	use sqlx::PgPool;
	#[cfg(feature = "sqlite")]
	use sqlx::SqlitePool;

	/// Table identifier for `auth_tokens`.
	#[derive(Debug, Iden)]
	// Allow dead_code: some variants are used only for DDL or selected dialects
	#[allow(dead_code)]
	enum AuthTokens {
		Table,
		Token,
		UserId,
		ExpiresAt,
		Metadata,
		CreatedAt,
	}

	/// Supported SQLx backend pools for [`DatabaseTokenStorage`].
	#[derive(Debug, Clone)]
	enum TokenStorageBackend {
		#[cfg(feature = "postgres")]
		Postgres(PgPool),
		#[cfg(feature = "mysql")]
		MySql(MySqlPool),
		#[cfg(feature = "sqlite")]
		Sqlite(SqlitePool),
	}

	/// Database-backed token storage supporting PostgreSQL, MySQL, and SQLite.
	///
	/// Persists [`StoredToken`] records in an `auth_tokens` table with
	/// dialect-aware DDL and upsert semantics constructed via `reinhardt-query`.
	///
	/// # Examples
	///
	/// ```rust,ignore
	/// use reinhardt_auth::DatabaseTokenStorage;
	/// use sqlx::PgPool;
	///
	/// let pool = PgPool::connect("postgres://...").await?;
	/// let storage = DatabaseTokenStorage::new(pool);
	/// storage.initialize().await?;
	/// ```
	#[derive(Debug, Clone)]
	pub struct DatabaseTokenStorage {
		backend: TokenStorageBackend,
	}

	impl DatabaseTokenStorage {
		/// Create a new PostgreSQL-backed token storage.
		#[cfg(feature = "postgres")]
		pub fn new(pool: PgPool) -> Self {
			Self::from_postgres_pool(pool)
		}

		/// Create a new PostgreSQL-backed token storage from a [`PgPool`].
		#[cfg(feature = "postgres")]
		pub fn from_postgres_pool(pool: PgPool) -> Self {
			Self {
				backend: TokenStorageBackend::Postgres(pool),
			}
		}

		/// Create a new MySQL-backed token storage from a [`MySqlPool`].
		#[cfg(feature = "mysql")]
		pub fn from_mysql_pool(pool: MySqlPool) -> Self {
			Self {
				backend: TokenStorageBackend::MySql(pool),
			}
		}

		/// Create a new SQLite-backed token storage from a [`SqlitePool`].
		#[cfg(feature = "sqlite")]
		pub fn from_sqlite_pool(pool: SqlitePool) -> Self {
			Self {
				backend: TokenStorageBackend::Sqlite(pool),
			}
		}

		/// Create a token storage from a [`DatabaseConnection`], automatically
		/// selecting the matching SQL dialect (PostgreSQL, MySQL, or SQLite).
		pub fn from_connection(connection: &DatabaseConnection) -> TokenStorageResult<Self> {
			match connection.database_type() {
				DatabaseType::Postgres => {
					#[cfg(feature = "postgres")]
					{
						let pool = connection.into_postgres().ok_or_else(|| {
							TokenStorageError::StorageError(
								"DatabaseConnection reported Postgres backend without a PgPool"
									.to_string(),
							)
						})?;
						Ok(Self::from_postgres_pool(pool))
					}
					#[cfg(not(feature = "postgres"))]
					{
						Err(TokenStorageError::StorageError(
							"reinhardt-auth `postgres` feature is required for PostgreSQL token storage"
								.to_string(),
						))
					}
				}
				DatabaseType::Mysql => {
					#[cfg(feature = "mysql")]
					{
						let pool = connection.into_mysql().ok_or_else(|| {
							TokenStorageError::StorageError(
								"DatabaseConnection reported MySQL backend without a MySqlPool"
									.to_string(),
							)
						})?;
						Ok(Self::from_mysql_pool(pool))
					}
					#[cfg(not(feature = "mysql"))]
					{
						Err(TokenStorageError::StorageError(
							"reinhardt-auth `mysql` feature is required for MySQL token storage"
								.to_string(),
						))
					}
				}
				DatabaseType::Sqlite => {
					#[cfg(feature = "sqlite")]
					{
						let pool = connection.into_sqlite().ok_or_else(|| {
							TokenStorageError::StorageError(
								"DatabaseConnection reported SQLite backend without a SqlitePool"
									.to_string(),
							)
						})?;
						Ok(Self::from_sqlite_pool(pool))
					}
					#[cfg(not(feature = "sqlite"))]
					{
						Err(TokenStorageError::StorageError(
							"reinhardt-auth `sqlite` feature is required for SQLite token storage"
								.to_string(),
						))
					}
				}
			}
		}

		/// Return the underlying [`DatabaseType`] of this storage.
		pub fn backend_type(&self) -> DatabaseType {
			match &self.backend {
				#[cfg(feature = "postgres")]
				TokenStorageBackend::Postgres(_) => DatabaseType::Postgres,
				#[cfg(feature = "mysql")]
				TokenStorageBackend::MySql(_) => DatabaseType::Mysql,
				#[cfg(feature = "sqlite")]
				TokenStorageBackend::Sqlite(_) => DatabaseType::Sqlite,
			}
		}

		/// Return the underlying PostgreSQL connection pool if backed by PostgreSQL.
		#[cfg(feature = "postgres")]
		pub fn postgres_pool(&self) -> Option<&PgPool> {
			match &self.backend {
				TokenStorageBackend::Postgres(pool) => Some(pool),
				#[allow(unreachable_patterns)] // Reachable when mysql or sqlite feature is enabled.
				_ => None,
			}
		}

		/// Return the underlying MySQL connection pool if backed by MySQL.
		#[cfg(feature = "mysql")]
		pub fn mysql_pool(&self) -> Option<&MySqlPool> {
			match &self.backend {
				TokenStorageBackend::MySql(pool) => Some(pool),
				#[allow(unreachable_patterns)]
				// Reachable when postgres or sqlite feature is enabled.
				_ => None,
			}
		}

		/// Return the underlying SQLite connection pool if backed by SQLite.
		#[cfg(feature = "sqlite")]
		pub fn sqlite_pool(&self) -> Option<&SqlitePool> {
			match &self.backend {
				TokenStorageBackend::Sqlite(pool) => Some(pool),
				#[allow(unreachable_patterns)]
				// Reachable when postgres or mysql feature is enabled.
				_ => None,
			}
		}

		/// Initialize the `auth_tokens` table and indexes idempotently for the
		/// active database backend.
		pub async fn initialize(&self) -> TokenStorageResult<()> {
			match &self.backend {
				#[cfg(feature = "postgres")]
				TokenStorageBackend::Postgres(pool) => {
					let table_sql = build_create_table_sql_postgres();
					sqlx::query(&table_sql)
						.execute(pool)
						.await
						.map_err(|e| TokenStorageError::StorageError(e.to_string()))?;

					for index_sql in build_create_index_sqls(&PostgresQueryBuilder) {
						sqlx::query(&index_sql)
							.execute(pool)
							.await
							.map_err(|e| TokenStorageError::StorageError(e.to_string()))?;
					}
					Ok(())
				}
				#[cfg(feature = "mysql")]
				TokenStorageBackend::MySql(pool) => {
					let table_sql = build_create_table_sql_mysql();
					sqlx::query(&table_sql)
						.execute(pool)
						.await
						.map_err(|e| TokenStorageError::StorageError(e.to_string()))?;

					for index_sql in build_create_index_sqls(&MySqlQueryBuilder) {
						if let Err(err) = sqlx::query(&index_sql).execute(pool).await {
							// MySQL does not support `CREATE INDEX IF NOT EXISTS`; error 1061
							// (`ER_DUP_KEYNAME`) indicates the index already exists.
							let is_duplicate_index = match &err {
								sqlx::Error::Database(db_err) => db_err
									.try_downcast_ref::<sqlx::mysql::MySqlDatabaseError>()
									.is_some_and(|mysql_err| mysql_err.number() == 1061),
								_ => false,
							};
							if !is_duplicate_index {
								return Err(TokenStorageError::StorageError(err.to_string()));
							}
						}
					}
					Ok(())
				}
				#[cfg(feature = "sqlite")]
				TokenStorageBackend::Sqlite(pool) => {
					let table_sql = build_create_table_sql_sqlite();
					sqlx::query(&table_sql)
						.execute(pool)
						.await
						.map_err(|e| TokenStorageError::StorageError(e.to_string()))?;

					for index_sql in build_create_index_sqls(&SqliteQueryBuilder) {
						sqlx::query(&index_sql)
							.execute(pool)
							.await
							.map_err(|e| TokenStorageError::StorageError(e.to_string()))?;
					}
					Ok(())
				}
			}
		}
	}

	#[cfg(feature = "postgres")]
	fn build_create_table_sql_postgres() -> String {
		Query::create_table()
			.if_not_exists()
			.table("auth_tokens")
			.col(ColumnDef::new("token").string_len(255).primary_key(true))
			.col(ColumnDef::new("user_id").big_integer().not_null(true))
			.col(ColumnDef::new("expires_at").big_integer())
			.col(
				ColumnDef::new("metadata")
					.jsonb()
					.not_null(true)
					.default(Expr::val(serde_json::json!({})).into_simple_expr()),
			)
			.col(
				ColumnDef::new("created_at")
					.big_integer()
					.not_null(true)
					.default(
						Func::pg_extract_epoch(Expr::current_timestamp().into_simple_expr())
							.cast_as("int8"),
					),
			)
			.to_string(PostgresQueryBuilder)
	}

	#[cfg(feature = "mysql")]
	fn build_create_table_sql_mysql() -> String {
		Query::create_table()
			.if_not_exists()
			.table("auth_tokens")
			.col(ColumnDef::new("token").string_len(255).primary_key(true))
			.col(ColumnDef::new("user_id").big_integer().not_null(true))
			.col(ColumnDef::new("expires_at").big_integer())
			.col(
				ColumnDef::new("metadata")
					.json()
					.not_null(true)
					.default(Expr::cust("(JSON_OBJECT())").into_simple_expr()),
			)
			.col(
				ColumnDef::new("created_at")
					.big_integer()
					.not_null(true)
					.default(Expr::cust("(UNIX_TIMESTAMP())").into_simple_expr()),
			)
			.to_string(MySqlQueryBuilder)
	}

	#[cfg(feature = "sqlite")]
	fn build_create_table_sql_sqlite() -> String {
		Query::create_table()
			.if_not_exists()
			.table("auth_tokens")
			.col(ColumnDef::new("token").string_len(255).primary_key(true))
			.col(ColumnDef::new("user_id").big_integer().not_null(true))
			.col(ColumnDef::new("expires_at").big_integer())
			.col(
				ColumnDef::new("metadata")
					.text()
					.not_null(true)
					.default(Expr::val("{}").into_simple_expr()),
			)
			.col(
				ColumnDef::new("created_at")
					.big_integer()
					.not_null(true)
					.default(
						Expr::cust("(CAST(strftime('%s', 'now') AS INTEGER))").into_simple_expr(),
					),
			)
			.to_string(SqliteQueryBuilder)
	}

	fn build_create_index_sqls<B: QueryBuilder>(builder: &B) -> [String; 2] {
		let index_user_id_stmt = Query::create_index()
			.if_not_exists()
			.name("idx_auth_tokens_user_id")
			.table(Alias::new("auth_tokens"))
			.col(Alias::new("user_id"))
			.to_owned();

		let index_expires_at_stmt = Query::create_index()
			.if_not_exists()
			.name("idx_auth_tokens_expires_at")
			.table(Alias::new("auth_tokens"))
			.col(Alias::new("expires_at"))
			.to_owned();

		[
			builder.build_create_index(&index_user_id_stmt).0,
			builder.build_create_index(&index_expires_at_stmt).0,
		]
	}

	fn build_upsert_statement(
		token: &StoredToken,
		metadata_value: reinhardt_query::Value,
	) -> InsertStatement {
		Query::insert()
			.into_table(AuthTokens::Table.into_iden())
			.columns([
				AuthTokens::Token,
				AuthTokens::UserId,
				AuthTokens::ExpiresAt,
				AuthTokens::Metadata,
			])
			.values_panic(vec![
				token.token.clone().into_value(),
				token.user_id.into_value(),
				token.expires_at.into_value(),
				metadata_value,
			])
			.on_conflict(
				OnConflict::column(AuthTokens::Token)
					.update_columns([AuthTokens::ExpiresAt, AuthTokens::Metadata])
					.to_owned(),
			)
			.take()
	}

	fn build_select_by_token_statement(token: &str) -> SelectStatement {
		Query::select()
			.columns([
				AuthTokens::Token.into_iden(),
				AuthTokens::UserId.into_iden(),
				AuthTokens::ExpiresAt.into_iden(),
				AuthTokens::Metadata.into_iden(),
			])
			.from(AuthTokens::Table.into_iden())
			.and_where(Expr::col(AuthTokens::Token.into_iden()).eq(token))
			.take()
	}

	fn build_select_by_user_statement(user_id: i64) -> SelectStatement {
		Query::select()
			.columns([
				AuthTokens::Token.into_iden(),
				AuthTokens::UserId.into_iden(),
				AuthTokens::ExpiresAt.into_iden(),
				AuthTokens::Metadata.into_iden(),
			])
			.from(AuthTokens::Table.into_iden())
			.and_where(Expr::col(AuthTokens::UserId.into_iden()).eq(user_id))
			.take()
	}

	fn build_delete_by_token_statement(token: &str) -> DeleteStatement {
		Query::delete()
			.from_table(AuthTokens::Table.into_iden())
			.and_where(Expr::col(AuthTokens::Token.into_iden()).eq(token))
			.take()
	}

	fn build_delete_by_user_statement(user_id: i64) -> DeleteStatement {
		Query::delete()
			.from_table(AuthTokens::Table.into_iden())
			.and_where(Expr::col(AuthTokens::UserId.into_iden()).eq(user_id))
			.take()
	}

	fn build_cleanup_expired_statement(current_time: i64) -> DeleteStatement {
		Query::delete()
			.from_table(AuthTokens::Table.into_iden())
			.and_where(Expr::col(AuthTokens::ExpiresAt.into_iden()).is_not_null())
			.and_where(Expr::col(AuthTokens::ExpiresAt.into_iden()).lt(current_time))
			.take()
	}

	#[async_trait]
	impl TokenStorage for DatabaseTokenStorage {
		async fn store(&self, token: StoredToken) -> TokenStorageResult<()> {
			match &self.backend {
				#[cfg(feature = "postgres")]
				TokenStorageBackend::Postgres(pool) => {
					let metadata_json = serde_json::to_value(&token.metadata)
						.map_err(|e| TokenStorageError::StorageError(e.to_string()))?;
					let (sql, arguments) =
						prepare(build_upsert_statement(&token, metadata_json.into_value()))
							.map_err(TokenStorageError::StorageError)?;
					sqlx::query_with(&sql, arguments)
						.execute(pool)
						.await
						.map_err(|e| TokenStorageError::StorageError(e.to_string()))?;
					Ok(())
				}
				#[cfg(feature = "mysql")]
				TokenStorageBackend::MySql(pool) => {
					let metadata_json = serde_json::to_value(&token.metadata)
						.map_err(|e| TokenStorageError::StorageError(e.to_string()))?;
					let (sql, arguments) =
						prepare_mysql(build_upsert_statement(&token, metadata_json.into_value()))
							.map_err(TokenStorageError::StorageError)?;
					sqlx::query_with(&sql, arguments)
						.execute(pool)
						.await
						.map_err(|e| TokenStorageError::StorageError(e.to_string()))?;
					Ok(())
				}
				#[cfg(feature = "sqlite")]
				TokenStorageBackend::Sqlite(pool) => {
					let metadata_str = serde_json::to_string(&token.metadata)
						.map_err(|e| TokenStorageError::StorageError(e.to_string()))?;
					let (sql, arguments) =
						prepare_sqlite(build_upsert_statement(&token, metadata_str.into_value()))
							.map_err(TokenStorageError::StorageError)?;
					sqlx::query_with(&sql, arguments)
						.execute(pool)
						.await
						.map_err(|e| TokenStorageError::StorageError(e.to_string()))?;
					Ok(())
				}
			}
		}

		async fn get(&self, token: &str) -> TokenStorageResult<StoredToken> {
			let stmt = build_select_by_token_statement(token);
			match &self.backend {
				#[cfg(feature = "postgres")]
				TokenStorageBackend::Postgres(pool) => {
					let (sql, arguments) =
						prepare(stmt).map_err(TokenStorageError::StorageError)?;
					let row: Option<(String, i64, Option<i64>, serde_json::Value)> =
						sqlx::query_as_with(&sql, arguments)
							.fetch_optional(pool)
							.await
							.map_err(|e| TokenStorageError::StorageError(e.to_string()))?;
					match row {
						Some((token_val, user_id, expires_at, metadata_json)) => {
							let metadata: HashMap<String, String> =
								serde_json::from_value(metadata_json).unwrap_or_default();
							Ok(StoredToken {
								token: token_val,
								user_id,
								expires_at,
								metadata,
							})
						}
						None => Err(TokenStorageError::NotFound),
					}
				}
				#[cfg(feature = "mysql")]
				TokenStorageBackend::MySql(pool) => {
					let (sql, arguments) =
						prepare_mysql(stmt).map_err(TokenStorageError::StorageError)?;
					let row: Option<(String, i64, Option<i64>, serde_json::Value)> =
						sqlx::query_as_with(&sql, arguments)
							.fetch_optional(pool)
							.await
							.map_err(|e| TokenStorageError::StorageError(e.to_string()))?;
					match row {
						Some((token_val, user_id, expires_at, metadata_json)) => {
							let metadata: HashMap<String, String> =
								serde_json::from_value(metadata_json).unwrap_or_default();
							Ok(StoredToken {
								token: token_val,
								user_id,
								expires_at,
								metadata,
							})
						}
						None => Err(TokenStorageError::NotFound),
					}
				}
				#[cfg(feature = "sqlite")]
				TokenStorageBackend::Sqlite(pool) => {
					let (sql, arguments) =
						prepare_sqlite(stmt).map_err(TokenStorageError::StorageError)?;
					let row: Option<(String, i64, Option<i64>, String)> =
						sqlx::query_as_with(&sql, arguments)
							.fetch_optional(pool)
							.await
							.map_err(|e| TokenStorageError::StorageError(e.to_string()))?;
					match row {
						Some((token_val, user_id, expires_at, metadata_str)) => {
							let metadata: HashMap<String, String> =
								serde_json::from_str(&metadata_str).unwrap_or_default();
							Ok(StoredToken {
								token: token_val,
								user_id,
								expires_at,
								metadata,
							})
						}
						None => Err(TokenStorageError::NotFound),
					}
				}
			}
		}

		async fn get_user_tokens(&self, user_id: i64) -> TokenStorageResult<Vec<StoredToken>> {
			let stmt = build_select_by_user_statement(user_id);
			match &self.backend {
				#[cfg(feature = "postgres")]
				TokenStorageBackend::Postgres(pool) => {
					let (sql, arguments) =
						prepare(stmt).map_err(TokenStorageError::StorageError)?;
					let rows: Vec<(String, i64, Option<i64>, serde_json::Value)> =
						sqlx::query_as_with(&sql, arguments)
							.fetch_all(pool)
							.await
							.map_err(|e| TokenStorageError::StorageError(e.to_string()))?;
					Ok(rows
						.into_iter()
						.map(|(token_val, uid, expires_at, metadata_json)| StoredToken {
							token: token_val,
							user_id: uid,
							expires_at,
							metadata: serde_json::from_value(metadata_json).unwrap_or_default(),
						})
						.collect())
				}
				#[cfg(feature = "mysql")]
				TokenStorageBackend::MySql(pool) => {
					let (sql, arguments) =
						prepare_mysql(stmt).map_err(TokenStorageError::StorageError)?;
					let rows: Vec<(String, i64, Option<i64>, serde_json::Value)> =
						sqlx::query_as_with(&sql, arguments)
							.fetch_all(pool)
							.await
							.map_err(|e| TokenStorageError::StorageError(e.to_string()))?;
					Ok(rows
						.into_iter()
						.map(|(token_val, uid, expires_at, metadata_json)| StoredToken {
							token: token_val,
							user_id: uid,
							expires_at,
							metadata: serde_json::from_value(metadata_json).unwrap_or_default(),
						})
						.collect())
				}
				#[cfg(feature = "sqlite")]
				TokenStorageBackend::Sqlite(pool) => {
					let (sql, arguments) =
						prepare_sqlite(stmt).map_err(TokenStorageError::StorageError)?;
					let rows: Vec<(String, i64, Option<i64>, String)> =
						sqlx::query_as_with(&sql, arguments)
							.fetch_all(pool)
							.await
							.map_err(|e| TokenStorageError::StorageError(e.to_string()))?;
					Ok(rows
						.into_iter()
						.map(|(token_val, uid, expires_at, metadata_str)| StoredToken {
							token: token_val,
							user_id: uid,
							expires_at,
							metadata: serde_json::from_str(&metadata_str).unwrap_or_default(),
						})
						.collect())
				}
			}
		}

		async fn delete(&self, token: &str) -> TokenStorageResult<()> {
			let stmt = build_delete_by_token_statement(token);
			let rows_affected = match &self.backend {
				#[cfg(feature = "postgres")]
				TokenStorageBackend::Postgres(pool) => {
					let (sql, arguments) =
						prepare(stmt).map_err(TokenStorageError::StorageError)?;
					sqlx::query_with(&sql, arguments)
						.execute(pool)
						.await
						.map_err(|e| TokenStorageError::StorageError(e.to_string()))?
						.rows_affected()
				}
				#[cfg(feature = "mysql")]
				TokenStorageBackend::MySql(pool) => {
					let (sql, arguments) =
						prepare_mysql(stmt).map_err(TokenStorageError::StorageError)?;
					sqlx::query_with(&sql, arguments)
						.execute(pool)
						.await
						.map_err(|e| TokenStorageError::StorageError(e.to_string()))?
						.rows_affected()
				}
				#[cfg(feature = "sqlite")]
				TokenStorageBackend::Sqlite(pool) => {
					let (sql, arguments) =
						prepare_sqlite(stmt).map_err(TokenStorageError::StorageError)?;
					sqlx::query_with(&sql, arguments)
						.execute(pool)
						.await
						.map_err(|e| TokenStorageError::StorageError(e.to_string()))?
						.rows_affected()
				}
			};

			if rows_affected == 0 {
				return Err(TokenStorageError::NotFound);
			}
			Ok(())
		}

		async fn delete_user_tokens(&self, user_id: i64) -> TokenStorageResult<()> {
			let stmt = build_delete_by_user_statement(user_id);
			match &self.backend {
				#[cfg(feature = "postgres")]
				TokenStorageBackend::Postgres(pool) => {
					let (sql, arguments) =
						prepare(stmt).map_err(TokenStorageError::StorageError)?;
					sqlx::query_with(&sql, arguments)
						.execute(pool)
						.await
						.map_err(|e| TokenStorageError::StorageError(e.to_string()))?;
				}
				#[cfg(feature = "mysql")]
				TokenStorageBackend::MySql(pool) => {
					let (sql, arguments) =
						prepare_mysql(stmt).map_err(TokenStorageError::StorageError)?;
					sqlx::query_with(&sql, arguments)
						.execute(pool)
						.await
						.map_err(|e| TokenStorageError::StorageError(e.to_string()))?;
				}
				#[cfg(feature = "sqlite")]
				TokenStorageBackend::Sqlite(pool) => {
					let (sql, arguments) =
						prepare_sqlite(stmt).map_err(TokenStorageError::StorageError)?;
					sqlx::query_with(&sql, arguments)
						.execute(pool)
						.await
						.map_err(|e| TokenStorageError::StorageError(e.to_string()))?;
				}
			}
			Ok(())
		}

		async fn cleanup_expired(&self, current_time: i64) -> TokenStorageResult<usize> {
			let stmt = build_cleanup_expired_statement(current_time);
			let rows_affected = match &self.backend {
				#[cfg(feature = "postgres")]
				TokenStorageBackend::Postgres(pool) => {
					let (sql, arguments) =
						prepare(stmt).map_err(TokenStorageError::StorageError)?;
					sqlx::query_with(&sql, arguments)
						.execute(pool)
						.await
						.map_err(|e| TokenStorageError::StorageError(e.to_string()))?
						.rows_affected()
				}
				#[cfg(feature = "mysql")]
				TokenStorageBackend::MySql(pool) => {
					let (sql, arguments) =
						prepare_mysql(stmt).map_err(TokenStorageError::StorageError)?;
					sqlx::query_with(&sql, arguments)
						.execute(pool)
						.await
						.map_err(|e| TokenStorageError::StorageError(e.to_string()))?
						.rows_affected()
				}
				#[cfg(feature = "sqlite")]
				TokenStorageBackend::Sqlite(pool) => {
					let (sql, arguments) =
						prepare_sqlite(stmt).map_err(TokenStorageError::StorageError)?;
					sqlx::query_with(&sql, arguments)
						.execute(pool)
						.await
						.map_err(|e| TokenStorageError::StorageError(e.to_string()))?
						.rows_affected()
				}
			};
			Ok(rows_affected as usize)
		}
	}

	#[cfg(test)]
	mod dialect_sql_tests {
		use super::*;
		use rstest::rstest;

		#[cfg(feature = "postgres")]
		#[rstest]
		fn postgres_ddl_and_upsert_use_postgres_dialect() {
			let ddl = build_create_table_sql_postgres();
			assert!(ddl.contains("JSONB"), "{ddl}");
			assert!(
				ddl.contains("EXTRACT(EPOCH FROM CURRENT_TIMESTAMP)"),
				"{ddl}"
			);
			let token = StoredToken::new("tok", 7);
			let upsert_sql = build_upsert_statement(&token, serde_json::json!({}).into_value())
				.to_string(PostgresQueryBuilder);
			assert!(upsert_sql.contains("ON CONFLICT"), "{upsert_sql}");
			assert!(upsert_sql.contains("DO UPDATE SET"), "{upsert_sql}");
		}

		#[cfg(feature = "mysql")]
		#[rstest]
		fn mysql_ddl_and_upsert_use_mysql_dialect() {
			let ddl = build_create_table_sql_mysql();
			assert!(ddl.contains("JSON"), "{ddl}");
			assert!(ddl.contains("(JSON_OBJECT())"), "{ddl}");
			assert!(ddl.contains("(UNIX_TIMESTAMP())"), "{ddl}");
			let token = StoredToken::new("tok", 7);
			let upsert_sql = build_upsert_statement(&token, serde_json::json!({}).into_value())
				.to_string(MySqlQueryBuilder);
			assert!(
				upsert_sql.contains("ON DUPLICATE KEY UPDATE"),
				"{upsert_sql}"
			);
			assert!(upsert_sql.contains("VALUES(`expires_at`)"), "{upsert_sql}");
			assert!(upsert_sql.contains("VALUES(`metadata`)"), "{upsert_sql}");
		}

		#[cfg(feature = "sqlite")]
		#[rstest]
		fn sqlite_ddl_and_upsert_use_sqlite_dialect() {
			let ddl = build_create_table_sql_sqlite();
			assert!(ddl.contains("TEXT"), "{ddl}");
			assert!(ddl.contains("strftime('%s', 'now')"), "{ddl}");
			let token = StoredToken::new("tok", 7);
			let upsert_sql = build_upsert_statement(&token, "{}".to_string().into_value())
				.to_string(SqliteQueryBuilder);
			assert!(upsert_sql.contains("ON CONFLICT"), "{upsert_sql}");
			assert!(upsert_sql.contains("DO UPDATE SET"), "{upsert_sql}");
		}
	}

	#[cfg(all(test, feature = "sqlite"))]
	mod sqlite_tests {
		use super::*;
		use rstest::rstest;

		async fn sqlite_storage() -> DatabaseTokenStorage {
			let conn = DatabaseConnection::connect_sqlite("sqlite::memory:")
				.await
				.expect("in-memory SQLite connection should succeed");
			let storage = DatabaseTokenStorage::from_connection(&conn)
				.expect("from_connection should build SQLite DatabaseTokenStorage");
			assert_eq!(storage.backend_type(), DatabaseType::Sqlite);
			storage.initialize().await.unwrap();
			// Verify initialize() is idempotent
			storage.initialize().await.unwrap();
			storage
		}

		#[rstest]
		#[tokio::test]
		async fn sqlite_initialized_schema_preserves_epoch_and_json_defaults() {
			// Arrange
			let storage = sqlite_storage().await;
			let pool = storage
				.sqlite_pool()
				.expect("SQLite storage must expose sqlite_pool");

			// Act
			sqlx::query(
				"INSERT INTO auth_tokens (token, user_id) VALUES ('schema-default-probe', -1)",
			)
			.execute(pool)
			.await
			.unwrap();
			let (created_at, expected, metadata): (i64, i64, String) = sqlx::query_as(
				"SELECT created_at, CAST(strftime('%s', 'now') AS INTEGER), metadata FROM auth_tokens WHERE token = 'schema-default-probe'",
			)
			.fetch_one(pool)
			.await
			.unwrap();

			// Assert
			assert!((expected - created_at).abs() <= 5);
			assert_eq!(metadata, "{}");
		}

		#[rstest]
		#[case::no_expiration_empty_metadata(None, false)]
		#[case::no_expiration_json_metadata(None, true)]
		#[case::expiration_empty_metadata(Some(1_900_000_000), false)]
		#[case::expiration_json_metadata(Some(1_900_000_000), true)]
		#[tokio::test]
		async fn sqlite_round_trips_token_expiration_and_metadata(
			#[case] expiration: Option<i64>,
			#[case] with_metadata: bool,
		) {
			// Arrange
			let storage = sqlite_storage().await;
			let mut token = StoredToken::new("'quoted ? $1", 42);
			token.expires_at = expiration;
			if with_metadata {
				token
					.metadata
					.insert("provider".into(), "'quoted \"json\" ? $2 日本語\n".into());
			}

			// Act
			storage.store(token.clone()).await.unwrap();

			// Assert
			assert_eq!(storage.get(&token.token).await.unwrap(), token);
			assert_eq!(storage.get_user_tokens(42).await.unwrap(), vec![token]);
		}

		#[rstest]
		#[case::remains_without_expiration(None, None)]
		#[case::adds_expiration(None, Some(2_000_000_000))]
		#[case::removes_expiration(Some(1_900_000_000), None)]
		#[case::changes_expiration(Some(1_900_000_000), Some(2_000_000_000))]
		#[tokio::test]
		async fn sqlite_upsert_replaces_expiration_and_metadata(
			#[case] original_expiration: Option<i64>,
			#[case] updated_expiration: Option<i64>,
		) {
			// Arrange
			let storage = sqlite_storage().await;
			let mut original = StoredToken::new("'quoted ? $1", 42)
				.with_metadata("provider", "original")
				.with_metadata("obsolete", "removed on conflict");
			original.expires_at = original_expiration;
			storage.store(original).await.unwrap();
			let mut replacement = StoredToken::new("'quoted ? $1", 42);
			replacement.expires_at = updated_expiration;
			if updated_expiration.is_some() {
				replacement
					.metadata
					.insert("provider".into(), "'updated \"json\" ? $2 日本語\n".into());
			}

			// Act
			storage.store(replacement.clone()).await.unwrap();

			// Assert
			assert_eq!(storage.get(&replacement.token).await.unwrap(), replacement);
			assert_eq!(
				storage.get_user_tokens(42).await.unwrap(),
				vec![replacement]
			);
		}

		#[rstest]
		#[tokio::test]
		async fn sqlite_delete_and_cleanup_expired_handle_boundaries() {
			// Arrange
			let storage = sqlite_storage().await;
			let expired = StoredToken::new("tok-expired", 7).with_expiration(100);
			let exact = StoredToken::new("tok-exact", 7).with_expiration(200);
			let future = StoredToken::new("tok-future", 7).with_expiration(300);
			let eternal = StoredToken::new("tok-eternal", 7);
			for tok in [&expired, &exact, &future, &eternal] {
				storage.store(tok.clone()).await.unwrap();
			}

			// Act & Assert: cleanup_expired deletes strictly < current_time
			assert_eq!(storage.cleanup_expired(200).await.unwrap(), 1);
			assert_eq!(
				storage.get("tok-expired").await,
				Err(TokenStorageError::NotFound)
			);
			assert_eq!(storage.get("tok-exact").await.unwrap(), exact);
			assert_eq!(storage.get("tok-future").await.unwrap(), future);
			assert_eq!(storage.get("tok-eternal").await.unwrap(), eternal);

			// Delete single token & NotFound on repeat
			storage.delete("tok-exact").await.unwrap();
			assert_eq!(
				storage.delete("tok-exact").await,
				Err(TokenStorageError::NotFound)
			);

			// Delete all remaining tokens for user 7
			storage.delete_user_tokens(7).await.unwrap();
			assert!(storage.get_user_tokens(7).await.unwrap().is_empty());
		}
	}

	#[cfg(all(test, feature = "postgres"))]
	mod database_tests {
		use super::*;
		use reinhardt_testkit::fixtures::postgres_container;
		use rstest::*;
		use testcontainers::{ContainerAsync, GenericImage};

		#[fixture]
		async fn storage(
			#[future] postgres_container: (ContainerAsync<GenericImage>, Arc<PgPool>, u16, String),
		) -> (DatabaseTokenStorage, ContainerAsync<GenericImage>) {
			let (container, pool, _port, _url) = postgres_container.await;
			let storage = DatabaseTokenStorage::new(pool.as_ref().clone());
			storage.initialize().await.unwrap();
			(storage, container)
		}

		#[rstest]
		#[tokio::test]
		async fn initialized_schema_preserves_epoch_and_json_defaults(
			#[future] storage: (DatabaseTokenStorage, ContainerAsync<GenericImage>),
		) {
			// Arrange
			let (storage, _container) = storage.await;
			let pool = storage
				.postgres_pool()
				.expect("PostgreSQL storage must expose postgres_pool");
			// Act
			let (created_at, expected, metadata): (i64, i64, serde_json::Value) = sqlx::query_as(
				"INSERT INTO auth_tokens (token, user_id) VALUES ('schema-default-probe', -1) RETURNING created_at, EXTRACT(EPOCH FROM NOW())::BIGINT, metadata",
			)
			.fetch_one(pool)
			.await
			.unwrap();
			// Assert
			assert_eq!(created_at, expected);
			assert_eq!(metadata, serde_json::json!({}));
		}

		#[rstest]
		#[case::no_expiration_empty_metadata(None, false)]
		#[case::no_expiration_json_metadata(None, true)]
		#[case::expiration_empty_metadata(Some(1_900_000_000), false)]
		#[case::expiration_json_metadata(Some(1_900_000_000), true)]
		#[tokio::test]
		async fn round_trips_token_expiration_and_metadata(
			#[future] storage: (DatabaseTokenStorage, ContainerAsync<GenericImage>),
			#[case] expiration: Option<i64>,
			#[case] with_metadata: bool,
		) {
			// Arrange
			let (storage, _container) = storage.await;
			let mut token = StoredToken::new("'quoted ? $1", 42);
			token.expires_at = expiration;
			if with_metadata {
				token
					.metadata
					.insert("provider".into(), "'quoted \"json\" ? $2 日本語\n".into());
			}

			// Act
			storage.store(token.clone()).await.unwrap();

			// Assert
			assert_eq!(storage.get(&token.token).await.unwrap(), token);
			assert_eq!(storage.get_user_tokens(42).await.unwrap(), vec![token]);
		}

		#[rstest]
		#[case::remains_without_expiration(None, None)]
		#[case::adds_expiration(None, Some(2_000_000_000))]
		#[case::removes_expiration(Some(1_900_000_000), None)]
		#[case::changes_expiration(Some(1_900_000_000), Some(2_000_000_000))]
		#[tokio::test]
		async fn upsert_replaces_expiration_and_metadata(
			#[future] storage: (DatabaseTokenStorage, ContainerAsync<GenericImage>),
			#[case] original_expiration: Option<i64>,
			#[case] updated_expiration: Option<i64>,
		) {
			// Arrange
			let (storage, _container) = storage.await;
			let mut original = StoredToken::new("'quoted ? $1", 42)
				.with_metadata("provider", "original")
				.with_metadata("obsolete", "removed on conflict");
			original.expires_at = original_expiration;
			storage.store(original).await.unwrap();
			let mut replacement = StoredToken::new("'quoted ? $1", 42);
			replacement.expires_at = updated_expiration;
			if updated_expiration.is_some() {
				replacement
					.metadata
					.insert("provider".into(), "'updated \"json\" ? $2 日本語\n".into());
			}

			// Act
			storage.store(replacement.clone()).await.unwrap();

			// Assert
			assert_eq!(storage.get(&replacement.token).await.unwrap(), replacement);
			assert_eq!(
				storage.get_user_tokens(42).await.unwrap(),
				vec![replacement]
			);
		}

		#[rstest]
		#[case(None)]
		#[case(Some(1_900_000_000))]
		#[tokio::test]
		async fn stores_bound_token_and_native_json_metadata(
			#[future] storage: (DatabaseTokenStorage, ContainerAsync<GenericImage>),
			#[case] expiration: Option<i64>,
		) {
			// Arrange: the fixture owns the container and pool through RAII.
			let (storage, _container) = storage.await;
			let mut token = StoredToken::new("'quoted ? $1", 42);
			token.expires_at = expiration;
			token
				.metadata
				.insert("provider".into(), "'quoted \"json\" ? $2".into());
			// Act
			storage.store(token.clone()).await.unwrap();
			// Assert: native JSON and NULL/Some expiration survive get/list and conflict update.
			assert_eq!(storage.get(&token.token).await.unwrap(), token);
			assert_eq!(
				storage.get_user_tokens(42).await.unwrap(),
				vec![token.clone()]
			);
			token.expires_at = Some(2_000_000_000);
			token.metadata.insert("provider".into(), "updated".into());
			storage.store(token.clone()).await.unwrap();
			assert_eq!(storage.get(&token.token).await.unwrap(), token);
			assert_eq!(storage.cleanup_expired(2_000_000_001).await.unwrap(), 1);
			assert_eq!(
				storage.get(&token.token).await,
				Err(TokenStorageError::NotFound)
			);
			storage.store(token.clone()).await.unwrap();
			storage.delete(&token.token).await.unwrap();
			assert_eq!(
				storage.delete(&token.token).await,
				Err(TokenStorageError::NotFound)
			);
			storage.store(token.clone()).await.unwrap();
			storage.delete_user_tokens(42).await.unwrap();
			assert_eq!(storage.get_user_tokens(42).await.unwrap(), vec![]);
		}
	}
}

#[cfg(all(
	feature = "database",
	any(feature = "postgres", feature = "mysql", feature = "sqlite")
))]
pub use database_storage::DatabaseTokenStorage;

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn test_stored_token_creation() {
		let token = StoredToken::new("abc123", 42);
		assert_eq!(token.token(), "abc123");
		assert_eq!(token.user_id(), 42);
		assert_eq!(token.expires_at(), None);
	}

	#[test]
	fn test_stored_token_with_expiration() {
		let token = StoredToken::new("abc123", 42).with_expiration(1234567890);
		assert_eq!(token.expires_at(), Some(1234567890));
	}

	#[test]
	fn test_stored_token_is_expired() {
		let token = StoredToken::new("abc123", 42).with_expiration(1234567890);
		assert!(!token.is_expired(1000000000));
		assert!(token.is_expired(2000000000));
	}

	#[test]
	fn test_stored_token_metadata() {
		let token = StoredToken::new("abc123", 42)
			.with_metadata("device", "mobile")
			.with_metadata("ip", "192.168.1.1");

		assert_eq!(token.get_metadata("device"), Some("mobile"));
		assert_eq!(token.get_metadata("ip"), Some("192.168.1.1"));
		assert_eq!(token.get_metadata("nonexistent"), None);
	}

	#[tokio::test]
	async fn test_in_memory_storage_store_and_get() {
		let storage = InMemoryTokenStorage::new();
		let token = StoredToken::new("abc123", 42);

		storage.store(token.clone()).await.unwrap();
		let retrieved = storage.get("abc123").await.unwrap();

		assert_eq!(retrieved.token(), "abc123");
		assert_eq!(retrieved.user_id(), 42);
	}

	#[tokio::test]
	async fn test_in_memory_storage_get_nonexistent() {
		let storage = InMemoryTokenStorage::new();
		let result = storage.get("nonexistent").await;

		assert!(result.is_err());
		assert!(matches!(result.unwrap_err(), TokenStorageError::NotFound));
	}

	#[tokio::test]
	async fn test_in_memory_storage_get_user_tokens() {
		let storage = InMemoryTokenStorage::new();

		storage.store(StoredToken::new("token1", 1)).await.unwrap();
		storage.store(StoredToken::new("token2", 1)).await.unwrap();
		storage.store(StoredToken::new("token3", 2)).await.unwrap();

		let user1_tokens = storage.get_user_tokens(1).await.unwrap();
		assert_eq!(user1_tokens.len(), 2);

		let user2_tokens = storage.get_user_tokens(2).await.unwrap();
		assert_eq!(user2_tokens.len(), 1);
	}

	#[tokio::test]
	async fn test_in_memory_storage_delete() {
		let storage = InMemoryTokenStorage::new();
		storage.store(StoredToken::new("abc123", 42)).await.unwrap();

		assert!(storage.get("abc123").await.is_ok());

		storage.delete("abc123").await.unwrap();

		assert!(storage.get("abc123").await.is_err());
	}

	#[tokio::test]
	async fn test_in_memory_storage_delete_user_tokens() {
		let storage = InMemoryTokenStorage::new();

		storage.store(StoredToken::new("token1", 1)).await.unwrap();
		storage.store(StoredToken::new("token2", 1)).await.unwrap();
		storage.store(StoredToken::new("token3", 2)).await.unwrap();

		storage.delete_user_tokens(1).await.unwrap();

		let user1_tokens = storage.get_user_tokens(1).await.unwrap();
		assert_eq!(user1_tokens.len(), 0);

		let user2_tokens = storage.get_user_tokens(2).await.unwrap();
		assert_eq!(user2_tokens.len(), 1);
	}

	#[tokio::test]
	async fn test_in_memory_storage_cleanup_expired() {
		let storage = InMemoryTokenStorage::new();

		storage
			.store(StoredToken::new("token1", 1).with_expiration(1000))
			.await
			.unwrap();
		storage
			.store(StoredToken::new("token2", 2).with_expiration(2000))
			.await
			.unwrap();
		storage
			.store(StoredToken::new("token3", 3).with_expiration(3000))
			.await
			.unwrap();

		let removed = storage.cleanup_expired(1500).await.unwrap();
		assert_eq!(removed, 1);

		assert!(storage.get("token1").await.is_err());
		assert!(storage.get("token2").await.is_ok());
		assert!(storage.get("token3").await.is_ok());
	}

	#[tokio::test]
	async fn test_in_memory_storage_len_and_is_empty() {
		let storage = InMemoryTokenStorage::new();
		assert_eq!(storage.len().await, 0);
		assert!(storage.is_empty().await);
	}

	#[tokio::test]
	async fn test_in_memory_storage_clear() {
		let storage = InMemoryTokenStorage::new();
		storage.clear().await;
		assert!(storage.is_empty().await);
	}

	#[tokio::test]
	async fn test_in_memory_storage_len_after_store() {
		// Arrange
		let storage = InMemoryTokenStorage::new();

		// Act
		storage.store(StoredToken::new("t1", 1)).await.unwrap();
		storage.store(StoredToken::new("t2", 2)).await.unwrap();

		// Assert
		assert_eq!(storage.len().await, 2);
		assert!(!storage.is_empty().await);
	}

	#[tokio::test]
	async fn test_in_memory_storage_clear_removes_all() {
		// Arrange
		let storage = InMemoryTokenStorage::new();
		storage.store(StoredToken::new("t1", 1)).await.unwrap();
		storage.store(StoredToken::new("t2", 2)).await.unwrap();
		assert_eq!(storage.len().await, 2);

		// Act
		storage.clear().await;

		// Assert
		assert_eq!(storage.len().await, 0);
		assert!(storage.is_empty().await);
	}

	#[tokio::test]
	async fn test_in_memory_storage_default_is_empty() {
		// Arrange
		let storage = InMemoryTokenStorage::default();

		// Assert
		assert!(storage.is_empty().await);
	}

	#[tokio::test]
	async fn test_in_memory_storage_store_overwrites_existing() {
		// Arrange
		let storage = InMemoryTokenStorage::new();
		storage
			.store(StoredToken::new("token1", 1).with_expiration(100))
			.await
			.unwrap();

		// Act - store with same token key but different user
		storage
			.store(StoredToken::new("token1", 2).with_expiration(200))
			.await
			.unwrap();

		// Assert - should have updated
		let retrieved = storage.get("token1").await.unwrap();
		assert_eq!(retrieved.user_id(), 2);
		assert_eq!(retrieved.expires_at(), Some(200));
		assert_eq!(storage.len().await, 1);
	}

	#[tokio::test]
	async fn test_in_memory_storage_cleanup_no_expiration() {
		// Arrange
		let storage = InMemoryTokenStorage::new();
		storage.store(StoredToken::new("t1", 1)).await.unwrap(); // no expiration

		// Act
		let removed = storage.cleanup_expired(9999999).await.unwrap();

		// Assert - token without expiration should not be removed
		assert_eq!(removed, 0);
		assert_eq!(storage.len().await, 1);
	}

	#[tokio::test]
	async fn test_token_storage_error_display() {
		// Assert
		assert_eq!(TokenStorageError::NotFound.to_string(), "Token not found");
		assert_eq!(TokenStorageError::Expired.to_string(), "Token expired");
		assert_eq!(
			TokenStorageError::StorageError("disk full".to_string()).to_string(),
			"Storage error: disk full"
		);
		assert_eq!(
			TokenStorageError::InvalidFormat.to_string(),
			"Invalid token format"
		);
	}
}
