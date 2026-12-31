use reinhardt::model;
use reinhardt_db::{
	associations::{ForeignKeyField, OneToOneField},
	backends::{DatabaseConnection, DatabaseType},
	migrations::{
		DatabaseMigrationExecutor, Migration, MigrationAutodetector, ProjectState, SchemaEditor,
		global_registry,
	},
	orm::{CustomManager, DatabaseConnectionLease, Model},
};
use reinhardt_query::prelude::{
	MySqlQueryBuilder, PostgresQueryBuilder, Query, QueryStatementBuilder, SqliteQueryBuilder,
	Value, Values,
};
use reinhardt_test::fixtures::{mysql_container, postgres_container};
use rstest::rstest;

#[model(app_label = "teams", table_name = "teams")]
struct Team {
	#[field(primary_key = true)]
	id: i64,
	#[rel(foreign_key, deferrable = Deferred, db_constraint = "team_lead")]
	lead: ForeignKeyField<"people.Member", i64>,
}

#[model(app_label = "people", table_name = "members")]
struct Member {
	#[field(primary_key = true)]
	id: i64,
	#[rel(foreign_key, deferrable = Immediate, db_constraint = "member_team")]
	team: ForeignKeyField<"teams.Team", i64>,
}

#[model(app_label = "plain", table_name = "projects")]
struct Project {
	#[field(primary_key = true)]
	id: i64,
	#[rel(foreign_key)]
	owner: ForeignKeyField<"Owner", i64>,
}

#[model(app_label = "plain", table_name = "owners")]
struct Owner {
	#[field(primary_key = true)]
	id: i64,
	#[rel(foreign_key, null = true)]
	project: ForeignKeyField<"Project", i64>,
}

#[model(app_label = "profiles", table_name = "users_by_scope",
	constraints = [unique(fields = ["tenant", "code"], name = "tenant_code")])]
struct ScopedUser {
	#[field(primary_key = true)]
	id: i64,
	tenant: i64,
	code: i64,
}

#[model(app_label = "profiles", table_name = "profiles")]
struct Profile {
	#[field(primary_key = true)]
	id: i64,
	tenant: i64,
	#[rel(one_to_one, shared_fields = ["tenant"], to_field = "code")]
	user: OneToOneField<"ScopedUser", i64>,
}

fn generate(apps: &[&str]) -> Vec<Migration> {
	let registry = global_registry();
	let labels = apps.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
	assert!(
		registry
			.validate_relationships_for_apps(Some(&labels))
			.unwrap()
			.is_empty()
	);
	let mut state = ProjectState::new();
	for app in apps {
		for model in registry.get_app_models(app) {
			state.add_model(model.to_model_state());
		}
	}
	MigrationAutodetector::new(ProjectState::new(), state)
		.try_generate_migrations()
		.unwrap()
}

