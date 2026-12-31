//! Exercise the application entry point without registering either crate as an app.
use database_only_probe::{Invoice, User};
use reinhardt::db::{
	migrations::{MigrationAutodetector, ProjectState, model_registry::global_registry},
	orm::{Model, registry::global_model_registry},
	relationships::{self, RelationshipLookupError},
};
use reinhardt_apps::{Apps, registry};
use sales::Receipt;

fn main() {
	// Arrange
	let apps = Apps::new(vec![]);
	assert!(registry::get_reverse_relations_for_model("accounts.User").is_empty());
	assert_eq!(User::model_name(), "User");
	assert_eq!(sales::User::model_name(), "User");
	assert_eq!(Invoice::app_label(), "billing");

	// Act
	apps.populate().unwrap();
	let state = ProjectState::try_from_global_registry().unwrap();
	let migrations = MigrationAutodetector::new(ProjectState::new(), state.clone())
		.try_generate_migrations()
		.unwrap();

	// Assert
	let declarations = registry::get_registered_relationships();
	assert_eq!(declarations.len(), 6);
	assert!(std::ptr::eq(
		declarations,
		reinhardt_apps::get_registered_relationships()
	));
	assert!(
		relationships::detect_relationship_cycles()
			.unwrap()
			.is_empty()
	);
	assert_eq!(
		relationships::relationships_to_model("accounts.User")
			.unwrap()
			.len(),
		6
	);
	assert!(matches!(
		relationships::resolve_model("User"),
		Err(RelationshipLookupError::AmbiguousModel { .. })
	));
	assert!(registry::get_relationships_to_model("User").is_empty());
	assert!(registry::get_reverse_relations_for_model("User").is_empty());
	assert!(global_registry().find_model_by_name("User").is_none());
	for (app, name) in [
		("accounts", "User"),
		("billing", "Invoice"),
		("sales", "User"),
		("sales", "Receipt"),
	] {
		assert!(global_model_registry().get(app, name).is_some());
		assert!(state.get_model(app, name).is_some());
		assert!(migrations.iter().any(|m| m.app_label == app));
	}
	for (name, relations) in [
		("sales.Receipt", Receipt::relationship_metadata()),
		("billing.Invoice", Invoice::relationship_metadata()),
	] {
		let edges = relationships::relationships_for_model(name).unwrap();
		assert_eq!(edges.len(), 3);
		assert_eq!(relations.len(), 3);
		assert!(relations.iter().all(|r| r.related_model == "accounts.User"));
		assert!(
			edges
				.iter()
				.all(|r| r.to_model == "accounts.User" && declarations.contains(r))
		);
		assert_eq!(registry::get_relationships_for_model(name).len(), 3);
	}
	let receipt = global_registry().get_model("sales", "Receipt").unwrap();
	for field in ["buyer_id", "contact_id"] {
		let params = &receipt.fields[field].params;
		assert_eq!(params["fk_target"], "User");
		assert_eq!(params["fk_target_app"], "accounts");
		assert_eq!(params["fk_target_model"], "User");
	}
	assert_eq!(receipt.many_to_many_fields[0].to_model, "accounts.User");
	assert!(
		declarations
			.iter()
			.any(|r| r.through_table == Some("receipt_watchers"))
	);
	assert_eq!(registry::get_relationships_for_model("Receipt").len(), 3);
	let reverse = registry::get_reverse_relations_for_model("accounts.User");
	for name in [
		"sales_receipt_buyer_set",
		"receipt_set",
		"first_receipt",
		"watched",
		"invoices",
	] {
		let accessor = relationships::resolve_reverse_accessor("accounts.User", name)
			.unwrap()
			.unwrap();
		assert!(reverse.iter().any(|r| r.accessor_name == name
			&& r.related_model == accessor.relationship.from_model
			&& r.through_field == accessor.relationship.field_name));
	}
	println!(
		"2 database-only crates, 4 models, 6 relationships, {} migrations",
		migrations.len()
	);
}
