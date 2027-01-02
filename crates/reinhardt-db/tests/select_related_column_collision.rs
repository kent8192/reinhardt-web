#![cfg(all(feature = "orm", feature = "associations"))]

//! Regression tests for Issue #7104: `select_related` must never overwrite root
//! model columns when the joined table shares column names such as `id` and `name`.

use std::time::Duration;

use reinhardt_core::macros::model;
use reinhardt_db::associations::ForeignKeyField;
use reinhardt_db::backends::DatabaseConnection as BackendsConnection;
use reinhardt_db::orm::connection::{DatabaseConnection, DatabaseConnectionLease};
use reinhardt_db::orm::model::FieldSelector;
use reinhardt_db::orm::query::{Filter, FilterOperator, FilterValue, QuerySet};
use reinhardt_db::orm::relations::{
	RelationDescriptor, RelationJoinKind, RelationMultiplicity, RelationPath, RelationStep,
};
use reinhardt_db::orm::{Manager, Model};
use rstest::rstest;
use serde::{Deserialize, Serialize};
#[cfg(feature = "sqlite")]
use tempfile::TempDir;
#[cfg(any(feature = "postgres", feature = "mysql"))]
use testcontainers::{
	ContainerAsync, GenericImage, ImageExt,
	core::{IntoContainerPort, WaitFor},
	runners::AsyncRunner,
};

#[cfg(any(feature = "postgres", feature = "mysql"))]
const MAX_CONNECT_RETRIES: u32 = 7;

#[model(app_label = "sr_collision", table_name = "sr_orgs")]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Org {
	#[field(primary_key = true)]
	id: i64,
	#[field(max_length = 255)]
	name: String,
}

#[model(app_label = "sr_collision", table_name = "sr_accounts")]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Account {
	#[field(primary_key = true)]
	id: i64,
	#[field(max_length = 255)]
	name: String,
	#[rel(foreign_key, null = true)]
	org: ForeignKeyField<Org, i64>,
}

#[model(app_label = "sr_collision", table_name = "sr_orders")]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Order {
	#[field(primary_key = true)]
	id: i64,
	#[field(max_length = 255)]
	name: String,
	#[rel(foreign_key)]
	buyer: ForeignKeyField<Account, i64>,
}

/// Unregistered manual `Model` used to exercise the convention-based string and
/// metadata-free typed `select_related` paths.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct LegacyOrder {
	id: Option<i64>,
	name: String,
	buyer_id: i64,
}

#[derive(Clone, Debug)]
struct LegacyOrderFields;

impl FieldSelector for LegacyOrderFields {
	fn with_alias(self, _alias: &str) -> Self {
		self
	}
}

impl Model for LegacyOrder {
	type PrimaryKey = i64;
	type Fields = LegacyOrderFields;
	type Objects = Manager<Self>;

	fn app_label() -> &'static str {
		"sr_collision_legacy"
	}

	fn table_name() -> &'static str {
		"sr_legacy_orders"
	}

	fn new_fields() -> Self::Fields {
		LegacyOrderFields
	}

	fn primary_key(&self) -> Option<Self::PrimaryKey> {
		self.id
	}

	fn set_primary_key(&mut self, value: Self::PrimaryKey) {
		self.id = Some(value);
	}
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct LegacyBuyer {
	id: Option<i64>,
	name: String,
}

#[derive(Clone, Debug)]
struct LegacyBuyerFields;

impl FieldSelector for LegacyBuyerFields {
	fn with_alias(self, _alias: &str) -> Self {
		self
	}
}

impl Model for LegacyBuyer {
	type PrimaryKey = i64;
	type Fields = LegacyBuyerFields;
	type Objects = Manager<Self>;

	fn app_label() -> &'static str {
		"sr_collision_legacy"
	}

	fn table_name() -> &'static str {
		"buyers"
	}

	fn new_fields() -> Self::Fields {
		LegacyBuyerFields
	}

	fn primary_key(&self) -> Option<Self::PrimaryKey> {
		self.id
	}

	fn set_primary_key(&mut self, value: Self::PrimaryKey) {
		self.id = Some(value);
	}
}

struct LegacyOrderBuyerDescriptor;

impl RelationDescriptor for LegacyOrderBuyerDescriptor {
	type Source = LegacyOrder;
	type Target = LegacyBuyer;

	fn steps() -> Vec<RelationStep> {
		vec![RelationStep {
			name: "buyer".into(),
			source_table: "sr_legacy_orders".into(),
			target_table: "buyers".into(),
			source_column: "buyer_id".into(),
			target_column: "id".into(),
			shared_columns: Default::default(),
			default_join_kind: RelationJoinKind::Inner,
			multiplicity: RelationMultiplicity::Single,
		}]
	}
}

