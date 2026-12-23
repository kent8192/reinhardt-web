//! PostgreSQL state store. The migrations are registered with Reinhardt's migration engine.

use super::protocol::TokenPrincipal;
use super::store::{
	AuthorizationCommit, AuthorizedClient, ClientRegistration, CodeInspection, CodeRedemption,
	CodeRedemptionRequest, CodeRedemptionWithRefresh, DeviceAuthorizationStatus,
	DeviceDecisionCommit, DevicePoll, DeviceRedemption, DeviceRedemptionRequest, OAuthServerStore,
	PendingRecord, RefreshInspection, RefreshRotation, RefreshRotationRequest,
	ResourceRegistration, StoredCode, StoredDeviceAuthorization, StoredRefreshToken, StoredToken,
	StoredTokenFamily, summarize_authorized_clients, token_matches_code,
};
use crate::database_query::{json_text_path, prepare, schema_operation};
use async_trait::async_trait;
use reinhardt_db::migrations::Migration;
use reinhardt_query::prelude::{
	Alias, ColumnDef, Expr, ExprTrait, IntoIden, OnConflict, Query, Value,
};
use reinhardt_query::types::ForeignKeyAction;
use serde::Serialize;
use sqlx::{PgPool, Postgres, Transaction, types::Json};

const DEVICE_TABLE: &str = "oauth_server_device_authorizations";
const FAMILIES: &str = "oauth_server_token_families";
const REFRESH_TOKENS: &str = "oauth_server_refresh_tokens";
const CLIENT_REVOCATIONS: &str = "oauth_server_client_revocations";

/// OAuth state store shared by PostgreSQL-backed server instances.
#[derive(Clone)]
pub struct PostgresOAuthStore {
	pool: PgPool,
}
impl PostgresOAuthStore {
	/// Use a PostgreSQL pool whose schema has been migrated.
	pub fn new(pool: PgPool) -> Self {
		Self { pool }
	}
	/// Return the PostgreSQL migrations for the host's migration graph, in apply order.
	///
	/// The initial migration keeps its published identity. The second migration
	/// depends on it and adds the Device Authorization table; the third depends on the
	/// second and adds token families and refresh tokens; the fourth records the approved
	/// client name on token families; the fifth adds persistent per-client revocation
	/// generations used to fence in-flight authorizations against `revoke_client`; the
	/// sixth records whether each token family originated from a metadata-document client
	/// (defaulting existing rows to `false`, i.e. registered). The store requires all of
	/// them.
	///
	/// If a deployment previously issued untagged metadata-document grants before
	/// applying migration `0006_oauth_server_family_mechanism`, revoke those grants via
	/// `revoke_client` (or backfill rows whose `client_id` is absent from
	/// `oauth_server_clients` across `oauth_server_token_families`,
	/// `oauth_server_tokens.payload`, and `oauth_server_codes.payload`, revoking any
	/// colliding IDs that already have a registered client row) before serving traffic.
	pub fn migrations() -> Vec<Migration> {
		vec![
			Self::initial_migration(),
			Self::device_authorization_migration(),
			Self::refresh_token_migration(),
			Self::family_client_name_migration(),
			Self::client_revocation_migration(),
			Self::family_mechanism_migration(),
		]
	}
	/// Issuing-mechanism migration (`0006_oauth_server_family_mechanism`): records
	/// whether each token family was issued to a metadata-document client so an explicit
	/// registration override for the same `client_id` cannot reclassify prior grants.
	fn family_mechanism_migration() -> Migration {
		Migration::new("0006_oauth_server_family_mechanism", "oauth_server")
			.add_dependency("oauth_server", "0005_oauth_server_client_revocations")
			.add_operation(schema_operation(
				Query::alter_table()
					.table(FAMILIES)
					.add_column(
						ColumnDef::new("metadata_document_client")
							.boolean()
							.not_null(true)
							.default(Expr::constant_false().into_simple_expr())
							.clone(),
					)
					.take(),
				Query::alter_table()
					.table(FAMILIES)
					.drop_column("metadata_document_client")
					.take(),
			))
	}
	/// Client-revocation generation migration (`0005_oauth_server_client_revocations`):
	/// monotonically incremented on `revoke_client` / `disable_client` so an in-flight
	/// `begin_authorization` that passed trust checks before a cut-off cannot persist a
	/// pending authorization afterwards.
	fn client_revocation_migration() -> Migration {
		Migration::new("0005_oauth_server_client_revocations", "oauth_server")
			.add_dependency("oauth_server", "0004_oauth_server_family_client_names")
			.add_operation(schema_operation(
				Query::create_table()
					.table(CLIENT_REVOCATIONS)
					.col(ColumnDef::new("client_id").text().primary_key(true))
					.col(
						ColumnDef::new("generation")
							.big_integer()
							.not_null(true)
							.default(Expr::val(0_i64).into_simple_expr()),
					)
					.take(),
				Query::drop_table().table(CLIENT_REVOCATIONS).take(),
			))
	}
	/// Client-name migration (`0004_oauth_server_family_client_names`): a nullable column
	/// holding the client name the user approved when each token family started.
	fn family_client_name_migration() -> Migration {
		Migration::new("0004_oauth_server_family_client_names", "oauth_server")
			.add_dependency("oauth_server", "0003_oauth_server_refresh_tokens")
			.add_operation(schema_operation(
				Query::alter_table()
					.table(FAMILIES)
					.add_column(ColumnDef::new("client_name").text().clone())
					.take(),
				Query::alter_table()
					.table(FAMILIES)
					.drop_column("client_name")
					.take(),
			))
	}
	fn device_authorization_migration() -> Migration {
		[
			schema_operation(
				Query::create_table()
					.table(DEVICE_TABLE)
					.col(
						ColumnDef::new("device_code_digest")
							.text()
							.primary_key(true),
					)
					.col(ColumnDef::new("id").text().not_null(true))
					.col(ColumnDef::new("user_code_digest").text().not_null(true))
					.col(ColumnDef::new("payload").jsonb().not_null(true))
					.col(ColumnDef::new("client_id").text().not_null(true))
					.col(ColumnDef::new("expires_at").big_integer().not_null(true))
					.take(),
				Query::drop_table().table(DEVICE_TABLE).take(),
			),
			schema_operation(
				Query::create_index()
					.name("oauth_server_device_authorizations_id")
					.table(DEVICE_TABLE)
					.unique()
					.col("id")
					.take(),
				Query::drop_index()
					.name("oauth_server_device_authorizations_id")
					.take(),
			),
			schema_operation(
				Query::create_index()
					.name("oauth_server_device_authorizations_user_code")
					.table(DEVICE_TABLE)
					.unique()
					.col("user_code_digest")
					.take(),
				Query::drop_index()
					.name("oauth_server_device_authorizations_user_code")
					.take(),
			),
			schema_operation(
				Query::create_index()
					.name("oauth_server_device_authorizations_client")
					.table(DEVICE_TABLE)
					.col("client_id")
					.take(),
				Query::drop_index()
					.name("oauth_server_device_authorizations_client")
					.take(),
			),
			schema_operation(
				Query::create_index()
					.name("oauth_server_device_authorizations_expiry")
					.table(DEVICE_TABLE)
					.col("expires_at")
					.take(),
				Query::drop_index()
					.name("oauth_server_device_authorizations_expiry")
					.take(),
			),
		]
		.into_iter()
		.fold(
			Migration::new("0002_oauth_server_device_authorizations", "oauth_server")
				.add_dependency("oauth_server", "0001_oauth_server"),
			|migration, operation| migration.add_operation(operation),
		)
	}
	fn initial_migration() -> Migration {
		// Keep the published identity and one statement per operation: PostgreSQL
		// prepares RunSQL operations individually, and rollback runs in reverse order.
		[
			schema_operation(
				Query::create_table()
					.table("oauth_server_clients")
					.col(ColumnDef::new("client_id").text().primary_key(true))
					.col(ColumnDef::new("payload").jsonb().not_null(true))
					.take(),
				Query::drop_table().table("oauth_server_clients").take(),
			),
			schema_operation(
				Query::create_table()
					.table("oauth_server_resources")
					.col(ColumnDef::new("resource_id").text().primary_key(true))
					.col(ColumnDef::new("payload").jsonb().not_null(true))
					.take(),
				Query::drop_table().table("oauth_server_resources").take(),
			),
			schema_operation(
				Query::create_index()
					.name("oauth_server_resource_audience")
					.table("oauth_server_resources")
					.unique()
					.expr(json_text_path(&["audience"]))
					.take(),
				Query::drop_index()
					.name("oauth_server_resource_audience")
					.take(),
			),
			schema_operation(
				Query::create_table()
					.table("oauth_server_pending")
					.col(ColumnDef::new("id").text().primary_key(true))
					.col(ColumnDef::new("payload").jsonb().not_null(true))
					.col(ColumnDef::new("expires_at").big_integer().not_null(true))
					.take(),
				Query::drop_table().table("oauth_server_pending").take(),
			),
			schema_operation(
				Query::create_index()
					.name("oauth_server_pending_expiry")
					.table("oauth_server_pending")
					.col("expires_at")
					.take(),
				Query::drop_index()
					.name("oauth_server_pending_expiry")
					.take(),
			),
			schema_operation(
				Query::create_table()
					.table("oauth_server_codes")
					.col(ColumnDef::new("digest").text().primary_key(true))
					.col(ColumnDef::new("payload").jsonb().not_null(true))
					.col(ColumnDef::new("client_id").text().not_null(true))
					.col(ColumnDef::new("expires_at").big_integer().not_null(true))
					.col(
						ColumnDef::new("redeemed")
							.boolean()
							.not_null(true)
							.default(Expr::constant_false().into_simple_expr()),
					)
					.col(
						ColumnDef::new("replayed")
							.boolean()
							.not_null(true)
							.default(Expr::constant_false().into_simple_expr()),
					)
					.take(),
				Query::drop_table().table("oauth_server_codes").take(),
			),
			schema_operation(
				Query::create_index()
					.name("oauth_server_codes_expiry")
					.table("oauth_server_codes")
					.col("expires_at")
					.take(),
				Query::drop_index().name("oauth_server_codes_expiry").take(),
			),
			schema_operation(
				Query::create_table()
					.table("oauth_server_tokens")
					.col(ColumnDef::new("digest").text().primary_key(true))
					.col(ColumnDef::new("payload").jsonb().not_null(true))
					.col(ColumnDef::new("client_id").text().not_null(true))
					.col(ColumnDef::new("user_id").text())
					.col(ColumnDef::new("code_digest").text())
					.col(ColumnDef::new("expires_at").big_integer().not_null(true))
					.col(
						ColumnDef::new("revoked")
							.boolean()
							.not_null(true)
							.default(Expr::constant_false().into_simple_expr()),
					)
					.foreign_key(
						["code_digest"],
						"oauth_server_codes",
						["digest"],
						None,
						None,
					)
					.take(),
				Query::drop_table().table("oauth_server_tokens").take(),
			),
			schema_operation(
				Query::create_index()
					.name("oauth_server_tokens_client")
					.table("oauth_server_tokens")
					.col("client_id")
					.take(),
				Query::drop_index()
					.name("oauth_server_tokens_client")
					.take(),
			),
			schema_operation(
				Query::create_index()
					.name("oauth_server_tokens_user")
					.table("oauth_server_tokens")
					.col("user_id")
					.r#where(Expr::col("user_id").is_not_null())
					.take(),
				Query::drop_index().name("oauth_server_tokens_user").take(),
			),
			schema_operation(
				Query::create_index()
					.name("oauth_server_tokens_expiry")
					.table("oauth_server_tokens")
					.col("expires_at")
					.take(),
				Query::drop_index()
					.name("oauth_server_tokens_expiry")
					.take(),
			),
			schema_operation(
				Query::create_index()
					.name("oauth_server_tokens_code")
					.table("oauth_server_tokens")
					.col("code_digest")
					.r#where(Expr::col("code_digest").is_not_null())
					.take(),
				Query::drop_index().name("oauth_server_tokens_code").take(),
			),
		]
		.into_iter()
		.fold(
			Migration::new("0001_oauth_server", "oauth_server"),
			|migration, operation| migration.add_operation(operation),
		)
	}

