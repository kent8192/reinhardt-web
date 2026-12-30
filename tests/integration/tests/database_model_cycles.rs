//! Exercise typed declarations through app startup and both migration commands.
use self::Department as Division;
use reinhardt::db::{
	associations::{ForeignKeyField, OneToOneField},
	migrations::{DeferrableOption, model_registry::global_registry},
	relationships::{self, Deferrable},
};
use reinhardt::model;
use reinhardt_apps::{Apps, get_relationships_for_model, get_reverse_relations_for_model};
use reinhardt_commands::{BaseCommand, CommandContext, MakeMigrationsCommand, MigrateCommand};
use rstest::*;
use serial_test::serial;
use uuid::Uuid;

#[model(app_label = "company")]
struct Department {
	#[field(primary_key = true)]
	id: Option<Uuid>,
	#[rel(one_to_one, deferrable = Immediate)]
	manager: OneToOneField<Employee>,
}

#[model(app_label = "company")]
struct Employee {
	#[field(primary_key = true)]
	id: Option<i64>,
	#[rel(foreign_key)]
	department: ForeignKeyField<Division>,
	#[rel(foreign_key, deferrable = Deferred)]
	mentor: ForeignKeyField<Employee>,
	#[rel(foreign_key, null = true)]
	deputy: ForeignKeyField<Employee>,
}

#[model(app_label = "company")]
struct Office {
	#[field(primary_key = true)]
	id: Option<i64>,
	#[field(foreign_key = Division, db_column = "division_ref")]
	division: Uuid,
}

#[rstest]
#[serial(database_model_cycles)]
fn scalar_foreign_key_uses_the_declared_type_and_physical_column() {
	use reinhardt::db::orm::Model;
	// Arrange
	let model = global_registry().get_model("company", "Office").unwrap();
	// Act
	let edges = relationships::relationships_for_model("Office").unwrap();
	let orm = Office::relationship_metadata();
	// Assert
	assert_eq!(edges.len(), 1);
	assert_eq!(edges[0].to_model, "company.Department");
	assert_eq!(edges[0].db_column, Some("division_ref"));
	assert_eq!(orm.len(), 1);
	assert_eq!(orm[0].related_model, edges[0].to_model);
	assert_eq!(orm[0].foreign_key.as_deref(), edges[0].db_column);
	assert_eq!(
		model.fields["division_ref"].params["fk_target"],
		"Department"
	);
}

#[rstest]
#[serial(database_model_cycles)]
fn independent_primary_key_types_anchor_a_mutual_cycle() {
	// Arrange
	let registry = global_registry();
	let employee = registry.get_model("company", "Employee").unwrap();
	let department = registry.get_model("company", "Department").unwrap();
	// Act
	let report = relationships::validate_registry().unwrap();
	let cycles = relationships::detect_relationship_cycles().unwrap();
	let model = relationships::resolve_model("company.Employee").unwrap();
	// Assert
	assert_eq!(cycles.len(), 3);
	assert_eq!(report.warnings.len(), 1);
	assert_eq!(
		report.warnings[0].cycle.to_string(),
		"company.Department.manager -> company.Employee.department -> company.Department"
	);
	for (field, expected) in [
		(
			&employee.fields["mentor_id"],
			Some(DeferrableOption::Deferred),
		),
		(&employee.fields["department_id"], None),
		(
			&department.fields["manager_id"],
			Some(DeferrableOption::Immediate),
		),
	] {
		assert_eq!(field.foreign_key.as_ref().unwrap().deferrable, expected);
	}
	assert!(
		model
			.relationships
			.iter()
			.any(|r| r.field_name == "mentor" && r.deferrable == Some(Deferrable::Deferred))
	);
	assert!(
		model
			.relationships
			.iter()
			.any(|r| r.field_name == "deputy" && !r.required)
	);
}