enum BackendFixture {
	#[cfg(feature = "postgres")]
	Postgres {
		connection: DatabaseConnection,
		_lease: DatabaseConnectionLease,
		_container: ContainerAsync<GenericImage>,
	},
	#[cfg(feature = "mysql")]
	MySql {
		connection: DatabaseConnection,
		_lease: DatabaseConnectionLease,
		_container: ContainerAsync<GenericImage>,
	},
	#[cfg(feature = "sqlite")]
	Sqlite {
		connection: DatabaseConnection,
		_lease: DatabaseConnectionLease,
		_directory: TempDir,
	},
}

impl BackendFixture {
	fn connection(&self) -> DatabaseConnection {
		match self {
			#[cfg(feature = "postgres")]
			Self::Postgres { connection, .. } => *connection,
			#[cfg(feature = "mysql")]
			Self::MySql { connection, .. } => *connection,
			#[cfg(feature = "sqlite")]
			Self::Sqlite { connection, .. } => *connection,
		}
	}
}

#[cfg(any(feature = "postgres", feature = "mysql"))]
async fn connect_with_retry(url: &str) -> BackendsConnection {
	for attempt in 0..=MAX_CONNECT_RETRIES {
		match BackendsConnection::connect(url).await {
			Ok(connection) => return connection,
			Err(error) if attempt < MAX_CONNECT_RETRIES => {
				eprintln!(
					"select_related backend connection attempt {} of {} failed: {error}",
					attempt + 1,
					MAX_CONNECT_RETRIES + 1,
				);
				tokio::time::sleep(Duration::from_millis(200 * 2_u64.pow(attempt + 1))).await;
			}
			Err(error) => panic!(
				"select_related backend connection failed after {} attempts: {error}",
				MAX_CONNECT_RETRIES + 1,
			),
		}
	}
	unreachable!("final connection attempt either returns or panics")
}

#[cfg(feature = "postgres")]
async fn postgres_fixture() -> BackendFixture {
	let container = GenericImage::new("postgres", "16-alpine")
		.with_exposed_port(5432.tcp())
		.with_wait_for(WaitFor::message_on_stderr(
			"database system is ready to accept connections",
		))
		.with_startup_timeout(Duration::from_secs(120))
		.with_env_var("POSTGRES_HOST_AUTH_METHOD", "trust")
		.start()
		.await
		.expect("PostgreSQL 16 container should start");
	let port = container
		.get_host_port_ipv4(5432)
		.await
		.expect("PostgreSQL port should be exposed");
	let owner = connect_with_retry(&format!(
		"postgres://postgres@127.0.0.1:{port}/postgres?sslmode=disable"
	))
	.await;
	let lease = DatabaseConnectionLease::register(owner).expect("PostgreSQL lease should register");
	BackendFixture::Postgres {
		connection: lease.handle(),
		_lease: lease,
		_container: container,
	}
}

#[cfg(feature = "mysql")]
async fn mysql_fixture() -> BackendFixture {
	let container = GenericImage::new("mysql", "8.0")
		.with_exposed_port(3306.tcp())
		.with_wait_for(WaitFor::message_on_stderr(
			"port: 3306  MySQL Community Server",
		))
		.with_startup_timeout(Duration::from_secs(120))
		.with_env_var("MYSQL_ROOT_PASSWORD", "test")
		.with_env_var("MYSQL_DATABASE", "select_related_collision")
		.start()
		.await
		.expect("MySQL 8 container should start");
	let port = container
		.get_host_port_ipv4(3306)
		.await
		.expect("MySQL port should be exposed");
	let owner = connect_with_retry(&format!(
		"mysql://root:test@127.0.0.1:{port}/select_related_collision"
	))
	.await;
	let lease = DatabaseConnectionLease::register(owner).expect("MySQL lease should register");
	BackendFixture::MySql {
		connection: lease.handle(),
		_lease: lease,
		_container: container,
	}
}

#[cfg(feature = "sqlite")]
async fn sqlite_fixture() -> BackendFixture {
	let directory = tempfile::Builder::new()
		.prefix("reinhardt-sr-collision-")
		.tempdir_in("/tmp")
		.expect("SQLite temporary directory should be created under /tmp");
	let database_path = directory.path().join("select_related.sqlite");
	let owner =
		BackendsConnection::connect_sqlite(&format!("sqlite:///{}", database_path.display()))
			.await
			.expect("SQLite connection should open");
	let lease = DatabaseConnectionLease::register(owner).expect("SQLite lease should register");
	BackendFixture::Sqlite {
		connection: lease.handle(),
		_lease: lease,
		_directory: directory,
	}
}