	/// Refresh-token migration (`0003_oauth_server_refresh_tokens`): token families,
	/// refresh tokens, and the family link of access tokens. It depends on the Device
	/// Authorization migration so the app's migration graph stays linear.
	fn refresh_token_migration() -> Migration {
		// One statement per operation, as in the initial migration.
		[
			schema_operation(
				Query::create_table()
					.table(FAMILIES)
					.col(ColumnDef::new("family_id").text().primary_key(true))
					.col(ColumnDef::new("client_id").text().not_null(true))
					.col(ColumnDef::new("user_id").text().not_null(true))
					.col(ColumnDef::new("scopes").jsonb().not_null(true))
					.col(ColumnDef::new("audience").text().not_null(true))
					.col(ColumnDef::new("code_digest").text().not_null(true))
					.col(ColumnDef::new("created_at").big_integer().not_null(true))
					.col(
						ColumnDef::new("absolute_expires_at")
							.big_integer()
							.not_null(true),
					)
					.col(
						ColumnDef::new("revoked")
							.boolean()
							.not_null(true)
							.default(Expr::constant_false().into_simple_expr()),
					)
					.foreign_key(
						["code_digest"],
						"oauth_server_codes",
						["digest"],
						None,
						None,
					)
					.take(),
				Query::drop_table().table(FAMILIES).take(),
			),
			schema_operation(
				Query::create_index()
					.name("oauth_server_families_client")
					.table(FAMILIES)
					.col("client_id")
					.take(),
				Query::drop_index()
					.name("oauth_server_families_client")
					.take(),
			),
			schema_operation(
				Query::create_index()
					.name("oauth_server_families_user")
					.table(FAMILIES)
					.col("user_id")
					.take(),
				Query::drop_index()
					.name("oauth_server_families_user")
					.take(),
			),
			schema_operation(
				Query::create_index()
					.name("oauth_server_families_code")
					.table(FAMILIES)
					.col("code_digest")
					.take(),
				Query::drop_index()
					.name("oauth_server_families_code")
					.take(),
			),
			schema_operation(
				Query::create_index()
					.name("oauth_server_families_expiry")
					.table(FAMILIES)
					.col("absolute_expires_at")
					.take(),
				Query::drop_index()
					.name("oauth_server_families_expiry")
					.take(),
			),
			schema_operation(
				Query::create_table()
					.table(REFRESH_TOKENS)
					.col(ColumnDef::new("digest").text().primary_key(true))
					.col(ColumnDef::new("family_id").text().not_null(true))
					.col(ColumnDef::new("parent_digest").text())
					.col(ColumnDef::new("issued_at").big_integer().not_null(true))
					.col(
						ColumnDef::new("idle_expires_at")
							.big_integer()
							.not_null(true),
					)
					.col(
						ColumnDef::new("rotated")
							.boolean()
							.not_null(true)
							.default(Expr::constant_false().into_simple_expr()),
					)
					.foreign_key(
						["family_id"],
						FAMILIES,
						["family_id"],
						Some(ForeignKeyAction::Cascade),
						None,
					)
					.take(),
				Query::drop_table().table(REFRESH_TOKENS).take(),
			),
			schema_operation(
				Query::create_index()
					.name("oauth_server_refresh_tokens_family")
					.table(REFRESH_TOKENS)
					.col("family_id")
					.take(),
				Query::drop_index()
					.name("oauth_server_refresh_tokens_family")
					.take(),
			),
			schema_operation(
				Query::alter_table()
					.table("oauth_server_tokens")
					.add_column(ColumnDef::new("family_id").text().clone())
					.take(),
				Query::alter_table()
					.table("oauth_server_tokens")
					.drop_column("family_id")
					.take(),
			),
			schema_operation(
				Query::create_index()
					.name("oauth_server_tokens_family")
					.table("oauth_server_tokens")
					.col("family_id")
					.r#where(Expr::col("family_id").is_not_null())
					.take(),
				Query::drop_index()
					.name("oauth_server_tokens_family")
					.take(),
			),
		]
		.into_iter()
		.fold(
			Migration::new("0003_oauth_server_refresh_tokens", "oauth_server")
				.add_dependency("oauth_server", "0002_oauth_server_device_authorizations"),
			|migration, operation| migration.add_operation(operation),
		)
	}

