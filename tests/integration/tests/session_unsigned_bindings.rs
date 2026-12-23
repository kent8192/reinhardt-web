//! Public Session queries preserve supported unsigned filter values through
//! query construction, prepared arguments, SQLite execution, and model hydration.
//!
//! On main, `FilterValue::from(u64)` converts supported values to signed integers.
//! Direct `BigUnsigned` conversion and overflow rejection therefore remain binder
//! component tests; the public filter API cannot exercise that representation.

use reinhardt_db::orm::{
	DatabaseConnection, Filter, FilterOperator, FilterValue, Manager, Model,
	connection::{BackendsConnection, DatabaseConnectionLease},
	fields::{BigIntegerField, Field},
	inspection::FieldInfo,
	model::FieldSelector,
	query::QuerySet,
	session::Session,
};
use reinhardt_query::{
	ColumnDef, Iden, IntoIden, Query, QueryStatementBuilder, SqliteQueryBuilder,
};
use reinhardt_test::fixtures::loader::temp_dir;
use rstest::*;
use serde::{Deserialize, Serialize};
use tempfile::TempDir;

#[derive(Debug, Iden)]
enum SessionUnsignedRecord {
	Table,
	Id,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct UnsignedRecord {
	id: i64,
}

#[derive(Clone)]
struct UnsignedRecordFields;

impl FieldSelector for UnsignedRecordFields {
	fn with_alias(self, _alias: &str) -> Self {
		self
	}
}

impl Model for UnsignedRecord {
	type PrimaryKey = i64;
	type Fields = UnsignedRecordFields;
	type Objects = Manager<Self>;

	fn table_name() -> &'static str {
		"session_unsigned_record"
	}

	fn new_fields() -> Self::Fields {
		UnsignedRecordFields
	}

	fn primary_key(&self) -> Option<Self::PrimaryKey> {
		Some(self.id)
	}

	fn set_primary_key(&mut self, value: Self::PrimaryKey) {
		self.id = value;
	}

	fn field_metadata() -> Vec<FieldInfo> {
		let mut id = BigIntegerField::new();
		id.base.primary_key = true;
		id.set_attributes_from_name("id");
		vec![FieldInfo::from_field(&id)]
	}
}

/// Fields drop in order: the connection closes before its database directory.
struct SessionFixture {
	connection: DatabaseConnection,
	_lease: DatabaseConnectionLease,
	_directory: TempDir,
}

#[fixture]
async fn session_database(temp_dir: TempDir) -> SessionFixture {
	let database_url = format!(
		"sqlite://{}",
		temp_dir.path().join("session.sqlite").display()
	);
	let owner = BackendsConnection::connect_sqlite(&database_url)
		.await
		.unwrap();
	let lease = DatabaseConnectionLease::register(owner).unwrap();
	let connection = lease.handle();
	let schema = Query::create_table()
		.table(SessionUnsignedRecord::Table.into_iden())
		.col(
			ColumnDef::new(SessionUnsignedRecord::Id)
				.big_integer()
				.primary_key(true),
		)
		.to_string(SqliteQueryBuilder);
	connection.execute(&schema, Vec::new()).await.unwrap();
	SessionFixture {
		connection,
		_lease: lease,
		_directory: temp_dir,
	}
}

#[rstest]
#[case::zero(0, 0)]
#[case::ordinary(42, 42)]
#[case::above_i32_max((i32::MAX as u64) + 1, i64::from(i32::MAX) + 1)]
#[case::at_i64_max(i64::MAX as u64, i64::MAX)]
#[tokio::test]
async fn session_list_preserves_supported_unsigned_filters(
	#[future] session_database: SessionFixture,
	#[case] value: u64,
	#[case] expected: i64,
) {
	// Arrange: seed the independent signed oracle through reinhardt-query.
	let fixture = session_database.await;
	let insert = Query::insert()
		.into_table(SessionUnsignedRecord::Table.into_iden())
		.columns([SessionUnsignedRecord::Id])
		.values_panic([expected])
		.to_string(SqliteQueryBuilder);
	fixture
		.connection
		.execute(&insert, Vec::new())
		.await
		.unwrap();
	let session = Session::new(fixture.connection);
	let queryset = QuerySet::<UnsignedRecord>::new().filter(Filter::new(
		"id",
		FilterOperator::Eq,
		FilterValue::from(value),
	));

	// Act
	let records = session.list(&queryset).await.unwrap();

	// Assert: compare complete model rows, including values above i32::MAX.
	assert_eq!(records, vec![UnsignedRecord { id: expected }]);
}
