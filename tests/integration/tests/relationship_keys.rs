use reinhardt::{ModelEnum, model};
use reinhardt_db::{
	associations::{ForeignKeyField, OneToOneField},
	backends::DatabaseConnection,
	migrations::{FieldType, MigrationAutodetector, Operation, ProjectState, global_registry},
	orm::{
		DatabaseConnectionLease, DatabaseField, FieldCodecContext, FieldCodecError, Model,
		OrmExecutor,
	},
};
use reinhardt_query::{ColumnDef, Query, QueryBuilder, QueryStatementBuilder, SqliteQueryBuilder};
use rstest::rstest;
use serde::{Deserialize, Serialize};
use serial_test::serial;

macro_rules! key {
	($name:ident) => {
		#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
		struct $name(i64);

		impl DatabaseField for $name {
			type Storage = i64;
			fn encode_database(&self) -> Result<i64, FieldCodecError> {
				Ok(self.0)
			}
			fn decode_database(value: i64, _: &FieldCodecContext) -> Result<Self, FieldCodecError> {
				Ok(Self(value))
			}
		}
	};
}
key!(ExternalUserId);
key!(UserId);
key!(IntermediateId);

#[model(app_label = "keys", table_name = "accounts")]
struct Account {
	#[field(primary_key = true)]
	id: i64,
	code: UserId,
}

#[model(app_label = "keys", table_name = "orders")]
struct Order {
	#[field(primary_key = true)]
	id: i64,
	#[rel(foreign_key, to_field = "code")]
	account: ForeignKeyField<"Account", ExternalUserId>,
}

#[path = "relationships/registry.rs"]
mod registry;
use registry::ModelRegistryGuard;

#[rstest]
#[serial(global_registry)]
#[tokio::test]
async fn direct_and_eager_loads_require_the_exact_registered_pair() {
	// Arrange
	let registry = global_registry();
	let _guard = ModelRegistryGuard::snapshot();
	let connection = DatabaseConnection::connect_sqlite("sqlite::memory:")
		.await
		.unwrap();
	let lease = DatabaseConnectionLease::register(connection).unwrap();
	let mut db = lease.handle();
	for (table, column) in [("accounts", "code"), ("orders", "account_id")] {
		let create = Query::create_table()
			.table(table)
			.col(ColumnDef::new("id").integer().primary_key(true))
			.col(ColumnDef::new(column).integer())
			.to_owned();
		let (sql, _) = SqliteQueryBuilder.build_create_table(&create);
		db.execute(&sql, vec![]).await.unwrap();
		let insert = Query::insert()
			.into_table(table)
			.columns(["id", column])
			.values_panic([1_i64, 42])
			.build(SqliteQueryBuilder);
		db.execute_generated(insert, None).await.unwrap();
	}
	let source = Order::objects().all().get_with_db(&mut db).await.unwrap();
	let joined = Order::objects().select_related(["account"]);
	let prefetched = Order::objects().prefetch_related(["account"]);

	// Act
	for transitive in [false, true] {
		if transitive {
			registry
				.register_key_compatibility::<ExternalUserId, IntermediateId>()
				.unwrap();
			registry
				.register_key_compatibility::<IntermediateId, UserId>()
				.unwrap();
		}
		let reason = registry
			.validate_relationships_for_apps(Some(&["keys".into()]))
			.unwrap_err()
			.to_string();
		assert!(reason.contains("register_key_compatibility"), "{reason}");
		for error in [
			source.account(&mut db).await.unwrap_err(),
			joined.all_with_db(&mut db).await.unwrap_err(),
			prefetched.all_with_db(&mut db).await.unwrap_err(),
		] {
			assert!(error.to_string().contains("keys.Order.account"), "{error}");
		}
	}
	registry
		.register_key_compatibility::<ExternalUserId, UserId>()
		.unwrap();

	// Assert
	assert!(
		registry
			.validate_relationships_for_apps(Some(&["keys".into()]))
			.unwrap()
			.is_empty()
	);
	for order in [
		source,
		joined.get_with_db(&mut db).await.unwrap(),
		prefetched.get_with_db(&mut db).await.unwrap(),
	] {
		let account = order.account(&mut db).await.unwrap().unwrap();
		assert_eq!(
			account.try_into_model::<Account>().unwrap().code,
			UserId(42)
		);
	}
}

#[model(app_label = "storages", table_name = "topics")]
struct Topic {
	#[field(primary_key = true)]
	id: i64,
	#[field(field_type = "citext", max_length = 64, unique = true)]
	slug: String,
}

#[model(app_label = "storages", table_name = "replies")]
struct Reply {
	#[field(primary_key = true)]
	id: i64,
	#[rel(foreign_key, to_field = "slug", related_name = "named_replies")]
	named: ForeignKeyField<"storages.Topic", String>,
	#[rel(foreign_key, to_field = "slug", related_name = "typed_replies")]
	typed: ForeignKeyField<Topic, String>,
}

