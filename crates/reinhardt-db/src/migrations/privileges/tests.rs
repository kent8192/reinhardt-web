//! Unit tests for privilege operations.
use super::*;
use crate::migrations::{
	FilesystemRepository, Migration, MigrationRenderOptions, Operation, ProjectState,
};
use rstest::rstest;

fn agents_grant() -> ObjectPrivileges {
	ObjectPrivileges::new(
		PrivilegeTarget::table("agents"),
		vec![
			PrivilegeEntry::new(PrivilegeKind::Select),
			PrivilegeEntry::new(PrivilegeKind::Update).with_columns(vec!["label"]),
		],
		vec![PrivilegeGrantee::role("app_server")],
	)
}

fn reader_defaults() -> DefaultPrivileges {
	DefaultPrivileges::new(
		vec!["app_owner"],
		DefaultPrivilegeTarget::Tables,
		vec![PrivilegeKind::Select],
		vec![PrivilegeGrantee::role("app_reader")],
	)
	.with_schemas(vec!["public"])
}

/// Wraps check lines in the `DO` block that every operation renders.
fn block(lines: &[&str]) -> String {
	let body: String = lines.iter().map(|line| format!("\t{line}\n")).collect();
	format!(
		"DO $reinhardt_privileges$\nDECLARE\n\treinhardt_target oid;\n\treinhardt_owner oid;\n\treinhardt_acl aclitem[];\n\treinhardt_grantee oid;\nBEGIN\n{body}END\n$reinhardt_privileges$;"
	)
}

const AGENTS_TABLE: &str = "SELECT c.oid, c.relowner, coalesce(c.relacl, acldefault('r', c.relowner)) INTO reinhardt_target, reinhardt_owner, reinhardt_acl FROM pg_class c WHERE c.oid = to_regclass('agents') AND c.relkind IN ('r', 'p', 'v', 'm', 'f');";
const AGENTS_EXISTS: &str = "IF reinhardt_target IS NULL THEN RAISE EXCEPTION USING MESSAGE = 'table \"agents\" does not exist'; END IF;";
const AGENTS_OWNER: &str = "IF NOT pg_has_role(current_user, reinhardt_owner, 'USAGE') THEN RAISE EXCEPTION USING MESSAGE = 'privilege operations on table \"agents\" must run as its owner, a member of the owner role, or a superuser'; END IF;";
const APP_SERVER: &str =
	"reinhardt_grantee := (SELECT oid FROM pg_roles WHERE rolname = 'app_server');";
const APP_SERVER_EXISTS: &str = "IF reinhardt_grantee IS NULL THEN RAISE EXCEPTION USING MESSAGE = 'role \"app_server\" does not exist'; END IF;";