fn insert<const N: usize>(
	db: &DatabaseConnection,
	table: &'static str,
	columns: [&'static str; N],
	values: [i64; N],
) -> (String, Values) {
	let mut query = Query::insert();
	query
		.into_table(table)
		.columns(columns)
		.values_panic(values.map(Value::from));
	match db.database_type() {
		DatabaseType::Sqlite => query.build(SqliteQueryBuilder),
		DatabaseType::Postgres => query.build(PostgresQueryBuilder),
		DatabaseType::Mysql => query.build(MySqlQueryBuilder),
	}
}

async fn check_deferral(db: &DatabaseConnection) {
	// Arrange
	let plan = generate(&["teams", "people"]);
	let mut executor = DatabaseMigrationExecutor::new(db.clone());
	let team = |id, lead| insert(db, "teams", ["id", "lead_id"], [id, lead]);
	let member = |id, team| insert(db, "members", ["id", "team_id"], [id, team]);
	let applied = executor.apply_migrations(&plan).await.unwrap();
	assert_eq!(applied.applied.len(), 3);
	// Constraint timing is transaction control, outside the query builder's DML API.
	let defer = match db.database_type() {
		DatabaseType::Postgres => "SET CONSTRAINTS ALL DEFERRED",
		DatabaseType::Sqlite => "PRAGMA defer_foreign_keys = ON",
		DatabaseType::Mysql => unreachable!(),
	};

	// Act
	let mut tx = db.begin().await.unwrap();
	tx.execute_generated(team(1, 2), None).await.unwrap();
	tx.execute_generated(member(2, 1), None).await.unwrap();
	tx.commit().await.unwrap();
	let mut tx = db.begin().await.unwrap();
	let immediate = tx.execute_generated(member(4, 3), None).await.unwrap_err();
	tx.rollback().await.unwrap();
	let mut tx = db.begin().await.unwrap();
	tx.execute(defer, vec![]).await.unwrap();
	tx.execute_generated(member(4, 3), None).await.unwrap();
	tx.execute_generated(team(3, 4), None).await.unwrap();
	tx.commit().await.unwrap();

	// Assert
	assert!(
		immediate.to_string().to_lowercase().contains("foreign key"),
		"{immediate}"
	);
	for (statement, explicit) in [(team(5, 99), false), (member(6, 99), true)] {
		let mut tx = db.begin().await.unwrap();
		if explicit {
			tx.execute(defer, vec![]).await.unwrap();
		}
		tx.execute_generated(statement, None).await.unwrap();
		let error = tx.commit().await.unwrap_err();
		assert!(
			error.to_string().to_lowercase().contains("foreign key"),
			"{error}"
		);
	}
}

async fn check_uniqueness(db: &DatabaseConnection) {
	// Arrange
	let plan = generate(&["profiles"]);
	let mut executor = DatabaseMigrationExecutor::new(db.clone());
	executor.apply_migrations(&plan).await.unwrap();
	for tenant in [1, 2, 3] {
		let user = insert(
			db,
			"users_by_scope",
			["id", "tenant", "code"],
			[tenant, tenant, 7],
		);
		db.execute_generated(user, None).await.unwrap();
	}
	let profile = |id, tenant| insert(db, "profiles", ["id", "tenant", "user_id"], [id, tenant, 7]);

	// Act
	db.execute_generated(profile(1, 1), None).await.unwrap();
	db.execute_generated(profile(2, 2), None).await.unwrap();
	let duplicate = db.execute_generated(profile(3, 1), None).await.unwrap_err();
	let lease = DatabaseConnectionLease::register(db.clone()).unwrap();
	let mut upserts = Vec::new();
	for tenant in [2, 3] {
		let (profile, created) = Profile::objects()
			.get_or_create()
			.lookup(Profile::field_tenant(), tenant)
			.lookup(Profile::field_user_id(), 7)
			.default(Profile::field_id(), 9)
			.execute_with(&mut lease.handle())
			.await
			.unwrap();
		upserts.push((profile.id, profile.tenant, created));
	}

	// Assert
	assert!(
		duplicate.to_string().to_lowercase().contains("unique"),
		"{duplicate}"
	);
	assert_eq!(upserts, [(2, 2, false), (9, 3, true)]);
}

#[rstest]
#[tokio::test]
async fn generated_sqlite_constraints() {
	// Arrange
	let db = DatabaseConnection::connect_sqlite("sqlite::memory:")
		.await
		.unwrap();

	// Act and Assert
	check_deferral(&db).await;
	check_uniqueness(&db).await;
}

#[rstest]
#[tokio::test]
async fn generated_postgres_constraints() {
	// Arrange
	let (_container, _pool, _port, url) = postgres_container().await;
	let db = DatabaseConnection::connect_postgres(&url).await.unwrap();

	// Act and Assert
	check_deferral(&db).await;
	check_uniqueness(&db).await;
}

#[rstest]
#[tokio::test]
async fn mysql_rejects_explicit_timing_before_creating_any_tables() {
	// Arrange
	let (_container, _pool, _port, url) = mysql_container().await;
	let db = DatabaseConnection::connect_mysql(&url).await.unwrap();
	let mut executor = DatabaseMigrationExecutor::new(db.clone());

	// Act
	let error = executor
		.apply_migrations(&generate(&["teams", "people"]))
		.await
		.unwrap_err();

	// Assert
	assert!(
		error
			.to_string()
			.contains("MySQL does not support DEFERRABLE"),
		"{error}"
	);
	let mut editor = SchemaEditor::new(db.clone(), false, db.database_type())
		.await
		.unwrap();
	for table in ["reinhardt_migrations", "teams", "members"] {
		assert!(!editor.table_exists(table).await.unwrap(), "{table}");
	}
	let plan = generate(&["plain"]);
	assert_eq!(
		executor
			.apply_migrations(&plan)
			.await
			.unwrap()
			.applied
			.len(),
		1
	);
	for (table, field) in [("projects", "owner_id"), ("owners", "project_id")] {
		let statement = insert(&db, table, ["id", field], [1, 99]);
		let error = db.execute_generated(statement, None).await.unwrap_err();
		assert!(
			error.to_string().to_lowercase().contains("foreign key"),
			"{error}"
		);
	}
}