	/// Access the underlying pool for host-managed migrations and operations.
	pub fn pool(&self) -> &PgPool {
		&self.pool
	}
	/// Redeem a code and store its token, optionally starting a token family.
	async fn redeem_code(
		&self,
		request: CodeRedemptionRequest<'_>,
		family: Option<(&StoredTokenFamily, &StoredRefreshToken)>,
	) -> Result<CodeRedemption, String> {
		let CodeRedemptionRequest {
			digest,
			client_id,
			redirect_uri,
			challenge,
			resource,
			expect_oidc,
			now,
			token,
		} = request;
		if let Some((family, refresh_token)) = family {
			// A malformed request is a caller bug, not an invalid client grant.
			if family.code_digest != digest
				|| family.client_id != client_id
				|| token.family_id.as_deref() != Some(family.family_id.as_str())
				|| refresh_token.family_id != family.family_id
				|| refresh_token.parent_digest.is_some()
				|| refresh_token.rotated
				|| family.revoked
			{
				return Err("inconsistent token family redemption".to_owned());
			}
		} else if token.family_id.is_some() {
			return Err("family-linked tokens require family redemption".to_owned());
		}
		let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
		let (sql, arguments) = prepare(
			Query::select()
				.columns(["payload", "redeemed", "expires_at"])
				.from(Alias::new("oauth_server_codes"))
				.and_where(Expr::col(Alias::new("digest").into_iden()).eq(digest))
				.lock_exclusive()
				.take(),
		)?;
		let row: Option<(Json<StoredCode>, bool, i64)> = sqlx::query_as_with(&sql, arguments)
			.fetch_optional(&mut *tx)
			.await
			.map_err(|e| e.to_string())?;
		let Some((Json(mut code), redeemed, expiry)) = row else {
			return Ok(CodeRedemption::Invalid);
		};
		if code.client_id != client_id
			|| code.redirect_uri != redirect_uri
			|| code.challenge != challenge
			|| resource.is_some_and(|r| r != code.audience)
			|| code.oidc != expect_oidc
		{
			return Ok(CodeRedemption::Invalid);
		}
		if redeemed {
			let (sql, arguments) = update_flag("oauth_server_codes", "replayed", "digest", digest)?;
			sqlx::query_with(&sql, arguments)
				.execute(&mut *tx)
				.await
				.map_err(|e| e.to_string())?;
			let (sql, arguments) =
				update_flag("oauth_server_tokens", "revoked", "code_digest", digest)?;
			sqlx::query_with(&sql, arguments)
				.execute(&mut *tx)
				.await
				.map_err(|e| e.to_string())?;
			revoke_code_families(&mut tx, digest).await?;
			tx.commit().await.map_err(|e| e.to_string())?;
			return Ok(CodeRedemption::Replay);
		}
		if expiry <= now || !token_matches_code(&token, &code) {
			return Ok(CodeRedemption::Invalid);
		}
		if let Some((family, _)) = family
			&& (family.user_id != code.user_id
				|| family.scopes != code.scopes
				|| family.audience != code.audience
				|| family.metadata_document_client != code.metadata_document_client)
		{
			return Ok(CodeRedemption::Invalid);
		}
		let (sql, arguments) = update_flag("oauth_server_codes", "redeemed", "digest", digest)?;
		sqlx::query_with(&sql, arguments)
			.execute(&mut *tx)
			.await
			.map_err(|e| e.to_string())?;
		code.redeemed = true;
		if let Some((family, refresh_token)) = family {
			insert_family(&mut tx, family).await?;
			insert_refresh_token(&mut tx, refresh_token).await?;
		}
		insert_token(&mut tx, &token).await?;
		tx.commit().await.map_err(|e| e.to_string())?;
		Ok(CodeRedemption::Valid(code))
	}
	/// Delete expired pending requests, tokens, token families, codes, and Device
	/// Authorizations in one transaction. Run this periodically from a host maintenance job.
	///
	/// A token family is deleted once its absolute lifetime has passed and no unrevoked,
	/// unexpired access token still references it, together with its refresh tokens
	/// (rotated ones are kept until the family's absolute deadline for reuse detection).
	/// Codes referenced by a remaining token or family are retained.
	pub async fn purge_expired(&self, now: i64) -> Result<u64, String> {
		let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
		let mut deleted = 0;
		for table in [
			"oauth_server_pending",
			"oauth_server_tokens",
			REFRESH_TOKENS,
			FAMILIES,
			"oauth_server_codes",
			DEVICE_TABLE,
		] {
			let mut query = Query::delete();
			query.from_table(Alias::new(table));
			match table {
				REFRESH_TOKENS => {
					let mut expired = Query::select();
					expired
						.column(Alias::new("family_id"))
						.from(Alias::new(FAMILIES))
						.and_where(
							Expr::col(Alias::new("absolute_expires_at").into_iden()).lte(now),
						);
					query.and_where(
						Expr::col(Alias::new("family_id").into_iden()).in_subquery(expired),
					);
				}
				FAMILIES => {
					query.and_where(
						Expr::col(Alias::new("absolute_expires_at").into_iden()).lte(now),
					);
					// Retain expired families while an unrevoked live access token still
					// references them so `authorized_clients` keeps the original approval time.
					let mut live_tokens = Query::select();
					live_tokens
						.column(Alias::new("family_id"))
						.from(Alias::new("oauth_server_tokens"))
						.and_where(
							Expr::col(("oauth_server_tokens", "family_id"))
								.eq(Expr::col((FAMILIES, "family_id"))),
						)
						.and_where(
							Expr::col(("oauth_server_tokens", "revoked")).eq(false),
						);
					query.and_where(Expr::not_exists(live_tokens));
				}
				_ => {
					query.and_where(Expr::col(Alias::new("expires_at").into_iden()).lte(now));
				}
			}
			if table == "oauth_server_codes" {
				for referencing in ["oauth_server_tokens", FAMILIES] {
					let mut subquery = Query::select();
					subquery
						.column(Alias::new("code_digest"))
						.from(Alias::new(referencing))
						.and_where(
							Expr::col((referencing, "code_digest"))
								.eq(Expr::col(("oauth_server_codes", "digest"))),
						);
					query.and_where(Expr::not_exists(subquery));
				}
			}
			let (sql, arguments) = prepare(query)?;
			deleted += sqlx::query_with(&sql, arguments)
				.execute(&mut *tx)
				.await
				.map_err(|e| e.to_string())?
				.rows_affected();
		}
		tx.commit().await.map_err(|e| e.to_string())?;
		Ok(deleted)
	}
}

fn json_value<T: Serialize>(value: &T) -> Result<Value, String> {
	serde_json::to_value(value)
		.map(|json| Value::Json(Some(Box::new(json))))
		.map_err(|e| e.to_string())
}

fn update_flag(
	table: &'static str,
	field: &'static str,
	key: &'static str,
	value: &str,
) -> Result<crate::database_query::Prepared, String> {
	prepare(
		Query::update()
			.table(Alias::new(table))
			.value(Alias::new(field), true)
			.and_where(Expr::col(Alias::new(key).into_iden()).eq(value))
			.take(),
	)
}

async fn insert_token(
	tx: &mut Transaction<'_, Postgres>,
	token: &StoredToken,
) -> Result<(), String> {
	let user_id = match &token.principal {
		TokenPrincipal::User(id) => Some(id.as_str()),
		TokenPrincipal::Client(_) => None,
	};
	let (sql, arguments) = prepare(
		Query::insert()
			.into_table(Alias::new("oauth_server_tokens"))
			.columns([
				"digest",
				"payload",
				"client_id",
				"user_id",
				"code_digest",
				"expires_at",
				"revoked",
				"family_id",
			])
			.values(vec![
				token.digest.clone().into(),
				json_value(token)?,
				token.client_id.clone().into(),
				Value::String(user_id.map(|id| Box::new(id.to_owned()))),
				Value::String(token.code_digest.clone().map(Box::new)),
				token.expires_at.into(),
				token.revoked.into(),
				Value::String(token.family_id.clone().map(Box::new)),
			])?
			.take(),
	)?;
	sqlx::query_with(&sql, arguments)
		.execute(&mut **tx)
		.await
		.map_err(|e| e.to_string())?;
	Ok(())
}
async fn insert_code(tx: &mut Transaction<'_, Postgres>, code: &StoredCode) -> Result<(), String> {
	let (sql, arguments) = prepare(
		Query::insert()
			.into_table(Alias::new("oauth_server_codes"))
			.columns(["digest", "payload", "client_id", "expires_at"])
			.values(vec![
				code.digest.clone().into(),
				json_value(code)?,
				code.client_id.clone().into(),
				code.expires_at.into(),
			])?
			.take(),
	)?;
	sqlx::query_with(&sql, arguments)
		.execute(&mut **tx)
		.await
		.map_err(|e| e.to_string())?;
	Ok(())
}

async fn execute(
	tx: &mut Transaction<'_, Postgres>,
	(sql, arguments): crate::database_query::Prepared,
) -> Result<u64, String> {
	sqlx::query_with(&sql, arguments)
		.execute(&mut **tx)
		.await
		.map(|result| result.rows_affected())
		.map_err(|e| e.to_string())
}

async fn insert_family(
	tx: &mut Transaction<'_, Postgres>,
	family: &StoredTokenFamily,
) -> Result<(), String> {
	let prepared = prepare(
		Query::insert()
			.into_table(Alias::new(FAMILIES))
			.columns(FAMILY_COLUMNS)
			.values(vec![
				family.family_id.clone().into(),
				family.client_id.clone().into(),
				family.user_id.clone().into(),
				json_value(&family.scopes)?,
				family.audience.clone().into(),
				family.code_digest.clone().into(),
				family.created_at.into(),
				family.absolute_expires_at.into(),
				family.revoked.into(),
				Value::String(family.client_name.clone().map(Box::new)),
				family.metadata_document_client.into(),
			])?
			.take(),
	)?;
	execute(tx, prepared).await.map(drop)
}

async fn insert_refresh_token(
	tx: &mut Transaction<'_, Postgres>,
	token: &StoredRefreshToken,
) -> Result<(), String> {
	let prepared = prepare(
		Query::insert()
			.into_table(Alias::new(REFRESH_TOKENS))
			.columns(REFRESH_TOKEN_COLUMNS)
			.values(vec![
				token.digest.clone().into(),
				token.family_id.clone().into(),
				Value::String(token.parent_digest.clone().map(Box::new)),
				token.issued_at.into(),
				token.idle_expires_at.into(),
				token.rotated.into(),
			])?
			.take(),
	)?;
	execute(tx, prepared).await.map(drop)
}

const FAMILY_COLUMNS: [&str; 11] = [
	"family_id",
	"client_id",
	"user_id",
	"scopes",
	"audience",
	"code_digest",
	"created_at",
	"absolute_expires_at",
	"revoked",
	"client_name",
	"metadata_document_client",
];
const REFRESH_TOKEN_COLUMNS: [&str; 6] = [
	"digest",
	"family_id",
	"parent_digest",
	"issued_at",
	"idle_expires_at",
	"rotated",
];

type FamilyRow = (
	String,
	String,
	String,
	Json<Vec<String>>,
	String,
	String,
	i64,
	i64,
	bool,
	Option<String>,
	bool,
);
type RefreshTokenRow = (String, String, Option<String>, i64, i64, bool);

fn family_from_row(row: FamilyRow) -> StoredTokenFamily {
	let (
		family_id,
		client_id,
		user_id,
		Json(scopes),
		audience,
		code_digest,
		created_at,
		absolute_expires_at,
		revoked,
		client_name,
		metadata_document_client,
	) = row;
	StoredTokenFamily {
		family_id,
		client_id,
		user_id,
		scopes,
		audience,
		code_digest,
		created_at,
		absolute_expires_at,
		revoked,
		client_name,
		metadata_document_client,
	}
}

fn refresh_token_from_row(row: RefreshTokenRow) -> StoredRefreshToken {
	let (digest, family_id, parent_digest, issued_at, idle_expires_at, rotated) = row;
	StoredRefreshToken {
		digest,
		family_id,
		parent_digest,
		issued_at,
		idle_expires_at,
		rotated,
	}
}