#[rstest]
#[serial(global_registry)]
#[tokio::test]
async fn references_accept_the_explicit_type_of_their_target() {
	// Arrange
	let registry = global_registry();
	let _guard = ModelRegistryGuard::snapshot();
	let connection = DatabaseConnection::connect_sqlite("sqlite::memory:")
		.await
		.unwrap();
	let lease = DatabaseConnectionLease::register(connection).unwrap();
	let mut db = lease.handle();
	for sql in [
		"CREATE TABLE topics (id INTEGER PRIMARY KEY, slug TEXT UNIQUE)",
		"CREATE TABLE replies (id INTEGER PRIMARY KEY, named_id TEXT, typed_id TEXT)",
		"INSERT INTO topics VALUES (1, 'rust'), (2, 'sql')",
		"INSERT INTO replies VALUES (1, 'rust', 'sql')",
	] {
		db.execute(sql, vec![]).await.unwrap();
	}

	// Act
	let warnings = registry
		.validate_relationships_for_apps(Some(&["storages".into()]))
		.unwrap();
	let state = registry
		.get_model("storages", "Reply")
		.unwrap()
		.to_model_state();
	let joined = Reply::objects()
		.select_related(["named", "typed"])
		.get_with_db(&mut db)
		.await
		.unwrap();
	let prefetched = Reply::objects()
		.prefetch_related(["named", "typed"])
		.get_with_db(&mut db)
		.await
		.unwrap();

	// Assert
	assert_eq!(warnings, []);
	for column in ["named_id", "typed_id"] {
		assert_eq!(state.fields[column].field_type, FieldType::CIText);
	}
	for reply in [joined, prefetched] {
		let named = reply.named(&mut db).await.unwrap().unwrap();
		let typed = reply.typed(&mut db).await.unwrap().unwrap();
		assert_eq!(named.try_into_model::<Topic>().unwrap().slug, "rust");
		assert_eq!(typed.slug, "sql");
	}
}

#[model(app_label = "chains", table_name = "assets")]
struct Asset {
	#[field(primary_key = true)]
	id: i64,
	#[field(max_length = 32, unique = true)]
	code: String,
}

#[model(app_label = "chains", table_name = "asset_details")]
struct AssetDetail {
	#[field(primary_key = true)]
	id: i64,
	#[rel(one_to_one, to_field = "code")]
	asset: OneToOneField<Asset, String>,
}

#[model(app_label = "chains", table_name = "detail_notes")]
struct DetailNote {
	#[field(primary_key = true)]
	id: i64,
	#[rel(foreign_key, to_field = "asset")]
	detail: ForeignKeyField<"AssetDetail", String>,
}

#[rstest]
#[serial(global_registry)]
fn migrations_follow_references_to_the_declared_storage() {
	// Arrange
	let registry = global_registry();
	let _guard = ModelRegistryGuard::snapshot();
	let mut state = ProjectState::new();
	for model in ["Asset", "AssetDetail", "DetailNote"] {
		state.add_model(
			registry
				.get_model("chains", model)
				.unwrap()
				.to_model_state(),
		);
	}

	// Act
	let operations = MigrationAutodetector::new(ProjectState::new(), state)
		.try_generate_operations()
		.unwrap();

	// Assert
	for (table, column) in [
		("assets", "code"),
		("asset_details", "asset_id"),
		("detail_notes", "detail_id"),
	] {
		let storage = operations.iter().find_map(|operation| match operation {
			Operation::CreateTable { name, columns, .. } if name == table => columns
				.iter()
				.find(|definition| definition.name == column)
				.map(|definition| &definition.type_definition),
			_ => None,
		});
		assert_eq!(
			storage,
			Some(&FieldType::from(FieldType::varchar(32))),
			"{table}.{column}"
		);
	}
}

#[model(app_label = "scopes", table_name = "resources")]
struct Resource {
	#[field(primary_key = true)]
	id: i64,
	#[field(max_length = 64)]
	tenant: String,
}

#[model(app_label = "scopes", table_name = "assignments")]
struct Assignment {
	#[field(primary_key = true)]
	id: i64,
	#[field(max_length = 16)]
	tenant: String,
	#[rel(foreign_key, shared_fields = ["tenant"], null = true)]
	resource: ForeignKeyField<"Resource", i64>,
}

#[model(app_label = "scopes")]
struct NullableResource {
	#[field(primary_key = true)]
	id: i64,
	#[field(max_length = 16)]
	tenant: Option<String>,
}

#[model(app_label = "scopes")]
struct UuidResource {
	#[field(primary_key = true)]
	id: uuid::Uuid,
	#[field(max_length = 16)]
	tenant: String,
}

