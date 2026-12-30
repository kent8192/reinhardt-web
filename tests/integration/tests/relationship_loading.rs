use reinhardt::model;
use reinhardt_core::exception::Result;
use reinhardt_db::{
	associations::ForeignKeyField,
	backends::{DatabaseConnection, QueryResult, QueryValue, Row},
	orm::{
		DatabaseBackend, DatabaseConnectionLease, ExecutionContextId, Model, OrmExecutor,
		WriteUnit, events::EventScope,
	},
};
use reinhardt_query::prelude::{
	ColumnDef, Query, QueryBuilder, QueryStatementBuilder, SqliteQueryBuilder, Value,
};
use rstest::{fixture, rstest};
use serde_json::json;

#[model(app_label = "files", table_name = "attachments")]
struct Attachment {
	#[field(primary_key = true)]
	id: i64,
	#[field(db_column = "workspace", max_length = 16)]
	tenant: String,
	#[rel(foreign_key, to_field = "code", shared_fields = ["tenant"], null = true, db_column = "file_key")]
	object: ForeignKeyField<"StoredFile", String>,
}

#[model(app_label = "files", table_name = "stored_files")]
struct StoredFile {
	#[field(primary_key = true)]
	id: i64,
	#[field(db_column = "scope", max_length = 16)]
	tenant: String,
	#[field(db_column = "file_code", max_length = 64)]
	code: String,
	#[rel(foreign_key, to_field = "name", shared_fields = ["tenant"], db_column = "owner_name")]
	owner: ForeignKeyField<"Owner", String>,
}

#[model(app_label = "files", table_name = "owners")]
struct Owner {
	#[field(primary_key = true)]
	id: i64,
	#[field(max_length = 16)]
	tenant: String,
	#[field(db_column = "handle", max_length = 64)]
	name: String,
}

struct Counted<'a> {
	inner: &'a mut dyn OrmExecutor,
	statements: usize,
}

impl<'a> Counted<'a> {
	fn new(inner: &'a mut dyn OrmExecutor) -> Self {
		Self {
			inner,
			statements: 0,
		}
	}

	fn assert_queries(&mut self, expected: usize) {
		assert_eq!(std::mem::take(&mut self.statements), expected);
	}
}

#[async_trait::async_trait]
impl OrmExecutor for Counted<'_> {
	fn backend(&self) -> DatabaseBackend {
		self.inner.backend()
	}
	fn event_scope(&self) -> Option<EventScope> {
		self.inner.event_scope()
	}
	fn execution_context_id(&self) -> Option<ExecutionContextId> {
		self.inner.execution_context_id()
	}
	async fn begin_write_unit(&mut self) -> Result<Box<dyn WriteUnit + '_>> {
		self.inner.begin_write_unit().await
	}
	async fn execute(&mut self, sql: &str, params: Vec<QueryValue>) -> Result<QueryResult> {
		self.statements += 1;
		self.inner.execute(sql, params).await
	}
	async fn fetch_all(&mut self, sql: &str, params: Vec<QueryValue>) -> Result<Vec<Row>> {
		self.statements += 1;
		self.inner.fetch_all(sql, params).await
	}
	async fn fetch_optional(&mut self, sql: &str, params: Vec<QueryValue>) -> Result<Option<Row>> {
		self.statements += 1;
		self.inner.fetch_optional(sql, params).await
	}
	async fn fetch_one(&mut self, sql: &str, params: Vec<QueryValue>) -> Result<Row> {
		self.statements += 1;
		self.inner.fetch_one(sql, params).await
	}
}

fn file(id: i64, tenant: &str, code: &str) -> (String, reinhardt_query::Values) {
	Query::insert()
		.into_table("stored_files")
		.columns(["id", "scope", "file_code", "owner_name"])
		.values_panic([Value::from(id), tenant.into(), code.into(), "alex".into()])
		.build(SqliteQueryBuilder)
}

#[fixture]
async fn database() -> DatabaseConnectionLease {
	let db = DatabaseConnection::connect_sqlite("sqlite::memory:")
		.await
		.unwrap();
	for (table, fields) in [
		("attachments", &["workspace", "file_key"][..]),
		("stored_files", &["scope", "file_code", "owner_name"]),
		("owners", &["tenant", "handle"]),
	] {
		let mut create = Query::create_table();
		create
			.table(table)
			.col(ColumnDef::new("id").integer().primary_key(true));
		for &column in fields {
			create.col(ColumnDef::new(column).text());
		}
		let (sql, _) = SqliteQueryBuilder.build_create_table(&create);
		db.execute(&sql, vec![]).await.unwrap();
	}
	for (id, tenant) in [(1_i64, "a"), (2, "b")] {
		for (table, columns, key) in [
			("attachments", ["id", "workspace", "file_key"], "shared"),
			("owners", ["id", "tenant", "handle"], "alex"),
		] {
			let insert = Query::insert()
				.into_table(table)
				.columns(columns)
				.values_panic([Value::from(id), tenant.into(), key.into()])
				.build(SqliteQueryBuilder);
			db.execute_generated(insert, None).await.unwrap();
		}
		db.execute_generated(file(id + 10, tenant, "shared"), None)
			.await
			.unwrap();
		db.execute_generated(file(id + 20, tenant, "alternate"), None)
			.await
			.unwrap();
	}
	let missing = Query::insert()
		.into_table("attachments")
		.columns(["id", "workspace", "file_key"])
		.values_panic([Value::from(3_i64), "c".into(), "shared".into()])
		.build(SqliteQueryBuilder);
	db.execute_generated(missing, None).await.unwrap();
	DatabaseConnectionLease::register(db).unwrap()
}

