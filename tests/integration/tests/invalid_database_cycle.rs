//! A real typed cycle whose alternate target has an incompatible storage type.
use reinhardt::db::{associations::ForeignKeyField, relationships};
use reinhardt::model;
use reinhardt_apps::Apps;
use reinhardt_commands::{BaseCommand, CommandContext, MakeMigrationsCommand, MigrateCommand};
use rstest::*;
use serial_test::serial;

#[model(app_label = "cycle")]
struct Account {
	#[field(primary_key = true)]
	id: Option<i64>,
	#[field(max_length = 40, unique = true)]
	code: String,
	#[rel(foreign_key)]
	team: ForeignKeyField<Team>,
}

#[model(app_label = "cycle")]
struct Team {
	#[field(primary_key = true)]
	id: Option<i64>,
	#[rel(foreign_key, to_field = "code")]
	owner: ForeignKeyField<Account>,
}

#[rstest]
#[serial(invalid_database_cycle)]
#[tokio::test]
async fn invalid_cycle_prevents_startup_and_migration_work() {
	// Arrange
	let ctx = CommandContext::new(vec![]);
	let cycle = "cycle.Account.team -> cycle.Team.owner -> cycle.Account";

	// Act
	let diagnostics = [
		relationships::validate_registry().unwrap_err().to_string(),
		Apps::new(vec![]).populate().unwrap_err().to_string(),
		MakeMigrationsCommand
			.execute(&ctx)
			.await
			.unwrap_err()
			.to_string(),
		MigrateCommand.execute(&ctx).await.unwrap_err().to_string(),
	];

	// Assert
	for diagnostic in diagnostics {
		assert!(diagnostic.contains(cycle), "{diagnostic}");
		assert!(
			diagnostic.contains("incompatible reference type i64"),
			"{diagnostic}"
		);
		assert!(diagnostic.contains("cycle.Account.code"), "{diagnostic}");
		assert!(diagnostic.contains("String"), "{diagnostic}");
	}
}