#[rstest]
fn grant_renders_ownership_checks_before_the_grant() {
	// Arrange
	let operation = PrivilegeOperation::Grant {
		definition: agents_grant(),
	};

	// Act
	let sql = operation.to_sql();

	// Assert
	assert_eq!(
		sql,
		r#"DO $reinhardt_privileges$
DECLARE
	reinhardt_target oid;
	reinhardt_owner oid;
	reinhardt_acl aclitem[];
	reinhardt_grantee oid;
BEGIN
	SELECT c.oid, c.relowner, coalesce(c.relacl, acldefault('r', c.relowner)) INTO reinhardt_target, reinhardt_owner, reinhardt_acl FROM pg_class c WHERE c.oid = to_regclass('agents') AND c.relkind IN ('r', 'p', 'v', 'm', 'f');
	IF reinhardt_target IS NULL THEN RAISE EXCEPTION USING MESSAGE = 'table "agents" does not exist'; END IF;
	IF NOT pg_has_role(current_user, reinhardt_owner, 'USAGE') THEN RAISE EXCEPTION USING MESSAGE = 'privilege operations on table "agents" must run as its owner, a member of the owner role, or a superuser'; END IF;
	IF NOT EXISTS (SELECT 1 FROM pg_attribute t WHERE t.attrelid = reinhardt_target AND t.attname = 'label' AND t.attnum > 0 AND NOT t.attisdropped) THEN RAISE EXCEPTION USING MESSAGE = 'column "label" of table "agents" does not exist'; END IF;
	reinhardt_grantee := (SELECT oid FROM pg_roles WHERE rolname = 'app_server');
	IF reinhardt_grantee IS NULL THEN RAISE EXCEPTION USING MESSAGE = 'role "app_server" does not exist'; END IF;
	IF EXISTS (SELECT 1 FROM aclexplode(reinhardt_acl) a WHERE a.grantor = reinhardt_owner AND a.grantee = reinhardt_grantee AND a.privilege_type = 'SELECT') THEN RAISE EXCEPTION USING MESSAGE = 'role "app_server" already holds SELECT on table "agents"'; END IF;
	IF EXISTS (SELECT 1 FROM pg_attribute t, aclexplode(t.attacl) a WHERE t.attrelid = reinhardt_target AND t.attnum > 0 AND NOT t.attisdropped AND a.grantor = reinhardt_owner AND a.grantee = reinhardt_grantee AND a.privilege_type = 'SELECT') THEN RAISE EXCEPTION USING MESSAGE = 'role "app_server" holds column SELECT privileges on table "agents", which rolling back the table grant would also remove'; END IF;
	IF EXISTS (SELECT 1 FROM aclexplode((SELECT t.attacl FROM pg_attribute t WHERE t.attrelid = reinhardt_target AND t.attname = 'label' AND t.attnum > 0 AND NOT t.attisdropped)) a WHERE a.grantor = reinhardt_owner AND a.grantee = reinhardt_grantee AND a.privilege_type = 'UPDATE') THEN RAISE EXCEPTION USING MESSAGE = 'role "app_server" already holds UPDATE on column "label" of table "agents"'; END IF;
	DECLARE reinhardt_previous_role text := current_setting('role');
	BEGIN
	PERFORM set_config('role', (SELECT rolname FROM pg_roles WHERE oid = reinhardt_owner), true);
	IF pg_table_is_visible(reinhardt_target) IS NOT TRUE THEN RAISE EXCEPTION USING MESSAGE = 'privilege target is not visible as its owner'; END IF;
	GRANT SELECT, UPDATE ("label") ON TABLE "agents" TO "app_server";
	PERFORM set_config('role', reinhardt_previous_role, true);
	END;
END
$reinhardt_privileges$;"#
	);
}

#[rstest]
fn table_revoke_also_rejects_column_privileges_it_would_remove() {
	// Arrange
	let operation = PrivilegeOperation::Revoke {
		definition: ObjectPrivileges::new(
			PrivilegeTarget::table("agents"),
			vec![PrivilegeEntry::new(PrivilegeKind::Select)],
			vec![PrivilegeGrantee::role("app_server")],
		)
		.with_grant_option(true),
		cascade: false,
	};

	// Act
	let sql = operation.to_sql();

	// Assert
	assert_eq!(
		sql,
		block(&[
			AGENTS_TABLE,
			AGENTS_EXISTS,
			AGENTS_OWNER,
			APP_SERVER,
			APP_SERVER_EXISTS,
			"IF NOT EXISTS (SELECT 1 FROM aclexplode(reinhardt_acl) a WHERE a.grantor = reinhardt_owner AND a.grantee = reinhardt_grantee AND a.privilege_type = 'SELECT' AND a.is_grantable) THEN RAISE EXCEPTION USING MESSAGE = 'role \"app_server\" does not hold SELECT on table \"agents\" with grant option'; END IF;",
			"IF EXISTS (SELECT 1 FROM pg_attribute t, aclexplode(t.attacl) a WHERE t.attrelid = reinhardt_target AND t.attnum > 0 AND NOT t.attisdropped AND a.grantor = reinhardt_owner AND a.grantee = reinhardt_grantee AND a.privilege_type = 'SELECT') THEN RAISE EXCEPTION USING MESSAGE = 'role \"app_server\" holds column SELECT privileges on table \"agents\", which revoking the table privilege would also remove'; END IF;",
			"DECLARE reinhardt_previous_role text := current_setting('role');",
			"BEGIN",
			"PERFORM set_config('role', (SELECT rolname FROM pg_roles WHERE oid = reinhardt_owner), true);",
			"IF pg_table_is_visible(reinhardt_target) IS NOT TRUE THEN RAISE EXCEPTION USING MESSAGE = 'privilege target is not visible as its owner'; END IF;",
			"REVOKE SELECT ON TABLE \"agents\" FROM \"app_server\";",
			"PERFORM set_config('role', reinhardt_previous_role, true);",
			"END;",
		])
	);
}

