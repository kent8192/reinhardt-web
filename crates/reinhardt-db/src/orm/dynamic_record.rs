//! Read-only access to related rows without linking the target type (P0).

use super::{Model, QueryRow};
#[cfg(feature = "migrations")]
use super::{OrmExecutor, registry::global_model_registry};
#[cfg(feature = "migrations")]
use crate::migrations::model_registry::global_registry;
use reinhardt_core::exception::{Error, Result};
#[cfg(feature = "migrations")]
use reinhardt_query::prelude::{Alias, ColumnRef, Expr, ExprTrait, Query};
use serde::de::DeserializeOwned;
use std::{any::Any, fmt, sync::Arc};

/// A related model and its public Info projection (P0, native only).
///
/// Field reads and deserialization use only the serialized Info companion.
/// Recovering the original model requires its concrete type and performs no SQL.
#[derive(Clone)]
pub struct DynamicRecord {
	app_label: String,
	model_name: String,
	public_data: std::result::Result<serde_json::Value, String>,
	retained_model: Option<Arc<dyn Any + Send + Sync>>,
}

impl fmt::Debug for DynamicRecord {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		let mut debug = f.debug_struct("DynamicRecord");
		debug
			.field("app_label", &self.app_label)
			.field("model_name", &self.model_name);
		match &self.public_data {
			Ok(data) => debug.field("public_data", data),
			Err(_) => debug.field("public_data", &"<unavailable>"),
		}
		.finish()
	}
}

impl DynamicRecord {
	pub(super) fn decode<M: Model + 'static>(row: QueryRow) -> Result<Self> {
		for field in M::field_metadata() {
			if row.data.get(field.db_column_name()).is_none() && row.data.get(&field.name).is_none()
			{
				return Err(Error::Validation(format!(
					"Incomplete {}.{} record, missing {}",
					M::app_label(),
					M::model_name(),
					field.name
				)));
			}
		}
		let model = row
			.deserialize_model::<M>()
			.map_err(|e| Error::Validation(e.to_string()))?;
		Ok(Self {
			app_label: M::app_label().into(),
			model_name: M::model_name().into(),
			public_data: model.__relation_public_data(),
			retained_model: Some(Arc::new(model)),
		})
	}

	/// Returns the declaring application.
	pub fn app_label(&self) -> &str {
		&self.app_label
	}
	/// Returns the registered model name.
	pub fn model_name(&self) -> &str {
		&self.model_name
	}
	/// Returns the canonical `app.Model` identity.
	pub fn qualified_model_name(&self) -> String {
		format!("{}.{}", self.app_label, self.model_name)
	}

	fn data(&self) -> Result<&serde_json::Value> {
		self.public_data.as_ref().map_err(|message| {
			Error::Validation(format!(
				"{} Info unavailable: {message}",
				self.qualified_model_name()
			))
		})
	}

	/// Deserializes the public Info payload into a compatible type.
	pub fn deserialize<T: DeserializeOwned>(&self) -> Result<T> {
		T::deserialize(self.data()?).map_err(|e| {
			Error::Validation(format!("Invalid {} Info: {e}", self.qualified_model_name()))
		})
	}

	/// Reads a serialized field by name. An absent field is distinct from JSON null.
	pub fn get<T: DeserializeOwned>(&self, field: &str) -> Result<T> {
		let value = self
			.data()?
			.as_object()
			.and_then(|map| map.get(field))
			.ok_or_else(|| {
				Error::Validation(format!(
					"{} Info has no field '{field}'",
					self.qualified_model_name()
				))
			})?;
		T::deserialize(value).map_err(|e| {
			Error::Validation(format!(
				"Invalid {}.{field}: {e}",
				self.qualified_model_name()
			))
		})
	}

	/// Borrows the complete model after checking its identity and concrete Rust type.
	pub fn try_as_model<M: Model + 'static>(&self) -> Result<&M> {
		if (self.app_label(), self.model_name()) != (M::app_label(), M::model_name()) {
			return Err(Error::Validation(format!(
				"Expected {}.{}, got {}",
				M::app_label(),
				M::model_name(),
				self.qualified_model_name()
			)));
		}
		self.retained_model
			.as_deref()
			.and_then(|model| model.downcast_ref::<M>())
			.ok_or_else(|| {
				Error::Validation(format!(
					"No complete {} model of the requested type",
					self.qualified_model_name()
				))
			})
	}

	/// Recovers the full model, including fields excluded from the Info projection.
	pub fn try_into_model<M: Model + 'static>(self) -> Result<M> {
		self.try_as_model::<M>().cloned()
	}
}