async fn setup_schema_and_seed(db: &DatabaseConnection) {
	for ddl in [
		"CREATE TABLE sr_orgs (id BIGINT PRIMARY KEY, name VARCHAR(255) NOT NULL)",
		"CREATE TABLE sr_accounts (id BIGINT PRIMARY KEY, name VARCHAR(255) NOT NULL, org_id BIGINT NULL)",
		"CREATE TABLE sr_orders (id BIGINT PRIMARY KEY, name VARCHAR(255) NOT NULL, buyer_id BIGINT NOT NULL)",
		"CREATE TABLE buyers (id BIGINT PRIMARY KEY, name VARCHAR(255) NOT NULL)",
		"CREATE TABLE sr_legacy_orders (id BIGINT PRIMARY KEY, name VARCHAR(255) NOT NULL, buyer_id BIGINT NOT NULL)",
	] {
		db.execute(ddl, Vec::new())
			.await
			.unwrap_or_else(|error| panic!("DDL failed ({ddl}): {error}"));
	}

	for insert in [
		"INSERT INTO sr_orgs (id, name) VALUES (10, 'org-10'), (20, 'org-20')",
		"INSERT INTO sr_accounts (id, name, org_id) VALUES (1, 'acct-1', 10), (2, 'acct-2', NULL)",
		"INSERT INTO sr_orders (id, name, buyer_id) VALUES (1, 'order-1', 1), (2, 'order-2', 2), (3, 'order-3', 2)",
		"INSERT INTO buyers (id, name) VALUES (1, 'legacy-buyer-1'), (2, 'legacy-buyer-2')",
		"INSERT INTO sr_legacy_orders (id, name, buyer_id) VALUES (1, 'legacy-order-1', 1), (2, 'legacy-order-2', 2), (3, 'legacy-order-3', 2)",
	] {
		db.execute(insert, Vec::new())
			.await
			.unwrap_or_else(|error| panic!("Seed INSERT failed ({insert}): {error}"));
	}
}

