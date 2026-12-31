//! Migrate an empty database from typed declarations, then reload through the ORM.
use reinhardt::db::{
	associations::ForeignKeyField,
	backends::DatabaseConnection,
	migrations::{
		DatabaseMigrationExecutor, MigrationAutodetector, ProjectState,
		model_registry::global_registry, operations::postgres::CreateExtension,
	},
	orm::{DatabaseConnectionLease, Model, Vector},
};
use reinhardt::model;
use reinhardt_test::fixtures::{cockroachdb_container, mysql_container, postgres_container};
use rstest::*;
use serial_test::serial;
use std::sync::Arc;
use testcontainers::{
	ContainerAsync, GenericImage, ImageExt,
	core::{IntoContainerPort, WaitFor},
	runners::AsyncRunner,
};

#[model(app_label = "library")]
struct Shelf {
	#[field(primary_key = true)]
	id: Option<i64>,
	#[field(max_length = 100)]
	title: String,
}

#[model(app_label = "library")]
struct Book {
	#[field(primary_key = true)]
	id: Option<i64>,
	#[field(max_length = 100)]
	title: String,
	#[rel(foreign_key, related_name = "books")]
	shelf: ForeignKeyField<Shelf>,
}

#[model(app_label = "library")]
struct Embedding {
	#[field(primary_key = true)]
	id: Option<i64>,
	#[rel(foreign_key)]
	shelf: ForeignKeyField<Shelf>,
	value: Vector<3>,
}

async fn migrate(db: DatabaseConnection, child: &str) -> DatabaseConnectionLease {
	let mut state = ProjectState::new();
	for model in ["Shelf", child] {
		state.add_model(
			global_registry()
				.find_model_qualified("library", model)
				.unwrap()
				.to_model_state(),
		);
	}
	let mut migrations = MigrationAutodetector::new(ProjectState::new(), state)
		.try_generate_migrations()
		.unwrap();
	assert_eq!(migrations.len(), 1);
	if child == "Embedding" {
		migrations[0]
			.operations
			.insert(0, CreateExtension::new("vector").into_operation());
	}
	let lease = DatabaseConnectionLease::register(db.clone()).unwrap();
	DatabaseMigrationExecutor::new(db)
		.apply_migrations(&migrations)
		.await
		.unwrap();
	lease
}

async fn round_trip(db: DatabaseConnection) {
	// Arrange
	let lease = migrate(db, "Book").await;
	let mut conn = lease.handle();
	let mut shelf = Shelf {
		id: None,
		title: "fiction".into(),
	};
	shelf.save_with_conn(&mut conn).await.unwrap();
	let shelf_id = shelf.id.unwrap();
	let book = Book {
		id: None,
		title: "Dune".into(),
		shelf: Default::default(),
		shelf_id,
	};

	// Act
	let saved = Book::objects()
		.create_with_conn(&mut conn, &book)
		.await
		.unwrap();
	let loaded = Book::objects().all().get_with_db(&mut conn).await.unwrap();
	let parent = loaded.shelf(&mut conn).await.unwrap();

	// Assert
	assert_eq!(loaded.id.unwrap(), saved.id.unwrap());
	assert_eq!(loaded.title, "Dune");
	assert_eq!(loaded.shelf_id, shelf_id);
	assert_eq!(parent, Some(shelf));
}

type PostgresFixture = (ContainerAsync<GenericImage>, Arc<sqlx::PgPool>, u16, String);
type MySqlFixture = (
	ContainerAsync<GenericImage>,
	Arc<sqlx::MySqlPool>,
	u16,
	String,
);

#[rstest]
#[serial(database_only)]
#[tokio::test]
async fn sqlite() {
	round_trip(
		DatabaseConnection::connect_sqlite("sqlite::memory:")
			.await
			.unwrap(),
	)
	.await;
}

#[rstest]
#[serial(database_only)]
#[tokio::test]
async fn postgres(#[future] postgres_container: PostgresFixture) {
	let (_container, _pool, _, url) = postgres_container.await;
	round_trip(DatabaseConnection::connect_postgres(&url).await.unwrap()).await;
}

#[rstest]
#[serial(database_only)]
#[tokio::test]
async fn mysql(#[future] mysql_container: MySqlFixture) {
	let (_container, _pool, _, url) = mysql_container.await;
	round_trip(DatabaseConnection::connect_mysql(&url).await.unwrap()).await;
}

#[rstest]
#[serial(database_only)]
#[tokio::test]
async fn cockroachdb() {
	let (_container, _pool, _, url) = cockroachdb_container().await;
	let db = DatabaseConnection::connect_postgres(&url).await.unwrap();
	assert!(db.is_cockroachdb());
	round_trip(db).await;
}

#[fixture]
async fn vector_database() -> (ContainerAsync<GenericImage>, DatabaseConnection) {
	let container = GenericImage::new("pgvector/pgvector", "pg16")
		.with_exposed_port(5432.tcp())
		.with_wait_for(WaitFor::message_on_stderr(
			"database system is ready to accept connections",
		))
		.with_env_var("POSTGRES_PASSWORD", "test")
		.start()
		.await
		.unwrap();
	let port = container.get_host_port_ipv4(5432).await.unwrap();
	let url = format!("postgres://postgres:test@127.0.0.1:{port}/postgres?sslmode=disable");
	let db = DatabaseConnection::connect_postgres(&url).await.unwrap();
	(container, db)
}

#[rstest]
#[serial(database_only)]
#[tokio::test]
async fn pgvector(#[future] vector_database: (ContainerAsync<GenericImage>, DatabaseConnection)) {
	// Arrange
	let (_container, db) = vector_database.await;
	let lease = migrate(db, "Embedding").await;
	let mut conn = lease.handle();
	let mut shelf = Shelf {
		id: None,
		title: "vectors".into(),
	};
	shelf.save_with_conn(&mut conn).await.unwrap();
	let expected = [1.25, -0.5, 0.0];
	let mut child = Embedding {
		id: None,
		shelf: Default::default(),
		shelf_id: shelf.id.unwrap(),
		value: Vector::try_from_slice(&expected).unwrap(),
	};

	// Act
	child.save_with_conn(&mut conn).await.unwrap();
	let loaded = Embedding::objects()
		.all()
		.get_with_db(&mut conn)
		.await
		.unwrap();
	let parent = loaded.shelf(&mut conn).await.unwrap();

	// Assert
	assert_eq!(loaded.id.unwrap(), child.id.unwrap());
	assert_eq!(loaded.value.as_slice(), expected);
	assert_eq!(parent, Some(shelf));
}