#[rstest]
fn option_only_grant_requires_the_privilege_without_its_option() {
	// Arrange
	let operation = PrivilegeOperation::Grant {
		definition: ObjectPrivileges::new(
			PrivilegeTarget::sequence("agent_ids"),
			vec![PrivilegeEntry::new(PrivilegeKind::Usage)],
			vec![PrivilegeGrantee::role("app_server")],
		)
		.with_grant_option(true)
		.with_option_only(true),
	};

	// Act
	let sql = operation.to_sql();

	// Assert
	assert_eq!(
		sql,
		block(&[
			"SELECT c.oid, c.relowner, coalesce(c.relacl, acldefault('s', c.relowner)) INTO reinhardt_target, reinhardt_owner, reinhardt_acl FROM pg_class c WHERE c.oid = to_regclass('agent_ids') AND c.relkind IN ('S');",
			"IF reinhardt_target IS NULL THEN RAISE EXCEPTION USING MESSAGE = 'sequence \"agent_ids\" does not exist'; END IF;",
			"IF NOT pg_has_role(current_user, reinhardt_owner, 'USAGE') THEN RAISE EXCEPTION USING MESSAGE = 'privilege operations on sequence \"agent_ids\" must run as its owner, a member of the owner role, or a superuser'; END IF;",
			APP_SERVER,
			APP_SERVER_EXISTS,
			"IF NOT EXISTS (SELECT 1 FROM aclexplode(reinhardt_acl) a WHERE a.grantor = reinhardt_owner AND a.grantee = reinhardt_grantee AND a.privilege_type = 'USAGE' AND NOT a.is_grantable) THEN RAISE EXCEPTION USING MESSAGE = 'role \"app_server\" does not hold USAGE on sequence \"agent_ids\" without grant option'; END IF;",
			"DECLARE reinhardt_previous_role text := current_setting('role');",
			"BEGIN",
			"PERFORM set_config('role', (SELECT rolname FROM pg_roles WHERE oid = reinhardt_owner), true);",
			"IF pg_table_is_visible(reinhardt_target) IS NOT TRUE THEN RAISE EXCEPTION USING MESSAGE = 'privilege target is not visible as its owner'; END IF;",
			"GRANT USAGE ON SEQUENCE \"agent_ids\" TO \"app_server\" WITH GRANT OPTION;",
			"PERFORM set_config('role', reinhardt_previous_role, true);",
			"END;",
		])
	);
}

#[rstest]
fn option_only_revoke_renders_grant_option_for() {
	// Arrange
	let operation = PrivilegeOperation::Revoke {
		definition: ObjectPrivileges::new(
			PrivilegeTarget::schema("reporting"),
			vec![PrivilegeEntry::new(PrivilegeKind::Usage)],
			vec![PrivilegeGrantee::role("app_server")],
		)
		.with_grant_option(true)
		.with_option_only(true),
		cascade: false,
	};

	// Act
	let sql = operation.to_sql();

	// Assert
	assert_eq!(
		sql,
		block(&[
			"SELECT n.oid, n.nspowner, coalesce(n.nspacl, acldefault('n', n.nspowner)) INTO reinhardt_target, reinhardt_owner, reinhardt_acl FROM pg_namespace n WHERE n.nspname = 'reporting';",
			"IF reinhardt_target IS NULL THEN RAISE EXCEPTION USING MESSAGE = 'schema \"reporting\" does not exist'; END IF;",
			"IF NOT pg_has_role(current_user, reinhardt_owner, 'USAGE') THEN RAISE EXCEPTION USING MESSAGE = 'privilege operations on schema \"reporting\" must run as its owner, a member of the owner role, or a superuser'; END IF;",
			APP_SERVER,
			APP_SERVER_EXISTS,
			"IF NOT EXISTS (SELECT 1 FROM aclexplode(reinhardt_acl) a WHERE a.grantor = reinhardt_owner AND a.grantee = reinhardt_grantee AND a.privilege_type = 'USAGE' AND a.is_grantable) THEN RAISE EXCEPTION USING MESSAGE = 'role \"app_server\" does not hold USAGE on schema \"reporting\" with grant option'; END IF;",
			"DECLARE reinhardt_previous_role text := current_setting('role');",
			"BEGIN",
			"PERFORM set_config('role', (SELECT rolname FROM pg_roles WHERE oid = reinhardt_owner), true);",
			"REVOKE GRANT OPTION FOR USAGE ON SCHEMA \"reporting\" FROM \"app_server\";",
			"PERFORM set_config('role', reinhardt_previous_role, true);",
			"END;",
		])
	);
}