async fn verify_typed_and_string_select_related(fixture: BackendFixture) {
	// Arrange
	let mut db = fixture.connection();
	setup_schema_and_seed(&db).await;

	// Act: typed single-hop select_related on registered #[model]
	let typed_orders = Order::objects()
		.select_related(Order::rel_buyer())
		.order_by(&["id"])
		.all_with_db(&mut db)
		.await
		.expect("typed select_related query should succeed");

	// Assert: root id and name columns are preserved (not overwritten by Account)
	let typed_ids: Vec<i64> = typed_orders.iter().map(|order| order.id).collect();
	let typed_names: Vec<&str> = typed_orders
		.iter()
		.map(|order| order.name.as_str())
		.collect();
	assert_eq!(typed_ids, vec![1, 2, 3]);
	assert_eq!(typed_names, vec!["order-1", "order-2", "order-3"]);

	// Act: first_with_db and get_with_db with typed select_related
	let first_order = Order::objects()
		.select_related(Order::rel_buyer())
		.order_by(&["id"])
		.first_with_db(&mut db)
		.await
		.expect("typed select_related first_with_db should succeed")
		.expect("first order should exist");
	let third_order = Order::objects()
		.select_related(Order::rel_buyer())
		.filter(Filter::new("id", FilterOperator::Eq, FilterValue::Int(3)))
		.get_with_db(&mut db)
		.await
		.expect("typed select_related get_with_db should succeed");

	// Assert
	assert_eq!((first_order.id, first_order.name.as_str()), (1, "order-1"));
	assert_eq!((third_order.id, third_order.name.as_str()), (3, "order-3"));

	// Act: string select_related on registered #[model]
	let string_orders = Order::objects()
		.select_related(["buyer"])
		.order_by(&["id"])
		.all_with_db(&mut db)
		.await
		.expect("string select_related query should succeed");

	// Assert
	let string_ids: Vec<i64> = string_orders.iter().map(|order| order.id).collect();
	let string_names: Vec<&str> = string_orders
		.iter()
		.map(|order| order.name.as_str())
		.collect();
	assert_eq!(string_ids, vec![1, 2, 3]);
	assert_eq!(string_names, vec!["order-1", "order-2", "order-3"]);

	// Act: nested multi-hop typed select_related (Order -> Account -> optional Org)
	let nested_orders = Order::objects()
		.select_related(Order::rel_buyer().into_typed().rel_org())
		.order_by(&["id"])
		.all_with_db(&mut db)
		.await
		.expect("nested typed select_related query should succeed");

	// Assert: root columns survive multi-hop join where all three tables share id and name
	let nested_ids: Vec<i64> = nested_orders.iter().map(|order| order.id).collect();
	let nested_names: Vec<&str> = nested_orders
		.iter()
		.map(|order| order.name.as_str())
		.collect();
	assert_eq!(nested_ids, vec![1, 2, 3]);
	assert_eq!(nested_names, vec!["order-1", "order-2", "order-3"]);

	// Act: convention-based string select_related on unregistered Model
	let legacy_string_orders = QuerySet::<LegacyOrder>::new()
		.select_related(["buyer"])
		.order_by(&["id"])
		.all_with_db(&mut db)
		.await
		.expect("convention-based string select_related should succeed");

	// Assert
	let legacy_string_ids: Vec<Option<i64>> =
		legacy_string_orders.iter().map(|order| order.id).collect();
	let legacy_string_names: Vec<&str> = legacy_string_orders
		.iter()
		.map(|order| order.name.as_str())
		.collect();
	assert_eq!(legacy_string_ids, vec![Some(1), Some(2), Some(3)]);
	assert_eq!(
		legacy_string_names,
		vec!["legacy-order-1", "legacy-order-2", "legacy-order-3"]
	);

	// Act: typed select_related on unregistered Model
	let legacy_path =
		RelationPath::<LegacyOrder, LegacyBuyer>::from_descriptor::<LegacyOrderBuyerDescriptor>();
	let legacy_typed_orders = QuerySet::<LegacyOrder>::new()
		.select_related(legacy_path)
		.order_by(&["id"])
		.all_with_db(&mut db)
		.await
		.expect("unregistered typed select_related should succeed");

	// Assert
	let legacy_typed_ids: Vec<Option<i64>> =
		legacy_typed_orders.iter().map(|order| order.id).collect();
	let legacy_typed_names: Vec<&str> = legacy_typed_orders
		.iter()
		.map(|order| order.name.as_str())
		.collect();
	assert_eq!(legacy_typed_ids, vec![Some(1), Some(2), Some(3)]);
	assert_eq!(
		legacy_typed_names,
		vec!["legacy-order-1", "legacy-order-2", "legacy-order-3"]
	);

	// Assert eager hydration cache: delete backing tables so only cached related models can satisfy lookups.
	#[cfg(feature = "migrations")]
	{
		db.execute("DELETE FROM sr_accounts", Vec::new())
			.await
			.expect("deleting sr_accounts should succeed");
		db.execute("DELETE FROM sr_orgs", Vec::new())
			.await
			.expect("deleting sr_orgs should succeed");

		let mut cached_buyers = Vec::new();
		for order in &typed_orders {
			let buyer = order
				.buyer(&mut db)
				.await
				.expect("cached buyer lookup should succeed")
				.expect("buyer should be eagerly cached");
			cached_buyers.push((buyer.id, buyer.name));
		}
		assert_eq!(
			cached_buyers,
			vec![
				(1, "acct-1".to_string()),
				(2, "acct-2".to_string()),
				(2, "acct-2".to_string()),
			]
		);

		let first_nested_buyer = nested_orders[0]
			.buyer(&mut db)
			.await
			.expect("cached nested buyer lookup should succeed")
			.expect("first nested buyer should be cached");
		let first_nested_org = first_nested_buyer
			.org(&mut db)
			.await
			.expect("cached org lookup should succeed")
			.expect("first buyer org should be cached");
		assert_eq!(
			(first_nested_org.id, first_nested_org.name.as_str()),
			(10, "org-10")
		);

		let second_nested_buyer = nested_orders[1]
			.buyer(&mut db)
			.await
			.expect("cached second buyer lookup should succeed")
			.expect("second nested buyer should be cached");
		assert!(
			second_nested_buyer
				.org(&mut db)
				.await
				.expect("cached null org lookup should succeed")
				.is_none()
		);
	}
}

#[cfg(feature = "sqlite")]
#[rstest]
#[tokio::test]
async fn select_related_preserves_root_columns_on_sqlite() {
	let fixture = sqlite_fixture().await;
	verify_typed_and_string_select_related(fixture).await;
}

#[cfg(feature = "postgres")]
#[rstest]
#[tokio::test]
async fn select_related_preserves_root_columns_on_postgres() {
	let fixture = postgres_fixture().await;
	verify_typed_and_string_select_related(fixture).await;
}

#[cfg(feature = "mysql")]
#[rstest]
#[tokio::test]
async fn select_related_preserves_root_columns_on_mysql() {
	let fixture = mysql_fixture().await;
	verify_typed_and_string_select_related(fixture).await;
}
