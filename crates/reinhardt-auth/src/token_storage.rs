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
	#[cfg(any(feature = "mysql", feature = "sqlite"))]
	use reinhardt_query::prelude::Order;
	#[cfg(feature = "postgres")]
	use reinhardt_query::prelude::PostgresQueryBuilder;
	#[cfg(feature = "sqlite")]
	use reinhardt_query::prelude::SqliteQueryBuilder;
	use reinhardt_query::prelude::{
		Alias, ColumnDef, DeleteStatement, Expr, ExprTrait, Func, Iden, InsertStatement, IntoIden,
		IntoValue, OnConflict, Query, QueryBuilder, QueryStatementBuilder, SelectStatement,
		SimpleExpr,
	};
	#[cfg(feature = "mysql")]
	use sqlx::MySqlPool;
	#[cfg(feature = "postgres")]
	use sqlx::PgPool;
	#[cfg(feature = "sqlite")]
	use sqlx::{Row, SqlitePool};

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
		/// active database backend, validating that any pre-existing schema and
		/// stored token keys conform to the non-empty `1..=255` UTF-8 byte key
		/// contract enforced by [`TokenStorage::store`].
		pub async fn initialize(&self) -> TokenStorageResult<()> {
			match &self.backend {
				#[cfg(feature = "postgres")]
				TokenStorageBackend::Postgres(pool) => {
					let table_sql = build_create_table_sql_postgres();
					sqlx::query(&table_sql)
						.execute(pool)
						.await
						.map_err(|e| TokenStorageError::StorageError(e.to_string()))?;

					// Validate that the PostgreSQL server encoding is convertible to UTF-8
					// (rejecting SQL_ASCII, where CONVERT_TO(..., 'UTF8') performs no UTF-8
					// validation or conversion), that `auth_tokens.token` is `NOT NULL` and
					// backed by a valid, immediate (non-deferrable), default-opclass/collation,
					// non-partial single-column unique/primary-key arbiter index (and no
					// matching deferrable unique index on `auth_tokens`), and that any
					// pre-existing rows satisfy the non-empty 1..=255 UTF-8 byte key contract
					// independent of server_encoding (e.g. LATIN1 or UTF8).
					let utf8_octet_len = SimpleExpr::FunctionCall(
						"OCTET_LENGTH".into_iden(),
						vec![SimpleExpr::FunctionCall(
							"CONVERT_TO".into_iden(),
							vec![
								Expr::col("token").into_simple_expr(),
								Expr::val("UTF8").into_simple_expr(),
							],
						)],
					);
					let server_encoding_expr = SimpleExpr::FunctionCall(
						"CURRENT_SETTING".into_iden(),
						vec![Expr::val("server_encoding").into_simple_expr()],
					);
					// Only built-in text and varchar preserve trailing spaces. A
					// bounded varchar must fit MAX_TOKEN_BYTES ASCII characters.
					// PostgreSQL stores varchar(n) as n + VARHDRSZ in atttypmod.
					const VARHDRSZ: i32 = 4;
					let token_type = |name: &'static str| {
						Expr::col(("pg_attribute", "atttypid")).eq(SimpleExpr::FunctionCall(
							"to_regtype".into_iden(),
							vec![Expr::val(name).into_simple_expr()],
						))
					};
					let first_key_is_token = SimpleExpr::FunctionCall(
						"pg_get_indexdef".into_iden(),
						vec![
							Expr::col(("pg_index", "indexrelid")).into_simple_expr(),
							Expr::val(1_i32).into_simple_expr(),
							Expr::val(true).into_simple_expr(),
						],
					)
					.eq("token");
					let unique_token_index_subquery = Query::select()
						.expr(Func::count(Expr::asterisk().into_simple_expr()))
						.from(("pg_catalog", "pg_index"))
						.inner_join(
							("pg_catalog", "pg_class"),
							Expr::col(("pg_class", "oid")).eq(Expr::col(("pg_index", "indrelid"))),
						)
						.inner_join(
							("pg_catalog", "pg_attribute"),
							Expr::col(("pg_attribute", "attrelid"))
								.eq(Expr::col(("pg_class", "oid")))
								.and(Expr::col(("pg_attribute", "attname")).eq("token")),
						)
						.inner_join(
							("pg_catalog", "pg_collation"),
							Expr::col(("pg_collation", "oid"))
								.eq(Expr::col(("pg_attribute", "attcollation"))),
						)
						.inner_join(
							("pg_catalog", "pg_opclass"),
							SimpleExpr::TextCast(Box::new(
								Expr::col(("pg_opclass", "oid")).into_simple_expr(),
							))
							.eq(SimpleExpr::TextCast(Box::new(
								Expr::col(("pg_index", "indclass")).into_simple_expr(),
							))),
						)
						.and_where(Expr::col(("pg_class", "oid")).eq(SimpleExpr::FunctionCall(
							"to_regclass".into_iden(),
							vec![Expr::val("\"auth_tokens\"").into_simple_expr()],
						)))
						.and_where(
							token_type("pg_catalog.text").or(token_type("pg_catalog.varchar")),
						)
						.and_where(
							Expr::col(("pg_attribute", "atttypmod"))
								.eq(-1_i32)
								.or(Expr::col(("pg_attribute", "atttypmod"))
									.gte(MAX_TOKEN_BYTES as i32 + VARHDRSZ)),
						)
						.and_where(Expr::col(("pg_collation", "collisdeterministic")).eq(true))
						.and_where(Expr::col(("pg_attribute", "attnotnull")).eq(true))
						.and_where(Expr::col(("pg_attribute", "attisdropped")).eq(false))
						.and_where(Expr::col(("pg_index", "indisunique")).eq(true))
						.and_where(Expr::col(("pg_index", "indimmediate")).eq(true))
						.and_where(Expr::col(("pg_index", "indisvalid")).eq(true))
						.and_where(Expr::col(("pg_index", "indisready")).eq(true))
						.and_where(Expr::col(("pg_index", "indislive")).eq(true))
						.and_where(Expr::col(("pg_index", "indpred")).is_null())
						.and_where(Expr::col(("pg_index", "indnkeyatts")).eq(1_i32))
						.and_where(Expr::col(("pg_opclass", "opcdefault")).eq(true))
						.and_where(
							SimpleExpr::TextCast(Box::new(
								Expr::col(("pg_index", "indcollation")).into_simple_expr(),
							))
							.eq(SimpleExpr::TextCast(Box::new(
								Expr::col(("pg_attribute", "attcollation")).into_simple_expr(),
							))),
						)
						.and_where(first_key_is_token.clone())
						.to_owned();
					// ON CONFLICT (token) can infer multiple indexes. A second
					// index with a different collation or opclass could otherwise
					// select a different token even alongside a valid primary key.
					// Count all potential arbiters plus any deferrable unique index.
					let candidate_index_subquery = Query::select()
						.expr(Func::count(Expr::asterisk().into_simple_expr()))
						.from(("pg_catalog", "pg_index"))
						.and_where(Expr::col(("pg_index", "indrelid")).eq(
							SimpleExpr::FunctionCall(
								"to_regclass".into_iden(),
								vec![Expr::val("\"auth_tokens\"").into_simple_expr()],
							),
						))
						.and_where(Expr::col(("pg_index", "indisunique")).eq(true))
						.and_where(
							Expr::col(("pg_index", "indimmediate"))
								.eq(false)
								.or(Expr::col(("pg_index", "indnkeyatts"))
									.eq(1_i32)
									.and(first_key_is_token)),
						)
						.to_owned();
					let invalid_count_subquery = Query::select()
						.expr(Func::count(Expr::asterisk().into_simple_expr()))
						.from("auth_tokens")
						.and_where(
							Expr::col("token")
								.is_null()
								.or(Expr::col("token").eq(""))
								.or(utf8_octet_len.gt(MAX_TOKEN_BYTES as i32)),
						)
						.to_owned();
					let invalid_key_stmt = Query::select()
						.expr(server_encoding_expr)
						.expr(Expr::subquery(unique_token_index_subquery))
						.expr(Expr::subquery(candidate_index_subquery))
						.expr(Expr::subquery(invalid_count_subquery))
						.to_owned();
					let (invalid_key_sql, invalid_key_args) =
						crate::database_query::prepare(invalid_key_stmt)
							.map_err(TokenStorageError::StorageError)?;
					let (
						server_encoding,
						unique_index_count,
						candidate_index_count,
						invalid_count,
					): (String, i64, i64, i64) = sqlx::query_as_with(&invalid_key_sql, invalid_key_args)
						.fetch_one(pool)
						.await
						.map_err(|e| TokenStorageError::StorageError(e.to_string()))?;
					if server_encoding.eq_ignore_ascii_case("SQL_ASCII") {
						return Err(TokenStorageError::StorageError(
							"PostgreSQL server_encoding SQL_ASCII does not enforce or convert UTF-8 \
							 token keys; use UTF8 or a UTF-8-convertible server encoding"
								.to_string(),
						));
					}
					if unique_index_count == 0 || candidate_index_count != unique_index_count {
						return Err(TokenStorageError::StorageError(format!(
							"existing PostgreSQL auth_tokens.token column (immediate_token_arbiters={unique_index_count}, candidate_or_deferrable_indexes={candidate_index_count}) \
							 must be NOT NULL TEXT or VARCHAR with a deterministic collation and capacity for at least {MAX_TOKEN_BYTES} characters, backed by an immediate (NOT DEFERRABLE) default-opclass non-partial single-column PRIMARY KEY or UNIQUE index, and have no incompatible token arbiters or deferrable unique indexes; \
							 migrate to `token VARCHAR(255) NOT NULL PRIMARY KEY`"
						)));
					}
					if invalid_count > 0 {
						return Err(TokenStorageError::StorageError(format!(
							"existing PostgreSQL auth_tokens table contains {invalid_count} row(s) with NULL, empty, or >{MAX_TOKEN_BYTES}-byte UTF-8 token keys; migrate or delete nonconforming legacy rows"
						)));
					}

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

					// Validate that a pre-existing `auth_tokens.token` column is
					// non-null, strictly byte-exact NO PAD (not a case-insensitive or
					// PAD-SPACE collation inherited from the database default), backed
					// by a full-length single-column PRIMARY KEY or UNIQUE index on `token`,
					// and free of any other unique indexes (such as `UNIQUE(user_id)`,
					// prefix `UNIQUE(token(16))`, or functional unique indexes) that would
					// cause MySQL's targetless `ON DUPLICATE KEY UPDATE` to overwrite a
					// different bearer-token row.
					let single_col_unique_index_subquery = Query::select()
						.column("INDEX_NAME")
						.from(("INFORMATION_SCHEMA", "STATISTICS"))
						.and_where(
							Expr::col("TABLE_SCHEMA")
								.eq(SimpleExpr::FunctionCall("DATABASE".into_iden(), vec![])),
						)
						.and_where(Expr::col("TABLE_NAME").eq("auth_tokens"))
						.and_where(Expr::col("NON_UNIQUE").eq(0_i32))
						.group_by("INDEX_NAME")
						.and_having(Func::count(Expr::asterisk().into_simple_expr()).eq(1_i32))
						.and_having(
							Func::count(SimpleExpr::Case(Box::new(
								reinhardt_query::expr::CaseStatement::new().when(
									SimpleExpr::FunctionCall(
										"LOWER".into_iden(),
										vec![SimpleExpr::TextCast(Box::new(
											Expr::col("COLUMN_NAME").into_simple_expr(),
										))],
									)
									.eq("token")
									.and(Expr::col("SUB_PART").is_null()),
									Expr::val(1_i32).into_simple_expr(),
								),
							)))
							.eq(1_i32),
						)
						.to_owned();
					let unique_index_count_subquery = Query::select()
						.expr(Func::count(Expr::asterisk().into_simple_expr()))
						.from_subquery(single_col_unique_index_subquery, "single_token_unique_idx")
						.to_owned();
					let all_unique_indexes_subquery = Query::select()
						.column("INDEX_NAME")
						.from(("INFORMATION_SCHEMA", "STATISTICS"))
						.and_where(
							Expr::col("TABLE_SCHEMA")
								.eq(SimpleExpr::FunctionCall("DATABASE".into_iden(), vec![])),
						)
						.and_where(Expr::col("TABLE_NAME").eq("auth_tokens"))
						.and_where(Expr::col("NON_UNIQUE").eq(0_i32))
						.group_by("INDEX_NAME")
						.to_owned();
					let total_unique_index_count_subquery = Query::select()
						.expr(Func::count(Expr::asterisk().into_simple_expr()))
						.from_subquery(all_unique_indexes_subquery, "all_unique_idx")
						.to_owned();
					let column_check_stmt = Query::select()
						.expr(SimpleExpr::FunctionCall(
							"LOWER".into_iden(),
							vec![SimpleExpr::TextCast(Box::new(
								Expr::col("DATA_TYPE").into_simple_expr(),
							))],
						))
						.expr(SimpleExpr::TextCast(Box::new(
							Expr::col("COLLATION_NAME").into_simple_expr(),
						)))
						.expr(SimpleExpr::FunctionCall(
							"UPPER".into_iden(),
							vec![SimpleExpr::TextCast(Box::new(
								Expr::col("IS_NULLABLE").into_simple_expr(),
							))],
						))
						.expr(Expr::subquery(unique_index_count_subquery))
						.expr(Expr::subquery(total_unique_index_count_subquery))
						.from(("INFORMATION_SCHEMA", "COLUMNS"))
						.and_where(
							Expr::col("TABLE_SCHEMA")
								.eq(SimpleExpr::FunctionCall("DATABASE".into_iden(), vec![])),
						)
						.and_where(Expr::col("TABLE_NAME").eq("auth_tokens"))
						.and_where(Expr::col("COLUMN_NAME").eq("token"))
						// VARBINARY counts bytes, VARCHAR counts characters. The
						// octet capacity of a narrow utf8mb4 column is misleading.
						.and_where(Expr::col("CHARACTER_MAXIMUM_LENGTH").gte(MAX_TOKEN_BYTES as i32))
						.to_owned();
					let (column_check_sql, column_check_args) =
						crate::database_query::prepare_mysql(column_check_stmt)
							.map_err(TokenStorageError::StorageError)?;
					let column_info: Option<(String, Option<String>, String, i64, i64)> =
						sqlx::query_as_with(&column_check_sql, column_check_args)
							.fetch_optional(pool)
							.await
							.map_err(|e| TokenStorageError::StorageError(e.to_string()))?;

					let Some((
						data_type,
						collation,
						is_nullable,
						unique_index_count,
						total_unique_index_count,
					)) = column_info
					else {
						return Err(TokenStorageError::StorageError(format!(
							"MySQL auth_tokens.token is missing or cannot hold {MAX_TOKEN_BYTES} ASCII characters; migrate to VARBINARY(255) NOT NULL PRIMARY KEY"
						)));
					};
					let is_byte_exact_no_pad = data_type == "varbinary"
						|| (data_type == "varchar"
							&& collation
								.as_deref()
								.is_some_and(|c| c.eq_ignore_ascii_case("utf8mb4_0900_bin")));
					let incompatible_unique_index_count =
						total_unique_index_count - unique_index_count;
					if is_nullable != "NO"
						|| !is_byte_exact_no_pad
						|| unique_index_count == 0
						|| incompatible_unique_index_count > 0
					{
						return Err(TokenStorageError::StorageError(format!(
							"existing MySQL auth_tokens.token column (type={data_type}, collation={}, nullable={is_nullable}, single_column_token_unique_indexes={unique_index_count}, incompatible_unique_indexes={incompatible_unique_index_count}) \
							 must be byte-exact NO PAD, NOT NULL, backed by a full-length single-column PRIMARY KEY or UNIQUE index on token, and have no secondary/prefix/expression unique indexes; migrate to VARBINARY(255) NOT NULL PRIMARY KEY",
							collation.as_deref().unwrap_or("none")
						)));
					}

					// Validate in bounded keyset-paginated batches (avoiding full-table
					// materialization) that every pre-existing MySQL token row is valid
					// UTF-8 and within 1..=255 UTF-8 bytes (rejecting malformed binary
					// bytes seeded into VARBINARY as well as empty or >255-byte keys).
					let mut after_token: Option<Vec<u8>> = None;
					loop {
						let mut batch_stmt = Query::select()
							.column("token")
							.from("auth_tokens")
							.order_by("token", Order::Asc)
							.limit(LEGACY_KEY_SCAN_BATCH_SIZE)
							.to_owned();
						if let Some(ref prev) = after_token {
							batch_stmt.and_where(Expr::col("token").gt(Expr::val(prev.clone())));
						}
						let (batch_sql, batch_args) =
							crate::database_query::prepare_mysql(batch_stmt)
								.map_err(TokenStorageError::StorageError)?;
						let batch_tokens: Vec<Vec<u8>> =
							sqlx::query_scalar_with(&batch_sql, batch_args)
								.fetch_all(pool)
								.await
								.map_err(|e| TokenStorageError::StorageError(e.to_string()))?;
						let batch_len = batch_tokens.len();
						for raw_token in &batch_tokens {
							if raw_token.is_empty()
								|| raw_token.len() > MAX_TOKEN_BYTES
								|| std::str::from_utf8(raw_token).is_err()
							{
								return Err(TokenStorageError::StorageError(format!(
									"existing MySQL auth_tokens table contains an empty, >{MAX_TOKEN_BYTES}-byte, or invalid UTF-8 token key; migrate or delete nonconforming legacy rows"
								)));
							}
						}
						if (batch_len as u64) < LEGACY_KEY_SCAN_BATCH_SIZE {
							break;
						}
						after_token = batch_tokens.into_iter().last();
					}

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

					// Validate that a pre-existing SQLite `auth_tokens.token` column
					// explicitly enforces NOT NULL, is the sole single-column PRIMARY KEY
					// backed by a byte-exact BINARY unique index (rejecting INTEGER rowid
					// aliases, composite PKs, and NOCASE/RTRIM collations), uses BINARY
					// column comparison semantics, and holds no NULL keys.
					// Vendor-operational SQLite PRAGMA inspections (#5895 item 5).
					let columns: Vec<(i64, String, String, i64, Option<String>, i64)> =
						sqlx::query_as("PRAGMA table_info('auth_tokens')")
							.fetch_all(pool)
							.await
							.map_err(|e| TokenStorageError::StorageError(e.to_string()))?;
					let pk_column_count =
						columns.iter().filter(|(_, _, _, _, _, pk)| *pk > 0).count();
					let token_col = columns.iter().find(|(_, name, _, _, _, _)| name == "token");
					let token_is_not_null_single_pk = pk_column_count == 1
						&& token_col
							.is_some_and(|(_, _, _, notnull, _, pk)| *notnull != 0 && *pk == 1);
					if !token_is_not_null_single_pk {
						return Err(TokenStorageError::StorageError(
							"existing SQLite auth_tokens.token column must be declared as the sole \
							 `VARCHAR(255) NOT NULL PRIMARY KEY`; recreate or migrate auth_tokens"
								.to_string(),
						));
					}
					// SQLite type affinity rules (§3.1): `INT` takes precedence over
					// `CHAR`/`CLOB`/`TEXT`, and `NUMERIC`/`REAL`/`BLOB`/untyped columns
					// coerce or reject decimal-looking tokens like `'01'`, `'1'`, `'1.0'`.
					// Require explicit TEXT affinity on `auth_tokens.token`.
					let token_has_text_affinity =
						token_col.is_some_and(|(_, _, col_type, _, _, _)| {
							let upper = col_type.to_ascii_uppercase();
							!upper.contains("INT")
								&& (upper.contains("CHAR")
									|| upper.contains("CLOB") || upper.contains("TEXT"))
						});
					if !token_has_text_affinity {
						return Err(TokenStorageError::StorageError(
							"existing SQLite auth_tokens.token column does not have TEXT affinity \
							 (NUMERIC/INTEGER/REAL/BLOB affinities coerce opaque tokens such as \
							 '01' vs '1'); recreate or migrate auth_tokens with \
							 `token VARCHAR(255) NOT NULL PRIMARY KEY`"
								.to_string(),
						));
					}

					let index_list: Vec<(i64, String, i64, String, i64)> =
						sqlx::query_as("PRAGMA index_list('auth_tokens')")
							.fetch_all(pool)
							.await
							.map_err(|e| TokenStorageError::StorageError(e.to_string()))?;
					let mut has_binary_token_pk_index = false;
					for (_, index_name, is_unique, origin, is_partial) in &index_list {
						let escaped_index = index_name.replace('\'', "''");
						let xinfo_sql = format!("PRAGMA index_xinfo('{escaped_index}')");
						let xinfo_rows: Vec<(i64, i64, Option<String>, i64, String, i64)> =
							sqlx::query_as(&xinfo_sql)
								.fetch_all(pool)
								.await
								.map_err(|e| TokenStorageError::StorageError(e.to_string()))?;
						let key_cols: Vec<(&str, &str)> = xinfo_rows
							.iter()
							.filter(|(_, _, _, _, _, is_key)| *is_key != 0)
							.map(|(_, _, col_name, _, coll, _)| {
								(col_name.as_deref().unwrap_or(""), coll.as_str())
							})
							.collect();
						for &(col_name, coll) in &key_cols {
							if col_name == "token" && !coll.eq_ignore_ascii_case("BINARY") {
								return Err(TokenStorageError::StorageError(format!(
									"existing SQLite auth_tokens index '{index_name}' on token uses \
									 non-byte-exact collation '{coll}'; recreate or migrate auth_tokens \
									 with BINARY collation"
								)));
							}
						}
						if origin == "pk"
							&& *is_unique != 0 && *is_partial == 0
							&& key_cols.len() == 1
							&& key_cols[0].0 == "token"
							&& key_cols[0].1.eq_ignore_ascii_case("BINARY")
						{
							has_binary_token_pk_index = true;
						}
					}
					if !has_binary_token_pk_index {
						return Err(TokenStorageError::StorageError(
							"existing SQLite auth_tokens.token primary key is missing a byte-exact \
							 BINARY unique index (e.g. INTEGER PRIMARY KEY alias or non-BINARY PK); \
							 recreate or migrate auth_tokens with `token VARCHAR(255) NOT NULL PRIMARY KEY`"
								.to_string(),
						));
					}

					// Verify effective column-level collation via a zero-row compound
					// UNION inheriting `auth_tokens.token`'s collating sequence, catching
					// definitions like `token TEXT COLLATE NOCASE, PRIMARY KEY (token COLLATE BINARY)`.
					let mut collation_union = Query::select()
						.column("token")
						.from("auth_tokens")
						.and_where(Expr::val(1_i32).eq(0_i32))
						.to_owned();
					for probe in ["Aa", "aA", "tok", "tok "] {
						collation_union.union(Query::select().expr(Expr::val(probe)).to_owned());
					}
					let collation_check_stmt = Query::select()
						.expr(Func::count(Expr::asterisk().into_simple_expr()))
						.from_subquery(collation_union, "collation_probe")
						.to_owned();
					let (collation_sql, collation_args) =
						crate::database_query::prepare_sqlite(collation_check_stmt)
							.map_err(TokenStorageError::StorageError)?;
					let distinct_probes: i64 =
						sqlx::query_scalar_with(&collation_sql, collation_args)
							.fetch_one(pool)
							.await
							.map_err(|e| TokenStorageError::StorageError(e.to_string()))?;
					if distinct_probes != 4 {
						return Err(TokenStorageError::StorageError(
							"existing SQLite auth_tokens.token column collation collapses case or \
							 trailing-space variants; recreate or migrate auth_tokens with BINARY collation"
								.to_string(),
						));
					}
					// Validate in bounded keyset-paginated batches (avoiding full-table
					// materialization) that every pre-existing SQLite token row has TEXT
					// storage class, decodes cleanly as valid UTF-8 (catching malformed
					// short/long TEXT values such as `CAST(X'80' AS TEXT)`), and measures
					// 1..=255 UTF-8 bytes independently of `PRAGMA encoding` (`UTF-8`,
					// `UTF-16le`, `UTF-16be`) or embedded NUL bytes.
					let mut after_token: Option<String> = None;
					loop {
						let definitely_invalid_storage_class = Expr::col("token")
							.is_null()
							.or(Expr::col("token").lte(""))
							.or(Expr::col("token").gte(Expr::val(Vec::<u8>::new())));
						let mut batch_stmt = Query::select()
							.expr(SimpleExpr::Case(Box::new(
								reinhardt_query::expr::CaseStatement::new()
									.when(
										definitely_invalid_storage_class,
										Expr::val(1_i32).into_simple_expr(),
									)
									.else_result(Expr::val(0_i32).into_simple_expr()),
							)))
							.column("token")
							.from("auth_tokens")
							.order_by("token", Order::Asc)
							.limit(LEGACY_KEY_SCAN_BATCH_SIZE)
							.to_owned();
						if let Some(ref prev) = after_token {
							batch_stmt.and_where(Expr::col("token").gt(prev.as_str()));
						}
						let (batch_sql, batch_args) =
							crate::database_query::prepare_sqlite(batch_stmt)
								.map_err(TokenStorageError::StorageError)?;
						let rows = sqlx::query_with(&batch_sql, batch_args)
							.fetch_all(pool)
							.await
							.map_err(|e| TokenStorageError::StorageError(e.to_string()))?;
						let batch_len = rows.len();
						for row in &rows {
							let invalid_storage_class: i32 = row
								.try_get(0)
								.map_err(|e| TokenStorageError::StorageError(e.to_string()))?;
							if invalid_storage_class != 0 {
								return Err(TokenStorageError::StorageError(
									"existing SQLite auth_tokens table contains a NULL, empty, or non-TEXT token key; migrate or delete nonconforming legacy rows"
										.to_string(),
								));
							}
							let decoded_token: &str = row.try_get(1).map_err(|e| {
								TokenStorageError::StorageError(format!(
									"existing SQLite auth_tokens table contains an invalid UTF-8 token key: {e}"
								))
							})?;
							if decoded_token.is_empty() || decoded_token.len() > MAX_TOKEN_BYTES {
								return Err(TokenStorageError::StorageError(format!(
									"existing SQLite auth_tokens table contains an empty or >{MAX_TOKEN_BYTES}-byte UTF-8 token key; migrate or delete nonconforming legacy rows"
								)));
							}
						}
						if (batch_len as u64) < LEGACY_KEY_SCAN_BATCH_SIZE {
							break;
						}
						let last_token: String = rows
							.last()
							.expect("full batch is non-empty")
							.try_get(1)
							.map_err(|e| TokenStorageError::StorageError(e.to_string()))?;
						after_token = Some(last_token);
					}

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

	/// Maximum encoded token length in bytes enforced consistently across all
	/// database backends (`VARCHAR(255)` / `VARBINARY(255)`).
	const MAX_TOKEN_BYTES: usize = 255;

	/// Bounded batch size for keyset-paginated legacy `auth_tokens.token` validation
	/// during `initialize()`, keeping peak memory $O(1)$ independent of table size.
	#[cfg(any(feature = "mysql", feature = "sqlite"))]
	const LEGACY_KEY_SCAN_BATCH_SIZE: u64 = 512;

	#[cfg(feature = "postgres")]
	fn build_create_table_sql_postgres() -> String {
		Query::create_table()
			.if_not_exists()
			.table("auth_tokens")
			.col(
				ColumnDef::new("token")
					.string_len(255)
					.not_null(true)
					.primary_key(true),
			)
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
		let stmt = Query::create_table()
			.if_not_exists()
			.table("auth_tokens")
			// VARBINARY(255) NOT NULL PRIMARY KEY guarantees byte-exact NO PAD
			// token identity regardless of the database/table default collation
			// (e.g. utf8mb4_0900_ai_ci) and distinguishes trailing spaces and
			// case variants across MySQL 5.7/8.x and MariaDB.
			.col(
				ColumnDef::new("token")
					.var_binary(255)
					.not_null(true)
					.primary_key(true),
			)
			.col(ColumnDef::new("user_id").big_integer().not_null(true))
			.col(ColumnDef::new("expires_at").big_integer())
			.col(
				ColumnDef::new("metadata")
					.json()
					.not_null(true)
					.default(Func::empty_json_object()),
			)
			.col(
				ColumnDef::new("created_at")
					.big_integer()
					.not_null(true)
					.default(Func::current_unix_timestamp()),
			)
			.to_owned();
		MySqlQueryBuilder
			.build_create_table_checked(&stmt)
			.expect("MySQL auth_tokens table DDL must pass checked validation")
			.0
	}

	#[cfg(feature = "sqlite")]
	fn build_create_table_sql_sqlite() -> String {
		let stmt = Query::create_table()
			.if_not_exists()
			.table("auth_tokens")
			// Explicit NOT NULL is required in SQLite because non-INTEGER
			// PRIMARY KEY columns otherwise permit NULL values.
			.col(
				ColumnDef::new("token")
					.string_len(255)
					.not_null(true)
					.primary_key(true),
			)
			.col(ColumnDef::new("user_id").big_integer().not_null(true))
			.col(ColumnDef::new("expires_at").big_integer())
			.col(
				ColumnDef::new("metadata")
					.text()
					.not_null(true)
					.default(Func::empty_json_object()),
			)
			.col(
				ColumnDef::new("created_at")
					.big_integer()
					.not_null(true)
					.default(Func::current_unix_timestamp()),
			)
			.to_owned();
		SqliteQueryBuilder
			.build_create_table_checked(&stmt)
			.expect("SQLite auth_tokens table DDL must pass checked validation")
			.0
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
		token_value: reinhardt_query::Value,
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
				token_value,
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

	fn build_select_by_token_statement(token_value: reinhardt_query::Value) -> SelectStatement {
		Query::select()
			.columns([
				AuthTokens::Token.into_iden(),
				AuthTokens::UserId.into_iden(),
				AuthTokens::ExpiresAt.into_iden(),
				AuthTokens::Metadata.into_iden(),
			])
			.from(AuthTokens::Table.into_iden())
			.and_where(Expr::col(AuthTokens::Token.into_iden()).eq(token_value))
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

	fn build_delete_by_token_statement(token_value: reinhardt_query::Value) -> DeleteStatement {
		Query::delete()
			.from_table(AuthTokens::Table.into_iden())
			.and_where(Expr::col(AuthTokens::Token.into_iden()).eq(token_value))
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
			if token.token.is_empty() || token.token.len() > MAX_TOKEN_BYTES {
				return Err(TokenStorageError::InvalidFormat);
			}
			match &self.backend {
				#[cfg(feature = "postgres")]
				TokenStorageBackend::Postgres(pool) => {
					let metadata_json = serde_json::to_value(&token.metadata)
						.map_err(|e| TokenStorageError::StorageError(e.to_string()))?;
					let (sql, arguments) = prepare(build_upsert_statement(
						token.token.clone().into_value(),
						&token,
						metadata_json.into_value(),
					))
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
					let (sql, arguments) = prepare_mysql(build_upsert_statement(
						token.token.as_bytes().to_vec().into_value(),
						&token,
						metadata_json.into_value(),
					))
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
					let (sql, arguments) = prepare_sqlite(build_upsert_statement(
						token.token.clone().into_value(),
						&token,
						metadata_str.into_value(),
					))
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
			match &self.backend {
				#[cfg(feature = "postgres")]
				TokenStorageBackend::Postgres(pool) => {
					let stmt = build_select_by_token_statement(token.to_owned().into_value());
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
					let stmt =
						build_select_by_token_statement(token.as_bytes().to_vec().into_value());
					let (sql, arguments) =
						prepare_mysql(stmt).map_err(TokenStorageError::StorageError)?;
					let row: Option<(Vec<u8>, i64, Option<i64>, serde_json::Value)> =
						sqlx::query_as_with(&sql, arguments)
							.fetch_optional(pool)
							.await
							.map_err(|e| TokenStorageError::StorageError(e.to_string()))?;
					match row {
						Some((token_bytes, user_id, expires_at, metadata_json)) => {
							let token_val = String::from_utf8(token_bytes).map_err(|e| {
								TokenStorageError::StorageError(format!(
									"Invalid UTF-8 in stored token: {e}"
								))
							})?;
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
					let stmt = build_select_by_token_statement(token.to_owned().into_value());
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
					let rows: Vec<(Vec<u8>, i64, Option<i64>, serde_json::Value)> =
						sqlx::query_as_with(&sql, arguments)
							.fetch_all(pool)
							.await
							.map_err(|e| TokenStorageError::StorageError(e.to_string()))?;
					rows.into_iter()
						.map(|(token_bytes, uid, expires_at, metadata_json)| {
							let token_val = String::from_utf8(token_bytes).map_err(|e| {
								TokenStorageError::StorageError(format!(
									"Invalid UTF-8 in stored token: {e}"
								))
							})?;
							Ok(StoredToken {
								token: token_val,
								user_id: uid,
								expires_at,
								metadata: serde_json::from_value(metadata_json).unwrap_or_default(),
							})
						})
						.collect()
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
			let rows_affected = match &self.backend {
				#[cfg(feature = "postgres")]
				TokenStorageBackend::Postgres(pool) => {
					let stmt = build_delete_by_token_statement(token.to_owned().into_value());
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
					let stmt =
						build_delete_by_token_statement(token.as_bytes().to_vec().into_value());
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
					let stmt = build_delete_by_token_statement(token.to_owned().into_value());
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
			assert!(ddl.contains("NOT NULL PRIMARY KEY"), "{ddl}");
			assert!(ddl.contains("JSONB"), "{ddl}");
			assert!(
				ddl.contains("EXTRACT(EPOCH FROM CURRENT_TIMESTAMP)"),
				"{ddl}"
			);
			let token = StoredToken::new("tok", 7);
			let upsert_sql = build_upsert_statement(
				token.token.clone().into_value(),
				&token,
				serde_json::json!({}).into_value(),
			)
			.to_string(PostgresQueryBuilder);
			assert!(upsert_sql.contains("ON CONFLICT"), "{upsert_sql}");
			assert!(upsert_sql.contains("DO UPDATE SET"), "{upsert_sql}");
		}

		#[cfg(feature = "mysql")]
		#[rstest]
		fn mysql_ddl_and_upsert_use_mysql_dialect() {
			let ddl = build_create_table_sql_mysql();
			assert!(
				ddl.to_ascii_uppercase()
					.contains("VARBINARY(255) NOT NULL PRIMARY KEY"),
				"MySQL token column must be byte-exact NO PAD VARBINARY(255) NOT NULL PRIMARY KEY: {ddl}"
			);
			assert!(ddl.contains("JSON"), "{ddl}");
			assert!(ddl.contains("(JSON_OBJECT())"), "{ddl}");
			assert!(ddl.contains("(UNIX_TIMESTAMP())"), "{ddl}");
			let token = StoredToken::new("tok", 7);
			let upsert_sql = build_upsert_statement(
				token.token.as_bytes().to_vec().into_value(),
				&token,
				serde_json::json!({}).into_value(),
			)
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
			assert!(
				ddl.contains(r#""token" VARCHAR(255) PRIMARY KEY NOT NULL"#),
				"SQLite token column must explicitly declare PRIMARY KEY NOT NULL: {ddl}"
			);
			assert!(ddl.contains("TEXT"), "{ddl}");
			assert!(ddl.contains("strftime('%s', 'now')"), "{ddl}");
			let token = StoredToken::new("tok", 7);
			let upsert_sql = build_upsert_statement(
				token.token.clone().into_value(),
				&token,
				"{}".to_string().into_value(),
			)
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

			// Act — insert omitting both `metadata` and `created_at` to exercise DDL defaults.
			sqlx::query(
				"INSERT INTO auth_tokens (token, user_id) VALUES ('schema-default-probe', 77)",
			)
			.execute(pool)
			.await
			.unwrap();
			let (created_at, expected, raw_metadata): (i64, i64, String) = sqlx::query_as(
				"SELECT created_at, CAST(strftime('%s', 'now') AS INTEGER), metadata \
				 FROM auth_tokens WHERE token = 'schema-default-probe'",
			)
			.fetch_one(pool)
			.await
			.unwrap();
			let fetched = storage.get("schema-default-probe").await.unwrap();

			// Assert
			assert_eq!(raw_metadata, "{}");
			assert!(
				(expected - created_at).abs() <= 2,
				"expected epoch ~{expected}, got {created_at}"
			);
			assert!(fetched.metadata.is_empty());
			assert_eq!(fetched.user_id(), 77);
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

		#[rstest]
		#[tokio::test]
		async fn sqlite_rejects_null_token_insert_oversized_token_and_legacy_nullable_schema() {
			// Arrange: initialized storage enforces NOT NULL and 255-byte max length
			let storage = sqlite_storage().await;
			let pool = storage
				.sqlite_pool()
				.expect("SQLite storage must expose sqlite_pool");

			// Act & Assert 1: raw NULL token INSERT is refused by NOT NULL constraint
			let null_insert =
				sqlx::query("INSERT INTO auth_tokens (token, user_id) VALUES (NULL, 1)")
					.execute(pool)
					.await;
			assert!(
				null_insert.is_err(),
				"SQLite auth_tokens.token must reject NULL inserts"
			);

			// Act & Assert 2: oversized (> 255-byte) token is rejected consistently
			let too_long = StoredToken::new("x".repeat(256), 1);
			assert_eq!(
				storage.store(too_long).await,
				Err(TokenStorageError::InvalidFormat)
			);

			// Act & Assert 3: pre-existing legacy table without NOT NULL is rejected by initialize()
			let legacy_pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
			sqlx::query(
				"CREATE TABLE auth_tokens (
					token VARCHAR(255) PRIMARY KEY,
					user_id BIGINT NOT NULL,
					expires_at BIGINT,
					metadata TEXT NOT NULL DEFAULT '{}',
					created_at BIGINT NOT NULL DEFAULT 0
				)",
			)
			.execute(&legacy_pool)
			.await
			.unwrap();
			let legacy_storage = DatabaseTokenStorage::from_sqlite_pool(legacy_pool);
			let err = legacy_storage
				.initialize()
				.await
				.expect_err("initialize() must reject pre-existing SQLite table missing NOT NULL");
			assert!(
				err.to_string().contains("NOT NULL"),
				"expected NOT NULL migration error, got: {err}"
			);

			// Act & Assert 4: pre-existing NOCASE, RTRIM, column-NOCASE+PK-BINARY, and INTEGER PK
			// schemas must all be rejected by initialize() before any token operation.
			for (label, bad_ddl) in [
				(
					"NOCASE PK",
					"CREATE TABLE auth_tokens (
						token VARCHAR(255) COLLATE NOCASE NOT NULL PRIMARY KEY,
						user_id BIGINT NOT NULL,
						expires_at BIGINT,
						metadata TEXT NOT NULL DEFAULT '{}',
						created_at BIGINT NOT NULL DEFAULT 0
					)",
				),
				(
					"RTRIM PK",
					"CREATE TABLE auth_tokens (
						token VARCHAR(255) COLLATE RTRIM NOT NULL PRIMARY KEY,
						user_id BIGINT NOT NULL,
						expires_at BIGINT,
						metadata TEXT NOT NULL DEFAULT '{}',
						created_at BIGINT NOT NULL DEFAULT 0
					)",
				),
				(
					"NOCASE column with BINARY PK",
					"CREATE TABLE auth_tokens (
						token VARCHAR(255) COLLATE NOCASE NOT NULL,
						user_id BIGINT NOT NULL,
						expires_at BIGINT,
						metadata TEXT NOT NULL DEFAULT '{}',
						created_at BIGINT NOT NULL DEFAULT 0,
						PRIMARY KEY (token COLLATE BINARY)
					)",
				),
				(
					"INTEGER rowid PK",
					"CREATE TABLE auth_tokens (
						token INTEGER NOT NULL PRIMARY KEY,
						user_id BIGINT NOT NULL,
						expires_at BIGINT,
						metadata TEXT NOT NULL DEFAULT '{}',
						created_at BIGINT NOT NULL DEFAULT 0
					)",
				),
				(
					"NUMERIC affinity PK",
					"CREATE TABLE auth_tokens (
						token NUMERIC NOT NULL PRIMARY KEY,
						user_id BIGINT NOT NULL,
						expires_at BIGINT,
						metadata TEXT NOT NULL DEFAULT '{}',
						created_at BIGINT NOT NULL DEFAULT 0
					)",
				),
				(
					"REAL affinity PK",
					"CREATE TABLE auth_tokens (
						token REAL NOT NULL PRIMARY KEY,
						user_id BIGINT NOT NULL,
						expires_at BIGINT,
						metadata TEXT NOT NULL DEFAULT '{}',
						created_at BIGINT NOT NULL DEFAULT 0
					)",
				),
				(
					"non-rowid INT affinity PK",
					"CREATE TABLE auth_tokens (
						token INT NOT NULL PRIMARY KEY,
						user_id BIGINT NOT NULL,
						expires_at BIGINT,
						metadata TEXT NOT NULL DEFAULT '{}',
						created_at BIGINT NOT NULL DEFAULT 0
					)",
				),
				(
					"BLOB affinity PK",
					"CREATE TABLE auth_tokens (
						token BLOB NOT NULL PRIMARY KEY,
						user_id BIGINT NOT NULL,
						expires_at BIGINT,
						metadata TEXT NOT NULL DEFAULT '{}',
						created_at BIGINT NOT NULL DEFAULT 0
					)",
				),
			] {
				let bad_pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
				sqlx::query(bad_ddl).execute(&bad_pool).await.unwrap();
				let bad_storage = DatabaseTokenStorage::from_sqlite_pool(bad_pool);
				let bad_err = bad_storage.initialize().await.expect_err(&format!(
					"initialize() must reject unsafe pre-existing SQLite schema: {label}"
				));
				assert!(
					bad_err.to_string().contains("BINARY")
						|| bad_err.to_string().contains("PRIMARY KEY")
						|| bad_err.to_string().contains("TEXT affinity"),
					"unexpected error for {label}: {bad_err}"
				);
			}

			// Also reject an existing TEXT-affinity table holding a non-TEXT (BLOB), empty,
			// 256-byte ASCII, or 258-byte multibyte UTF-8 (86 Japanese scalars <= 255 chars) row.
			let oversized_ascii_256 = "a".repeat(MAX_TOKEN_BYTES + 1);
			let oversized_utf8_258 = "あ".repeat(86);
			assert_eq!(oversized_utf8_258.chars().count(), 86);
			assert_eq!(oversized_utf8_258.len(), 258);
			for bad_seed in [
				None,
				Some(""),
				Some(oversized_ascii_256.as_str()),
				Some(oversized_utf8_258.as_str()),
			] {
				let bad_row_pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
				sqlx::query(
					"CREATE TABLE auth_tokens (
						token VARCHAR(255) NOT NULL PRIMARY KEY,
						user_id BIGINT NOT NULL,
						expires_at BIGINT,
						metadata TEXT NOT NULL DEFAULT '{}',
						created_at BIGINT NOT NULL DEFAULT 0
					)",
				)
				.execute(&bad_row_pool)
				.await
				.unwrap();
				if let Some(str_key) = bad_seed {
					sqlx::query("INSERT INTO auth_tokens (token, user_id) VALUES (?, 1)")
						.bind(str_key)
						.execute(&bad_row_pool)
						.await
						.unwrap();
				} else {
					sqlx::query("INSERT INTO auth_tokens (token, user_id) VALUES (X'3031', 1)")
						.execute(&bad_row_pool)
						.await
						.unwrap();
				}
				let bad_row_storage = DatabaseTokenStorage::from_sqlite_pool(bad_row_pool);
				assert!(
					bad_row_storage.initialize().await.is_err(),
					"initialize() must reject pre-existing nonconforming SQLite row: {bad_seed:?}"
				);
			}

			// Reject pre-existing SQLite TEXT-affinity rows containing malformed UTF-8
			// bytes (`CAST(X'80' AS TEXT)` 1-byte short invalid UTF-8 and 301-byte long
			// invalid UTF-8), including past the first 512-row keyset batch boundary.
			for invalid_text_insert in [
				"INSERT INTO auth_tokens (token, user_id) VALUES (CAST(X'80' AS TEXT), 1)",
				"INSERT INTO auth_tokens (token, user_id) VALUES (CAST(X'FF' || zeroblob(300) AS TEXT), 1)",
			] {
				let invalid_utf8_pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
				sqlx::query(
					"CREATE TABLE auth_tokens (
						token VARCHAR(255) NOT NULL PRIMARY KEY,
						user_id BIGINT NOT NULL,
						expires_at BIGINT,
						metadata TEXT NOT NULL DEFAULT '{}',
						created_at BIGINT NOT NULL DEFAULT 0
					)",
				)
				.execute(&invalid_utf8_pool)
				.await
				.unwrap();
				sqlx::query(invalid_text_insert)
					.execute(&invalid_utf8_pool)
					.await
					.unwrap();
				let invalid_utf8_storage =
					DatabaseTokenStorage::from_sqlite_pool(invalid_utf8_pool);
				let err = invalid_utf8_storage
					.initialize()
					.await
					.expect_err("SQLite initialize() must reject malformed UTF-8 TEXT token rows");
				assert!(
					err.to_string().contains("UTF-8"),
					"expected UTF-8 validation error, got: {err}"
				);
			}

			let paged_pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
			sqlx::query(
				"CREATE TABLE auth_tokens (
					token VARCHAR(255) NOT NULL PRIMARY KEY,
					user_id BIGINT NOT NULL,
					expires_at BIGINT,
					metadata TEXT NOT NULL DEFAULT '{}',
					created_at BIGINT NOT NULL DEFAULT 0
				)",
			)
			.execute(&paged_pool)
			.await
			.unwrap();
			for idx in 0..550_u32 {
				sqlx::query("INSERT INTO auth_tokens (token, user_id) VALUES (?, 1)")
					.bind(format!("batch-key-{idx:04}"))
					.execute(&paged_pool)
					.await
					.unwrap();
			}
			let paged_storage = DatabaseTokenStorage::from_sqlite_pool(paged_pool.clone());
			paged_storage.initialize().await.unwrap();
			// Append a short invalid-UTF-8 TEXT key (`0xFE` > `'b'`) landing in batch 2 (>512).
			sqlx::query("INSERT INTO auth_tokens (token, user_id) VALUES (CAST(X'FE' AS TEXT), 1)")
				.execute(&paged_pool)
				.await
				.unwrap();
			assert!(
				paged_storage.initialize().await.is_err(),
				"keyset-batched SQLite scan must reject invalid UTF-8 row in second batch"
			);

			// Valid Unicode + embedded NUL byte controls on SQLite:
			// `"tok\0ok"`, `"認証-\0-🔑"`, and exact 255-byte `"a\0" + "x"*253` survive
			// reopen (`initialize()`), `get()`, and `get_user_tokens()`, whereas 256-byte
			// `"a\0" + "x"*254` (which SQLite SQL `LENGTH(token)` would truncate to 1!)
			// is rejected by `initialize()`.
			let nul_short = "tok\0ok".to_string();
			let nul_unicode = "認証-\0-🔑".to_string();
			let nul_exact_255 = format!("a\0{}", "x".repeat(MAX_TOKEN_BYTES - 2));
			let nul_oversized_256 = format!("a\0{}", "x".repeat(MAX_TOKEN_BYTES - 1));
			assert_eq!(nul_exact_255.len(), MAX_TOKEN_BYTES);
			assert_eq!(nul_oversized_256.len(), MAX_TOKEN_BYTES + 1);
			let nul_pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
			let nul_storage = DatabaseTokenStorage::from_sqlite_pool(nul_pool.clone());
			nul_storage.initialize().await.unwrap();
			for (k, uid) in [
				(&nul_short, 710_i64),
				(&nul_unicode, 710_i64),
				(&nul_exact_255, 711_i64),
			] {
				sqlx::query("INSERT INTO auth_tokens (token, user_id) VALUES (?, ?)")
					.bind(k)
					.bind(uid)
					.execute(&nul_pool)
					.await
					.unwrap();
			}
			nul_storage.initialize().await.unwrap();
			assert_eq!(nul_storage.get(&nul_short).await.unwrap().user_id(), 710);
			assert_eq!(nul_storage.get(&nul_unicode).await.unwrap().user_id(), 710);
			assert_eq!(
				nul_storage.get(&nul_exact_255).await.unwrap().user_id(),
				711
			);
			assert_eq!(nul_storage.get_user_tokens(710).await.unwrap().len(), 2);
			sqlx::query("INSERT INTO auth_tokens (token, user_id) VALUES (?, 712)")
				.bind(&nul_oversized_256)
				.execute(&nul_pool)
				.await
				.unwrap();
			assert!(
				nul_storage.initialize().await.is_err(),
				"SQLite initialize() must reject 256-byte token containing embedded NUL"
			);

			// Exact 255-byte boundary controls (both 255-byte ASCII and 255-byte multibyte
			// UTF-8 = 85 Japanese chars) survive pre-existing DB reopen (`initialize()`),
			// `get()`, and `store()` upsert updates, while 256-byte ASCII and 258-byte UTF-8
			// are rejected on `store()` with `InvalidFormat`.
			let exact_ascii_255 = "b".repeat(MAX_TOKEN_BYTES);
			let exact_utf8_255 = "あ".repeat(85);
			assert_eq!(exact_utf8_255.len(), MAX_TOKEN_BYTES);
			let reopen_pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
			sqlx::query(
				"CREATE TABLE auth_tokens (
					token VARCHAR(255) NOT NULL PRIMARY KEY,
					user_id BIGINT NOT NULL,
					expires_at BIGINT,
					metadata TEXT NOT NULL DEFAULT '{}',
					created_at BIGINT NOT NULL DEFAULT 0
				)",
			)
			.execute(&reopen_pool)
			.await
			.unwrap();
			for (seed_key, uid) in [(&exact_ascii_255, 701_i64), (&exact_utf8_255, 702_i64)] {
				sqlx::query("INSERT INTO auth_tokens (token, user_id) VALUES (?, ?)")
					.bind(seed_key)
					.bind(uid)
					.execute(&reopen_pool)
					.await
					.unwrap();
			}
			let reopen_storage = DatabaseTokenStorage::from_sqlite_pool(reopen_pool);
			reopen_storage.initialize().await.unwrap();
			assert_eq!(
				reopen_storage
					.get(&exact_ascii_255)
					.await
					.unwrap()
					.user_id(),
				701
			);
			assert_eq!(
				reopen_storage.get(&exact_utf8_255).await.unwrap().user_id(),
				702
			);
			let updated_utf8_255 =
				StoredToken::new(&exact_utf8_255, 702).with_metadata("reopen", "updated");
			reopen_storage
				.store(updated_utf8_255.clone())
				.await
				.unwrap();
			assert_eq!(
				reopen_storage.get(&exact_utf8_255).await.unwrap(),
				updated_utf8_255
			);

			// Real UTF-16LE and UTF-16BE SQLite database encoding controls:
			// 128-byte ASCII (256 UTF-16 bytes), 255-byte ASCII (510 UTF-16 bytes),
			// and 255-byte Japanese (85 chars = 170 UTF-16 bytes) all pass reopen
			// (`initialize()`) and `store()` upsert updates, whereas pre-seeded
			// 256-byte ASCII and 258-byte Japanese (86 chars = 172 UTF-16 bytes <= 255!)
			// are rejected by `initialize()`.
			let ascii_128 = "c".repeat(128);
			for pragma_enc in ["UTF-16le", "UTF-16be"] {
				let utf16_pool = sqlx::sqlite::SqlitePoolOptions::new()
					.max_connections(1)
					.connect("sqlite::memory:")
					.await
					.unwrap();
				sqlx::query(&format!("PRAGMA encoding = '{pragma_enc}'"))
					.execute(&utf16_pool)
					.await
					.unwrap();
				let utf16_storage = DatabaseTokenStorage::from_sqlite_pool(utf16_pool.clone());
				utf16_storage.initialize().await.unwrap();
				let active_enc: String = sqlx::query_scalar("PRAGMA encoding")
					.fetch_one(&utf16_pool)
					.await
					.unwrap();
				assert!(
					active_enc.eq_ignore_ascii_case(pragma_enc),
					"expected active SQLite encoding {pragma_enc}, got {active_enc}"
				);

				for (tok_str, uid) in [
					(ascii_128.as_str(), 901_i64),
					(exact_ascii_255.as_str(), 902_i64),
					(exact_utf8_255.as_str(), 903_i64),
				] {
					utf16_storage
						.store(StoredToken::new(tok_str, uid))
						.await
						.unwrap();
				}
				// Reopen (`initialize()`) on populated UTF-16LE/BE database succeeds!
				utf16_storage.initialize().await.unwrap();
				let updated_utf16_255 =
					StoredToken::new(&exact_ascii_255, 902).with_metadata("enc", pragma_enc);
				utf16_storage
					.store(updated_utf16_255.clone())
					.await
					.unwrap();
				assert_eq!(
					utf16_storage.get(&exact_ascii_255).await.unwrap(),
					updated_utf16_255
				);

				for bad_utf16_key in [oversized_ascii_256.as_str(), oversized_utf8_258.as_str()] {
					sqlx::query("INSERT INTO auth_tokens (token, user_id) VALUES (?, 999)")
						.bind(bad_utf16_key)
						.execute(&utf16_pool)
						.await
						.unwrap();
					assert!(
						utf16_storage.initialize().await.is_err(),
						"SQLite {pragma_enc} initialize() must reject >255-UTF-8-byte key (utf8_len={})",
						bad_utf16_key.len()
					);
					sqlx::query("DELETE FROM auth_tokens WHERE user_id = 999")
						.execute(&utf16_pool)
						.await
						.unwrap();
				}
				utf16_storage.initialize().await.unwrap();
			}

			// Reject empty, 256-byte ASCII, and 258-byte UTF-8 token keys on store()
			// with InvalidFormat before writing so subsequent initialize() restarts stay valid.
			assert_eq!(
				storage.store(StoredToken::new("", 1)).await,
				Err(TokenStorageError::InvalidFormat)
			);
			assert_eq!(
				storage
					.store(StoredToken::new(&oversized_ascii_256, 1))
					.await,
				Err(TokenStorageError::InvalidFormat)
			);
			assert_eq!(
				storage
					.store(StoredToken::new(&oversized_utf8_258, 1))
					.await,
				Err(TokenStorageError::InvalidFormat)
			);
			storage.initialize().await.unwrap();

			// Act & Assert 5: fresh BINARY TEXT PK positive controls across case variants,
			// trailing spaces, decimal-looking tokens (`01`, `1`, `1.0`, `1e0`),
			// get/delete/upsert, and reopen/restart (`initialize()` on populated DB).
			let tok_aa_upper = StoredToken::new("Aa", 101).with_metadata("v", "1");
			let tok_aa_lower = StoredToken::new("aA", 202).with_metadata("v", "2");
			let tok_plain = StoredToken::new("tok", 303);
			let tok_space = StoredToken::new("tok ", 404);
			let tok_dec_01 = StoredToken::new("01", 501).with_metadata("d", "01");
			let tok_dec_1 = StoredToken::new("1", 502).with_metadata("d", "1");
			let tok_dec_1_0 = StoredToken::new("1.0", 503).with_metadata("d", "1.0");
			let tok_dec_1e0 = StoredToken::new("1e0", 504).with_metadata("d", "1e0");
			for tok in [
				&tok_aa_upper,
				&tok_aa_lower,
				&tok_plain,
				&tok_space,
				&tok_dec_01,
				&tok_dec_1,
				&tok_dec_1_0,
				&tok_dec_1e0,
			] {
				storage.store(tok.clone()).await.unwrap();
			}
			// Re-run initialize() simulating service restart on populated BINARY TEXT schema.
			storage.initialize().await.unwrap();
			assert_eq!(storage.get("Aa").await.unwrap(), tok_aa_upper);
			assert_eq!(storage.get("aA").await.unwrap(), tok_aa_lower);
			assert_eq!(storage.get("AA").await, Err(TokenStorageError::NotFound));
			assert_eq!(storage.get("tok").await.unwrap(), tok_plain);
			assert_eq!(storage.get("tok ").await.unwrap(), tok_space);
			assert_eq!(storage.get("01").await.unwrap(), tok_dec_01);
			assert_eq!(storage.get("1").await.unwrap(), tok_dec_1);
			assert_eq!(storage.get("1.0").await.unwrap(), tok_dec_1_0);
			assert_eq!(storage.get("1e0").await.unwrap(), tok_dec_1e0);

			let tok_dec_01_updated = StoredToken::new("01", 501).with_metadata("d", "01-updated");
			storage.store(tok_dec_01_updated.clone()).await.unwrap();
			assert_eq!(storage.get("01").await.unwrap(), tok_dec_01_updated);
			assert_eq!(storage.get("1").await.unwrap(), tok_dec_1);
			assert_eq!(storage.get("1.0").await.unwrap(), tok_dec_1_0);
			assert_eq!(storage.get("1e0").await.unwrap(), tok_dec_1e0);

			storage.delete("01").await.unwrap();
			assert_eq!(storage.get("01").await, Err(TokenStorageError::NotFound));
			assert_eq!(storage.get("1").await.unwrap(), tok_dec_1);

			let tok_aa_updated = StoredToken::new("Aa", 101).with_metadata("v", "updated");
			storage.store(tok_aa_updated.clone()).await.unwrap();
			assert_eq!(storage.get("Aa").await.unwrap(), tok_aa_updated);
			assert_eq!(storage.get("aA").await.unwrap(), tok_aa_lower);

			storage.delete("Aa").await.unwrap();
			assert_eq!(storage.get("Aa").await, Err(TokenStorageError::NotFound));
			assert_eq!(storage.get("aA").await.unwrap(), tok_aa_lower);
			storage.delete("tok").await.unwrap();
			assert_eq!(storage.get("tok").await, Err(TokenStorageError::NotFound));
			assert_eq!(storage.get("tok ").await.unwrap(), tok_space);
		}
	}

	#[cfg(all(test, feature = "mysql"))]
	mod mysql_tests {
		use super::*;
		use rstest::*;
		use testcontainers::core::{IntoContainerPort, WaitFor};
		use testcontainers::runners::AsyncRunner;
		use testcontainers::{ContainerAsync, GenericImage, ImageExt};

		async fn start_mysql_container() -> (ContainerAsync<GenericImage>, MySqlPool) {
			let container = GenericImage::new("mysql", "8.1")
				.with_exposed_port(3306.tcp())
				.with_wait_for(WaitFor::message_on_stderr(
					"port: 3306  MySQL Community Server",
				))
				.with_startup_timeout(std::time::Duration::from_secs(120))
				.with_env_var("MYSQL_ROOT_PASSWORD", "test")
				.with_env_var("MYSQL_DATABASE", "test_db")
				.start()
				.await
				.expect("MySQL 8.1 container must start");

			tokio::time::sleep(std::time::Duration::from_millis(500)).await;
			let port = container
				.get_host_port_ipv4(3306)
				.await
				.expect("MySQL host port must be mapped");
			let url = format!("mysql://root:test@127.0.0.1:{port}/test_db");

			let mut attempt = 0;
			let pool = loop {
				match sqlx::mysql::MySqlPoolOptions::new()
					.max_connections(4)
					.connect(&url)
					.await
				{
					Ok(pool) => break pool,
					Err(e) if attempt < 15 => {
						attempt += 1;
						tokio::time::sleep(std::time::Duration::from_millis(500)).await;
						let _ = e;
					}
					Err(e) => panic!("failed to connect to MySQL container after retries: {e}"),
				}
			};
			(container, pool)
		}

		#[rstest]
		#[tokio::test]
		async fn mysql_byte_exact_token_identity_under_case_insensitive_collation_and_legacy_rejection()
		 {
			// Arrange: connect to a real MySQL 8.1 container and explicitly ensure
			// the database default collation is case-insensitive (`utf8mb4_0900_ai_ci`).
			let (_container, pool) = start_mysql_container().await;
			let pool = Arc::new(pool);
			sqlx::raw_sql(
				"ALTER DATABASE test_db CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci",
			)
			.execute(pool.as_ref())
			.await
			.unwrap();
			sqlx::query("DROP TABLE IF EXISTS auth_tokens")
				.execute(pool.as_ref())
				.await
				.unwrap();

			// Act & Assert 1: pre-existing case-insensitive VARCHAR table is rejected by initialize()
			sqlx::query(
				"CREATE TABLE auth_tokens (
					token VARCHAR(255) CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci NOT NULL PRIMARY KEY,
					user_id BIGINT NOT NULL,
					expires_at BIGINT,
					metadata JSON NOT NULL DEFAULT (JSON_OBJECT()),
					created_at BIGINT NOT NULL DEFAULT (UNIX_TIMESTAMP())
				)",
			)
			.execute(pool.as_ref())
			.await
			.unwrap();

			let storage = DatabaseTokenStorage::from_mysql_pool(pool.as_ref().clone());
			let legacy_err = storage.initialize().await.expect_err(
				"initialize() must reject legacy case-insensitive MySQL auth_tokens table",
			);
			assert!(
				legacy_err.to_string().contains("VARBINARY(255)"),
				"expected VARBINARY migration guidance, got: {legacy_err}"
			);

			for column in [
				"VARBINARY(8)",
				"VARCHAR(254) CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_bin",
				"CHAR(255) CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_bin",
			] {
				sqlx::query(&format!(
					"ALTER TABLE auth_tokens MODIFY token {column} NOT NULL"
				))
				.execute(pool.as_ref())
				.await
				.unwrap();
				let err = storage
					.initialize()
					.await
					.expect_err("incompatible token column");
				assert!(
					err.to_string().contains("VARBINARY(255)"),
					"{column}: {err}"
				);
			}

			sqlx::query(
				"ALTER TABLE auth_tokens MODIFY token VARCHAR(255) CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_bin NOT NULL",
			)
			.execute(pool.as_ref())
			.await
			.unwrap();
			storage.initialize().await.unwrap();
			let full_width = StoredToken::new("a".repeat(255), 989);
			storage.store(full_width.clone()).await.unwrap();
			storage.initialize().await.unwrap();
			assert_eq!(storage.get(&full_width.token).await.unwrap(), full_width);

			// Also reject pre-existing MySQL `VARBINARY(255) NOT NULL` schemas that lack
			// a full-length single-column PRIMARY KEY or UNIQUE index on `token`
			// (no unique index, composite PK `(token, user_id)`, or prefix unique index `token(16)`).
			for (bad_mysql_label, bad_mysql_ddl) in [
				(
					"no unique constraint on token",
					"CREATE TABLE auth_tokens (
						token VARBINARY(255) NOT NULL,
						user_id BIGINT NOT NULL,
						expires_at BIGINT,
						metadata JSON NOT NULL DEFAULT (JSON_OBJECT()),
						created_at BIGINT NOT NULL DEFAULT (UNIX_TIMESTAMP())
					)",
				),
				(
					"composite PRIMARY KEY (token, user_id)",
					"CREATE TABLE auth_tokens (
						token VARBINARY(255) NOT NULL,
						user_id BIGINT NOT NULL,
						expires_at BIGINT,
						metadata JSON NOT NULL DEFAULT (JSON_OBJECT()),
						created_at BIGINT NOT NULL DEFAULT (UNIX_TIMESTAMP()),
						PRIMARY KEY (token, user_id)
					)",
				),
				(
					"prefix UNIQUE KEY (token(16))",
					"CREATE TABLE auth_tokens (
						token VARBINARY(255) NOT NULL,
						user_id BIGINT NOT NULL,
						expires_at BIGINT,
						metadata JSON NOT NULL DEFAULT (JSON_OBJECT()),
						created_at BIGINT NOT NULL DEFAULT (UNIX_TIMESTAMP()),
						UNIQUE KEY uq_token_prefix (token(16))
					)",
				),
				(
					"full token PK plus secondary UNIQUE(user_id)",
					"CREATE TABLE auth_tokens (
						token VARBINARY(255) NOT NULL PRIMARY KEY,
						user_id BIGINT NOT NULL UNIQUE,
						expires_at BIGINT,
						metadata JSON NOT NULL DEFAULT (JSON_OBJECT()),
						created_at BIGINT NOT NULL DEFAULT (UNIX_TIMESTAMP())
					)",
				),
				(
					"full token PK plus additional prefix UNIQUE(token(16))",
					"CREATE TABLE auth_tokens (
						token VARBINARY(255) NOT NULL PRIMARY KEY,
						user_id BIGINT NOT NULL,
						expires_at BIGINT,
						metadata JSON NOT NULL DEFAULT (JSON_OBJECT()),
						created_at BIGINT NOT NULL DEFAULT (UNIX_TIMESTAMP()),
						UNIQUE KEY uq_extra_prefix (token(16))
					)",
				),
				(
					"full token PK plus functional expression UNIQUE",
					"CREATE TABLE auth_tokens (
						token VARBINARY(255) NOT NULL PRIMARY KEY,
						user_id BIGINT NOT NULL,
						expires_at BIGINT,
						metadata JSON NOT NULL DEFAULT (JSON_OBJECT()),
						created_at BIGINT NOT NULL DEFAULT (UNIX_TIMESTAMP()),
						UNIQUE KEY uq_expr ((OCTET_LENGTH(token)))
					)",
				),
			] {
				sqlx::query("DROP TABLE IF EXISTS auth_tokens")
					.execute(pool.as_ref())
					.await
					.unwrap();
				sqlx::query(bad_mysql_ddl)
					.execute(pool.as_ref())
					.await
					.unwrap();
				assert!(
					storage.initialize().await.is_err(),
					"MySQL initialize() must reject legacy table with {bad_mysql_label}"
				);
			}

			// Accept a pre-existing MySQL table backed by a full-length single-column
			// `UNIQUE KEY (token)` (not just `PRIMARY KEY`), verifying `ON DUPLICATE KEY UPDATE`
			// updates in place rather than inserting duplicate rows, while multiple distinct
			// tokens for the same user (even sharing a 16-byte prefix) stay completely separate.
			sqlx::query("DROP TABLE IF EXISTS auth_tokens")
				.execute(pool.as_ref())
				.await
				.unwrap();
			sqlx::query(
				"CREATE TABLE auth_tokens (
					token VARBINARY(255) NOT NULL,
					user_id BIGINT NOT NULL,
					expires_at BIGINT,
					metadata JSON NOT NULL DEFAULT (JSON_OBJECT()),
					created_at BIGINT NOT NULL DEFAULT (UNIX_TIMESTAMP()),
					UNIQUE KEY uq_auth_tokens_token (token)
				)",
			)
			.execute(pool.as_ref())
			.await
			.unwrap();
			storage.initialize().await.unwrap();
			storage
				.store(StoredToken::new("shared-prefix-16-A", 77).with_metadata("v", "1"))
				.await
				.unwrap();
			let second_same_user =
				StoredToken::new("shared-prefix-16-B", 77).with_metadata("v", "sibling");
			storage.store(second_same_user.clone()).await.unwrap();
			let uniq_updated = StoredToken::new("shared-prefix-16-A", 77)
				.with_expiration(1_950_000_000)
				.with_metadata("v", "2");
			storage.store(uniq_updated.clone()).await.unwrap();
			assert_eq!(
				storage.get("shared-prefix-16-A").await.unwrap(),
				uniq_updated
			);
			assert_eq!(
				storage.get("shared-prefix-16-B").await.unwrap(),
				second_same_user
			);
			assert_eq!(storage.get_user_tokens(77).await.unwrap().len(), 2);

			// Reject pre-existing MySQL `VARBINARY(255)` rows containing malformed UTF-8
			// bytes (short 1-byte `0x80` and long 200-byte invalid UTF-8), while accepting
			// valid Unicode, embedded NUL, and exact 255-UTF-8-byte multibyte reopen controls.
			for bad_bytes in [vec![0x80_u8], {
				let mut v = vec![0xFF_u8];
				v.extend_from_slice(&[b'a'; 199]);
				v
			}] {
				sqlx::query("INSERT INTO auth_tokens (token, user_id) VALUES (?, 88)")
					.bind(&bad_bytes)
					.execute(pool.as_ref())
					.await
					.unwrap();
				let bad_utf8_err = storage.initialize().await.expect_err(
					"MySQL initialize() must reject invalid UTF-8 bytes in VARBINARY token column",
				);
				assert!(
					bad_utf8_err.to_string().contains("UTF-8"),
					"expected UTF-8 error for invalid VARBINARY key, got: {bad_utf8_err}"
				);
				sqlx::query("DELETE FROM auth_tokens WHERE user_id = 88")
					.execute(pool.as_ref())
					.await
					.unwrap();
			}
			let mysql_nul_tok = StoredToken::new("mysql\0nul-🔑", 89);
			let mysql_255_utf8 = StoredToken::new("あ".repeat(85), 89);
			storage.store(mysql_nul_tok.clone()).await.unwrap();
			storage.store(mysql_255_utf8.clone()).await.unwrap();
			storage.initialize().await.unwrap();
			assert_eq!(
				storage.get(&mysql_nul_tok.token).await.unwrap(),
				mysql_nul_tok
			);
			assert_eq!(
				storage.get(&mysql_255_utf8.token).await.unwrap(),
				mysql_255_utf8
			);
			assert_eq!(storage.get_user_tokens(89).await.unwrap().len(), 2);

			// Clean slate: create table via initialize() (idempotent)
			sqlx::query("DROP TABLE auth_tokens")
				.execute(pool.as_ref())
				.await
				.unwrap();
			storage.initialize().await.unwrap();
			storage.initialize().await.unwrap();

			// Act & Assert 2: case variants `Aa` and `aA`, trailing space `"tok"` vs `"tok "`,
			// and multibyte UTF-8 tokens remain strictly distinct under utf8mb4_0900_ai_ci DB!
			let tok_upper_lower = StoredToken::new("Aa", 101)
				.with_expiration(1_900_000_000)
				.with_metadata("role", "owner-101");
			let tok_lower_upper = StoredToken::new("aA", 202)
				.with_expiration(2_000_000_000)
				.with_metadata("role", "owner-202");
			let exact_ascii = StoredToken::new("x".repeat(255), 303);
			storage.store(exact_ascii.clone()).await.unwrap();
			assert_eq!(storage.get(&exact_ascii.token).await.unwrap(), exact_ascii);
			let tok_plain = StoredToken::new("tok", 303);
			let tok_trailing_space = StoredToken::new("tok ", 404);
			let tok_utf8 = StoredToken::new("認証-αβγ-🔑", 505).with_metadata("lang", "日本語");

			for tok in [
				&tok_upper_lower,
				&tok_lower_upper,
				&tok_plain,
				&tok_trailing_space,
				&tok_utf8,
			] {
				storage.store(tok.clone()).await.unwrap();
			}

			assert_eq!(storage.get("Aa").await.unwrap(), tok_upper_lower);
			assert_eq!(storage.get("aA").await.unwrap(), tok_lower_upper);
			assert_eq!(storage.get("AA").await, Err(TokenStorageError::NotFound));
			assert_eq!(storage.get("tok").await.unwrap(), tok_plain);
			assert_eq!(storage.get("tok ").await.unwrap(), tok_trailing_space);
			assert_eq!(storage.get("認証-αβγ-🔑").await.unwrap(), tok_utf8);

			// Upsert on `Aa` updates only `Aa` and preserves `aA` untouched
			let tok_upper_lower_updated = StoredToken::new("Aa", 101)
				.with_expiration(2_100_000_000)
				.with_metadata("role", "updated-101");
			storage
				.store(tok_upper_lower_updated.clone())
				.await
				.unwrap();
			assert_eq!(storage.get("Aa").await.unwrap(), tok_upper_lower_updated);
			assert_eq!(storage.get("aA").await.unwrap(), tok_lower_upper);

			// Deleting `Aa` leaves `aA` intact; deleting `"tok"` leaves `"tok "` intact
			storage.delete("Aa").await.unwrap();
			assert_eq!(storage.get("Aa").await, Err(TokenStorageError::NotFound));
			assert_eq!(storage.get("aA").await.unwrap(), tok_lower_upper);

			storage.delete("tok").await.unwrap();
			assert_eq!(storage.get("tok").await, Err(TokenStorageError::NotFound));
			assert_eq!(storage.get("tok ").await.unwrap(), tok_trailing_space);

			// User token list decodes VARBINARY back to UTF-8 accurately
			assert_eq!(storage.get_user_tokens(505).await.unwrap(), vec![tok_utf8]);

			// Omitted `metadata` and `created_at` exercise typed MySQL DDL defaults
			// (`DEFAULT (JSON_OBJECT())` and `DEFAULT (UNIX_TIMESTAMP())`).
			sqlx::query(
				"INSERT INTO auth_tokens (token, user_id) VALUES ('schema-default-probe', 606)",
			)
			.execute(
				storage
					.mysql_pool()
					.expect("MySQL storage must expose mysql_pool"),
			)
			.await
			.unwrap();
			let (created_at, expected, metadata): (i64, i64, serde_json::Value) = sqlx::query_as(
				"SELECT created_at, CAST(UNIX_TIMESTAMP() AS SIGNED), metadata \
				 FROM auth_tokens WHERE token = 'schema-default-probe'",
			)
			.fetch_one(storage.mysql_pool().unwrap())
			.await
			.unwrap();
			let fetched_default = storage.get("schema-default-probe").await.unwrap();
			assert_eq!(metadata, serde_json::json!({}));
			assert!(
				(expected - created_at).abs() <= 2,
				"expected MySQL UNIX_TIMESTAMP ~{expected}, got {created_at}"
			);
			assert!(fetched_default.metadata.is_empty());
			assert_eq!(fetched_default.user_id(), 606);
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

			// 255-UTF-8-byte multibyte key (85 Japanese chars = 255 bytes) survives
			// reopen (`initialize()`) and `store()` upsert update on PostgreSQL, whereas
			// pre-existing 258-UTF-8-byte (86 Japanese chars <= VARCHAR(255)) or empty
			// rows are rejected by `initialize()`.
			let exact_utf8_255 = "あ".repeat(85);
			let oversized_utf8_258 = "あ".repeat(86);
			sqlx::query("INSERT INTO auth_tokens (token, user_id) VALUES ($1, 801)")
				.bind(&exact_utf8_255)
				.execute(pool)
				.await
				.unwrap();
			storage.initialize().await.unwrap();
			let updated_255 =
				StoredToken::new(&exact_utf8_255, 801).with_metadata("pg", "reopen-updated");
			storage.store(updated_255.clone()).await.unwrap();
			assert_eq!(storage.get(&exact_utf8_255).await.unwrap(), updated_255);
			let full_width = StoredToken::new("x".repeat(255), 803);
			storage.store(full_width.clone()).await.unwrap();
			assert_eq!(storage.get(&full_width.token).await.unwrap(), full_width);

			for bad_pg_key in ["", oversized_utf8_258.as_str()] {
				sqlx::query("INSERT INTO auth_tokens (token, user_id) VALUES ($1, 802)")
					.bind(bad_pg_key)
					.execute(pool)
					.await
					.unwrap();
				assert!(
					storage.initialize().await.is_err(),
					"PostgreSQL initialize() must reject legacy nonconforming key len={}",
					bad_pg_key.len()
				);
				sqlx::query("DELETE FROM auth_tokens WHERE token = $1")
					.bind(bad_pg_key)
					.execute(pool)
					.await
					.unwrap();
			}
			storage.initialize().await.unwrap();

			// Non-UTF8 PostgreSQL server_encoding (`LATIN1`) control:
			// `'é'` is 1 byte in LATIN1 but 2 bytes in UTF-8. 127 `'é'` chars
			// (254 UTF-8 bytes) pass reopen + `store()`, whereas 128 `'é'` chars
			// (128 LATIN1 bytes <= 255, 256 UTF-8 bytes > 255!) are rejected by
			// `OCTET_LENGTH(CONVERT_TO(token, 'UTF8'))` during `initialize()`, and
			// `SQL_ASCII` databases are rejected outright.
			sqlx::query(
				"CREATE DATABASE test_latin1 ENCODING 'LATIN1' LC_COLLATE 'C' LC_CTYPE 'C' TEMPLATE template0",
			)
			.execute(pool)
			.await
			.unwrap();
			let latin1_opts = pool
				.connect_options()
				.as_ref()
				.clone()
				.database("test_latin1");
			let latin1_pool = sqlx::postgres::PgPoolOptions::new()
				.max_connections(2)
				.connect_with(latin1_opts)
				.await
				.unwrap();
			let latin1_storage = DatabaseTokenStorage::new(latin1_pool.clone());
			latin1_storage.initialize().await.unwrap();
			let latin1_ok_254_utf8 = "é".repeat(127);
			let latin1_bad_256_utf8 = "é".repeat(128);
			assert_eq!(latin1_ok_254_utf8.len(), 254);
			assert_eq!(latin1_bad_256_utf8.len(), 256);
			latin1_storage
				.store(StoredToken::new(&latin1_ok_254_utf8, 811))
				.await
				.unwrap();
			latin1_storage.initialize().await.unwrap();
			sqlx::query("INSERT INTO auth_tokens (token, user_id) VALUES ($1, 812)")
				.bind(&latin1_bad_256_utf8)
				.execute(&latin1_pool)
				.await
				.unwrap();
			assert!(
				latin1_storage.initialize().await.is_err(),
				"LATIN1 PostgreSQL initialize() must reject 128-LATIN1-byte / 256-UTF-8-byte key"
			);
			latin1_pool.close().await;

			sqlx::query(
				"CREATE DATABASE test_sql_ascii ENCODING 'SQL_ASCII' LC_COLLATE 'C' LC_CTYPE 'C' TEMPLATE template0",
			)
			.execute(pool)
			.await
			.unwrap();
			let ascii_opts = pool
				.connect_options()
				.as_ref()
				.clone()
				.database("test_sql_ascii");
			let ascii_pool = sqlx::postgres::PgPoolOptions::new()
				.max_connections(1)
				.connect_with(ascii_opts)
				.await
				.unwrap();
			let ascii_storage = DatabaseTokenStorage::new(ascii_pool.clone());
			assert!(
				ascii_storage.initialize().await.is_err(),
				"PostgreSQL SQL_ASCII server_encoding must be rejected by initialize()"
			);
			ascii_pool.close().await;

			// Reject a pre-existing PostgreSQL `auth_tokens` table whose `token` column
			// lacks a non-partial single-column PRIMARY KEY / UNIQUE index or NOT NULL.
			sqlx::query("CREATE DATABASE test_pg_bad_schema TEMPLATE template0")
				.execute(pool)
				.await
				.unwrap();
			let bad_pg_opts = pool
				.connect_options()
				.as_ref()
				.clone()
				.database("test_pg_bad_schema");
			let bad_pg_pool = sqlx::postgres::PgPoolOptions::new()
				.max_connections(1)
				.connect_with(bad_pg_opts)
				.await
				.unwrap();
			let bad_pg_storage = DatabaseTokenStorage::new(bad_pg_pool.clone());
			sqlx::query(
				"CREATE COLLATION token_ci (provider = icu, locale = 'und-u-ks-level1', deterministic = false)",
			)
			.execute(&bad_pg_pool)
			.await
			.unwrap();
			for column in ["CHAR(255)", "VARCHAR(8)", "VARCHAR(255) COLLATE token_ci"] {
				bad_pg_storage.initialize().await.unwrap();
				sqlx::query(&format!(
					"ALTER TABLE auth_tokens ALTER COLUMN token TYPE {column}"
				))
				.execute(&bad_pg_pool)
				.await
				.unwrap();
				let err = bad_pg_storage
					.initialize()
					.await
					.expect_err("incompatible token column");
				assert!(err.to_string().contains("VARCHAR(255)"), "{column}: {err}");
				sqlx::query("DROP TABLE auth_tokens")
					.execute(&bad_pg_pool)
					.await
					.unwrap();
			}
			for (bad_pg_label, bad_pg_ddl) in [
				(
					"deterministic PK with a second nondeterministic unique index",
					"CREATE TABLE auth_tokens (
						token VARCHAR(255) NOT NULL PRIMARY KEY,
						user_id BIGINT NOT NULL,
						expires_at BIGINT,
						metadata JSONB NOT NULL DEFAULT '{}'::jsonb,
						created_at BIGINT NOT NULL DEFAULT 0
					); CREATE UNIQUE INDEX token_ci_idx ON auth_tokens (token COLLATE token_ci)",
				),
				(
					"no unique index",
					"CREATE TABLE auth_tokens (
						token VARCHAR(255) NOT NULL,
						user_id BIGINT NOT NULL,
						expires_at BIGINT,
						metadata JSONB NOT NULL DEFAULT '{}'::jsonb,
						created_at BIGINT NOT NULL DEFAULT 0
					)",
				),
				(
					"composite PRIMARY KEY (token, user_id)",
					"CREATE TABLE auth_tokens (
						token VARCHAR(255) NOT NULL,
						user_id BIGINT NOT NULL,
						expires_at BIGINT,
						metadata JSONB NOT NULL DEFAULT '{}'::jsonb,
						created_at BIGINT NOT NULL DEFAULT 0,
						PRIMARY KEY (token, user_id)
					)",
				),
				(
					"nullable UNIQUE(token)",
					"CREATE TABLE auth_tokens (
						token VARCHAR(255) UNIQUE,
						user_id BIGINT NOT NULL,
						expires_at BIGINT,
						metadata JSONB NOT NULL DEFAULT '{}'::jsonb,
						created_at BIGINT NOT NULL DEFAULT 0
					)",
				),
				(
					"sole DEFERRABLE INITIALLY IMMEDIATE UNIQUE(token)",
					"CREATE TABLE auth_tokens (
						token VARCHAR(255) NOT NULL,
						user_id BIGINT NOT NULL,
						expires_at BIGINT,
						metadata JSONB NOT NULL DEFAULT '{}'::jsonb,
						created_at BIGINT NOT NULL DEFAULT 0,
						CONSTRAINT uq_tok_deferrable UNIQUE (token) DEFERRABLE INITIALLY IMMEDIATE
					)",
				),
				(
					"sole DEFERRABLE INITIALLY IMMEDIATE PRIMARY KEY(token)",
					"CREATE TABLE auth_tokens (
						token VARCHAR(255) NOT NULL,
						user_id BIGINT NOT NULL,
						expires_at BIGINT,
						metadata JSONB NOT NULL DEFAULT '{}'::jsonb,
						created_at BIGINT NOT NULL DEFAULT 0,
						CONSTRAINT pk_tok_deferrable PRIMARY KEY (token) DEFERRABLE INITIALLY IMMEDIATE
					)",
				),
				(
					"mixed immediate PK plus matching DEFERRABLE UNIQUE(token)",
					"CREATE TABLE auth_tokens (
						token VARCHAR(255) NOT NULL PRIMARY KEY,
						user_id BIGINT NOT NULL,
						expires_at BIGINT,
						metadata JSONB NOT NULL DEFAULT '{}'::jsonb,
						created_at BIGINT NOT NULL DEFAULT 0,
						CONSTRAINT uq_tok_mixed_def UNIQUE (token) DEFERRABLE INITIALLY IMMEDIATE
					)",
				),
				(
					"non-default varchar_pattern_ops unique index",
					"CREATE TABLE auth_tokens (
						token VARCHAR(255) NOT NULL,
						user_id BIGINT NOT NULL,
						expires_at BIGINT,
						metadata JSONB NOT NULL DEFAULT '{}'::jsonb,
						created_at BIGINT NOT NULL DEFAULT 0
					); CREATE UNIQUE INDEX uq_tok_pattern ON auth_tokens (token varchar_pattern_ops)",
				),
			] {
				sqlx::query("DROP TABLE IF EXISTS auth_tokens")
					.execute(&bad_pg_pool)
					.await
					.unwrap();
				sqlx::raw_sql(bad_pg_ddl)
					.execute(&bad_pg_pool)
					.await
					.unwrap();
				assert!(
					bad_pg_storage.initialize().await.is_err(),
					"PostgreSQL initialize() must reject legacy schema: {bad_pg_label}"
				);
			}

			// Positive PostgreSQL 16 controls: both immediate `UNIQUE (token)` (non-PK)
			// and immediate `PRIMARY KEY (token)` pass `initialize()` and arbitrate
			// `store()` + upsert (`ON CONFLICT ("token") DO UPDATE`) cleanly.
			for (good_pg_label, good_pg_ddl) in [
				(
					"immediate NOT NULL UNIQUE(token)",
					"CREATE TABLE auth_tokens (
						token TEXT NOT NULL UNIQUE,
						user_id BIGINT NOT NULL,
						expires_at BIGINT,
						metadata JSONB NOT NULL DEFAULT '{}'::jsonb,
						created_at BIGINT NOT NULL DEFAULT 0
					)",
				),
				(
					"immediate NOT NULL PRIMARY KEY(token)",
					"CREATE TABLE auth_tokens (
						token VARCHAR(255) NOT NULL PRIMARY KEY,
						user_id BIGINT NOT NULL,
						expires_at BIGINT,
						metadata JSONB NOT NULL DEFAULT '{}'::jsonb,
						created_at BIGINT NOT NULL DEFAULT 0
					)",
				),
			] {
				sqlx::query("DROP TABLE IF EXISTS auth_tokens")
					.execute(&bad_pg_pool)
					.await
					.unwrap();
				sqlx::query(good_pg_ddl)
					.execute(&bad_pg_pool)
					.await
					.unwrap();
				// The same SELECT returns TEXT in one schema and VARCHAR in the other.
				// Clear the single connection's plans between schemas, keeping normal
				// statement caching for all operations within each case.
				sqlx::Connection::clear_cached_statements(
					&mut *bad_pg_pool.acquire().await.unwrap(),
				)
				.await
				.unwrap();
				bad_pg_storage.initialize().await.unwrap_or_else(|e| {
					panic!("expected {good_pg_label} to pass initialize(): {e}")
				});
				let variants =
					["tok ", "Tok", "tók", &"x".repeat(255)].map(|key| StoredToken::new(key, 902));
				for token in &variants {
					bad_pg_storage.store(token.clone()).await.unwrap();
				}
				let first = StoredToken::new("tok", 901).with_metadata("step", "1");
				bad_pg_storage.store(first).await.unwrap();
				let updated = StoredToken::new("tok", 901)
					.with_expiration(2_100_000_000)
					.with_metadata("step", "2");
				bad_pg_storage.store(updated.clone()).await.unwrap();
				assert_eq!(bad_pg_storage.get("tok").await.unwrap(), updated);
				bad_pg_storage.delete("tok").await.unwrap();
				assert_eq!(
					bad_pg_storage.get("tok").await,
					Err(TokenStorageError::NotFound)
				);
				for token in variants {
					assert_eq!(bad_pg_storage.get(&token.token).await.unwrap(), token);
				}
			}
			bad_pg_pool.close().await;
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