#[rstest]
fn public_grantee_uses_role_oid_zero() {
	// Arrange
	let operation = PrivilegeOperation::Grant {
		definition: ObjectPrivileges::new(
			PrivilegeTarget::table("agents"),
			vec![PrivilegeEntry::new(PrivilegeKind::Select)],
			vec![PrivilegeGrantee::Public],
		),
	};

	// Act
	let sql = operation.to_sql();

	// Assert
	assert_eq!(
		sql,
		block(&[
			AGENTS_TABLE,
			AGENTS_EXISTS,
			AGENTS_OWNER,
			"reinhardt_grantee := 0;",
			"IF EXISTS (SELECT 1 FROM aclexplode(reinhardt_acl) a WHERE a.grantor = reinhardt_owner AND a.grantee = reinhardt_grantee AND a.privilege_type = 'SELECT') THEN RAISE EXCEPTION USING MESSAGE = 'PUBLIC already holds SELECT on table \"agents\"'; END IF;",
			"IF EXISTS (SELECT 1 FROM pg_attribute t, aclexplode(t.attacl) a WHERE t.attrelid = reinhardt_target AND t.attnum > 0 AND NOT t.attisdropped AND a.grantor = reinhardt_owner AND a.grantee = reinhardt_grantee AND a.privilege_type = 'SELECT') THEN RAISE EXCEPTION USING MESSAGE = 'PUBLIC holds column SELECT privileges on table \"agents\", which rolling back the table grant would also remove'; END IF;",
			"DECLARE reinhardt_previous_role text := current_setting('role');",
			"BEGIN",
			"PERFORM set_config('role', (SELECT rolname FROM pg_roles WHERE oid = reinhardt_owner), true);",
			"IF pg_table_is_visible(reinhardt_target) IS NOT TRUE THEN RAISE EXCEPTION USING MESSAGE = 'privilege target is not visible as its owner'; END IF;",
			"GRANT SELECT ON TABLE \"agents\" TO PUBLIC;",
			"PERFORM set_config('role', reinhardt_previous_role, true);",
			"END;",
		])
	);
}

#[rstest]
fn schema_scoped_default_grant_reads_only_that_schema_entry() {
	// Arrange
	let operation = PrivilegeOperation::GrantDefault {
		definition: reader_defaults(),
	};

	// Act
	let sql = operation.to_sql();

	// Assert
	assert_eq!(
		sql,
		block(&[
			"reinhardt_owner := (SELECT oid FROM pg_roles WHERE rolname = 'app_owner');",
			"IF reinhardt_owner IS NULL THEN RAISE EXCEPTION USING MESSAGE = 'role \"app_owner\" does not exist'; END IF;",
			"reinhardt_target := (SELECT oid FROM pg_namespace WHERE nspname = 'public');",
			"IF reinhardt_target IS NULL THEN RAISE EXCEPTION USING MESSAGE = 'schema \"public\" does not exist'; END IF;",
			"reinhardt_acl := (SELECT defaclacl FROM pg_default_acl WHERE defaclrole = reinhardt_owner AND defaclnamespace = reinhardt_target AND defaclobjtype = 'r');",
			"reinhardt_grantee := (SELECT oid FROM pg_roles WHERE rolname = 'app_reader');",
			"IF reinhardt_grantee IS NULL THEN RAISE EXCEPTION USING MESSAGE = 'role \"app_reader\" does not exist'; END IF;",
			"IF EXISTS (SELECT 1 FROM aclexplode(reinhardt_acl) a WHERE a.grantor = reinhardt_owner AND a.grantee = reinhardt_grantee AND a.privilege_type = 'SELECT') THEN RAISE EXCEPTION USING MESSAGE = 'role \"app_reader\" already holds SELECT on default privileges of role \"app_owner\" on tables in schema \"public\"'; END IF;",
			"ALTER DEFAULT PRIVILEGES FOR ROLE \"app_owner\" IN SCHEMA \"public\" GRANT SELECT ON TABLES TO \"app_reader\";",
		])
	);
}

#[rstest]
fn global_default_revoke_falls_back_to_acldefault() {
	// Arrange
	let operation = PrivilegeOperation::RevokeDefault {
		definition: DefaultPrivileges::new(
			vec!["app_owner"],
			DefaultPrivilegeTarget::Functions,
			vec![PrivilegeKind::Execute],
			vec![PrivilegeGrantee::Public],
		),
	};

	// Act
	let sql = operation.to_sql();

	// Assert
	assert_eq!(
		sql,
		block(&[
			"reinhardt_owner := (SELECT oid FROM pg_roles WHERE rolname = 'app_owner');",
			"IF reinhardt_owner IS NULL THEN RAISE EXCEPTION USING MESSAGE = 'role \"app_owner\" does not exist'; END IF;",
			"reinhardt_acl := coalesce((SELECT defaclacl FROM pg_default_acl WHERE defaclrole = reinhardt_owner AND defaclnamespace = 0 AND defaclobjtype = 'f'), acldefault('f', reinhardt_owner));",
			"reinhardt_grantee := 0;",
			"IF NOT EXISTS (SELECT 1 FROM aclexplode(reinhardt_acl) a WHERE a.grantor = reinhardt_owner AND a.grantee = reinhardt_grantee AND a.privilege_type = 'EXECUTE' AND NOT a.is_grantable) THEN RAISE EXCEPTION USING MESSAGE = 'PUBLIC does not hold EXECUTE on default privileges of role \"app_owner\" on functions without grant option'; END IF;",
			"ALTER DEFAULT PRIVILEGES FOR ROLE \"app_owner\" REVOKE EXECUTE ON FUNCTIONS FROM PUBLIC;",
		])
	);
}