#[rstest]
#[serial(database_model_cycles)]
#[tokio::test]
async fn warning_allows_startup_generation_and_execution() {
	use reinhardt::db::orm::Model;
	// Arrange
	let dir = tempfile::tempdir().unwrap();
	// Run the real entry points from a project root without changing the
	// process-wide current directory or losing the warning output.
	if std::env::var_os("REINHARDT_CYCLE_COMMAND_CHILD").is_none() {
		std::fs::create_dir_all(dir.path().join("src/bin")).unwrap();
		std::fs::write(dir.path().join("src/bin/manage.rs"), "fn main() {}").unwrap();
		let output = std::process::Command::new(std::env::current_exe().unwrap())
			.current_dir(dir.path())
			.env("REINHARDT_CYCLE_COMMAND_CHILD", "1")
			.args([
				"warning_allows_startup_generation_and_execution",
				"--exact",
				"--nocapture",
			])
			.output()
			.unwrap();
		let messages = format!(
			"{}{}",
			String::from_utf8_lossy(&output.stdout),
			String::from_utf8_lossy(&output.stderr)
		);
		assert!(output.status.success(), "{messages}");
		assert_eq!(
			messages
				.matches("Required, immediately checked foreign keys")
				.count(),
			2,
			"{messages}"
		);
		return;
	}
	let mut ctx = CommandContext::new(vec!["company".into()]);
	let url = format!("sqlite:{}", dir.path().join("company.sqlite3").display());
	ctx.set_option("database".into(), url.clone());
	ctx.set_option(
		"migrations-dir".into(),
		dir.path().join("migrations").to_str().unwrap().into(),
	);
	ctx.set_option("force-empty-state".into(), "true".into());

	// Act
	Apps::new(vec![]).populate().unwrap();
	MakeMigrationsCommand.execute(&ctx).await.unwrap();
	MigrateCommand
		.execute(&ctx.with_args(vec![]))
		.await
		.unwrap();

	// Assert
	let connection = reinhardt::db::backends::DatabaseConnection::connect_sqlite(&url)
		.await
		.unwrap();
	for (table, timing) in [
		(Employee::table_name(), "DEFERRABLE INITIALLY DEFERRED"),
		(Department::table_name(), "DEFERRABLE INITIALLY IMMEDIATE"),
	] {
		let ddl = connection
			.fetch_one(
				"SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?",
				vec![table.into()],
			)
			.await
			.unwrap()
			.get::<String>("sql")
			.unwrap();
		assert_eq!(ddl.matches("DEFERRABLE").count(), 1, "{ddl}");
		assert!(ddl.contains(timing), "{ddl}");
	}
	let records = reinhardt::db::migrations::DatabaseMigrationRecorder::new(connection)
		.get_applied_migrations()
		.await
		.unwrap();
	assert!(
		records
			.iter()
			.any(|record| record.app == "company" && record.name == "0001_initial"),
		"{records:?}"
	);
	let reverse = get_reverse_relations_for_model("Department");
	assert_eq!(
		reverse,
		get_reverse_relations_for_model("company.Department")
	);
	assert!(
		reverse
			.iter()
			.any(|r| r.accessor_name == "employee_set" && r.related_model == "company.Employee")
	);
	assert_eq!(get_relationships_for_model("Employee").len(), 3);
}

#[rstest]
#[serial(database_model_cycles)]
fn admin_uses_the_declared_target_of_an_import_alias() {
	// Arrange
	use reinhardt_admin::server::type_inference::resolve_foreign_key_field_metadata;
	let registry = global_registry();
	let source = registry.get_model("company", "Employee").unwrap();
	let relationships = get_relationships_for_model("company.Employee");

	// Act
	let target =
		resolve_foreign_key_field_metadata(&source, "department", &relationships, registry)
			.unwrap()
			.target_model;

	// Assert
	assert_eq!(target.app_label, "company");
	assert_eq!(target.model_name, "Department");
}