/// Loads one reference from qualified metadata, with an instance-local hit or miss.
#[cfg(feature = "migrations")]
pub(super) async fn load<M: Model, E: OrmExecutor>(
	source: &M,
	field: &str,
	db: &mut E,
	reload: bool,
) -> Result<Option<DynamicRecord>> {
	let Some(key) = source.__relation_key_snapshot(field)? else {
		source.__clear_relation_cache(field);
		return Ok(None);
	};
	let context = db.execution_context_id();
	if !reload && let Some(record) = source.__get_cached_relation_value(field, context, &key) {
		return Ok(record);
	}
	source.__clear_relation_cache(field);
	let registry = global_registry();
	let invalid = |detail: &str| {
		Error::Validation(format!(
			"{}.{}.{field}: {detail}",
			M::app_label(),
			M::model_name()
		))
	};
	let owner = registry
		.get_model(M::app_label(), M::model_name())
		.ok_or_else(|| invalid("unregistered source"))?;
	let id = format!("{field}_id");
	let (_, reference) = owner
		.relation_column(Some(&id))
		.ok_or_else(|| invalid("missing reference column"))?;
	let app = reference
		.params
		.get("fk_target_app")
		.ok_or_else(|| invalid("missing target app"))?;
	let name = reference
		.params
		.get("fk_target")
		.ok_or_else(|| invalid("missing target model"))?;
	let missing = || invalid(&format!("unregistered target {app}.{name}"));
	let target = registry.get_model(app, name).ok_or_else(missing)?;
	let runtime = global_model_registry()
		.runtime(app, name)
		.ok_or_else(missing)?;
	let mut stmt = Query::select();
	stmt.column(ColumnRef::Asterisk)
		.from(Alias::new(&target.table_name))
		.limit(1);
	let shared = reference
		.params
		.get("fk_shared_fields")
		.into_iter()
		.flat_map(|names| names.split(','));
	let pairs = shared
		.map(|name| (name, Some(name)))
		.chain(std::iter::once((
			id.as_str(),
			reference.params.get("fk_target_field").map(String::as_str),
		)));
	let mut values = key.iter();
	for (local, remote) in pairs {
		let value = values
			.next()
			.ok_or_else(|| invalid("incomplete reference key"))?;
		let (_, left) = owner
			.relation_column(Some(local))
			.ok_or_else(|| invalid(&format!("missing source field {local}")))?;
		let (column, right) = target.relation_column(remote).ok_or_else(|| {
			invalid(&format!(
				"missing target field {} on {app}.{name}",
				remote.unwrap_or("primary key")
			))
		})?;
		if local != id && (left.is_nullable() || right.is_nullable()) {
			let side = if left.is_nullable() {
				"source"
			} else {
				"target"
			};
			return Err(invalid(&format!("nullable {side} shared field {local}")));
		}
		if left.rust_type_id().is_some()
			&& right.rust_type_id().is_some()
			&& left.rust_type_id() != right.rust_type_id()
		{
			return Err(invalid(&format!(
				"incompatible key types for {local} and {app}.{name}.{column}"
			)));
		}
		stmt.and_where(Expr::col(Alias::new(column)).eq(Expr::val(value.clone())));
	}
	if values.next().is_some() {
		return Err(invalid("unexpected reference key components"));
	}
	let built =
		super::execution::build_select_for_backend(&stmt, db.backend(), db.is_cockroachdb())
			.map_err(|e| invalid(&e.to_string()))?;
	let record = db
		.fetch_optional_generated(built, None)
		.await?
		.map(QueryRow::from_backend_row)
		.map(runtime.decode_dynamic_record)
		.transpose()?;
	source.__cache_relation_value(field, context, key, record.clone());
	Ok(record)
}

