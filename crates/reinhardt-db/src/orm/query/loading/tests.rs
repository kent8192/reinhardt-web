use crate::associations::{ForeignKeyField, ManyToManyField, OneToOneField};
use crate::backends::types::{QueryResult, QueryValue, Row, TransactionExecutor};
use crate::orm::query::QuerySet;
use crate::orm::{
	DatabaseField, ExecutionContextId, FieldCodecContext, FieldCodecError, Model,
	write_unit::TransactionExecutorOrm,
};
use reinhardt_core::{exception::Result, macros::model};
use reinhardt_query::prelude::{PostgresQueryBuilder, QueryStatementBuilder};
use rstest::rstest;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Tenant(i64);

impl DatabaseField for Tenant {
	type Storage = i64;

	fn encode_database(&self) -> std::result::Result<i64, FieldCodecError> {
		Ok(self.0 + 100)
	}

	fn decode_database(
		value: i64,
		_: &FieldCodecContext,
	) -> std::result::Result<Self, FieldCodecError> {
		Ok(Self(value - 100))
	}
}

#[model(app_label = "eager", table_name = "attachments")]
struct ChannelAttachment {
	#[field(primary_key = true)]
	id: i64,
	#[field(db_column = "local_scope")]
	tenant: Tenant,
	#[rel(foreign_key, shared_fields = ["tenant"], to_field = "code", db_column = "blob_ref", null = true, related_name = "attachments")]
	object: ForeignKeyField<"storage.Blob", Uuid>,
}

#[model(app_label = "storage", table_name = "stored_blobs")]
struct Blob {
	#[field(primary_key = true, db_column = "blob_pk")]
	id: i64,
	#[field(db_column = "scope")]
	tenant: Tenant,
	#[field(db_column = "external_id")]
	code: Uuid,
	#[rel(foreign_key, to_field = "name", db_column = "owner_name")]
	owner: ForeignKeyField<"eager.Person", String>,
}

#[model(app_label = "eager", table_name = "people")]
struct Person {
	#[field(primary_key = true, db_column = "person_pk")]
	id: i64,
	#[field(max_length = 64, db_column = "handle")]
	name: String,
	#[rel(foreign_key, null = true)]
	manager: ForeignKeyField<"Person", i64>,
	#[rel(
		many_to_many,
		through = "teams_people",
		source_field = "member",
		target_field = "team",
		related_name = "members"
	)]
	teams: ManyToManyField<Person, Team>,
}

#[model(app_label = "eager", table_name = "teams")]
struct Team {
	#[field(primary_key = true)]
	id: i64,
	#[rel(one_to_one)]
	lead: OneToOneField<"Person", i64>,
}

struct Recording {
	scope: Option<ExecutionContextId>,
	replies: VecDeque<Vec<Row>>,
	calls: Vec<(String, Vec<QueryValue>)>,
}

impl Recording {
	fn new(replies: impl IntoIterator<Item = Vec<Row>>) -> Self {
		Self {
			scope: Some(ExecutionContextId::next()),
			replies: replies.into_iter().collect(),
			calls: Vec::new(),
		}
	}

	fn db(&mut self) -> TransactionExecutorOrm<'_> {
		TransactionExecutorOrm::new(self)
	}
}

#[async_trait::async_trait]
impl TransactionExecutor for Recording {
	fn execution_context_id(&self) -> Option<ExecutionContextId> {
		self.scope
	}

	fn event_hooks(
		&self,
	) -> Option<std::sync::Arc<dyn crate::backends::events::ConnectionEventHooks>> {
		None
	}

	async fn fetch_all(&mut self, sql: &str, params: Vec<QueryValue>) -> Result<Vec<Row>> {
		self.calls.push((sql.to_owned(), params));
		Ok(self
			.replies
			.pop_front()
			.unwrap_or_else(|| panic!("Unexpected query {sql}")))
	}

	async fn fetch_optional(&mut self, sql: &str, params: Vec<QueryValue>) -> Result<Option<Row>> {
		Ok(self.fetch_all(sql, params).await?.pop())
	}

	async fn fetch_one(&mut self, _: &str, _: Vec<QueryValue>) -> Result<Row> {
		unreachable!()
	}

	async fn execute(&mut self, _: &str, _: Vec<QueryValue>) -> Result<QueryResult> {
		unreachable!()
	}

	async fn commit(self: Box<Self>) -> Result<()> {
		unreachable!()
	}

	async fn rollback(self: Box<Self>) -> Result<()> {
		unreachable!()
	}
}

const CODE: Uuid = Uuid::from_u128(42);

fn attachment(id: i64, tenant: i64, code: Option<Uuid>) -> Row {
	let mut row = Row::new();
	row.insert("id".into(), id.into());
	row.insert("local_scope".into(), tenant.into());
	row.insert(
		"blob_ref".into(),
		code.map_or(QueryValue::Null, QueryValue::Uuid),
	);
	row
}

fn blob(id: i64, tenant: i64, owner: &str) -> Row {
	let mut row = Row::new();
	row.insert("blob_pk".into(), id.into());
	row.insert("scope".into(), tenant.into());
	row.insert("external_id".into(), CODE.into());
	row.insert("owner_name".into(), owner.into());
	row
}

fn person(id: i64, name: &str, manager: i64) -> Row {
	let mut row = Row::new();
	row.insert("person_pk".into(), id.into());
	row.insert("handle".into(), name.into());
	row.insert("manager_id".into(), manager.into());
	row
}

fn join(root: &mut Row, hop: usize, row: Row) {
	for (column, value) in row.data {
		root.insert(format!("__sr_{hop}__{column}"), value);
	}
}