#[derive(Debug)]
enum InvalidKey {
	Width,
	Nullable,
	Storage,
}

#[rstest]
#[case::width(InvalidKey::Width, "incompatible key storage or constraints")]
#[case::nullable(InvalidKey::Nullable, "nullable target shared field tenant")]
#[case::storage(InvalidKey::Storage, "incompatible key storage or constraints")]
#[serial(global_registry)]
#[tokio::test]
async fn registered_keys_cannot_override_shared_constraints_or_storage(
	#[case] invalid: InvalidKey,
	#[case] reason: &str,
) {
	// Arrange
	let registry = global_registry();
	let _guard = ModelRegistryGuard::snapshot();
	let target = match invalid {
		InvalidKey::Nullable => "NullableResource",
		InvalidKey::Storage => {
			registry
				.register_key_compatibility::<i64, uuid::Uuid>()
				.unwrap();
			"UuidResource"
		}
		InvalidKey::Width => "Resource",
	};
	let mut resource = registry.get_model("scopes", target).unwrap();
	resource.model_name = "Resource".into();
	registry.remove_model("scopes", "Resource");
	registry.register_model(resource);
	let lease = DatabaseConnectionLease::register(
		DatabaseConnection::connect_sqlite("sqlite::memory:")
			.await
			.unwrap(),
	)
	.unwrap();
	let mut db = lease.handle();
	let row = Assignment {
		id: 7,
		tenant: "tenant-a".into(),
		resource: Default::default(),
		resource_id: Some(1),
	};

	// Act
	let registry_error = registry
		.validate_relationships_for_apps(Some(&["scopes".into()]))
		.unwrap_err();
	let direct = row.resource(&mut db).await.unwrap_err();
	let join = Assignment::objects()
		.select_related(["resource"])
		.all_with_db(&mut db)
		.await
		.unwrap_err();
	let prefetch = Assignment::objects()
		.prefetch_related(["resource"])
		.all_with_db(&mut db)
		.await
		.unwrap_err();

	// Assert
	for error in [
		registry_error.to_string(),
		direct.to_string(),
		join.to_string(),
		prefetch.to_string(),
	] {
		assert!(
			error.contains("scopes.Assignment.resource") && error.contains(reason),
			"{error}"
		);
	}
}

#[derive(ModelEnum, Clone, Copy, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[model_enum(repr = "i32")]
enum Region {
	#[default]
	#[model_enum(value = 1)]
	East,
	#[model_enum(value = 2)]
	West,
}

#[model(app_label = "domains")]
struct Destination {
	#[field(primary_key = true)]
	id: i64,
	region: Region,
}

#[model(app_label = "domains")]
struct Route {
	#[field(primary_key = true)]
	id: i64,
	#[rel(foreign_key, to_field = "region")]
	destination: ForeignKeyField<"Destination", Region>,
}

#[derive(ModelEnum, Clone, Copy, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[model_enum(repr = "i32")]
enum LocalRegion {
	#[default]
	#[model_enum(value = 1)]
	East,
	#[model_enum(value = 3)]
	North,
}

#[model(app_label = "local")]
struct LocalRoute {
	#[field(primary_key = true)]
	id: i64,
	#[rel(foreign_key, to_field = "region")]
	destination: ForeignKeyField<"domains.Destination", LocalRegion>,
}

#[rstest]
#[serial(global_registry)]
#[tokio::test]
async fn enum_keys_require_the_same_database_domain() {
	// Arrange
	let registry = global_registry();
	let _guard = ModelRegistryGuard::snapshot();
	registry
		.validate_relationships_for_apps(Some(&["domains".into()]))
		.unwrap();
	registry
		.register_key_compatibility::<LocalRegion, Region>()
		.unwrap();
	let lease = DatabaseConnectionLease::register(
		DatabaseConnection::connect_sqlite("sqlite::memory:")
			.await
			.unwrap(),
	)
	.unwrap();
	let mut db = lease.handle();
	let route = LocalRoute {
		id: 1,
		destination: Default::default(),
		destination_id: LocalRegion::East,
	};

	// Act
	let validation = registry
		.validate_relationships_for_apps(Some(&["local".into()]))
		.unwrap_err();
	let direct = route.destination(&mut db).await.unwrap_err();
	let join = LocalRoute::objects()
		.select_related(["destination"])
		.all_with_db(&mut db)
		.await
		.unwrap_err();
	let prefetch = LocalRoute::objects()
		.prefetch_related(["destination"])
		.all_with_db(&mut db)
		.await
		.unwrap_err();

	// Assert
	for error in [
		validation.to_string(),
		direct.to_string(),
		join.to_string(),
		prefetch.to_string(),
	] {
		assert!(
			error.contains("local.LocalRoute.destination")
				&& error.contains("incompatible key domain"),
			"{error}"
		);
	}
}