#[cfg(all(test, feature = "migrations", feature = "associations"))]
mod tests {
	use super::*;
	use crate::associations::{ForeignKeyField, OneToOneField};
	use crate::backends::{
		DatabaseConnection,
		backend::DatabaseBackend,
		types::{DatabaseType, QueryResult, QueryValue, Row, TransactionExecutor},
	};
	use crate::migrations::{Constraint, DeferrableOption};
	use crate::orm::{DatabaseConnectionLease, ExecutionContextId};
	use reinhardt_core::macros::model;
	use rstest::rstest;
	use serde_json::json;
	use std::sync::Mutex;

	#[model(app_label = "wave_targets", table_name = "wave_accounts")]
	struct Account {
		#[field(primary_key = true, db_column = "account_pk")]
		id: i64,
		#[field(db_column = "account_tenant")]
		tenant: i64,
		#[field(db_column = "account_code", max_length = 64)]
		#[serde(rename = "external_code")]
		code: String,
		#[field(skip_info = true, max_length = 64)]
		secret: String,
		#[serde(default, skip_serializing)]
		#[field(max_length = 64)]
		private: String,
		#[field(max_length = 64)]
		note: Option<String>,
	}

	use Account as AliasAccount;

	#[model(app_label = "wave_sources")]
	struct Invoice {
		#[field(primary_key = true)]
		id: i64,
		#[field(db_column = "local_tenant")]
		tenant: i64,
		#[rel(
            one_to_one, shared_fields = ["tenant"], to_field = "code",
            db_column = "account_ref", null = true, deferrable = Deferred
        )]
		account: OneToOneField<"wave_targets.Account", String>,
		#[rel(foreign_key, shared_fields = ["tenant"], to_field = "code", deferrable = Immediate)]
		typed: ForeignKeyField<AliasAccount, String>,
		#[rel(foreign_key)]
		unresolved: ForeignKeyField<"Account", i64>,
	}

	#[model(app_label = "wave_sources", info_serde = false)]
	struct Hidden {
		#[field(primary_key = true)]
		id: i64,
	}

	#[rstest]
	fn public_projection_and_retained_model_are_separate() {
		let row = QueryRow::new(
			json!({"account_pk":1,"account_tenant":42,"account_code":"X","secret":"redacted","private":"excluded","note":null}),
		);
		let record = DynamicRecord::decode::<Account>(row).unwrap();
		assert_eq!(record.qualified_model_name(), "wave_targets.Account");
		assert_eq!(record.get::<String>("external_code").unwrap(), "X");
		assert_eq!(
			record.deserialize::<serde_json::Value>().unwrap(),
			json!({"id":1,"tenant":42,"external_code":"X","note":null})
		);
		assert_eq!(record.deserialize::<AccountInfo>().unwrap().code, "X");
		assert_eq!(record.get::<Option<String>>("note").unwrap(), None);
		assert!(record.deserialize::<String>().is_err());
		for name in ["secret", "private", "code"] {
			assert!(record.get::<Option<String>>(name).is_err());
		}
		assert!(record.get::<i64>("external_code").is_err());
		let debug = format!("{record:?}");
		assert!(!debug.contains("redacted") && !debug.contains("excluded"));
		assert_eq!(record.try_as_model::<Account>().unwrap().secret, "redacted");
		assert!(record.clone().try_into_model::<Invoice>().is_err());
		assert_eq!(
			record.try_into_model::<Account>().unwrap().private,
			"excluded"
		);
		assert!(DynamicRecord::decode::<Account>(QueryRow::new(json!({"account_pk":1}))).is_err());
	}

	#[rstest]
	fn unavailable_projection_never_uses_the_private_row() {
		let mut record = DynamicRecord::decode::<Hidden>(QueryRow::new(json!({"id":9}))).unwrap();
		assert!(record.get::<i64>("id").is_err());
		assert!(record.deserialize::<serde_json::Value>().is_err());
		assert!(format!("{record:?}").contains("<unavailable>"));
		assert_eq!(record.try_as_model::<Hidden>().unwrap().id, 9);
		record.retained_model = Some(Arc::new(9_i64));
		assert!(record.try_as_model::<Hidden>().is_err());
		record.retained_model = None;
		assert!(record.try_into_model::<Hidden>().is_err());
	}

	#[rstest]
	fn scoped_metadata_preserves_identity_types_and_deferrable_options() {
		let owner = global_registry()
			.get_model("wave_sources", "Invoice")
			.unwrap();
		let field = &owner.fields["account_ref"];
		assert_eq!(field.rust_type_id(), Some(std::any::TypeId::of::<String>()));
		assert_eq!(
			field.rust_type_name(),
			Some(std::any::type_name::<String>())
		);
		assert!(field.is_nullable());
		assert_eq!(field.params["unique"], "false");
		let state = owner.to_model_state();
		assert!(
			state
				.constraints
				.iter()
				.any(|c| c.constraint_type == "unique"
					&& c.fields == ["local_tenant", "account_ref"])
		);
		for (column, timing) in [
			("account_ref", DeferrableOption::Deferred),
			("typed_id", DeferrableOption::Immediate),
		] {
			let definition = state
				.constraints
				.iter()
				.find(|c| {
					c.constraint_type == "foreign_key" && c.fields == ["local_tenant", column]
				})
				.unwrap();
			let constraint = definition.to_constraint();
			let Constraint::ForeignKey {
				referenced_table,
				referenced_columns,
				deferrable,
				..
			} = &constraint
			else {
				panic!("expected FK")
			};
			assert_eq!(referenced_table, "wave_accounts");
			assert_eq!(referenced_columns, &["account_tenant", "account_code"]);
			assert_eq!(*deferrable, Some(timing));
			let mut replay = crate::migrations::ProjectState::new();
			crate::migrations::Operation::CreateTable {
				name: "invoices".into(),
				columns: vec![],
				constraints: vec![constraint],
				without_rowid: None,
				interleave_in_parent: None,
				partition: None,
			}
			.state_forwards("wave_sources", &mut replay);
			let restored = replay.get_model("wave_sources", "invoices").unwrap();
			assert_eq!(&restored.constraints[0], definition);
		}
		let declarations =
			crate::relationships::get_relationships_for_model("wave_sources.Invoice");
		assert_eq!(declarations.len(), 3);
		assert_eq!(
			declarations
				.iter()
				.filter(|rel| rel.to_model == "wave_targets.Account")
				.count(),
			2
		);
		assert!(
			declarations
				.iter()
				.any(|rel| rel.to_model == "wave_sources.Account")
		);
	}

	#[rstest]
	fn relation_field_cache_copies_without_sharing_and_rejects_unknown_contexts() {
		let marker = ForeignKeyField::<(), String>::new();
		let scope = Some(ExecutionContextId::next());
		let key = vec![1_i64.into()];
		marker.set_cached(scope, key.clone(), None);
		let copy = marker.clone();
		let wire = serde_json::to_string(&marker).unwrap();
		assert_eq!(wire, "null");
		let restored: ForeignKeyField<(), String> = serde_json::from_str(&wire).unwrap();
		assert!(restored.get_cached(scope, &key).is_none());
		marker.clear_cache();
		assert!(marker.get_cached(scope, &key).is_none());
		assert!(matches!(copy.get_cached(scope, &key), Some(None)));
		assert!(copy.get_cached(None, &key).is_none());
		copy.set_cached(None, key.clone(), None);
		assert!(copy.get_cached(scope, &key).is_none());
		assert_eq!(format!("{copy:?}"), "ForeignKeyField");
	}

	#[derive(Default)]
	struct RecordingBackend(Mutex<Vec<(String, Vec<QueryValue>)>>);
	#[async_trait::async_trait]
	impl DatabaseBackend for RecordingBackend {
		fn database_type(&self) -> DatabaseType {
			DatabaseType::Postgres
		}
		fn placeholder(&self, index: usize) -> String {
			format!("${index}")
		}
		fn supports_returning(&self) -> bool {
			true
		}
		fn supports_on_conflict(&self) -> bool {
			true
		}
		fn as_any(&self) -> &dyn Any {
			self
		}
		async fn execute(&self, _: &str, _: Vec<QueryValue>) -> Result<QueryResult> {
			unreachable!()
		}
		async fn fetch_one(&self, _: &str, _: Vec<QueryValue>) -> Result<Row> {
			unreachable!()
		}
		async fn fetch_all(&self, _: &str, _: Vec<QueryValue>) -> Result<Vec<Row>> {
			unreachable!()
		}
		async fn begin(&self) -> Result<Box<dyn TransactionExecutor>> {
			unreachable!()
		}
		async fn fetch_optional(&self, sql: &str, params: Vec<QueryValue>) -> Result<Option<Row>> {
			let mut log = self.0.lock().unwrap();
			log.push((sql.to_owned(), params));
			if log.len() == 1 {
				return Ok(None);
			}
			let mut row = Row::new();
			row.insert("account_pk".into(), 1_i64.into());
			row.insert("account_tenant".into(), 42_i64.into());
			row.insert("account_code".into(), "X".into());
			row.insert("secret".into(), "original".into());
			row.insert("private".into(), "excluded".into());
			row.insert("note".into(), QueryValue::Null);
			Ok(Some(row))
		}
	}

	#[rstest]
	#[tokio::test]
	async fn execution_context_and_full_key_control_direct_queries() {
		let backend = Arc::new(RecordingBackend::default());
		let lease =
			DatabaseConnectionLease::register(DatabaseConnection::new(backend.clone())).unwrap();
		let other =
			DatabaseConnectionLease::register(DatabaseConnection::new(backend.clone())).unwrap();
		let mut db = lease.handle();
		let mut second = other.handle();
		assert_eq!(
			db.execution_context_id(),
			lease.clone().handle().execution_context_id()
		);
		assert_ne!(db.execution_context_id(), second.execution_context_id());
		let mut invoice = Invoice {
			id: 1,
			tenant: 42,
			account: OneToOneField::new(),
			account_id: None,
			typed: ForeignKeyField::new(),
			typed_id: "X".into(),
			unresolved: ForeignKeyField::new(),
			unresolved_id: 1,
		};
		assert!(invoice.account(&mut db).await.unwrap().is_none());
		assert!(invoice.unresolved(&mut db).await.is_err());
		assert!(backend.0.lock().unwrap().is_empty());
		invoice.account_id = Some("X".into());
		for _ in 0..2 {
			assert!(invoice.account(&mut db).await.unwrap().is_none());
		}
		{
			let log = backend.0.lock().unwrap();
			assert_eq!(log.len(), 1);
			let (sql, params) = &log[0];
			assert!(
				sql.contains("FROM \"wave_accounts\"")
					&& sql.contains("\"account_tenant\" = $1")
					&& sql.contains("\"account_code\" = $2")
					&& sql.contains("LIMIT"),
				"{sql}"
			);
			assert_eq!(
				&params[..2],
				&[QueryValue::from(42_i64), QueryValue::from("X")]
			);
		}
		let record = invoice.reload_account(&mut db).await.unwrap().unwrap();
		assert_eq!(
			record.try_into_model::<Account>().unwrap().secret,
			"original"
		);
		assert!(invoice.account(&mut db).await.unwrap().is_some());
		assert_eq!(backend.0.lock().unwrap().len(), 2);
		invoice.tenant = 43;
		invoice.account(&mut db).await.unwrap();
		invoice.account_id = Some("Y".into());
		invoice.account(&mut db).await.unwrap();
		invoice.account(&mut second).await.unwrap();
		assert_eq!(backend.0.lock().unwrap().len(), 5);
		for _ in 0..2 {
			assert_eq!(
				invoice.typed(&mut second).await.unwrap().unwrap().secret,
				"original"
			);
		}
		assert_eq!(backend.0.lock().unwrap().len(), 6);
		invoice.reload_typed(&mut second).await.unwrap();
		assert_eq!(backend.0.lock().unwrap().len(), 7);
	}
}