#[rstest]
#[tokio::test]
async fn joined_rows_cache_hits_misses_and_nested_models() {
	// Arrange
	let mut rows = vec![];
	for scope in [101, 102, 103] {
		let mut root = attachment(scope, scope, Some(CODE));
		let mut target = blob(scope + 10, scope, "alice");
		let mut owner = person(9, "alice", 9);
		if scope == 103 {
			for value in target.data.values_mut().chain(owner.data.values_mut()) {
				*value = QueryValue::Null;
			}
		}
		join(&mut root, 0, target);
		join(&mut root, 1, owner.clone());
		join(&mut root, 2, owner);
		rows.push(root);
	}
	let mut tx = Recording::new([rows]);

	// Act
	let roots = ChannelAttachment::objects()
		.select_related(["object", "object__owner__manager"])
		.all_with_db(&mut tx.db())
		.await
		.unwrap();

	// Assert
	assert_eq!(roots.len(), 3);
	assert_eq!(tx.calls.len(), 1);
	let sql = &tx.calls[0].0;
	assert_eq!(sql.matches("LEFT JOIN").count(), 3, "{sql}");
	assert!(
		sql.contains(r#""__sr_0"."scope" = "attachments"."local_scope""#),
		"{sql}"
	);
	assert!(
		sql.contains(r#""__sr_0"."external_id" = "attachments"."blob_ref""#),
		"{sql}"
	);
	assert!(
		sql.contains(r#""__sr_1"."handle" = "__sr_0"."owner_name""#),
		"{sql}"
	);
	assert!(
		sql.contains(r#""__sr_2"."person_pk" = "__sr_1"."manager_id""#),
		"{sql}"
	);
	for root in &roots[..2] {
		let target = root
			.object(&mut tx.db())
			.await
			.unwrap()
			.unwrap()
			.try_into_model::<Blob>()
			.unwrap();
		assert_eq!((target.id, target.tenant), (root.id + 10, root.tenant));
		let owner = target
			.owner(&mut tx.db())
			.await
			.unwrap()
			.unwrap()
			.try_into_model::<Person>()
			.unwrap();
		let manager = owner.manager(&mut tx.db()).await.unwrap().unwrap();
		assert_eq!(manager.get::<String>("name").unwrap(), "alice");
	}
	assert!(roots[2].object(&mut tx.db()).await.unwrap().is_none());
	assert_eq!(tx.calls.len(), 1);
}

#[rstest]
#[tokio::test]
async fn batches_distinct_tenant_keys_and_shares_cyclic_prefixes() {
	// Arrange
	let roots = vec![
		attachment(1, 101, Some(CODE)),
		attachment(2, 102, Some(CODE)),
		attachment(3, 103, Some(CODE)),
		attachment(4, 101, None),
		attachment(5, 101, Some(CODE)),
	];
	let mut tx = Recording::new([
		roots,
		vec![blob(20, 102, "bob"), blob(10, 101, "alice")],
		vec![person(8, "alice", 9), person(9, "bob", 9)],
		vec![person(9, "bob", 9)],
	]);

	// Act
	let roots = ChannelAttachment::objects()
		.prefetch_related(["object__owner", "object__owner__manager"])
		.all_with_executor(&mut tx)
		.await
		.unwrap();

	// Assert
	assert_eq!(tx.calls.len(), 4);
	let (sql, params) = &tx.calls[1];
	assert_eq!(sql.matches(" OR ").count(), 2, "{sql}");
	assert_eq!(sql.matches(" AND ").count(), 3, "{sql}");
	assert_eq!(
		params,
		&vec![
			101_i64.into(),
			CODE.into(),
			102_i64.into(),
			CODE.into(),
			103_i64.into(),
			CODE.into()
		]
	);
	assert!(tx.calls[2].0.contains(r#""handle" IN ("#));
	assert_eq!(tx.calls[3].1, vec![QueryValue::from(9_i64)]);
	let mut ids = vec![];
	for root in roots {
		let target = root.object(&mut tx.db()).await.unwrap();
		ids.push(
			target
				.as_ref()
				.map(|record| record.get::<i64>("id").unwrap()),
		);
		if let Some(record) = target {
			let blob = record.try_as_model::<Blob>().unwrap();
			let owner = blob.owner(&mut tx.db()).await.unwrap().unwrap();
			let manager = owner
				.try_as_model::<Person>()
				.unwrap()
				.manager(&mut tx.db())
				.await
				.unwrap()
				.unwrap();
			assert_eq!(manager.get::<i64>("id").unwrap(), 9);
		}
	}
	assert_eq!(ids, vec![Some(10), Some(20), None, None, Some(10)]);
	assert_eq!(tx.calls.len(), 4);
}

#[rstest]
#[tokio::test]
async fn first_prefetch_refreshes_misses_and_invalidates_on_key_or_context_change() {
	// Arrange
	let mut tx = Recording::new([
		vec![attachment(1, 101, Some(CODE))],
		vec![],
		vec![blob(10, 101, "a")],
		vec![blob(11, 102, "b")],
		vec![],
		vec![],
		vec![],
		vec![],
	]);

	// Act
	let mut root = ChannelAttachment::objects()
		.prefetch_related(["object"])
		.first_with_db(&mut tx.db())
		.await
		.unwrap()
		.unwrap();

	// Assert
	assert_eq!(tx.calls.len(), 2);
	assert!(root.object(&mut tx.db()).await.unwrap().is_none());
	assert_eq!(tx.calls.len(), 2);
	root.reload_object(&mut tx.db()).await.unwrap();
	assert_eq!(
		root.object(&mut tx.db())
			.await
			.unwrap()
			.unwrap()
			.get::<i64>("id")
			.unwrap(),
		10
	);
	assert_eq!(tx.calls.len(), 3);
	root.tenant = Tenant(2);
	assert_eq!(
		root.object(&mut tx.db())
			.await
			.unwrap()
			.unwrap()
			.get::<i64>("id")
			.unwrap(),
		11
	);
	assert_eq!(tx.calls.len(), 4);
	root.object_id = Some(Uuid::nil());
	assert!(root.object(&mut tx.db()).await.unwrap().is_none());
	assert_eq!(tx.calls.len(), 5);
	tx.scope = Some(ExecutionContextId::next());
	assert!(root.object(&mut tx.db()).await.unwrap().is_none());
	assert_eq!(tx.calls.len(), 6);
	tx.scope = None;
	for _ in 0..2 {
		assert!(root.object(&mut tx.db()).await.unwrap().is_none());
	}
	assert_eq!(tx.calls.len(), 8);
}

#[rstest]
#[tokio::test]
async fn empty_and_null_only_roots_skip_downstream_sql() {
	let mut tx = Recording::new([vec![], vec![attachment(1, 101, None)]]);
	let query = QuerySet::<ChannelAttachment>::new().prefetch_related(["object__owner"]);
	assert!(query.all_with_db(&mut tx.db()).await.unwrap().is_empty());
	let root = query.first_with_db(&mut tx.db()).await.unwrap().unwrap();
	assert!(root.object(&mut tx.db()).await.unwrap().is_none());
	assert_eq!(tx.calls.len(), 2);
}

#[rstest]
#[case("object__attachments")]
#[case("object__owner__teams")]
#[tokio::test]
async fn select_rejects_collection_steps_before_sql(#[case] path: &str) {
	let mut tx = Recording::new([]);
	let error = ChannelAttachment::objects()
		.select_related([path])
		.all_with_db(&mut tx.db())
		.await
		.unwrap_err();
	assert!(
		matches!(error, reinhardt_core::exception::Error::Validation(ref message)
        if message.contains(path) && message.contains("prefetch_related")),
		"{error}"
	);
	assert!(tx.calls.is_empty());
}

#[rstest]
#[case("eager_team_lead_set")]
#[case("team_set")]
fn reverse_one_to_one_uses_the_referencing_column(#[case] path: &str) {
	let sql = QuerySet::<Person>::new()
		.select_related([path])
		.select_related_query()
		.unwrap()
		.build(PostgresQueryBuilder)
		.0;
	assert!(
		sql.contains(
			r#"LEFT JOIN "teams" AS "__sr_0" ON "people"."person_pk" = "__sr_0"."lead_id""#
		),
		"{sql}"
	);
}

#[rstest]
#[tokio::test]
async fn reverse_and_through_collections_batch_once_per_shared_step() {
	// Arrange
	let mut team = Row::new();
	team.insert("id".into(), 4_i64.into());
	team.insert("lead_id".into(), 8_i64.into());
	let mut tx = Recording::new([
		vec![blob(20, 102, "bob"), blob(10, 101, "alice")],
		vec![
			attachment(1, 101, Some(CODE)),
			attachment(2, 102, Some(CODE)),
		],
		vec![person(8, "alice", 9), person(9, "bob", 9)],
		vec![blob(20, 102, "bob"), blob(10, 101, "alice")],
		vec![team],
		vec![person(8, "alice", 9)],
		vec![person(9, "bob", 9)],
	]);

	// Act
	QuerySet::<Blob>::new()
		.prefetch_related(["attachments__object", "owner__teams__members__manager"])
		.all_with_db(&mut tx.db())
		.await
		.unwrap();

	// Assert
	assert_eq!(tx.calls.len(), 7);
	let (sql, params) = &tx.calls[1];
	assert!(
		sql.contains(r#""local_scope" = $1"#) && sql.contains(r#""blob_ref" = $2"#),
		"{sql}"
	);
	assert_eq!(
		params,
		&vec![102_i64.into(), CODE.into(), 101_i64.into(), CODE.into()]
	);
	for (idx, column, key) in [(4, "member", 8), (5, "team", 4)] {
		let (sql, params) = &tx.calls[idx];
		assert!(sql.contains(r#"INNER JOIN "teams_people""#), "{sql}");
		assert!(sql.contains(&format!(r#""{column}" IN ("#)), "{sql}");
		assert_eq!(params[0], QueryValue::from(key as i64));
	}
	assert_eq!(tx.calls[6].1, vec![QueryValue::from(9_i64)]);
}

#[rstest]
#[tokio::test]
async fn joined_prefix_is_reused_by_sibling_batches() {
	let mut root = person(1, "root", 2);
	join(&mut root, 0, person(2, "lead", 3));
	let mut tx = Recording::new([vec![root], vec![person(3, "director", 3)], vec![]]);

	let root = Person::objects()
		.select_related(["manager"])
		.prefetch_related(["manager__manager", "manager__teams"])
		.first_with_db(&mut tx.db())
		.await
		.unwrap()
		.unwrap();

	assert_eq!(tx.calls.len(), 3);
	assert_eq!(tx.calls[1].1, vec![QueryValue::from(3_i64)]);
	assert_eq!(tx.calls[2].1, vec![QueryValue::from(2_i64)]);
	let manager = root
		.manager(&mut tx.db())
		.await
		.unwrap()
		.unwrap()
		.try_into_model::<Person>()
		.unwrap();
	let director = manager.manager(&mut tx.db()).await.unwrap().unwrap();
	assert_eq!(director.get::<String>("name").unwrap(), "director");
	assert_eq!(tx.calls.len(), 3);
}

#[rstest]
#[tokio::test]
async fn unknown_context_never_reuses_eager_results() {
	let mut tx = Recording::new([
		vec![person(1, "root", 2)],
		vec![person(2, "old", 2)],
		vec![person(2, "new", 2)],
		vec![],
	]);
	tx.scope = None;

	let root = Person::objects()
		.prefetch_related(["manager"])
		.first_with_db(&mut tx.db())
		.await
		.unwrap()
		.unwrap();

	assert_eq!(tx.calls.len(), 2);
	let fresh = root.manager(&mut tx.db()).await.unwrap().unwrap();
	assert_eq!(fresh.get::<String>("name").unwrap(), "new");
	assert!(root.manager(&mut tx.db()).await.unwrap().is_none());
	assert_eq!(tx.calls.len(), 4);
}

#[rstest]
#[case("missing")]
#[case("object__")]
#[case("object__missing")]
#[tokio::test]
async fn registered_paths_do_not_guess_missing_targets(#[case] path: &str) {
	let mut tx = Recording::new([]);
	for query in [
		ChannelAttachment::objects().select_related([path]),
		ChannelAttachment::objects().prefetch_related([path]),
	] {
		let error = query.all_with_db(&mut tx.db()).await.unwrap_err();
		assert!(
			matches!(error, reinhardt_core::exception::Error::Validation(ref message) if message.contains(path)),
			"{error}"
		);
	}
	assert!(tx.calls.is_empty());
}

#[rstest]
fn prefetch_preview_follows_the_full_reference_from_root_ids() {
	let queries = ChannelAttachment::objects()
		.prefetch_related(["object__owner"])
		.prefetch_related_queries(&[7, 9]);
	assert_eq!(queries.len(), 1);
	assert_eq!(queries[0].0, "object__owner");
	let (sql, values) = queries[0].1.build(PostgresQueryBuilder);
	assert_eq!(values.0, vec![7_i64.into(), 9_i64.into()]);
	assert!(
		sql.contains(r#"INNER JOIN "stored_blobs""#) && sql.contains(r#"INNER JOIN "people""#),
		"{sql}"
	);
	assert!(
		sql.contains(r#""__pf_0"."scope" = "root"."local_scope""#)
			&& sql.contains(r#""__pf_0"."external_id" = "root"."blob_ref""#),
		"{sql}"
	);
	assert!(
		sql.contains(r#""__pf_1"."handle" = "__pf_0"."owner_name""#),
		"{sql}"
	);
}

#[cfg(feature = "sqlite")]
#[rstest]
#[serial_test::serial(sqlx_drivers)]
#[tokio::test]
async fn default_connection_keeps_nested_records_after_rows_change() {
	use crate::orm::{
		OrmExecutor,
		manager::{get_connection, install_scoped_database},
	};
	use reinhardt_query::{ColumnDef, Query, QueryBuilder, SqliteQueryBuilder, Value};

	// Arrange
	let _scope = install_scoped_database("sqlite::memory:").await.unwrap();
	let mut db = get_connection().await.unwrap();
	let ddl = Query::create_table()
		.table("people")
		.col(ColumnDef::new("person_pk").integer().primary_key(true))
		.col(ColumnDef::new("handle").text())
		.col(ColumnDef::new("manager_id").integer())
		.to_owned();
	let (sql, _) = SqliteQueryBuilder.build_create_table(&ddl);
	db.execute(&sql, vec![]).await.unwrap();
	let insert = Query::insert()
		.into_table("people")
		.columns(["person_pk", "handle", "manager_id"])
		.values_panic([Value::from(1), "a".into(), 2.into()])
		.values_panic([Value::from(2), "b".into(), 1.into()])
		.build(SqliteQueryBuilder);
	db.execute_generated(insert, None).await.unwrap();

	// Act
	let joined = Person::objects()
		.select_related(["manager__manager"])
		.order_by(&["person_pk"])
		.first()
		.await
		.unwrap()
		.unwrap();
	let prefetched = Person::objects()
		.prefetch_related(["manager__manager"])
		.order_by(&["person_pk"])
		.all()
		.await
		.unwrap();
	db.execute_generated(
		Query::delete()
			.from_table("people")
			.build(SqliteQueryBuilder),
		None,
	)
	.await
	.unwrap();

	// Assert
	assert_eq!(joined.id, 1);
	assert_eq!(prefetched.len(), 2);
	for root in [&joined, &prefetched[0], &prefetched[1]] {
		let manager = root
			.manager(&mut db)
			.await
			.unwrap()
			.unwrap()
			.try_into_model::<Person>()
			.unwrap();
		assert_eq!(manager.id, 3 - root.id);
		assert_eq!(
			manager
				.manager(&mut db)
				.await
				.unwrap()
				.unwrap()
				.get::<i64>("id")
				.unwrap(),
			root.id
		);
		assert!(root.reload_manager(&mut db).await.unwrap().is_none());
	}
}

#[model(app_label = "eager", table_name = "folders")]
struct Folder {
	#[field(primary_key = true)]
	id: i64,
	#[field(db_column = "folder_scope")]
	tenant: Tenant,
	#[rel(
		many_to_many,
		through = "folder_contents",
		source_field = "folder_ref",
		target_field = "blob_ref",
		related_name = "folders"
	)]
	contents: ManyToManyField<Folder, Blob>,
}

#[model(app_label = "eager", table_name = "folder_contents")]
struct FolderContent {
	#[field(primary_key = true)]
	id: i64,
	#[field(db_column = "link_scope")]
	tenant: Tenant,
	#[rel(foreign_key, shared_fields = ["tenant"], db_column = "folder_ref")]
	folder: ForeignKeyField<"Folder", i64>,
	#[rel(foreign_key, shared_fields = ["tenant"], to_field = "code", db_column = "blob_ref")]
	object: ForeignKeyField<"storage.Blob", Uuid>,
}

#[rstest]
#[tokio::test]
async fn through_model_applies_both_shared_keys_in_both_directions() {
	let mut folder = Row::new();
	folder.insert("id".into(), 7_i64.into());
	folder.insert("folder_scope".into(), 101_i64.into());
	let mut tx = Recording::new([vec![folder.clone()], vec![blob(1, 101, "a")], vec![folder]]);

	Folder::objects()
		.prefetch_related(["contents__folders"])
		.all_with_db(&mut tx.db())
		.await
		.unwrap();

	assert_eq!(tx.calls.len(), 3);
	let (sql, params) = &tx.calls[1];
	assert_eq!(params, &vec![101_i64.into(), 7_i64.into()]);
	assert!(
		sql.contains(r#""stored_blobs"."scope" = "__through"."link_scope""#)
			&& sql.contains(r#""stored_blobs"."external_id" = "__through"."blob_ref""#)
			&& sql.contains(r#""__through"."folder_ref" = $2"#),
		"{sql}"
	);
	let (sql, params) = &tx.calls[2];
	assert_eq!(params, &vec![101_i64.into(), CODE.into()]);
	assert!(
		sql.contains(r#""folders"."folder_scope" = "__through"."link_scope""#)
			&& sql.contains(r#""folders"."id" = "__through"."folder_ref""#)
			&& sql.contains(r#""__through"."blob_ref" = $2"#),
		"{sql}"
	);
}

#[rstest]
#[case::only(QuerySet::only, &["id"])]
#[case::defer(QuerySet::defer, &["lead_id"])]
#[tokio::test]
async fn eager_loading_selects_the_keys_which_a_projection_omits(
	#[case] project: fn(QuerySet<Team>, &[&str]) -> QuerySet<Team>,
	#[case] fields: &[&str],
	#[values(true, false)] joined: bool,
) {
	// Arrange
	let owner = crate::backends::DatabaseConnection::connect_sqlite("sqlite::memory:")
		.await
		.unwrap();
	let lease = crate::orm::DatabaseConnectionLease::register(owner).unwrap();
	let mut db = lease.handle();
	for sql in [
		"CREATE TABLE people (person_pk INTEGER PRIMARY KEY, handle TEXT, manager_id INTEGER)",
		"CREATE TABLE teams (id INTEGER PRIMARY KEY, lead_id INTEGER)",
		"INSERT INTO people VALUES (7, 'Ada', NULL)",
		"INSERT INTO teams VALUES (1, 7)",
	] {
		db.execute(sql, vec![]).await.unwrap();
	}
	let teams = project(QuerySet::<Team>::new(), fields);
	let teams = if joined {
		teams.select_related(["lead"])
	} else {
		teams.prefetch_related(["lead"])
	};

	// Act
	let team = teams.all_with_db(&mut db).await.unwrap().pop().unwrap();
	let cached = team.lead(&mut db).await.unwrap().unwrap();
	let reloaded = team.reload_lead(&mut db).await.unwrap().unwrap();

	// Assert
	assert_eq!(team.lead_id, 7);
	for lead in [cached, reloaded] {
		assert_eq!(lead.try_into_model::<Person>().unwrap().id, 7);
	}
}

#[rstest]
#[tokio::test]
async fn eager_loading_selects_shared_and_collection_keys_once() {
	// Arrange
	let mut recording = Recording::new([vec![]]);
	let attachments = QuerySet::<ChannelAttachment>::new()
		.only(&["id", "blob_ref"])
		.prefetch_related(["object__owner", "object"]);

	// Act
	attachments.all_with_db(&mut recording.db()).await.unwrap();

	// Assert
	assert_eq!(
		recording.calls[0].0,
		r#"SELECT "id", "blob_ref", "local_scope" FROM "attachments""#
	);
}

#[model(app_label = "eager", table_name = "tags")]
struct Tag {
	#[field(primary_key = true, max_length = 32)]
	code: String,
}

#[model(app_label = "eager", table_name = "labels")]
struct Label {
	#[field(primary_key = true)]
	id: i64,
	#[rel(foreign_key)]
	tag: ForeignKeyField<"Tag", String>,
}

#[cfg(feature = "sqlite")]
async fn tagged_labels(
	labels: &[(i64, &str)],
	tags: &[&str],
) -> crate::orm::DatabaseConnectionLease {
	let owner = crate::backends::DatabaseConnection::connect_sqlite("sqlite::memory:")
		.await
		.unwrap();
	let lease = crate::orm::DatabaseConnectionLease::register(owner).unwrap();
	let db = lease.handle();
	for sql in [
		"CREATE TABLE tags (code TEXT COLLATE NOCASE PRIMARY KEY)",
		"CREATE TABLE labels (id INTEGER PRIMARY KEY, tag_id TEXT)",
	] {
		db.execute(sql, vec![]).await.unwrap();
	}
	for tag in tags {
		db.execute("INSERT INTO tags VALUES (?)", vec![(*tag).into()])
			.await
			.unwrap();
	}
	for (id, tag) in labels {
		db.execute(
			"INSERT INTO labels VALUES (?, ?)",
			vec![(*id).into(), (*tag).into()],
		)
		.await
		.unwrap();
	}
	lease
}

#[cfg(feature = "sqlite")]
#[rstest]
#[tokio::test]
async fn eager_loading_pairs_keys_with_the_database_collation() {
	// Arrange
	let tags: Vec<_> = (0..=100).map(|n| format!("TAG{n}")).collect();
	let mut codes: Vec<_> = (0..=100).map(|n| format!("tag{n}")).collect();
	codes.extend(["TAG0", "Tag0", "missing"].map(String::from));
	let labels: Vec<_> = (1..).zip(codes.iter().map(String::as_str)).collect();
	let tags: Vec<_> = tags.iter().map(String::as_str).collect();
	let lease = tagged_labels(&labels, &tags).await;
	let mut db = lease.handle();
	let expected: Vec<_> = codes
		.iter()
		.map(|code| (code != "missing").then(|| code.to_uppercase()))
		.collect();
	let query = || Label::objects().order_by(&["id"]);

	// Act
	let lazy = query().all_with_db(&mut db).await.unwrap();
	let mut targets = Vec::new();
	for label in &lazy {
		targets.push(label.tag(&mut db).await.unwrap());
	}
	let prefetched = query()
		.prefetch_related(["tag"])
		.all_with_db(&mut db)
		.await
		.unwrap();
	let joined = query()
		.select_related(["tag"])
		.all_with_db(&mut db)
		.await
		.unwrap();
	db.execute("DELETE FROM tags", vec![]).await.unwrap();

	// Assert
	let code = |target: Option<crate::orm::DynamicRecord>| {
		target.map(|record| record.get::<String>("code").unwrap())
	};
	assert_eq!(targets.into_iter().map(code).collect::<Vec<_>>(), expected);
	for eager in [&prefetched, &joined] {
		let mut targets = Vec::new();
		for label in eager {
			targets.push(code(label.tag(&mut db).await.unwrap()));
		}
		assert_eq!(targets, expected);
	}
}

#[model(app_label = "eager", table_name = "marks")]
struct Mark {
	#[field(primary_key = true, max_length = 32)]
	code: String,
	#[field(db_column = "__slot")]
	position: i64,
	#[field(db_column = "__slot_")]
	previous: i64,
}

#[model(app_label = "eager", table_name = "marked")]
struct Marked {
	#[field(primary_key = true)]
	id: i64,
	#[rel(foreign_key)]
	mark: ForeignKeyField<"Mark", String>,
}

#[cfg(feature = "sqlite")]
#[rstest]
#[tokio::test]
async fn prefetch_keeps_target_columns_named_like_the_key_slot() {
	// Arrange
	let owner = crate::backends::DatabaseConnection::connect_sqlite("sqlite::memory:")
		.await
		.unwrap();
	let lease = crate::orm::DatabaseConnectionLease::register(owner).unwrap();
	let mut db = lease.handle();
	for sql in [
		"CREATE TABLE marks (code TEXT COLLATE NOCASE PRIMARY KEY, __slot INTEGER, __slot_ INTEGER)",
		"CREATE TABLE marked (id INTEGER PRIMARY KEY, mark_id TEXT)",
		"INSERT INTO marks VALUES ('ABC', 5, 6)",
		"INSERT INTO marked VALUES (1, 'abc')",
	] {
		db.execute(sql, vec![]).await.unwrap();
	}

	// Act
	let marked = Marked::objects()
		.prefetch_related(["mark"])
		.all_with_db(&mut db)
		.await
		.unwrap();
	db.execute("DELETE FROM marks", vec![]).await.unwrap();

	// Assert
	let mark = marked[0].mark(&mut db).await.unwrap().unwrap();
	let mark = mark.try_as_model::<Mark>().unwrap();
	assert_eq!(
		(mark.code.as_str(), mark.position, mark.previous),
		("ABC", 5, 6)
	);
}

#[cfg(feature = "sqlite")]
#[rstest]
#[case::nested_scope(false)]
#[case::manual_savepoint(true)]
#[tokio::test]
async fn savepoint_rollback_drops_relations_cached_after_it(#[case] manual: bool) {
	use crate::orm::OrmExecutor;
	use reinhardt_core::exception::Error;

	// Arrange
	let lease = tagged_labels(&[(1, "draft")], &[]).await;
	let mut db = lease.handle();
	let label = QuerySet::<Label>::new()
		.first_with_db(&mut db)
		.await
		.unwrap()
		.unwrap();

	// Act
	let after = db
		.atomic(async |outer| {
			let insert = "INSERT INTO tags VALUES ('draft')";
			if manual {
				outer.savepoint("manual").await?;
				OrmExecutor::execute(outer, insert, vec![]).await?;
				assert!(label.tag(outer).await?.is_some());
				outer.rollback_to_savepoint("manual").await?;
			} else {
				let inner: Result<()> = outer
					.atomic(async |inner| {
						OrmExecutor::execute(inner, insert, vec![]).await?;
						assert!(label.tag(inner).await?.is_some());
						Err(Error::Internal("abandon".into()))
					})
					.await;
				assert!(inner.is_err());
			}
			label.tag(outer).await
		})
		.await
		.unwrap();

	// Assert
	assert!(after.is_none());
}

#[model(app_label = "eager", table_name = "slots")]
struct Slot {
	#[field(primary_key = true)]
	id: i64,
	tenant: i64,
	#[rel(foreign_key, shared_fields = ["tenant"], to_field = "code", related_name = "slots")]
	place: ForeignKeyField<"Place", i64>,
	#[rel(foreign_key, related_name = "previous_slots")]
	previous: ForeignKeyField<"Place", i64>,
}

#[model(app_label = "eager", table_name = "places")]
struct Place {
	#[field(primary_key = true)]
	id: i64,
	tenant: i64,
	code: i64,
}

#[cfg(feature = "sqlite")]
#[rstest]
#[case::composite("place__slots", 1_001)]
#[case::single("previous__previous_slots", 32_767)]
#[tokio::test]
async fn prefetch_splits_keys_beyond_the_sqlite_statement_limits(
	#[case] path: &str,
	#[case] rows: i64,
) {
	// Arrange
	let owner = crate::backends::DatabaseConnection::connect_sqlite("sqlite::memory:")
		.await
		.unwrap();
	let lease = crate::orm::DatabaseConnectionLease::register(owner).unwrap();
	let mut db = lease.handle();
	let numbers = "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?)";
	for ddl in [
		"CREATE TABLE places (id INTEGER PRIMARY KEY, tenant INTEGER, code INTEGER)",
		"CREATE TABLE slots (id INTEGER PRIMARY KEY, tenant INTEGER, place_id INTEGER, previous_id INTEGER)",
		"CREATE INDEX places_key ON places (tenant, code)",
		"CREATE INDEX slots_key ON slots (tenant, place_id)",
		"CREATE INDEX slots_previous ON slots (previous_id)",
	] {
		db.execute(ddl, vec![]).await.unwrap();
	}
	for insert in [
		format!("INSERT INTO places {numbers} SELECT i, i, i + 7 FROM n"),
		format!("INSERT INTO slots {numbers} SELECT i, i, i + 7, i FROM n"),
	] {
		db.execute(&insert, vec![rows.into()]).await.unwrap();
	}

	// Act
	let slots = Slot::objects()
		.prefetch_related([path])
		.order_by(&["id"])
		.all_with_db(&mut db)
		.await
		.unwrap();
	db.execute("DELETE FROM places", vec![]).await.unwrap();

	// Assert
	assert_eq!(slots.len(), rows as usize);
	for index in [0, 499, 500, 1_000, slots.len() - 1] {
		let slot = &slots[index];
		let place = if path.starts_with("place") {
			slot.place(&mut db).await.unwrap()
		} else {
			slot.previous(&mut db).await.unwrap()
		};
		assert_eq!(
			place.unwrap().try_as_model::<Place>().unwrap().id,
			slot.id,
			"key {index} must stay cached"
		);
	}
}

#[model(app_label = "eager", table_name = "shelves")]
struct Shelf {
	#[field(primary_key = true, db_column = "shelf_pk")]
	id: i64,
	#[field(db_column = "eager_volume_shelf_set")]
	position: i64,
	#[field(skip = true)]
	#[serde(default)]
	#[rel(one_to_many, to = Volume, foreign_key = "shelf_ref")]
	volumes: Vec<Volume>,
	#[field(skip = true)]
	#[serde(default)]
	#[rel(one_to_many, to = Note, foreign_key = "subject", to_field = "position")]
	notes: Vec<Note>,
	#[field(skip = true)]
	#[serde(default)]
	#[rel(one_to_many, to = Person, foreign_key = "manager_id")]
	strangers: Vec<Person>,
}

#[model(app_label = "eager", table_name = "volumes")]
struct Volume {
	#[field(primary_key = true)]
	id: i64,
	#[rel(foreign_key, db_column = "shelf_ref")]
	shelf: ForeignKeyField<"Shelf", i64>,
	#[rel(foreign_key, related_name = "archived")]
	archive: ForeignKeyField<"Shelf", i64>,
	#[rel(foreign_key)]
	overflow: ForeignKeyField<"Shelf", i64>,
}

#[model(app_label = "eager", table_name = "notes")]
struct Note {
	#[field(primary_key = true)]
	id: i64,
	#[field(db_column = "subject_ref")]
	subject: i64,
}

#[rstest]
#[case::declared_reference("volumes", r#""volumes" WHERE "volumes"."shelf_ref" IN ("#, 5)]
#[case::plain_column("notes", r#""notes" WHERE "notes"."subject_ref" IN ("#, 7)]
#[case::reverse_accessor(
	"eager_volume_shelf_set_cfc9b3008688",
	r#""volumes" WHERE "volumes"."shelf_ref" IN ("#,
	5
)]
#[tokio::test]
async fn collections_resolve_by_declared_and_published_names(
	#[case] path: &str,
	#[case] expected: &str,
	#[case] key: i64,
) {
	// Arrange
	let mut shelf = Row::new();
	shelf.insert("shelf_pk".into(), 5_i64.into());
	shelf.insert("eager_volume_shelf_set".into(), 7_i64.into());
	let mut tx = Recording::new([vec![shelf], vec![]]);

	// Act
	let shelves = Shelf::objects()
		.prefetch_related([path])
		.all_with_db(&mut tx.db())
		.await
		.unwrap();

	// Assert
	assert_eq!(shelves.len(), 1);
	assert_eq!(tx.calls.len(), 2);
	let (sql, params) = &tx.calls[1];
	assert!(sql.contains(expected), "{sql}");
	assert_eq!(params, &vec![QueryValue::from(key)]);
}

#[rstest]
#[case::column_name("eager_volume_shelf_set", "unknown or ambiguous")]
#[case::ambiguous_alias("volume_set", "unknown or ambiguous")]
#[case::other_target("strangers", "conflicts with eager.Person.manager")]
#[tokio::test]
async fn collections_reject_names_without_one_matching_reference(
	#[case] path: &str,
	#[case] reason: &str,
) {
	let mut tx = Recording::new([]);

	let error = Shelf::objects()
		.prefetch_related([path])
		.all_with_db(&mut tx.db())
		.await
		.unwrap_err()
		.to_string();

	assert!(error.contains(path) && error.contains(reason), "{error}");
	assert!(tx.calls.is_empty());
}

#[rstest]
#[case::same_relationship("Volume", "shelf_ref", true)]
#[case::other_column("Volume", "archive_id", false)]
#[case::other_model("Note", "shelf_ref", false)]
fn related_names_only_share_the_collection_they_reverse(
	#[case] source: &str,
	#[case] column: &str,
	#[case] accepted: bool,
) {
	use crate::migrations::model_registry::{ModelMetadata, ModelRegistry, global_registry};
	let registry = ModelRegistry::new();
	registry.register_model(global_registry().get_model("eager", "Shelf").unwrap());
	let volume = global_registry().get_model("eager", "Volume").unwrap();
	let mut source = ModelMetadata::new("eager", source, "sources");
	let reference = volume.fields["shelf_ref"]
		.clone()
		.with_param("rust_field_name", "shelf")
		.with_param("related_name", "volumes")
		.with_param("db_column", column);
	source.add_field(column.into(), reference);
	registry.register_model(source);

	let result = registry.validate_relationships();

	assert_eq!(result.is_ok(), accepted, "{result:?}");
	if let Err(error) = result {
		assert!(error.to_string().contains("related_name 'volumes'"));
	}
}

#[rstest]
#[case::declared("handle", "handle")]
#[case::placeholder("id", "person_pk")]
fn references_keep_an_explicit_target_column(#[case] declared: &str, #[case] expected: &str) {
	use crate::migrations::model_registry::global_registry;
	use crate::orm::relation_loading::Relation;
	let mut team = global_registry().get_model("eager", "Team").unwrap();
	let people = global_registry().get_model("eager", "Person").unwrap();
	let lead = team.fields.get_mut("lead_id").unwrap();
	lead.foreign_key.as_mut().unwrap().referenced_column = declared.into();
	let key = &people.fields[expected];
	lead.field_type = key.field_type.clone();
	lead.params.remove("max_length");
	if let Some(length) = key.params.get("max_length") {
		lead.params.insert("max_length".into(), length.clone());
	}
	if declared != "id" {
		*lead = lead.clone().with_rust_type::<String>();
	}

	let relation = Relation::forward(&team, "lead").unwrap();

	let columns: Vec<_> = relation
		.target_columns
		.iter()
		.map(|column| column.physical.as_str())
		.collect();
	assert_eq!(columns, [expected]);
}

#[model(app_label = "eager_typed", table_name = "typed_orgs")]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct TypedOrg {
	#[field(primary_key = true)]
	id: i64,
	#[field(max_length = 64)]
	name: String,
}

#[model(app_label = "eager_typed", table_name = "typed_accounts")]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct TypedAccount {
	#[field(primary_key = true)]
	id: i64,
	#[field(max_length = 64)]
	name: String,
	#[rel(foreign_key, null = true)]
	org: ForeignKeyField<TypedOrg, i64>,
}

#[model(app_label = "eager_typed", table_name = "typed_orders")]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct TypedOrder {
	#[field(primary_key = true)]
	id: i64,
	#[field(max_length = 64)]
	name: String,
	#[rel(foreign_key)]
	buyer: ForeignKeyField<TypedAccount, i64>,
}

#[rstest]
fn typed_select_related_projects_unique_aliases_and_reuses_planned_join() {
	// Arrange
	let queryset = TypedOrder::objects()
		.select_related(TypedOrder::rel_buyer())
		.select_related(["buyer"])
		.filter(
			TypedOrder::rel_buyer()
				.field(TypedAccount::field_name())
				.eq("alice"),
		);

	// Act
	let sql = queryset
		.to_sql()
		.expect("typed select_related SQL should compile");

	// Assert
	assert_eq!(sql.matches(r#"JOIN "typed_accounts""#).count(), 1, "{sql}");
	assert!(!sql.contains(r#""buyer".*"#), "{sql}");
	assert!(sql.contains(r#""buyer"."id" AS "__sr_0__id""#), "{sql}");
	assert!(sql.contains(r#""buyer"."name" AS "__sr_0__name""#), "{sql}");
	assert!(
		sql.contains(r#""buyer"."org_id" AS "__sr_0__org_id""#),
		"{sql}"
	);
}

#[rstest]
fn nested_typed_select_related_uses_rebased_planned_aliases_with_unique_projections() {
	// Arrange
	let queryset = QuerySet::<TypedOrder>::new()
		.from_as("buyer")
		.select_related(TypedOrder::rel_buyer().into_typed().rel_org());

	// Act
	let sql = queryset
		.to_sql()
		.expect("rebased nested typed select_related SQL should compile");

	// Assert
	assert_eq!(sql.matches(r#"JOIN "typed_accounts""#).count(), 1, "{sql}");
	assert_eq!(sql.matches(r#"JOIN "typed_orgs""#).count(), 1, "{sql}");
	assert!(!sql.contains(r#""buyer__buyer".*"#), "{sql}");
	assert!(!sql.contains(r#""buyer__buyer__org".*"#), "{sql}");
	assert!(
		sql.contains(r#""buyer__buyer"."id" AS "__sr_0__id""#),
		"{sql}"
	);
	assert!(
		sql.contains(r#""buyer__buyer"."name" AS "__sr_0__name""#),
		"{sql}"
	);
	assert!(
		sql.contains(r#""buyer__buyer__org"."id" AS "__sr_1__id""#),
		"{sql}"
	);
	assert!(
		sql.contains(r#""buyer__buyer__org"."name" AS "__sr_1__name""#),
		"{sql}"
	);
}
