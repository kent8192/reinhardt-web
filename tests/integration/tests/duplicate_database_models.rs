//! This executable deliberately links conflicting models outside the installed apps.
use reinhardt::db::{
	migrations::{ProjectState, model_registry::global_registry},
	orm::registry::global_model_registry,
	relationships::{self, RelationshipLookupError},
};
use reinhardt_apps::Apps;
use reinhardt_commands::{BaseCommand, CommandContext, MakeMigrationsCommand, MigrateCommand};
use rstest::*;
use serial_test::serial;

mod first {
	#[reinhardt::model(app_label = "outside", table_name = "original")]
	pub(crate) struct Invoice {
		#[field(primary_key = true)]
		pub id: i64,
	}
}

mod second {
	#[reinhardt::model(app_label = "outside", table_name = "replacement")]
	pub(crate) struct Invoice {
		#[field(primary_key = true)]
		pub id: i64,
	}
}

fn assert_origins(diagnostic: &str) {
	assert!(diagnostic.contains("outside.Invoice"), "{diagnostic}");
	assert!(diagnostic.contains("first::Invoice"), "{diagnostic}");
	assert!(diagnostic.contains("second::Invoice"), "{diagnostic}");
	assert_eq!(
		diagnostic.matches("duplicate_database_models.rs:").count(),
		2,
		"{diagnostic}"
	);
}

#[rstest]
#[serial(duplicate_database_models)]
fn no_registry_selects_a_winner() {
	// Arrange
	let registry = global_registry();
	let orm = global_model_registry();

	// Act
	let error = relationships::resolve_model("outside.Invoice").unwrap_err();
	let state = ProjectState::try_from_global_registry();

	// Assert
	assert!(matches!(
		error,
		RelationshipLookupError::DuplicateModel { .. }
	));
	assert_origins(&error.to_string());
	assert_origins(&state.unwrap_err().to_string());
	assert!(registry.get_model("outside", "Invoice").is_none());
	assert!(registry.find_model_by_name("Invoice").is_none());
	assert!(orm.get("outside", "Invoice").is_none());
	assert_eq!(orm.find_by_type_name("Invoice").len(), 2);
}

#[rstest]
#[serial(duplicate_database_models)]
#[tokio::test]
async fn unrelated_app_filter_cannot_hide_a_conflict() {
	// Arrange
	let apps = Apps::new(vec!["installed".into()]);
	let ctx = CommandContext::new(vec!["installed".into()]);

	// Act
	let startup = apps.populate();
	let generation = MakeMigrationsCommand.execute(&ctx).await;
	let execution = MigrateCommand.execute(&ctx).await;

	// Assert
	assert_origins(&startup.unwrap_err().to_string());
	assert_origins(&generation.unwrap_err().to_string());
	assert_origins(&execution.unwrap_err().to_string());
}