#[rstest]
fn dollar_quote_tag_avoids_identifiers_that_contain_it() {
	// Arrange
	let operation = PrivilegeOperation::Grant {
		definition: ObjectPrivileges::new(
			PrivilegeTarget::table("x$reinhardt_privileges$y"),
			vec![PrivilegeEntry::new(PrivilegeKind::Select)],
			vec![PrivilegeGrantee::Public],
		),
	};

	// Act
	let sql = operation.to_sql();

	// Assert
	assert!(sql.starts_with("DO $reinhardt_privileges_$\n"), "{sql}");
	assert!(sql.ends_with("\nEND\n$reinhardt_privileges_$;"), "{sql}");
	assert_eq!(sql.matches("$reinhardt_privileges_$").count(), 2);
}

#[rstest]
#[case::grant(
	PrivilegeOperation::Grant { definition: agents_grant() },
	PrivilegeOperation::Revoke { definition: agents_grant(), cascade: false },
)]
#[case::revoke(
	PrivilegeOperation::Revoke { definition: agents_grant().with_grant_option(true), cascade: false },
	PrivilegeOperation::Grant { definition: agents_grant().with_grant_option(true) },
)]
#[case::grant_default(
	PrivilegeOperation::GrantDefault { definition: reader_defaults() },
	PrivilegeOperation::RevokeDefault { definition: reader_defaults() },
)]
#[case::revoke_default(
	PrivilegeOperation::RevokeDefault { definition: reader_defaults() },
	PrivilegeOperation::GrantDefault { definition: reader_defaults() },
)]
fn reverse_swaps_grant_and_revoke_with_the_same_definition(
	#[case] operation: PrivilegeOperation,
	#[case] expected: PrivilegeOperation,
) {
	// Act
	let reversed = operation.reverse().unwrap();

	// Assert
	assert_eq!(reversed, expected);
	assert_eq!(reversed.reverse().unwrap(), operation);
}

#[rstest]
fn cascading_revoke_is_irreversible() {
	// Arrange
	let operation = PrivilegeOperation::Revoke {
		definition: agents_grant(),
		cascade: true,
	};

	// Act
	let result = operation.reverse();

	// Assert
	let Err(MigrationError::IrreversibleError(message)) = result else {
		panic!("expected IrreversibleError, got {result:?}");
	};
	assert_eq!(
		message,
		"REVOKE ... CASCADE on table \"agents\" also removes privileges that grantees passed on, which cannot be restored"
	);
}

fn invalid_message(result: Result<()>) -> String {
	match result {
		Err(MigrationError::InvalidMigration(message)) => message,
		other => panic!("expected InvalidMigration, got {other:?}"),
	}
}

