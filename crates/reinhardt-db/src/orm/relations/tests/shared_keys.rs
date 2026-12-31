use crate::associations::{ForeignKeyField, OneToOneField};
use crate::backends::DatabaseConnection;
use crate::orm::{DatabaseConnectionLease, Model};
use reinhardt_core::macros::model;
use reinhardt_query::prelude::{QueryStatementBuilder, SqliteQueryBuilder};
use rstest::{fixture, rstest};

#[model(app_label = "shared_keys", table_name = "accounts")]
struct Account {
	#[field(primary_key = true)]
	id: i64,
	#[field(db_column = "scope")]
	tenant: i64,
	code: i64,
	#[field(skip = true)]
	#[serde(default)]
	#[rel(one_to_many, to = Order, foreign_key = "buyer_ref", to_field = "code")]
	orders: Vec<Order>,
	#[field(skip = true)]
	#[serde(default)]
	#[rel(one_to_many, to = Refund, foreign_key = "buyer_id")]
	refunds: Vec<Refund>,
}

#[model(app_label = "shared_keys", table_name = "profiles")]
struct Profile {
	#[field(primary_key = true)]
	id: i64,
	#[field(db_column = "local_scope")]
	tenant: i64,
	#[rel(one_to_one, shared_fields = ["tenant"], to_field = "code")]
	account: OneToOneField<Account, i64>,
}

#[model(app_label = "shared_keys", table_name = "orders")]
struct Order {
	#[field(primary_key = true)]
	id: i64,
	tenant: i64,
	#[rel(foreign_key, shared_fields = ["tenant"], to_field = "code", db_column = "buyer_ref")]
	buyer: ForeignKeyField<Account, i64>,
}

#[model(app_label = "shared_keys", table_name = "refunds")]
struct Refund {
	#[field(primary_key = true)]
	id: i64,
	tenant: i64,
	#[rel(foreign_key, shared_fields = ["tenant"])]
	buyer: ForeignKeyField<Account, i64>,
}

/// Two tenants whose accounts share the code 7.
#[fixture]
async fn accounts() -> DatabaseConnectionLease {
	let owner = DatabaseConnection::connect_sqlite("sqlite::memory:")
		.await
		.unwrap();
	let lease = DatabaseConnectionLease::register(owner).unwrap();
	let db = lease.handle();
	for sql in [
		"CREATE TABLE accounts (id INTEGER PRIMARY KEY, scope INTEGER, code INTEGER)",
		"CREATE TABLE profiles (id INTEGER PRIMARY KEY, local_scope INTEGER, account_id INTEGER)",
		"CREATE TABLE orders (id INTEGER PRIMARY KEY, tenant INTEGER, buyer_ref INTEGER)",
		"INSERT INTO accounts VALUES (1, 10, 7), (2, 20, 7)",
		"INSERT INTO profiles VALUES (1, 10, 7), (2, 20, 7)",
		"INSERT INTO orders VALUES (1, 10, 7), (2, 20, 7), (3, 20, 7)",
	] {
		db.execute(sql, vec![]).await.unwrap();
	}
	lease
}

#[rstest]
#[tokio::test]
async fn typed_paths_join_the_shared_columns(#[future] accounts: DatabaseConnectionLease) {
	// Arrange
	let lease = accounts.await;
	let mut db = lease.handle();

	// Act
	let profiles = Profile::objects()
		.filter(Profile::rel_account().into_typed().field_id().eq(2_i64))
		.all_with_db(&mut db)
		.await
		.unwrap();
	let buyers = Account::objects()
		.filter(Account::rel_orders().into_typed().field_id().eq(3_i64))
		.all_with_db(&mut db)
		.await
		.unwrap();
	let orders = Order::objects()
		.filter(Order::rel_buyer().into_typed().field_id().eq(2_i64))
		.order_by(&["id"])
		.all_with_db(&mut db)
		.await
		.unwrap();

	// Assert
	let ids: Vec<_> = profiles.iter().map(|profile| profile.id).collect();
	assert_eq!(ids, [2]);
	let ids: Vec<_> = buyers.iter().map(|account| account.id).collect();
	assert_eq!(ids, [2]);
	let ids: Vec<_> = orders.iter().map(|order| order.id).collect();
	assert_eq!(ids, [2, 3]);
}

#[model(app_label = "shared_keys", table_name = "regions")]
struct Region {
	#[field(primary_key = true)]
	id: i64,
	#[field(max_length = 16)]
	tenant: String,
	#[field(max_length = 16)]
	code: String,
	#[field(skip = true)]
	#[serde(default)]
	#[rel(one_to_many, to = Office, foreign_key = "region_id", to_field = "code")]
	offices: Vec<Office>,
	#[field(skip = true)]
	#[serde(default)]
	#[rel(one_to_many, to = Depot, foreign_key = "region_id", to_field = "code")]
	depots: Vec<Depot>,
}

