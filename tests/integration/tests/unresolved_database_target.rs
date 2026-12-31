//! Partial applications can link their declarations before the target is available.
use reinhardt::db::relationships::{self, RelationshipLookupError};
use reinhardt_apps::{Apps, RELATIONSHIPS, RelationshipMetadata, RelationshipType};
use reinhardt_commands::{BaseCommand, CommandContext, MakeMigrationsCommand, MigrateCommand};
use rstest::*;
use serial_test::serial;

#[reinhardt::model(app_label = "partial")]
struct Invoice {
	#[field(primary_key = true)]
	id: i64,
}

#[linkme::distributed_slice(RELATIONSHIPS)]
static CUSTOMER: RelationshipMetadata = RelationshipMetadata::new(
	"partial.Invoice",
	"absent.Customer",
	RelationshipType::ForeignKey,
	"customer",
	None,
	Some("customer_id"),
	None,
);

#[rstest]
#[serial(unresolved_database_target)]
#[tokio::test]
async fn missing_target_only_blocks_affected_queries_and_complete_application_work() {
	// Arrange
	let ctx = CommandContext::new(vec![]);
	let expected = RelationshipLookupError::UnresolvedTarget {
		model: "partial.Invoice",
		field: "customer",
		target: "absent.Customer",
	};
	// Act
	let outgoing = relationships::relationships_for_model("Invoice");
	let incoming = relationships::relationships_to_model("Invoice");
	let startup = Apps::new(vec![]).populate();
	let generation = MakeMigrationsCommand.execute(&ctx).await;
	let execution = MigrateCommand.execute(&ctx).await;
	// Assert
	assert_eq!(outgoing.unwrap_err(), expected);
	assert_eq!(incoming.unwrap(), vec![]);
	assert_eq!(relationships::validate_registry().unwrap_err(), expected);
	for error in [
		startup.unwrap_err().to_string(),
		generation.unwrap_err().to_string(),
		execution.unwrap_err().to_string(),
	] {
		assert!(error.contains(&expected.to_string()), "{error}");
	}
}