#[rstest]
#[case::empty_target(
	ObjectPrivileges::new(PrivilegeTarget::table(""), vec![PrivilegeKind::Select.into()], vec![PrivilegeGrantee::Public]),
	"privilege target name must be nonempty and contain no NUL"
)]
#[case::no_privileges(
	ObjectPrivileges::new(PrivilegeTarget::table("agents"), Vec::new(), vec![PrivilegeGrantee::Public]),
	"a privilege operation must list at least one privilege"
)]
#[case::duplicate_privilege(
	ObjectPrivileges::new(
		PrivilegeTarget::table("agents"),
		vec![PrivilegeKind::Select.into(), PrivilegeEntry::new(PrivilegeKind::Select).with_columns(vec!["label"])],
		vec![PrivilegeGrantee::Public],
	),
	"privilege SELECT is listed more than once"
)]
#[case::privilege_invalid_on_target(
	ObjectPrivileges::new(PrivilegeTarget::table("agents"), vec![PrivilegeKind::Usage.into()], vec![PrivilegeGrantee::Public]),
	"privilege USAGE is not valid on a table"
)]
#[case::execute_on_object(
	ObjectPrivileges::new(PrivilegeTarget::schema("app"), vec![PrivilegeKind::Execute.into()], vec![PrivilegeGrantee::Public]),
	"privilege EXECUTE is not valid on a schema"
)]
#[case::columns_on_sequence(
	ObjectPrivileges::new(
		PrivilegeTarget::sequence("agent_ids"),
		vec![PrivilegeEntry::new(PrivilegeKind::Select).with_columns(vec!["last_value"])],
		vec![PrivilegeGrantee::Public],
	),
	"column privileges are only valid on tables"
)]
#[case::columns_on_delete(
	ObjectPrivileges::new(
		PrivilegeTarget::table("agents"),
		vec![PrivilegeEntry::new(PrivilegeKind::Delete).with_columns(vec!["label"])],
		vec![PrivilegeGrantee::Public],
	),
	"privilege DELETE cannot be limited to columns; only SELECT, INSERT, UPDATE and REFERENCES can"
)]
#[case::empty_column_list(
	ObjectPrivileges::new(
		PrivilegeTarget::table("agents"),
		vec![PrivilegeEntry::new(PrivilegeKind::Update).with_columns(Vec::<String>::new())],
		vec![PrivilegeGrantee::Public],
	),
	"column privilege UPDATE must list at least one column"
)]
#[case::duplicate_column(
	ObjectPrivileges::new(
		PrivilegeTarget::table("agents"),
		vec![PrivilegeEntry::new(PrivilegeKind::Update).with_columns(vec!["label", "label"])],
		vec![PrivilegeGrantee::Public],
	),
	"column \"label\" is listed more than once"
)]
#[case::no_grantees(
	ObjectPrivileges::new(PrivilegeTarget::table("agents"), vec![PrivilegeKind::Select.into()], Vec::new()),
	"a privilege operation must list at least one grantee"
)]
#[case::role_named_public(
	ObjectPrivileges::new(PrivilegeTarget::table("agents"), vec![PrivilegeKind::Select.into()], vec![PrivilegeGrantee::role("public")]),
	"use PrivilegeGrantee::Public instead of a role named \"public\""
)]
#[case::duplicate_grantee(
	ObjectPrivileges::new(
		PrivilegeTarget::table("agents"),
		vec![PrivilegeKind::Select.into()],
		vec![PrivilegeGrantee::role("app_server"), PrivilegeGrantee::role("app_server")],
	),
	"role \"app_server\" is listed more than once"
)]
#[case::grant_option_to_public(
	ObjectPrivileges::new(PrivilegeTarget::table("agents"), vec![PrivilegeKind::Select.into()], vec![PrivilegeGrantee::Public])
		.with_grant_option(true),
	"the grant option can only be granted to roles, not PUBLIC"
)]
#[case::option_only_without_grant_option(
	ObjectPrivileges::new(PrivilegeTarget::table("agents"), vec![PrivilegeKind::Select.into()], vec![PrivilegeGrantee::role("app_server")])
		.with_option_only(true),
	"option_only requires grant_option"
)]
fn invalid_object_privileges_are_rejected(
	#[case] definition: ObjectPrivileges,
	#[case] expected: &str,
) {
	// Act
	let message = invalid_message(PrivilegeOperation::Grant { definition }.validate());

	// Assert
	assert_eq!(message, expected);
}

#[rstest]
#[case::no_target_roles(
	DefaultPrivileges::new(Vec::<String>::new(), DefaultPrivilegeTarget::Tables, vec![PrivilegeKind::Select], vec![PrivilegeGrantee::Public]),
	"default privileges must name at least one target role"
)]
#[case::duplicate_target_role(
	DefaultPrivileges::new(vec!["app_owner", "app_owner"], DefaultPrivilegeTarget::Tables, vec![PrivilegeKind::Select], vec![PrivilegeGrantee::Public]),
	"target role name \"app_owner\" is listed more than once"
)]
#[case::schema_scope_on_schemas(
	DefaultPrivileges::new(vec!["app_owner"], DefaultPrivilegeTarget::Schemas, vec![PrivilegeKind::Usage], vec![PrivilegeGrantee::Public])
		.with_schemas(vec!["public"]),
	"default privileges on schemas cannot be limited to schemas"
)]
#[case::privilege_invalid_for_object(
	DefaultPrivileges::new(vec!["app_owner"], DefaultPrivilegeTarget::Functions, vec![PrivilegeKind::Select], vec![PrivilegeGrantee::Public]),
	"privilege SELECT is not valid for default privileges on functions"
)]
#[case::no_privileges(
	DefaultPrivileges::new(vec!["app_owner"], DefaultPrivilegeTarget::Tables, Vec::new(), vec![PrivilegeGrantee::Public]),
	"a privilege operation must list at least one privilege"
)]
fn invalid_default_privileges_are_rejected(
	#[case] definition: DefaultPrivileges,
	#[case] expected: &str,
) {
	// Act
	let message = invalid_message(PrivilegeOperation::GrantDefault { definition }.validate());

	// Assert
	assert_eq!(message, expected);
}

