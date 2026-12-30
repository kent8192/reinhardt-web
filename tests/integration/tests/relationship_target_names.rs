//! Foreign key targets in migration SQL follow the identifier rules of each backend.

use reinhardt_db::{
	backends::DatabaseConnection,
	migrations::{DatabaseMigrationExecutor, Migration, Operation},
};
use reinhardt_test::fixtures::{mysql_container, postgres_container};
use rstest::rstest;

/// Applies `CREATE TABLE Parents` and one child table per reference, and
/// returns whether each reference was accepted.
async fn accepted(db: &DatabaseConnection, parents: &str, references: &[&str]) -> Vec<bool> {
	let mut executor = DatabaseMigrationExecutor::new(db.clone());
	let migration = |name: String, statements: Vec<String>| {
		statements
			.into_iter()
			.fold(Migration::new(name, "app"), |migration, sql| {
				migration.add_operation(Operation::RunSQL {
					sql,
					reverse_sql: None,
				})
			})
	};
	let table = format!("CREATE TABLE {parents} (ID BIGINT PRIMARY KEY)");
	executor
		.apply_migrations(&[migration("0001_parents".into(), vec![table])])
		.await
		.unwrap();
	let mut accepted = Vec::new();
	for (index, reference) in references.iter().enumerate() {
		let child = format!("child_{index}");
		let statements = vec![
			format!("CREATE TABLE {child} (parent BIGINT)"),
			format!(
				"ALTER TABLE {child} ADD CONSTRAINT {child}_fk FOREIGN KEY (parent) REFERENCES {reference}"
			),
		];
		let name = format!("0002_{child}");
		let result = executor
			.apply_migrations(&[migration(name, statements)])
			.await;
		if let Err(error) = &result {
			assert!(error.to_string().contains("Foreign key target"), "{error}");
		} else {
			let orphan = db
				.execute(&format!("INSERT INTO {child} VALUES (9)"), vec![])
				.await;
			assert!(orphan.is_err(), "{reference}");
		}
		accepted.push(result.is_ok());
	}
	accepted
}

#[rstest]
#[tokio::test]
async fn postgres_folds_only_unquoted_names() {
	// Arrange
	let (_container, _pool, _port, url) = postgres_container().await;
	let db = DatabaseConnection::connect_postgres(&url).await.unwrap();

	// Act
	let accepted = accepted(
		&db,
		"Parents",
		&[
			"Parents (ID)",
			r#""parents" ("id")"#,
			"public.parents (id)",
			r#""public"."parents" ("id")"#,
			r#""parents" ("ID")"#,
			r#""Parents" ("id")"#,
		],
	)
	.await;

	// Assert
	assert_eq!(accepted, [true, true, true, true, false, false]);
}

#[rstest]
#[tokio::test]
async fn mysql_ignores_the_case_of_column_names() {
	// Arrange
	let (_container, _pool, _port, url) = mysql_container().await;
	let db = DatabaseConnection::connect_mysql(&url).await.unwrap();

	// Act
	let accepted = accepted(
		&db,
		"parents",
		&["parents (ID)", "parents (id)", "`parents` (`Id`)"],
	)
	.await;

	// Assert
	assert_eq!(accepted, [true, true, true]);
}