/// Load a refresh token and its family, holding the family row lock until the
/// transaction ends. Every rotation, reuse revocation, and family revocation locks
/// the family first, so concurrent operations on one family are serialized and a
/// waiter re-reads the committed state after the lock is granted.
async fn lock_refresh_token(
	tx: &mut Transaction<'_, Postgres>,
	digest: &str,
) -> Result<Option<(StoredRefreshToken, StoredTokenFamily)>, String> {
	let (sql, arguments) = prepare(
		Query::select()
			.column(Alias::new("family_id"))
			.from(Alias::new(REFRESH_TOKENS))
			.and_where(Expr::col(Alias::new("digest").into_iden()).eq(digest))
			.take(),
	)?;
	let family_id: Option<(String,)> = sqlx::query_as_with(&sql, arguments)
		.fetch_optional(&mut **tx)
		.await
		.map_err(|e| e.to_string())?;
	let Some((family_id,)) = family_id else {
		return Ok(None);
	};
	let (sql, arguments) = prepare(
		Query::select()
			.columns(FAMILY_COLUMNS)
			.from(Alias::new(FAMILIES))
			.and_where(Expr::col(Alias::new("family_id").into_iden()).eq(family_id.as_str()))
			.lock_exclusive()
			.take(),
	)?;
	let family: Option<FamilyRow> = sqlx::query_as_with(&sql, arguments)
		.fetch_optional(&mut **tx)
		.await
		.map_err(|e| e.to_string())?;
	let Some(family) = family else {
		return Ok(None);
	};
	let (sql, arguments) = prepare(
		Query::select()
			.columns(REFRESH_TOKEN_COLUMNS)
			.from(Alias::new(REFRESH_TOKENS))
			.and_where(Expr::col(Alias::new("digest").into_iden()).eq(digest))
			.lock_exclusive()
			.take(),
	)?;
	let token: Option<RefreshTokenRow> = sqlx::query_as_with(&sql, arguments)
		.fetch_optional(&mut **tx)
		.await
		.map_err(|e| e.to_string())?;
	Ok(token.map(|token| (refresh_token_from_row(token), family_from_row(family))))
}

/// Mark one family revoked and revoke every access token issued from it.
async fn revoke_family(tx: &mut Transaction<'_, Postgres>, family_id: &str) -> Result<(), String> {
	let prepared = update_flag(FAMILIES, "revoked", "family_id", family_id)?;
	execute(tx, prepared).await?;
	let prepared = update_flag("oauth_server_tokens", "revoked", "family_id", family_id)?;
	execute(tx, prepared).await.map(drop)
}

/// Revoke the families started by a code, and the access tokens issued from them.
async fn revoke_code_families(
	tx: &mut Transaction<'_, Postgres>,
	code_digest: &str,
) -> Result<(), String> {
	let prepared = update_flag(FAMILIES, "revoked", "code_digest", code_digest)?;
	execute(tx, prepared).await?;
	let mut family_ids = Query::select();
	family_ids
		.column(Alias::new("family_id"))
		.from(Alias::new(FAMILIES))
		.and_where(Expr::col(Alias::new("code_digest").into_iden()).eq(code_digest));
	let prepared = prepare(
		Query::update()
			.table(Alias::new("oauth_server_tokens"))
			.value(Alias::new("revoked"), true)
			.and_where(Expr::col(Alias::new("family_id").into_iden()).in_subquery(family_ids))
			.take(),
	)?;
	execute(tx, prepared).await.map(drop)
}

/// Mark the codes matching `filter` redeemed and replayed, so a later exchange is
/// refused and revokes anything it would have issued.
async fn invalidate_codes(
	tx: &mut Transaction<'_, Postgres>,
	filter: reinhardt_query::SimpleExpr,
) -> Result<(), String> {
	let prepared = prepare(
		Query::update()
			.table(Alias::new("oauth_server_codes"))
			.value(Alias::new("redeemed"), true)
			.value(Alias::new("replayed"), true)
			.and_where(filter)
			.take(),
	)?;
	execute(tx, prepared).await.map(drop)
}

/// Revoke the token families of one owner (`client_id` or `user_id`).
async fn revoke_owner_families(
	tx: &mut Transaction<'_, Postgres>,
	owner_column: &'static str,
	owner: &str,
) -> Result<(), String> {
	let prepared = update_flag(FAMILIES, "revoked", owner_column, owner)?;
	execute(tx, prepared).await.map(drop)
}
async fn lock_device_authorization(
	tx: &mut Transaction<'_, Postgres>,
	column: &'static str,
	value: &str,
) -> Result<Option<StoredDeviceAuthorization>, String> {
	let (sql, arguments) = prepare(
		Query::select()
			.column(Alias::new("payload"))
			.from(Alias::new(DEVICE_TABLE))
			.and_where(Expr::col(Alias::new(column).into_iden()).eq(value))
			.lock_exclusive()
			.take(),
	)?;
	let row: Option<(Json<StoredDeviceAuthorization>,)> = sqlx::query_as_with(&sql, arguments)
		.fetch_optional(&mut **tx)
		.await
		.map_err(|e| e.to_string())?;
	Ok(row.map(|(Json(record),)| record))
}
async fn save_device_authorization(
	tx: &mut Transaction<'_, Postgres>,
	record: &StoredDeviceAuthorization,
) -> Result<(), String> {
	let (sql, arguments) = prepare(
		Query::update()
			.table(Alias::new(DEVICE_TABLE))
			.value(Alias::new("payload"), json_value(record)?)
			.and_where(
				Expr::col(Alias::new("device_code_digest").into_iden())
					.eq(record.device_code_digest.as_str()),
			)
			.take(),
	)?;
	sqlx::query_with(&sql, arguments)
		.execute(&mut **tx)
		.await
		.map_err(|e| e.to_string())?;
	Ok(())
}
/// Atomically increments the persistent revocation generation of `client_id`
/// inside `tx`, creating the row if this is the first revocation for that client.
async fn bump_client_revocation_generation(
	tx: &mut Transaction<'_, Postgres>,
	client_id: &str,
) -> Result<(), String> {
	let prepared = prepare(
		Query::insert()
			.into_table(Alias::new(CLIENT_REVOCATIONS))
			.columns(["client_id", "generation"])
			.values(vec![client_id.into(), 0_i64.into()])?
			.on_conflict(OnConflict::column("client_id").do_nothing())
			.take(),
	)?;
	execute(tx, prepared).await?;
	let (sql, arguments) = prepare(
		Query::select()
			.column(Alias::new("generation"))
			.from(Alias::new(CLIENT_REVOCATIONS))
			.and_where(Expr::col(Alias::new("client_id").into_iden()).eq(client_id))
			.lock_exclusive()
			.take(),
	)?;
	let (current,): (i64,) = sqlx::query_as_with(&sql, arguments)
		.fetch_one(&mut **tx)
		.await
		.map_err(|e| e.to_string())?;
	let next = current
		.checked_add(1)
		.ok_or_else(|| "client revocation generation overflow".to_owned())?;
	let prepared = prepare(
		Query::update()
			.table(Alias::new(CLIENT_REVOCATIONS))
			.value(Alias::new("generation"), next)
			.and_where(Expr::col(Alias::new("client_id").into_iden()).eq(client_id))
			.take(),
	)?;
	execute(tx, prepared).await?;
	Ok(())
}

/// Lock the Device Authorizations matching `filter` and invalidate them.
/// With `only_approved`, records in any other state are left untouched.
async fn invalidate_device_authorizations(
	tx: &mut Transaction<'_, Postgres>,
	filter: reinhardt_query::SimpleExpr,
	only_approved: bool,
) -> Result<(), String> {
	let (sql, arguments) = prepare(
		Query::select()
			.column(Alias::new("payload"))
			.from(Alias::new(DEVICE_TABLE))
			.and_where(filter)
			.lock_exclusive()
			.take(),
	)?;
	let rows: Vec<(Json<StoredDeviceAuthorization>,)> = sqlx::query_as_with(&sql, arguments)
		.fetch_all(&mut **tx)
		.await
		.map_err(|e| e.to_string())?;
	for (Json(mut record),) in rows {
		if only_approved && record.status != DeviceAuthorizationStatus::Approved {
			continue;
		}
		if record.invalidate() {
			save_device_authorization(tx, &record).await?;
		}
	}
	Ok(())
}
async fn read_device_authorization(
	pool: &PgPool,
	column: &'static str,
	value: &str,
) -> Result<Option<StoredDeviceAuthorization>, String> {
	let (sql, arguments) = prepare(
		Query::select()
			.column(Alias::new("payload"))
			.from(Alias::new(DEVICE_TABLE))
			.and_where(Expr::col(Alias::new(column).into_iden()).eq(value))
			.take(),
	)?;
	let row: Option<(Json<StoredDeviceAuthorization>,)> = sqlx::query_as_with(&sql, arguments)
		.fetch_optional(pool)
		.await
		.map_err(|e| e.to_string())?;
	Ok(row.map(|(Json(record),)| record))
}
async fn revoke_device_token(
	tx: &mut Transaction<'_, Postgres>,
	record: &StoredDeviceAuthorization,
) -> Result<(), String> {
	if let Some(token_digest) = &record.token_digest {
		let (sql, arguments) =
			update_flag("oauth_server_tokens", "revoked", "digest", token_digest)?;
		sqlx::query_with(&sql, arguments)
			.execute(&mut **tx)
			.await
			.map_err(|e| e.to_string())?;
	}
	Ok(())
}