#[rstest]
#[case::mysql(SqlDialect::Mysql, "mysql")]
#[case::sqlite(SqlDialect::Sqlite, "sqlite")]
#[case::cockroachdb(SqlDialect::Cockroachdb, "cockroachdb")]
fn non_postgres_dialects_reject_privilege_operations(
	#[case] dialect: SqlDialect,
	#[case] expected_backend: &str,
) {
	// Arrange
	let operation = Operation::Privilege {
		operation: PrivilegeOperation::Grant {
			definition: agents_grant(),
		},
	};

	// Act
	let forward = operation.try_to_sql(&dialect);
	let reverse = operation.to_reverse_sql(&dialect, &ProjectState::new());

	// Assert
	for result in [forward.map(|_| ()), reverse.map(|_| ())] {
		let Err(MigrationError::UnsupportedBackendFeature { feature, backend }) = result else {
			panic!("expected UnsupportedBackendFeature, got {result:?}");
		};
		assert_eq!(feature, "PostgreSQL privilege operations");
		assert_eq!(backend, expected_backend);
	}
}

#[rstest]
fn postgres_reverse_sql_is_the_inverse_operation() {
	// Arrange
	let operation = Operation::Privilege {
		operation: PrivilegeOperation::Grant {
			definition: agents_grant(),
		},
	};
	let inverse = PrivilegeOperation::Revoke {
		definition: agents_grant(),
		cascade: false,
	};

	// Act
	let reverse = operation
		.to_reverse_sql(&SqlDialect::Postgres, &ProjectState::new())
		.unwrap();

	// Assert
	assert_eq!(reverse, Some(vec![inverse.to_sql()]));
}

#[rstest]
fn privilege_operations_leave_project_state_unchanged() {
	// Arrange
	let mut state = ProjectState::new();
	let operation = Operation::Privilege {
		operation: PrivilegeOperation::Grant {
			definition: agents_grant(),
		},
	};

	// Act
	operation.state_forwards("agents", &mut state);
	operation.state_backwards("agents", &mut state);

	// Assert
	assert!(state.models.is_empty());
	assert!(!state.has_opaque_schema_operations);
}

#[rstest]
fn json_uses_kind_tags_for_every_payload() {
	// Arrange
	let operation = Operation::Privilege {
		operation: PrivilegeOperation::Revoke {
			definition: agents_grant(),
			cascade: false,
		},
	};

	// Act
	let json = serde_json::to_value(&operation).unwrap();
	let decoded: Operation = serde_json::from_value(json.clone()).unwrap();

	// Assert
	assert_eq!(
		json,
		serde_json::json!({
			"type": "Privilege",
			"operation": {
				"kind": "Revoke",
				"definition": {
					"target": { "kind": "Table", "name": "agents" },
					"privileges": [
						{ "privilege": "Select", "columns": null },
						{ "privilege": "Update", "columns": ["label"] },
					],
					"grantees": [{ "kind": "Role", "name": "app_server" }],
					"grant_option": false,
					"option_only": false,
				},
				"cascade": false,
			},
		})
	);
	assert_eq!(decoded, operation);
}

fn every_operation() -> Vec<Operation> {
	vec![
		Operation::Privilege {
			operation: PrivilegeOperation::Grant {
				definition: agents_grant(),
			},
		},
		Operation::Privilege {
			operation: PrivilegeOperation::Revoke {
				definition: ObjectPrivileges::new(
					PrivilegeTarget::sequence("agent_ids"),
					vec![PrivilegeEntry::new(PrivilegeKind::Usage)],
					vec![
						PrivilegeGrantee::role("app_server"),
						PrivilegeGrantee::Public,
					],
				),
				cascade: true,
			},
		},
		Operation::Privilege {
			operation: PrivilegeOperation::Grant {
				definition: ObjectPrivileges::new(
					PrivilegeTarget::schema("reporting"),
					vec![
						PrivilegeEntry::new(PrivilegeKind::Usage),
						PrivilegeEntry::new(PrivilegeKind::Create),
					],
					vec![PrivilegeGrantee::role("analyst")],
				)
				.with_grant_option(true)
				.with_option_only(true),
			},
		},
		Operation::Privilege {
			operation: PrivilegeOperation::GrantDefault {
				definition: reader_defaults().with_grant_option(true),
			},
		},
		Operation::Privilege {
			operation: PrivilegeOperation::RevokeDefault {
				definition: DefaultPrivileges::new(
					vec!["app_owner", "migrator"],
					DefaultPrivilegeTarget::Types,
					vec![PrivilegeKind::Usage],
					vec![PrivilegeGrantee::Public],
				),
			},
		},
	]
}