#[derive(Debug)]
enum Load {
	Direct,
	Join,
	Prefetch,
}

#[rstest]
#[case::direct(Load::Direct, 1, 5)]
#[case::join(Load::Join, 1, 0)]
// One query for the roots and one for each hop. The text key without a target
// adds one, because only the database can compare it with the rows found.
#[case::prefetch(Load::Prefetch, 4, 0)]
#[tokio::test]
async fn both_hops_match_the_tenant_and_preserve_the_wire_key(
	#[future] database: DatabaseConnectionLease,
	#[case] mode: Load,
	#[case] initial: usize,
	#[case] reads: usize,
) -> Result<()> {
	// Arrange
	let lease = database.await;
	let mut handle = lease.handle();
	let mut db = Counted::new(&mut handle);
	let query = Attachment::objects().all().order_by(&["id"]);
	let query = match mode {
		Load::Direct => query,
		Load::Join => query.select_related(["object__owner"]),
		Load::Prefetch => query.prefetch_related(["object__owner"]),
	};

	// Act
	let roots = query.all_with_db(&mut db).await?;
	db.assert_queries(initial);
	assert_eq!(roots.len(), 3);
	let mut found = Vec::new();
	for root in &roots[..2] {
		let object = root
			.object(&mut db)
			.await?
			.unwrap()
			.try_into_model::<StoredFile>()?;
		let owner = object
			.owner(&mut db)
			.await?
			.unwrap()
			.try_into_model::<Owner>()?;
		found.push((object.id, object.tenant, owner.id, owner.tenant));
		let info = serde_json::to_value(AttachmentInfo::from(root.clone())).unwrap();
		assert_eq!(info["object"], json!({"id":"shared"}));
	}

	// Assert
	assert_eq!(
		found,
		[
			(11, "a".into(), 1, "a".into()),
			(12, "b".into(), 2, "b".into())
		]
	);
	assert!(roots[2].object(&mut db).await?.is_none());
	db.assert_queries(reads);
	for root in &roots[..2] {
		let object = root.object(&mut db).await?.unwrap();
		assert_eq!(object.get::<i64>("id")?, root.id + 10);
	}
	assert!(roots[2].object(&mut db).await?.is_none());
	db.assert_queries(0);
	Ok(())
}

#[rstest]
#[tokio::test]
async fn missing_rows_cache_until_the_key_context_or_reload_changes(
	#[future] database: DatabaseConnectionLease,
) -> Result<()> {
	// Arrange
	let lease = database.await;
	let mut handle = lease.handle();
	let mut db = Counted::new(&mut handle);
	let mut root = Attachment {
		id: 5,
		tenant: "a".into(),
		object: Default::default(),
		object_id: None,
	};

	// Act
	assert!(root.object(&mut db).await?.is_none());
	db.assert_queries(0);
	root.object_id = Some("shared".into());
	assert_eq!(root.object(&mut db).await?.unwrap().get::<i64>("id")?, 11);
	db.assert_queries(1);
	root.tenant = "b".into();
	assert_eq!(root.object(&mut db).await?.unwrap().get::<i64>("id")?, 12);
	db.assert_queries(1);
	root.object_id = Some("alternate".into());
	assert_eq!(root.object(&mut db).await?.unwrap().get::<i64>("id")?, 22);
	db.assert_queries(1);

	// Assert
	lease
		.handle()
		.atomic(async |transaction| {
			let mut tx = Counted::new(transaction);
			for expected in [1, 0] {
				assert_eq!(root.object(&mut tx).await?.unwrap().get::<i64>("id")?, 22);
				tx.assert_queries(expected);
			}
			root.object_id = Some("pending".into());
			assert!(root.object(&mut tx).await?.is_none());
			tx.assert_queries(1);
			tx.inner
				.execute_generated(file(30, "b", "pending"), None)
				.await?;
			assert!(root.object(&mut tx).await?.is_none());
			tx.assert_queries(0);
			assert_eq!(
				root.reload_object(&mut tx)
					.await?
					.unwrap()
					.get::<i64>("id")?,
				30
			);
			tx.assert_queries(1);
			assert_eq!(root.object(&mut tx).await?.unwrap().get::<i64>("id")?, 30);
			tx.assert_queries(0);
			Ok::<_, reinhardt_core::exception::Error>(())
		})
		.await?;
	assert_eq!(root.object(&mut db).await?.unwrap().get::<i64>("id")?, 30);
	db.assert_queries(1);
	Ok(())
}