#[async_trait]
impl OAuthServerStore for PostgresOAuthStore {
	async fn put_client(&self, client: ClientRegistration) -> Result<(), String> {
		let (sql, arguments) = prepare(
			Query::insert()
				.into_table(Alias::new("oauth_server_clients"))
				.columns(["client_id", "payload"])
				.values(vec![client.client_id.clone().into(), json_value(&client)?])?
				.on_conflict(OnConflict::column("client_id").update_columns(["payload"]))
				.take(),
		)?;
		sqlx::query_with(&sql, arguments)
			.execute(&self.pool)
			.await
			.map_err(|e| e.to_string())?;
		Ok(())
	}
	async fn insert_client_if_absent(&self, client: ClientRegistration) -> Result<bool, String> {
		let (sql, arguments) = prepare(
			Query::insert()
				.into_table(Alias::new("oauth_server_clients"))
				.columns(["client_id", "payload"])
				.values(vec![client.client_id.clone().into(), json_value(&client)?])?
				.on_conflict(OnConflict::column("client_id").do_nothing())
				.take(),
		)?;
		let result = sqlx::query_with(&sql, arguments)
			.execute(&self.pool)
			.await
			.map_err(|e| e.to_string())?;
		Ok(result.rows_affected() == 1)
	}
	async fn compare_and_swap_client(
		&self,
		expected: &ClientRegistration,
		replacement: ClientRegistration,
	) -> Result<bool, String> {
		if replacement.client_id != expected.client_id {
			return Err("client identity cannot change".to_owned());
		}
		let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
		let (sql, arguments) = prepare(
			Query::select()
				.column(Alias::new("payload"))
				.from(Alias::new("oauth_server_clients"))
				.and_where(
					Expr::col(Alias::new("client_id").into_iden()).eq(expected.client_id.as_str()),
				)
				.lock_exclusive()
				.take(),
		)?;
		let row: Option<(Json<ClientRegistration>,)> = sqlx::query_as_with(&sql, arguments)
			.fetch_optional(&mut *tx)
			.await
			.map_err(|e| e.to_string())?;
		if row.as_ref().map(|(Json(client),)| client) != Some(expected) {
			return Ok(false);
		}
		let (sql, arguments) = prepare(
			Query::update()
				.table(Alias::new("oauth_server_clients"))
				.value(Alias::new("payload"), json_value(&replacement)?)
				.and_where(
					Expr::col(Alias::new("client_id").into_iden()).eq(expected.client_id.as_str()),
				)
				.take(),
		)?;
		sqlx::query_with(&sql, arguments)
			.execute(&mut *tx)
			.await
			.map_err(|e| e.to_string())?;
		tx.commit().await.map_err(|e| e.to_string())?;
		Ok(true)
	}
	async fn disable_client(&self, id: &str) -> Result<Option<u64>, String> {
		let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
		let (sql, arguments) = prepare(
			Query::select()
				.column(Alias::new("payload"))
				.from(Alias::new("oauth_server_clients"))
				.and_where(Expr::col(Alias::new("client_id").into_iden()).eq(id))
				.lock_exclusive()
				.take(),
		)?;
		let row: Option<(Json<ClientRegistration>,)> = sqlx::query_as_with(&sql, arguments)
			.fetch_optional(&mut *tx)
			.await
			.map_err(|e| e.to_string())?;
		let Some((Json(mut client),)) = row else {
			return Ok(None);
		};
		client.enabled = false;
		let (sql, arguments) = prepare(
			Query::update()
				.table(Alias::new("oauth_server_clients"))
				.value(Alias::new("payload"), json_value(&client)?)
				.and_where(Expr::col(Alias::new("client_id").into_iden()).eq(id))
				.take(),
		)?;
		sqlx::query_with(&sql, arguments)
			.execute(&mut *tx)
			.await
			.map_err(|e| e.to_string())?;
		bump_client_revocation_generation(&mut tx, id).await?;
		let (sql, arguments) = prepare(
			Query::delete()
				.from_table(Alias::new("oauth_server_pending"))
				.and_where(json_text_path(&["request", "client_id"]).eq(id))
				.take(),
		)?;
		sqlx::query_with(&sql, arguments)
			.execute(&mut *tx)
			.await
			.map_err(|e| e.to_string())?;
		let (sql, arguments) = prepare(
			Query::update()
				.table(Alias::new("oauth_server_codes"))
				.value(Alias::new("redeemed"), true)
				.value(Alias::new("replayed"), true)
				.and_where(Expr::col(Alias::new("client_id").into_iden()).eq(id))
				.take(),
		)?;
		sqlx::query_with(&sql, arguments)
			.execute(&mut *tx)
			.await
			.map_err(|e| e.to_string())?;
		revoke_owner_families(&mut tx, "client_id", id).await?;
		invalidate_device_authorizations(
			&mut tx,
			Expr::col(Alias::new("client_id").into_iden()).eq(id),
			false,
		)
		.await?;
		let (sql, arguments) = prepare(
			Query::update()
				.table(Alias::new("oauth_server_tokens"))
				.value(Alias::new("revoked"), true)
				.and_where(Expr::col(Alias::new("client_id").into_iden()).eq(id))
				.and_where(Expr::col("revoked").not())
				.take(),
		)?;
		let result = sqlx::query_with(&sql, arguments)
			.execute(&mut *tx)
			.await
			.map_err(|e| e.to_string())?;
		tx.commit().await.map_err(|e| e.to_string())?;
		Ok(Some(result.rows_affected()))
	}
	async fn client(&self, id: &str) -> Result<Option<ClientRegistration>, String> {
		let (sql, arguments) = prepare(
			Query::select()
				.column(Alias::new("payload"))
				.from(Alias::new("oauth_server_clients"))
				.and_where(Expr::col(Alias::new("client_id").into_iden()).eq(id))
				.take(),
		)?;
		let row: Option<(Json<ClientRegistration>,)> = sqlx::query_as_with(&sql, arguments)
			.fetch_optional(&self.pool)
			.await
			.map_err(|e| e.to_string())?;
		Ok(row.map(|(Json(client),)| client))
	}
	async fn public_client_for_origin(
		&self,
		origin: &str,
	) -> Result<Option<ClientRegistration>, String> {
		let (sql, arguments) = prepare(
			Query::select()
				.column(Alias::new("payload"))
				.from(Alias::new("oauth_server_clients"))
				.and_where(json_text_path(&["kind"]).eq("Public"))
				.and_where(json_text_path(&["enabled"]).eq("true"))
				.and_where(reinhardt_query::SimpleExpr::Binary(
					Box::new(Expr::col("payload").binary(
						reinhardt_query::BinOper::PgOperator(
							reinhardt_query::types::PgBinOper::JsonGetByIndex,
						),
						Expr::val("browser_origins").into_simple_expr(),
					)),
					reinhardt_query::BinOper::PgOperator(
						reinhardt_query::types::PgBinOper::Contains,
					),
					Box::new(Expr::val(serde_json::json!([origin])).into_simple_expr()),
				))
				.limit(1)
				.take(),
		)?;
		let row: Option<(Json<ClientRegistration>,)> = sqlx::query_as_with(&sql, arguments)
			.fetch_optional(&self.pool)
			.await
			.map_err(|e| e.to_string())?;
		Ok(row.map(|(Json(client),)| client))
	}
	async fn put_resource(&self, resource: ResourceRegistration) -> Result<(), String> {
		let (sql, arguments) = prepare(
			Query::insert()
				.into_table(Alias::new("oauth_server_resources"))
				.columns(["resource_id", "payload"])
				.values(vec![
					resource.resource_id.clone().into(),
					json_value(&resource)?,
				])?
				.on_conflict(OnConflict::column("resource_id").update_columns(["payload"]))
				.take(),
		)?;
		sqlx::query_with(&sql, arguments)
			.execute(&self.pool)
			.await
			.map_err(|e| e.to_string())?;
		Ok(())
	}
	async fn insert_resource_if_absent(
		&self,
		resource: ResourceRegistration,
	) -> Result<bool, String> {
		let (sql, arguments) = prepare(
			Query::insert()
				.into_table(Alias::new("oauth_server_resources"))
				.columns(["resource_id", "payload"])
				.values(vec![
					resource.resource_id.clone().into(),
					json_value(&resource)?,
				])?
				.on_conflict(OnConflict::column("resource_id").do_nothing())
				.take(),
		)?;
		let result = sqlx::query_with(&sql, arguments)
			.execute(&self.pool)
			.await
			.map_err(|e| e.to_string())?;
		Ok(result.rows_affected() == 1)
	}
	async fn compare_and_swap_resource(
		&self,
		expected: &ResourceRegistration,
		replacement: ResourceRegistration,
	) -> Result<bool, String> {
		if replacement.resource_id != expected.resource_id
			|| replacement.audience != expected.audience
		{
			return Err("resource identity cannot change".to_owned());
		}
		let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
		let (sql, arguments) = prepare(
			Query::select()
				.column(Alias::new("payload"))
				.from(Alias::new("oauth_server_resources"))
				.and_where(
					Expr::col(Alias::new("resource_id").into_iden())
						.eq(expected.resource_id.as_str()),
				)
				.lock_exclusive()
				.take(),
		)?;
		let row: Option<(Json<ResourceRegistration>,)> = sqlx::query_as_with(&sql, arguments)
			.fetch_optional(&mut *tx)
			.await
			.map_err(|e| e.to_string())?;
		if row.as_ref().map(|(Json(client),)| client) != Some(expected) {
			return Ok(false);
		}
		let (sql, arguments) = prepare(
			Query::update()
				.table(Alias::new("oauth_server_resources"))
				.value(Alias::new("payload"), json_value(&replacement)?)
				.and_where(
					Expr::col(Alias::new("resource_id").into_iden())
						.eq(expected.resource_id.as_str()),
				)
				.take(),
		)?;
		sqlx::query_with(&sql, arguments)
			.execute(&mut *tx)
			.await
			.map_err(|e| e.to_string())?;
		tx.commit().await.map_err(|e| e.to_string())?;
		Ok(true)
	}
	async fn resource(&self, id: &str) -> Result<Option<ResourceRegistration>, String> {
		let (sql, arguments) = prepare(
			Query::select()
				.column(Alias::new("payload"))
				.from(Alias::new("oauth_server_resources"))
				.and_where(Expr::col(Alias::new("resource_id").into_iden()).eq(id))
				.take(),
		)?;
		let row: Option<(Json<ResourceRegistration>,)> = sqlx::query_as_with(&sql, arguments)
			.fetch_optional(&self.pool)
			.await
			.map_err(|e| e.to_string())?;
		Ok(row.map(|(Json(resource),)| resource))
	}
	async fn resource_for_audience(
		&self,
		audience: &str,
	) -> Result<Option<ResourceRegistration>, String> {
		let (sql, arguments) = prepare(
			Query::select()
				.column(Alias::new("payload"))
				.from(Alias::new("oauth_server_resources"))
				.and_where(json_text_path(&["audience"]).eq(audience))
				.take(),
		)?;
		let row: Option<(Json<ResourceRegistration>,)> = sqlx::query_as_with(&sql, arguments)
			.fetch_optional(&self.pool)
			.await
			.map_err(|e| e.to_string())?;
		Ok(row.map(|(Json(resource),)| resource))
	}
	async fn put_pending(&self, id: &str, pending: PendingRecord) -> Result<(), String> {
		let (sql, arguments) = prepare(
			Query::insert()
				.into_table(Alias::new("oauth_server_pending"))
				.columns(["id", "payload", "expires_at"])
				.values(vec![
					id.into(),
					json_value(&pending)?,
					pending.expires_at.into(),
				])?
				.take(),
		)?;
		sqlx::query_with(&sql, arguments)
			.execute(&self.pool)
			.await
			.map_err(|e| e.to_string())?;
		Ok(())
	}
	async fn client_revocation_generation(&self, client_id: &str) -> Result<i64, String> {
		let (sql, arguments) = prepare(
			Query::select()
				.column(Alias::new("generation"))
				.from(Alias::new(CLIENT_REVOCATIONS))
				.and_where(Expr::col(Alias::new("client_id").into_iden()).eq(client_id))
				.take(),
		)?;
		let row: Option<(i64,)> = sqlx::query_as_with(&sql, arguments)
			.fetch_optional(&self.pool)
			.await
			.map_err(|e| e.to_string())?;
		Ok(row.map_or(0, |(generation,)| generation))
	}
	async fn put_pending_if_generation(
		&self,
		id: &str,
		pending: PendingRecord,
		expected_generation: i64,
	) -> Result<bool, String> {
		let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
		let client_id = pending.request.client_id.as_str();
		// Ensure a generation row exists so `SELECT ... FOR SHARE` always acquires a
		// row lock that serializes against a concurrent first `revoke_client`.
		let prepared = prepare(
			Query::insert()
				.into_table(Alias::new(CLIENT_REVOCATIONS))
				.columns(["client_id", "generation"])
				.values(vec![client_id.into(), 0_i64.into()])?
				.on_conflict(OnConflict::column("client_id").do_nothing())
				.take(),
		)?;
		execute(&mut tx, prepared).await?;
		let (sql, arguments) = prepare(
			Query::select()
				.column(Alias::new("generation"))
				.from(Alias::new(CLIENT_REVOCATIONS))
				.and_where(Expr::col(Alias::new("client_id").into_iden()).eq(client_id))
				.lock_shared()
				.take(),
		)?;
		let row: Option<(i64,)> = sqlx::query_as_with(&sql, arguments)
			.fetch_optional(&mut *tx)
			.await
			.map_err(|e| e.to_string())?;
		if row.map_or(0, |(generation,)| generation) != expected_generation {
			return Ok(false);
		}
		let prepared = prepare(
			Query::insert()
				.into_table(Alias::new("oauth_server_pending"))
				.columns(["id", "payload", "expires_at"])
				.values(vec![
					id.into(),
					json_value(&pending)?,
					pending.expires_at.into(),
				])?
				.take(),
		)?;
		execute(&mut tx, prepared).await?;
		tx.commit().await.map_err(|e| e.to_string())?;
		Ok(true)
	}
	async fn pending(&self, id: &str) -> Result<Option<PendingRecord>, String> {
		let (sql, arguments) = prepare(
			Query::select()
				.column(Alias::new("payload"))
				.from(Alias::new("oauth_server_pending"))
				.and_where(Expr::col(Alias::new("id").into_iden()).eq(id))
				.take(),
		)?;
		let row: Option<(Json<PendingRecord>,)> = sqlx::query_as_with(&sql, arguments)
			.fetch_optional(&self.pool)
			.await
			.map_err(|e| e.to_string())?;
		Ok(row.map(|(Json(pending),)| pending))
	}
	async fn complete_pending(&self, request: AuthorizationCommit<'_>) -> Result<bool, String> {
		let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
		let committed = self
			.complete_pending_in_transaction(&mut tx, request)
			.await?;
		if committed {
			tx.commit().await.map_err(|e| e.to_string())?;
		}
		Ok(committed)
	}
	async fn complete_pending_in_transaction(
		&self,
		tx: &mut Transaction<'_, Postgres>,
		request: AuthorizationCommit<'_>,
	) -> Result<bool, String> {
		let id = &request.pending.request.id;
		let (sql, arguments) = prepare(
			Query::select()
				.column(Alias::new("payload"))
				.from(Alias::new("oauth_server_pending"))
				.and_where(Expr::col(Alias::new("id").into_iden()).eq(id.as_str()))
				.lock_exclusive()
				.take(),
		)?;
		let row: Option<(Json<PendingRecord>,)> = sqlx::query_as_with(&sql, arguments)
			.fetch_optional(&mut **tx)
			.await
			.map_err(|e| e.to_string())?;
		if row.as_ref().map(|(Json(pending),)| pending) != Some(request.pending)
			|| !request.is_valid()
		{
			return Ok(false);
		}
		if let Some(code) = request.code {
			insert_code(tx, code).await?;
		}
		let (sql, arguments) = prepare(
			Query::delete()
				.from_table(Alias::new("oauth_server_pending"))
				.and_where(Expr::col(Alias::new("id").into_iden()).eq(id.as_str()))
				.take(),
		)?;
		sqlx::query_with(&sql, arguments)
			.execute(&mut **tx)
			.await
			.map_err(|e| e.to_string())?;
		Ok(true)
	}
	async fn take_pending(
		&self,
		id: &str,
		session_digest: &str,
		oidc: bool,
		now: i64,
	) -> Result<Option<PendingRecord>, String> {
		let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
		let (select_sql, select_arguments) = prepare(
			Query::select()
				.column(Alias::new("payload"))
				.from(Alias::new("oauth_server_pending"))
				.and_where(Expr::col(Alias::new("id").into_iden()).eq(id))
				.lock_exclusive()
				.take(),
		)?;
		let row: Option<(Json<PendingRecord>,)> =
			sqlx::query_as_with(&select_sql, select_arguments)
				.fetch_optional(&mut *tx)
				.await
				.map_err(|e| e.to_string())?;
		let Some((Json(pending),)) = row else {
			return Ok(None);
		};
		if pending.session_digest != session_digest
			|| pending.oidc != oidc
			|| pending.expires_at <= now
		{
			return Ok(None);
		}
		let (sql, arguments) = prepare(
			Query::delete()
				.from_table(Alias::new("oauth_server_pending"))
				.and_where(Expr::col(Alias::new("id").into_iden()).eq(id))
				.returning(["payload"])
				.take(),
		)?;
		sqlx::query_with(&sql, arguments)
			.execute(&mut *tx)
			.await
			.map_err(|e| e.to_string())?;
		tx.commit().await.map_err(|e| e.to_string())?;
		Ok(Some(pending))
	}
	async fn put_code(&self, code: StoredCode) -> Result<(), String> {
		let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
		insert_code(&mut tx, &code).await?;
		tx.commit().await.map_err(|e| e.to_string())
	}
	async fn code(&self, digest: &str) -> Result<Option<StoredCode>, String> {
		let (sql, arguments) = prepare(
			Query::select()
				.column(Alias::new("payload"))
				.from(Alias::new("oauth_server_codes"))
				.and_where(Expr::col(Alias::new("digest").into_iden()).eq(digest))
				.take(),
		)?;
		let row: Option<(Json<StoredCode>,)> = sqlx::query_as_with(&sql, arguments)
			.fetch_optional(&self.pool)
			.await
			.map_err(|e| e.to_string())?;
		Ok(row.map(|(Json(code),)| code))
	}
	async fn inspect_code_for_exchange(
		&self,
		request: CodeInspection<'_>,
	) -> Result<Option<StoredCode>, String> {
		let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
		let (sql, arguments) = prepare(
			Query::select()
				.columns(["payload", "redeemed", "expires_at"])
				.from(Alias::new("oauth_server_codes"))
				.and_where(Expr::col(Alias::new("digest").into_iden()).eq(request.digest))
				.lock_exclusive()
				.take(),
		)?;
		let row: Option<(Json<StoredCode>, bool, i64)> = sqlx::query_as_with(&sql, arguments)
			.fetch_optional(&mut *tx)
			.await
			.map_err(|e| e.to_string())?;
		let Some((Json(code), redeemed, expiry)) = row else {
			return Ok(None);
		};
		if !request.matches(&code) {
			return Ok(None);
		}
		if redeemed {
			let (sql, arguments) =
				update_flag("oauth_server_codes", "replayed", "digest", request.digest)?;
			sqlx::query_with(&sql, arguments)
				.execute(&mut *tx)
				.await
				.map_err(|e| e.to_string())?;
			let (sql, arguments) = update_flag(
				"oauth_server_tokens",
				"revoked",
				"code_digest",
				request.digest,
			)?;
			sqlx::query_with(&sql, arguments)
				.execute(&mut *tx)
				.await
				.map_err(|e| e.to_string())?;
			revoke_code_families(&mut tx, request.digest).await?;
			tx.commit().await.map_err(|e| e.to_string())?;
			return Ok(None);
		}
		Ok((expiry > request.now).then_some(code))
	}
	async fn redeem_code_and_store_token(
		&self,
		request: CodeRedemptionRequest<'_>,
	) -> Result<CodeRedemption, String> {
		self.redeem_code(request, None).await
	}
	async fn put_token(&self, token: StoredToken) -> Result<(), String> {
		if token.code_digest.is_some() {
			return Err("code-linked tokens require atomic redemption".to_owned());
		}
		let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
		insert_token(&mut tx, &token).await?;
		tx.commit().await.map_err(|e| e.to_string())?;
		Ok(())
	}
	async fn token(&self, digest: &str) -> Result<Option<StoredToken>, String> {
		let (sql, arguments) = prepare(
			Query::select()
				.columns(["payload", "revoked"])
				.from(Alias::new("oauth_server_tokens"))
				.and_where(Expr::col(Alias::new("digest").into_iden()).eq(digest))
				.take(),
		)?;
		let row: Option<(Json<StoredToken>, bool)> = sqlx::query_as_with(&sql, arguments)
			.fetch_optional(&self.pool)
			.await
			.map_err(|e| e.to_string())?;
		Ok(row.map(|(Json(mut token), revoked)| {
			token.revoked = revoked;
			token
		}))
	}
	async fn revoke_token(&self, digest: &str, client_id: &str) -> Result<(), String> {
		let (sql, arguments) = prepare(
			Query::update()
				.table(Alias::new("oauth_server_tokens"))
				.value(Alias::new("revoked"), true)
				.and_where(Expr::col(Alias::new("digest").into_iden()).eq(digest))
				.and_where(Expr::col(Alias::new("client_id").into_iden()).eq(client_id))
				.take(),
		)?;
		sqlx::query_with(&sql, arguments)
			.execute(&self.pool)
			.await
			.map_err(|e| e.to_string())?;
		Ok(())
	}
	async fn revoke_user(&self, user_id: &str) -> Result<u64, String> {
		let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
		let (sql, arguments) = prepare(
			Query::update()
				.table(Alias::new("oauth_server_codes"))
				.value(Alias::new("redeemed"), true)
				.value(Alias::new("replayed"), true)
				.and_where(json_text_path(&["user_id"]).eq(user_id))
				.take(),
		)?;
		sqlx::query_with(&sql, arguments)
			.execute(&mut *tx)
			.await
			.map_err(|e| e.to_string())?;
		revoke_owner_families(&mut tx, "user_id", user_id).await?;
		invalidate_device_authorizations(&mut tx, json_text_path(&["user_id"]).eq(user_id), true)
			.await?;
		let (sql, arguments) = prepare(
			Query::update()
				.table(Alias::new("oauth_server_tokens"))
				.value(Alias::new("revoked"), true)
				.and_where(Expr::col(Alias::new("user_id").into_iden()).eq(user_id))
				.and_where(Expr::col(Alias::new("revoked").into_iden()).eq(false))
				.take(),
		)?;
		let result = sqlx::query_with(&sql, arguments)
			.execute(&mut *tx)
			.await
			.map_err(|e| e.to_string())?;
		tx.commit().await.map_err(|e| e.to_string())?;
		Ok(result.rows_affected())
	}
	async fn retire_user(&self, user_id: &str) -> Result<(), String> {
		let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
		let (sql, arguments) = prepare(
			Query::update()
				.table(Alias::new("oauth_server_codes"))
				.value(Alias::new("redeemed"), true)
				.value(Alias::new("replayed"), true)
				.and_where(json_text_path(&["user_id"]).eq(user_id))
				.take(),
		)?;
		sqlx::query_with(&sql, arguments)
			.execute(&mut *tx)
			.await
			.map_err(|e| e.to_string())?;
		revoke_owner_families(&mut tx, "user_id", user_id).await?;
		invalidate_device_authorizations(&mut tx, json_text_path(&["user_id"]).eq(user_id), true)
			.await?;
		let (sql, arguments) = prepare(
			Query::update()
				.table(Alias::new("oauth_server_tokens"))
				.value(Alias::new("revoked"), true)
				.and_where(Expr::col(Alias::new("user_id").into_iden()).eq(user_id))
				.take(),
		)?;
		sqlx::query_with(&sql, arguments)
			.execute(&mut *tx)
			.await
			.map_err(|e| e.to_string())?;
		tx.commit().await.map_err(|e| e.to_string())?;
		Ok(())
	}
	async fn revoke_client(&self, client_id: &str) -> Result<u64, String> {
		let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
		let client = || Expr::col(Alias::new("client_id").into_iden()).eq(client_id);
		bump_client_revocation_generation(&mut tx, client_id).await?;
		let prepared = prepare(
			Query::delete()
				.from_table(Alias::new("oauth_server_pending"))
				.and_where(json_text_path(&["request", "client_id"]).eq(client_id))
				.take(),
		)?;
		execute(&mut tx, prepared).await?;
		invalidate_codes(&mut tx, client()).await?;
		revoke_owner_families(&mut tx, "client_id", client_id).await?;
		invalidate_device_authorizations(&mut tx, client(), false).await?;
		let (sql, arguments) = prepare(
			Query::update()
				.table(Alias::new("oauth_server_tokens"))
				.value(Alias::new("revoked"), true)
				.and_where(Expr::col(Alias::new("client_id").into_iden()).eq(client_id))
				.and_where(Expr::col(Alias::new("revoked").into_iden()).eq(false))
				.take(),
		)?;
		let revoked = execute(&mut tx, (sql, arguments)).await?;
		tx.commit().await.map_err(|e| e.to_string())?;
		Ok(revoked)
	}
	async fn authorized_clients(
		&self,
		user_id: &str,
		now: i64,
	) -> Result<Vec<AuthorizedClient>, String> {
		let mut tx = self
			.pool
			.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY")
			.await
			.map_err(|e| e.to_string())?;
		let mut live_refresh = Query::select();
		live_refresh
			.expr(Expr::val(1_i32).into_simple_expr())
			.from(Alias::new(REFRESH_TOKENS))
			.and_where(
				Expr::col((Alias::new(REFRESH_TOKENS), Alias::new("family_id")))
					.eq(Expr::col((Alias::new(FAMILIES), Alias::new("family_id")))),
			)
			.and_where(Expr::col((Alias::new(REFRESH_TOKENS), Alias::new("rotated"))).eq(false))
			.and_where(
				Expr::col((Alias::new(REFRESH_TOKENS), Alias::new("idle_expires_at"))).gt(now),
			);
		let live_families = Expr::col((Alias::new(FAMILIES), Alias::new("user_id")))
			.eq(user_id)
			.and(Expr::col((Alias::new(FAMILIES), Alias::new("revoked"))).eq(false))
			.and(Expr::col((Alias::new(FAMILIES), Alias::new("absolute_expires_at"))).gt(now))
			.and(Expr::exists(live_refresh).into_simple_expr());
		let (sql, arguments) = prepare(
			Query::select()
				.columns(FAMILY_COLUMNS)
				.from(Alias::new(FAMILIES))
				.and_where(live_families)
				.take(),
		)?;
		let families: Vec<FamilyRow> = sqlx::query_as_with(&sql, arguments)
			.fetch_all(&mut *tx)
			.await
			.map_err(|e| e.to_string())?;
		let families: Vec<StoredTokenFamily> = families.into_iter().map(family_from_row).collect();
		let (sql, arguments) = prepare(
			Query::select()
				.column(Alias::new("payload"))
				.from(Alias::new("oauth_server_tokens"))
				.and_where(Expr::col(Alias::new("user_id").into_iden()).eq(user_id))
				.and_where(Expr::col(Alias::new("revoked").into_iden()).eq(false))
				.and_where(Expr::col(Alias::new("expires_at").into_iden()).gt(now))
				.take(),
		)?;
		let tokens: Vec<(Json<StoredToken>,)> = sqlx::query_as_with(&sql, arguments)
			.fetch_all(&mut *tx)
			.await
			.map_err(|e| e.to_string())?;
		let tokens: Vec<StoredToken> = tokens.into_iter().map(|(Json(token),)| token).collect();
		let live_family_ids: std::collections::HashSet<&str> =
			families.iter().map(|f| f.family_id.as_str()).collect();
		let refreshes: Vec<StoredRefreshToken> = if families.is_empty() {
			Vec::new()
		} else {
			let (sql, arguments) = prepare(
				Query::select()
					.columns(REFRESH_TOKEN_COLUMNS)
					.from(Alias::new(REFRESH_TOKENS))
					.and_where(
						Expr::col(Alias::new("family_id").into_iden())
							.is_in(families.iter().map(|f| Expr::val(f.family_id.as_str()))),
					)
					.and_where(Expr::col(Alias::new("parent_digest").into_iden()).is_not_null())
					.take(),
			)?;
			let rows: Vec<RefreshTokenRow> = sqlx::query_as_with(&sql, arguments)
				.fetch_all(&mut *tx)
				.await
				.map_err(|e| e.to_string())?;
			rows.into_iter().map(refresh_token_from_row).collect()
		};
		let orphan_family_ids: Vec<&str> = tokens
			.iter()
			.filter_map(|t| t.family_id.as_deref())
			.filter(|fid| !live_family_ids.contains(fid))
			.collect::<std::collections::HashSet<_>>()
			.into_iter()
			.collect();
		let expired_family_created_at: std::collections::HashMap<String, i64> =
			if orphan_family_ids.is_empty() {
				std::collections::HashMap::new()
			} else {
				let (sql, arguments) = prepare(
					Query::select()
						.columns([Alias::new("family_id"), Alias::new("created_at")])
						.from(Alias::new(FAMILIES))
						.and_where(
							Expr::col(Alias::new("family_id").into_iden())
								.is_in(orphan_family_ids.iter().map(|id| Expr::val(*id))),
						)
						.take(),
				)?;
				let rows: Vec<(String, i64)> = sqlx::query_as_with(&sql, arguments)
					.fetch_all(&mut *tx)
					.await
					.map_err(|e| e.to_string())?;
				rows.into_iter().collect()
			};
		tx.commit().await.map_err(|e| e.to_string())?;
		Ok(summarize_authorized_clients(
			&families,
			&tokens,
			&refreshes,
			&expired_family_created_at,
		))
	}
	async fn revoke_authorization(&self, user_id: &str, client_id: &str) -> Result<u64, String> {
		let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
		let client = || Expr::col(Alias::new("client_id").into_iden()).eq(client_id);
		invalidate_codes(
			&mut tx,
			client().and(json_text_path(&["user_id"]).eq(user_id)),
		)
		.await?;
		let prepared = prepare(
			Query::update()
				.table(Alias::new(FAMILIES))
				.value(Alias::new("revoked"), true)
				.and_where(client())
				.and_where(Expr::col(Alias::new("user_id").into_iden()).eq(user_id))
				.take(),
		)?;
		execute(&mut tx, prepared).await?;
		invalidate_device_authorizations(
			&mut tx,
			client().and(json_text_path(&["user_id"]).eq(user_id)),
			true,
		)
		.await?;
		let prepared = prepare(
			Query::update()
				.table(Alias::new("oauth_server_tokens"))
				.value(Alias::new("revoked"), true)
				.and_where(client())
				.and_where(Expr::col(Alias::new("user_id").into_iden()).eq(user_id))
				.and_where(Expr::col(Alias::new("revoked").into_iden()).eq(false))
				.take(),
		)?;
		let revoked = execute(&mut tx, prepared).await?;
		tx.commit().await.map_err(|e| e.to_string())?;
		Ok(revoked)
	}
	async fn redeem_code_and_store_tokens(
		&self,
		request: CodeRedemptionWithRefresh<'_>,
	) -> Result<CodeRedemption, String> {
		let CodeRedemptionWithRefresh {
			redemption,
			family,
			refresh_token,
		} = request;
		self.redeem_code(redemption, Some((&family, &refresh_token)))
			.await
	}
	async fn inspect_refresh_token(
		&self,
		digest: &str,
		client_id: &str,
		now: i64,
	) -> Result<RefreshInspection, String> {
		let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
		let Some((token, family)) = lock_refresh_token(&mut tx, digest).await? else {
			return Ok(RefreshInspection::Invalid);
		};
		if family.revoked || family.absolute_expires_at <= now || family.client_id != client_id {
			return Ok(RefreshInspection::Invalid);
		}
		if token.rotated {
			revoke_family(&mut tx, &family.family_id).await?;
			tx.commit().await.map_err(|e| e.to_string())?;
			return Ok(RefreshInspection::Reused {
				family_id: family.family_id,
			});
		}
		if token.idle_expires_at <= now {
			return Ok(RefreshInspection::Invalid);
		}
		Ok(RefreshInspection::Active(token, family))
	}
	async fn rotate_refresh_token(
		&self,
		request: RefreshRotationRequest<'_>,
	) -> Result<RefreshRotation, String> {
		let RefreshRotationRequest {
			presented_digest,
			client_id,
			now,
			replacement,
			token,
		} = request;
		let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
		let Some((presented, family)) = lock_refresh_token(&mut tx, presented_digest).await? else {
			return Ok(RefreshRotation::Invalid);
		};
		if family.revoked || family.absolute_expires_at <= now || family.client_id != client_id {
			return Ok(RefreshRotation::Invalid);
		}
		if presented.rotated {
			revoke_family(&mut tx, &family.family_id).await?;
			tx.commit().await.map_err(|e| e.to_string())?;
			return Ok(RefreshRotation::Reused {
				family_id: family.family_id,
			});
		}
		if presented.idle_expires_at <= now {
			return Ok(RefreshRotation::Invalid);
		}
		// A replacement that does not extend this exact chain is a caller bug.
		if replacement.family_id != family.family_id
			|| replacement.parent_digest.as_deref() != Some(presented_digest)
			|| replacement.rotated
			|| token.family_id.as_deref() != Some(family.family_id.as_str())
			|| token.client_id != client_id
			|| token.principal != TokenPrincipal::User(family.user_id.clone())
			|| token.audience != family.audience
		{
			return Err("inconsistent refresh token rotation".to_owned());
		}
		let prepared = update_flag(REFRESH_TOKENS, "rotated", "digest", presented_digest)?;
		execute(&mut tx, prepared).await?;
		insert_refresh_token(&mut tx, &replacement).await?;
		insert_token(&mut tx, &token).await?;
		tx.commit().await.map_err(|e| e.to_string())?;
		Ok(RefreshRotation::Rotated)
	}
	async fn revoke_refresh_family(&self, digest: &str, client_id: &str) -> Result<bool, String> {
		let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
		let Some((_, family)) = lock_refresh_token(&mut tx, digest).await? else {
			return Ok(false);
		};
		if family.client_id != client_id {
			return Ok(false);
		}
		revoke_family(&mut tx, &family.family_id).await?;
		tx.commit().await.map_err(|e| e.to_string())?;
		Ok(true)
	}
	async fn insert_device_authorization(
		&self,
		record: StoredDeviceAuthorization,
		now: i64,
	) -> Result<bool, String> {
		let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
		// An expired record must not keep its User Code reserved.
		let (sql, arguments) = prepare(
			Query::delete()
				.from_table(Alias::new(DEVICE_TABLE))
				.and_where(
					Expr::col(Alias::new("user_code_digest").into_iden())
						.eq(record.user_code_digest.as_str()),
				)
				.and_where(Expr::col(Alias::new("expires_at").into_iden()).lte(now))
				.take(),
		)?;
		sqlx::query_with(&sql, arguments)
			.execute(&mut *tx)
			.await
			.map_err(|e| e.to_string())?;
		let (sql, arguments) = prepare(
			Query::insert()
				.into_table(Alias::new(DEVICE_TABLE))
				.columns([
					"device_code_digest",
					"id",
					"user_code_digest",
					"payload",
					"client_id",
					"expires_at",
				])
				.values(vec![
					record.device_code_digest.clone().into(),
					record.id.clone().into(),
					record.user_code_digest.clone().into(),
					json_value(&record)?,
					record.client_id.clone().into(),
					record.expires_at.into(),
				])?
				.on_conflict(OnConflict::new().do_nothing())
				.take(),
		)?;
		let result = sqlx::query_with(&sql, arguments)
			.execute(&mut *tx)
			.await
			.map_err(|e| e.to_string())?;
		tx.commit().await.map_err(|e| e.to_string())?;
		Ok(result.rows_affected() == 1)
	}
	async fn device_authorization(
		&self,
		device_code_digest: &str,
	) -> Result<Option<StoredDeviceAuthorization>, String> {
		read_device_authorization(&self.pool, "device_code_digest", device_code_digest).await
	}
	async fn device_authorization_by_id(
		&self,
		id: &str,
	) -> Result<Option<StoredDeviceAuthorization>, String> {
		read_device_authorization(&self.pool, "id", id).await
	}
	async fn bind_device_user_code(
		&self,
		user_code_digest: &str,
		session_digest: &str,
		now: i64,
	) -> Result<Option<StoredDeviceAuthorization>, String> {
		let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
		let Some(mut record) =
			lock_device_authorization(&mut tx, "user_code_digest", user_code_digest).await?
		else {
			return Ok(None);
		};
		let was_bound = record.session_digest.is_some();
		if !record.bind_session(session_digest, now) {
			return Ok(None);
		}
		if !was_bound {
			save_device_authorization(&mut tx, &record).await?;
		}
		tx.commit().await.map_err(|e| e.to_string())?;
		Ok(Some(record))
	}
	async fn decide_device_authorization(
		&self,
		commit: DeviceDecisionCommit<'_>,
	) -> Result<bool, String> {
		let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
		let Some(mut record) = lock_device_authorization(&mut tx, "id", commit.id).await? else {
			return Ok(false);
		};
		if !record.decide(&commit) {
			return Ok(false);
		}
		save_device_authorization(&mut tx, &record).await?;
		tx.commit().await.map_err(|e| e.to_string())?;
		Ok(true)
	}
	async fn poll_device_authorization(
		&self,
		device_code_digest: &str,
		client_id: &str,
		now: i64,
	) -> Result<DevicePoll, String> {
		let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
		let Some(mut record) =
			lock_device_authorization(&mut tx, "device_code_digest", device_code_digest).await?
		else {
			return Ok(DevicePoll::Invalid);
		};
		let before = record.clone();
		let outcome = record.poll(client_id, now);
		if matches!(outcome, DevicePoll::Replay) {
			revoke_device_token(&mut tx, &record).await?;
		}
		if record != before {
			save_device_authorization(&mut tx, &record).await?;
		}
		tx.commit().await.map_err(|e| e.to_string())?;
		Ok(outcome)
	}
	async fn redeem_device_authorization(
		&self,
		request: DeviceRedemptionRequest<'_>,
	) -> Result<DeviceRedemption, String> {
		let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
		let Some(mut record) =
			lock_device_authorization(&mut tx, "device_code_digest", request.device_code_digest)
				.await?
		else {
			return Ok(DeviceRedemption::Invalid);
		};
		let outcome = record.redeem(&request);
		match &outcome {
			DeviceRedemption::Valid(redeemed) => {
				save_device_authorization(&mut tx, redeemed).await?;
				insert_token(&mut tx, &request.token).await?;
			}
			DeviceRedemption::Replay => revoke_device_token(&mut tx, &record).await?,
			DeviceRedemption::Invalid => return Ok(outcome),
		}
		tx.commit().await.map_err(|e| e.to_string())?;
		Ok(outcome)
	}
}