#[rstest]
fn every_operation_round_trips_typed_source_and_json() {
	// Arrange
	let migration = every_operation().into_iter().fold(
		Migration::new("0002_privileges", "agents"),
		|migration, operation| migration.add_operation(operation),
	);

	// Act
	let json = serde_json::to_string(&migration).unwrap();
	let decoded: Migration = serde_json::from_str(&json).unwrap();
	let source = FilesystemRepository::new("/tmp/unused-6965-source")
		.render(
			&migration,
			MigrationRenderOptions {
				include_header: true,
			},
		)
		.unwrap();
	let ast = syn::parse_file(&source).unwrap();
	let loaded = crate::migrations::ast_parser::extract_migration_metadata_strict(
		&ast,
		"agents",
		"0002_privileges",
	)
	.unwrap();

	// Assert
	assert_eq!(decoded.operations, migration.operations);
	assert_eq!(loaded.operations, migration.operations);
	assert!(
		source
			.contains(r#"PrivilegeEntry::new(PrivilegeKind::Update).with_columns(vec!["label"])"#),
		"{source}"
	);
}

fn parse_operation(operation: &str) -> Result<Migration> {
	let source = format!(
		"use reinhardt::db::migrations::prelude::*;\n\
		 pub fn migration() -> Migration {{\n\
		     Migration::new(\"0002_privileges\", \"agents\").add_operation({operation})\n\
		 }}\n"
	);
	let ast = syn::parse_file(&source).unwrap();
	crate::migrations::ast_parser::extract_migration_metadata_strict(
		&ast,
		"agents",
		"0002_privileges",
	)
}

#[rstest]
#[case::all_privileges(
	"Operation::Privilege { operation: PrivilegeOperation::Grant { definition: ObjectPrivileges::new(PrivilegeTarget::table(\"agents\"), vec![PrivilegeEntry::new(PrivilegeKind::All)], vec![PrivilegeGrantee::Public]) } }",
	"operations[0].Privilege.PrivilegeKind is unsupported or malformed"
)]
#[case::unknown_builder(
	"Operation::Privilege { operation: PrivilegeOperation::Grant { definition: ObjectPrivileges::new(PrivilegeTarget::table(\"agents\"), vec![PrivilegeEntry::new(PrivilegeKind::Select)], vec![PrivilegeGrantee::Public]).with_cascade(true) } }",
	"operations[0].Privilege.with_cascade is unsupported or malformed"
)]
#[case::computed_name(
	"Operation::Privilege { operation: PrivilegeOperation::Grant { definition: ObjectPrivileges::new(PrivilegeTarget::table(table_name()), vec![PrivilegeEntry::new(PrivilegeKind::Select)], vec![PrivilegeGrantee::Public]) } }",
	"operations[0].Privilege.target is unsupported or malformed"
)]
#[case::revoke_without_cascade(
	"Operation::Privilege { operation: PrivilegeOperation::Revoke { definition: ObjectPrivileges::new(PrivilegeTarget::table(\"agents\"), vec![PrivilegeEntry::new(PrivilegeKind::Select)], vec![PrivilegeGrantee::Public]) } }",
	"operations[0].Privilege.cascade is unsupported or malformed"
)]
#[case::invalid_definition(
	"Operation::Privilege { operation: PrivilegeOperation::Grant { definition: ObjectPrivileges::new(PrivilegeTarget::table(\"agents\"), vec![PrivilegeEntry::new(PrivilegeKind::Usage)], vec![PrivilegeGrantee::Public]) } }",
	"privilege USAGE is not valid on a table"
)]
fn strict_parser_rejects_unsupported_privilege_source(
	#[case] operation: &str,
	#[case] expected: &str,
) {
	// Act
	let result = parse_operation(operation);

	// Assert
	let Err(MigrationError::InvalidMigration(message)) = result else {
		panic!("expected InvalidMigration, got {result:?}");
	};
	assert_eq!(message, expected);
}