#[model(app_label = "shared_keys", table_name = "offices")]
struct Office {
	#[field(primary_key = true)]
	id: i64,
	#[field(max_length = 16)]
	tenant: String,
	#[rel(foreign_key, shared_fields = ["tenant"], to_field = "code")]
	region: ForeignKeyField<Region, String>,
}

#[model(app_label = "shared_keys", table_name = "depots")]
struct Depot {
	#[field(primary_key = true)]
	id: i64,
	#[rel(one_to_one, to_field = "code")]
	region: OneToOneField<Region, String>,
}

#[rstest]
#[tokio::test]
async fn typed_paths_compare_keys_with_the_collation_of_the_referenced_column() {
	// Arrange
	let owner = DatabaseConnection::connect_sqlite("sqlite::memory:")
		.await
		.unwrap();
	let lease = DatabaseConnectionLease::register(owner).unwrap();
	let mut db = lease.handle();
	for sql in [
		"PRAGMA foreign_keys = ON",
		"CREATE TABLE regions (id INTEGER PRIMARY KEY, tenant TEXT COLLATE NOCASE, \
			code TEXT COLLATE NOCASE UNIQUE, UNIQUE (tenant, code))",
		"CREATE TABLE offices (id INTEGER PRIMARY KEY, tenant TEXT, region_id TEXT, \
			FOREIGN KEY (tenant, region_id) REFERENCES regions (tenant, code))",
		"CREATE TABLE depots (id INTEGER PRIMARY KEY, region_id TEXT REFERENCES regions (code))",
		"INSERT INTO regions VALUES (1, 'ACME', 'EAST')",
		"INSERT INTO offices VALUES (2, 'acme', 'east')",
		"INSERT INTO depots VALUES (3, 'east')",
	] {
		db.execute(sql, vec![]).await.unwrap();
	}

	// Act
	let office = Office::objects()
		.filter(Office::rel_region().into_typed().field_id().eq(1_i64))
		.all_with_db(&mut db)
		.await
		.unwrap();
	let depot = Depot::objects()
		.filter(Depot::rel_region().into_typed().field_id().eq(1_i64))
		.all_with_db(&mut db)
		.await
		.unwrap();
	let by_office = Region::objects()
		.filter(Region::rel_offices().into_typed().field_id().eq(2_i64))
		.all_with_db(&mut db)
		.await
		.unwrap();
	let by_depot = Region::objects()
		.filter(Region::rel_depots().into_typed().field_id().eq(3_i64))
		.all_with_db(&mut db)
		.await
		.unwrap();

	// Assert
	assert_eq!(office.len(), 1);
	assert_eq!(depot.len(), 1);
	assert_eq!(by_office.len(), 1);
	assert_eq!(by_depot.len(), 1);
}

#[rstest]
#[case::first_tenant(1, &[1])]
#[case::second_tenant(2, &[2, 3])]
#[tokio::test]
async fn reverse_accessors_match_the_whole_key(
	#[future] accounts: DatabaseConnectionLease,
	#[case] account: i64,
	#[case] expected: &[i64],
) {
	// Arrange
	let lease = accounts.await;
	let mut db = lease.handle();
	let account = Account::objects()
		.filter(Account::field_id().eq(account))
		.first_with_db(&mut db)
		.await
		.unwrap()
		.unwrap();

	// Act
	let orders = Order::buyer_accessor().reverse(&account);
	let rows = orders.all_with_conn(&mut db).await.unwrap();
	let count = orders.count_with_conn(&mut db).await.unwrap();

	// Assert
	let ids: Vec<_> = rows.iter().map(|order| order.id).collect();
	assert_eq!(ids, expected);
	assert_eq!(count, expected.len());
}

#[rstest]
fn typed_prefetch_previews_match_the_shared_columns() {
	// Arrange
	let accounts = Account::objects().prefetch_related(Account::rel_refunds());

	// Act
	let queries = accounts.prefetch_related_queries(&[1, 2]);

	// Assert
	assert_eq!(queries.len(), 1);
	assert_eq!(queries[0].0, "refunds");
	assert_eq!(
		queries[0].1.to_string(SqliteQueryBuilder),
		concat!(
			r#"SELECT "refunds".* FROM "refunds" AS "refunds" "#,
			r#"INNER JOIN "accounts" AS "__root" ON ("__root"."scope" = "refunds"."tenant" "#,
			r#"AND "__root"."id" = "refunds"."buyer_id") "#,
			r#"WHERE "refunds"."buyer_id" IN (1, 2)"#
		)
	);
}
