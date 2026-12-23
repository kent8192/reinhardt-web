use super::*;
use crate::migrations::{
	FieldState, FieldType, FilesystemRepository, Migration, MigrationRenderOptions, ModelState,
	Operation,
};
use rstest::{fixture, rstest};

fn tenant_policy() -> RowSecurityPolicy {
	RowSecurityPolicy::new(
		"documents",
		"tenant_isolation",
		PolicyKind::Permissive,
		PolicyCommand::All,
		vec![PolicyRole::role("app_server")],
	)
	.with_using("tenant_id = current_setting('app.tenant_id')::int")
	.with_check("tenant_id > 0")
}

fn invalid_message(result: Result<()>) -> String {
	match result {
		Err(MigrationError::InvalidMigration(message)) => message,
		other => panic!("expected InvalidMigration, got {other:?}"),
	}
}

#[fixture]
fn documents_state() -> ProjectState {
	let mut state = ProjectState::new();
	let mut model = ModelState::new("docs", "Document");
	model.table_name = "documents".into();
	model.add_field(FieldState::new("id", FieldType::Integer, false));
	model.add_field(FieldState::new("tenant_id", FieldType::Integer, false));
	state.add_model(model);
	state
}

fn with_policy(mut state: ProjectState, policy: RowSecurityPolicy) -> ProjectState {
	RowSecurityOperation::CreatePolicy { definition: policy }.state_forwards(&mut state);
	state
}

// =============================================================================
// Definition validation
// =============================================================================

#[rstest]
#[case::blank_table(
	RowSecurityPolicy::new(" ", "p", PolicyKind::Permissive, PolicyCommand::All, vec![PolicyRole::Public]).with_using("true"),
	"row security policy table must be nonblank and contain no NUL"
)]
#[case::nul_name(
	RowSecurityPolicy::new("t", "p\0", PolicyKind::Permissive, PolicyCommand::All, vec![PolicyRole::Public]).with_using("true"),
	"row security policy name must be nonblank and contain no NUL"
)]
#[case::no_roles(
	RowSecurityPolicy::new("t", "p", PolicyKind::Permissive, PolicyCommand::All, vec![]).with_using("true"),
	"row security policy \"p\" on table \"t\" must list its roles; use PolicyRole::Public for every role"
)]
#[case::blank_role(
	RowSecurityPolicy::new("t", "p", PolicyKind::Permissive, PolicyCommand::All, vec![PolicyRole::role("")]).with_using("true"),
	"row security policy role must be nonblank and contain no NUL"
)]
#[case::duplicate_role(
	RowSecurityPolicy::new("t", "p", PolicyKind::Permissive, PolicyCommand::All, vec![PolicyRole::role("a"), PolicyRole::role("a")]).with_using("true"),
	"row security policy \"p\" on table \"t\" lists role \"a\" more than once"
)]
#[case::public_twice(
	RowSecurityPolicy::new("t", "p", PolicyKind::Permissive, PolicyCommand::All, vec![PolicyRole::Public, PolicyRole::Public]).with_using("true"),
	"row security policy \"p\" on table \"t\" lists PUBLIC more than once"
)]
#[case::public_with_named(
	RowSecurityPolicy::new("t", "p", PolicyKind::Permissive, PolicyCommand::All, vec![PolicyRole::Public, PolicyRole::role("a")]).with_using("true"),
	"row security policy \"p\" on table \"t\" cannot combine PUBLIC with named roles"
)]
#[case::blank_using(
	RowSecurityPolicy::new("t", "p", PolicyKind::Permissive, PolicyCommand::All, vec![PolicyRole::Public]).with_using("  "),
	"row security policy \"p\" on table \"t\" using expression must be nonblank and contain no NUL"
)]
#[case::no_expression(
	RowSecurityPolicy::new("t", "p", PolicyKind::Permissive, PolicyCommand::All, vec![PolicyRole::Public]),
	"row security policy \"p\" on table \"t\" needs a using or a check expression"
)]
#[case::insert_using(
	RowSecurityPolicy::new("t", "p", PolicyKind::Permissive, PolicyCommand::Insert, vec![PolicyRole::Public]).with_using("true"),
	"row security policy \"p\" on table \"t\" is an INSERT policy and takes no using expression"
)]
#[case::select_check(
	RowSecurityPolicy::new("t", "p", PolicyKind::Permissive, PolicyCommand::Select, vec![PolicyRole::Public]).with_check("true"),
	"row security policy \"p\" on table \"t\" is a SELECT policy and takes no check expression"
)]
#[case::delete_check(
	RowSecurityPolicy::new("t", "p", PolicyKind::Restrictive, PolicyCommand::Delete, vec![PolicyRole::Public]).with_using("true").with_check("true"),
	"row security policy \"p\" on table \"t\" is a DELETE policy and takes no check expression"
)]
fn validate_rejects_invalid_definitions(#[case] policy: RowSecurityPolicy, #[case] expected: &str) {
	// Act
	let message = invalid_message(policy.validate());

	// Assert
	assert_eq!(message, expected);
}

#[rstest]
#[case::insert_check(PolicyCommand::Insert, None, Some("true"))]
#[case::select_using(PolicyCommand::Select, Some("true"), None)]
#[case::update_both(PolicyCommand::Update, Some("true"), Some("true"))]
fn validate_accepts_clauses_each_command_allows(
	#[case] command: PolicyCommand,
	#[case] using: Option<&str>,
	#[case] check: Option<&str>,
) {
	// Arrange
	let mut policy = RowSecurityPolicy::new(
		"t",
		"p",
		PolicyKind::Permissive,
		command,
		vec![PolicyRole::Public],
	);
	policy.using = using.map(str::to_string);
	policy.check = check.map(str::to_string);

	// Act
	let result = policy.validate();

	// Assert
	assert!(result.is_ok(), "{result:?}");
}

#[rstest]
#[case::rename(
	tenant_policy(),
	RowSecurityPolicy { name: "renamed".into(), ..tenant_policy() },
	"AlterPolicy cannot rename row security policy \"tenant_isolation\" on table \"documents\" or move it to another table"
)]
#[case::move_table(
	tenant_policy(),
	RowSecurityPolicy { table: "archive".into(), ..tenant_policy() },
	"AlterPolicy cannot rename row security policy \"tenant_isolation\" on table \"documents\" or move it to another table"
)]
#[case::command(
	tenant_policy(),
	RowSecurityPolicy { command: PolicyCommand::Update, ..tenant_policy() },
	"AlterPolicy cannot change the kind or command of row security policy \"tenant_isolation\" on table \"documents\"; drop and recreate the policy"
)]
#[case::kind(
	tenant_policy(),
	RowSecurityPolicy { kind: PolicyKind::Restrictive, ..tenant_policy() },
	"AlterPolicy cannot change the kind or command of row security policy \"tenant_isolation\" on table \"documents\"; drop and recreate the policy"
)]
#[case::remove_check(
	tenant_policy(),
	RowSecurityPolicy { check: None, ..tenant_policy() },
	"AlterPolicy cannot add or remove an expression of row security policy \"tenant_isolation\" on table \"documents\"; drop and recreate the policy"
)]
#[case::add_check(
	RowSecurityPolicy { check: None, ..tenant_policy() },
	tenant_policy(),
	"AlterPolicy cannot add or remove an expression of row security policy \"tenant_isolation\" on table \"documents\"; drop and recreate the policy"
)]
#[case::unchanged(
	tenant_policy(),
	tenant_policy(),
	"AlterPolicy does not change row security policy \"tenant_isolation\" on table \"documents\""
)]
fn alter_policy_rejects_changes_alter_policy_cannot_render(
	#[case] old: RowSecurityPolicy,
	#[case] new: RowSecurityPolicy,
	#[case] expected: &str,
) {
	// Arrange
	let operation = RowSecurityOperation::AlterPolicy { old, new };

	// Act
	let message = invalid_message(operation.validate());

	// Assert
	assert_eq!(message, expected);
}

#[rstest]
#[case::no_flags(
	"documents",
	None,
	None,
	"SetTableRowSecurity on table \"documents\" must set enabled, forced, or both"
)]
#[case::blank_table(
	" ",
	Some(true),
	None,
	"row security table must be nonblank and contain no NUL"
)]
fn set_table_row_security_requires_a_table_and_a_flag(
	#[case] table: &str,
	#[case] enabled: Option<bool>,
	#[case] forced: Option<bool>,
	#[case] expected: &str,
) {
	// Arrange
	let operation = RowSecurityOperation::SetTableRowSecurity {
		table: table.into(),
		enabled,
		forced,
	};

	// Act
	let message = invalid_message(operation.validate());

	// Assert
	assert_eq!(message, expected);
}

// =============================================================================
// SQL and reverse
// =============================================================================

#[rstest]
fn create_policy_renders_every_recorded_clause() {
	// Arrange
	let policy = RowSecurityPolicy::new(
		"documents",
		"tenant_isolation",
		PolicyKind::Restrictive,
		PolicyCommand::Update,
		vec![
			PolicyRole::role("app_server"),
			PolicyRole::role("app_worker"),
		],
	)
	.with_using("tenant_id = 1")
	.with_check("tenant_id > 0");

	// Act
	let sql = RowSecurityOperation::CreatePolicy { definition: policy }.to_sql();

	// Assert
	assert_eq!(
		sql,
		r#"CREATE POLICY "tenant_isolation" ON "documents" AS RESTRICTIVE FOR UPDATE TO "app_server", "app_worker" USING (tenant_id = 1) WITH CHECK (tenant_id > 0)"#
	);
}

#[rstest]
fn alter_policy_renders_the_new_roles_and_expressions() {
	// Arrange
	let new = RowSecurityPolicy {
		roles: vec![PolicyRole::Public],
		using: Some("tenant_id = 2".into()),
		..tenant_policy()
	};
	let operation = RowSecurityOperation::AlterPolicy {
		old: tenant_policy(),
		new,
	};

	// Act
	let sql = operation.to_sql();
	let reverse_sql = operation.reverse().to_sql();

	// Assert
	assert_eq!(
		sql,
		r#"ALTER POLICY "tenant_isolation" ON "documents" TO PUBLIC USING (tenant_id = 2) WITH CHECK (tenant_id > 0)"#
	);
	assert_eq!(
		reverse_sql,
		r#"ALTER POLICY "tenant_isolation" ON "documents" TO "app_server" USING (tenant_id = current_setting('app.tenant_id')::int) WITH CHECK (tenant_id > 0)"#
	);
}

#[rstest]
fn drop_policy_renders_without_options() {
	// Act
	let sql = RowSecurityOperation::DropPolicy {
		definition: tenant_policy(),
	}
	.to_sql();

	// Assert
	assert_eq!(sql, r#"DROP POLICY "tenant_isolation" ON "documents""#);
}

#[rstest]
#[case::enable(
	Some(true),
	None,
	r#"ALTER TABLE "documents" ENABLE ROW LEVEL SECURITY"#
)]
#[case::disable_and_no_force(
	Some(false),
	Some(false),
	r#"ALTER TABLE "documents" DISABLE ROW LEVEL SECURITY, NO FORCE ROW LEVEL SECURITY"#
)]
#[case::force(
	None,
	Some(true),
	r#"ALTER TABLE "documents" FORCE ROW LEVEL SECURITY"#
)]
fn set_table_row_security_renders_only_named_flags(
	#[case] enabled: Option<bool>,
	#[case] forced: Option<bool>,
	#[case] expected: &str,
) {
	// Arrange
	let operation = RowSecurityOperation::SetTableRowSecurity {
		table: "documents".into(),
		enabled,
		forced,
	};

	// Act
	let sql = operation.to_sql();

	// Assert
	assert_eq!(sql, expected);
}

#[rstest]
#[case::create(RowSecurityOperation::CreatePolicy { definition: tenant_policy() })]
#[case::drop(RowSecurityOperation::DropPolicy { definition: tenant_policy() })]
#[case::alter(RowSecurityOperation::AlterPolicy {
	old: tenant_policy(),
	new: RowSecurityPolicy { roles: vec![PolicyRole::Public], ..tenant_policy() },
})]
#[case::set(RowSecurityOperation::SetTableRowSecurity {
	table: "documents".into(),
	enabled: Some(true),
	forced: None,
})]
fn reverse_twice_restores_the_operation(#[case] operation: RowSecurityOperation) {
	// Act
	let restored = operation.reverse().reverse();

	// Assert
	assert_eq!(restored, operation);
}

#[rstest]
fn reverse_pairs_create_with_drop_and_flips_flags() {
	// Arrange
	let set = RowSecurityOperation::SetTableRowSecurity {
		table: "documents".into(),
		enabled: Some(true),
		forced: Some(false),
	};

	// Act
	let create_reverse = RowSecurityOperation::CreatePolicy {
		definition: tenant_policy(),
	}
	.reverse();
	let set_reverse = set.reverse();

	// Assert
	assert_eq!(
		create_reverse,
		RowSecurityOperation::DropPolicy {
			definition: tenant_policy()
		}
	);
	assert_eq!(
		set_reverse,
		RowSecurityOperation::SetTableRowSecurity {
			table: "documents".into(),
			enabled: Some(false),
			forced: Some(true),
		}
	);
}

#[rstest]
#[case::mysql(SqlDialect::Mysql, "mysql")]
#[case::sqlite(SqlDialect::Sqlite, "sqlite")]
#[case::cockroachdb(SqlDialect::Cockroachdb, "cockroachdb")]
fn non_postgres_dialects_are_rejected(#[case] dialect: SqlDialect, #[case] backend: &str) {
	// Arrange
	let operation = Operation::RowSecurity {
		operation: RowSecurityOperation::CreatePolicy {
			definition: tenant_policy(),
		},
	};

	// Act
	let error = operation.validate_for_dialect(&dialect).unwrap_err();

	// Assert
	assert!(matches!(
		error,
		MigrationError::UnsupportedBackendFeature { feature: "PostgreSQL row security", backend: found }
			if found == backend
	));
}

// =============================================================================
// State
// =============================================================================

#[rstest]
fn state_forwards_records_alters_and_forgets_policies(documents_state: ProjectState) {
	// Arrange
	let altered = RowSecurityPolicy {
		roles: vec![PolicyRole::Public],
		..tenant_policy()
	};
	let mut state = documents_state;
	let key = ("documents".to_string(), "tenant_isolation".to_string());

	// Act
	RowSecurityOperation::CreatePolicy {
		definition: tenant_policy(),
	}
	.state_forwards(&mut state);
	let created = state.row_security_policies.get(&key).cloned();
	RowSecurityOperation::AlterPolicy {
		old: tenant_policy(),
		new: altered.clone(),
	}
	.state_forwards(&mut state);
	let after_alter = state.row_security_policies.get(&key).cloned();
	RowSecurityOperation::DropPolicy {
		definition: altered.clone(),
	}
	.state_forwards(&mut state);

	// Assert
	assert_eq!(created, Some(tenant_policy()));
	assert_eq!(after_alter, Some(altered));
	assert!(state.row_security_policies.is_empty());
}

#[rstest]
fn state_forwards_keeps_only_non_default_flags(documents_state: ProjectState) {
	// Arrange
	let mut state = documents_state;
	let set = |enabled, forced| RowSecurityOperation::SetTableRowSecurity {
		table: "documents".into(),
		enabled,
		forced,
	};

	// Act
	set(Some(true), Some(true)).state_forwards(&mut state);
	let both = state.table_row_security.get("documents").copied();
	set(Some(false), None).state_forwards(&mut state);
	let forced_only = state.table_row_security.get("documents").copied();
	set(None, Some(false)).state_forwards(&mut state);

	// Assert
	assert_eq!(
		both,
		Some(TableRowSecurity {
			enabled: true,
			forced: true
		})
	);
	assert_eq!(
		forced_only,
		Some(TableRowSecurity {
			enabled: false,
			forced: true
		})
	);
	assert!(state.table_row_security.is_empty());
}

#[rstest]
fn validate_for_state_rejects_untracked_tables_unless_history_is_partial() {
	// Arrange
	let state = ProjectState::new();
	let operation = RowSecurityOperation::CreatePolicy {
		definition: tenant_policy(),
	};

	// Act
	let strict = operation.validate_for_state(&state, false);
	let partial = operation.validate_for_state(&state, true);

	// Assert
	assert_eq!(
		invalid_message(strict),
		"row security operation targets unknown table \"documents\""
	);
	assert!(partial.is_ok());
}

#[rstest]
fn validate_for_state_rejects_a_duplicate_policy(documents_state: ProjectState) {
	// Arrange
	let state = with_policy(documents_state, tenant_policy());
	let operation = RowSecurityOperation::CreatePolicy {
		definition: tenant_policy(),
	};

	// Act
	let message = invalid_message(operation.validate_for_state(&state, true));

	// Assert
	assert_eq!(
		message,
		"row security policy \"tenant_isolation\" on table \"documents\" already exists"
	);
}

#[rstest]
#[case::drop(RowSecurityOperation::DropPolicy {
	definition: RowSecurityPolicy { roles: vec![PolicyRole::Public], ..tenant_policy() },
})]
#[case::alter(RowSecurityOperation::AlterPolicy {
	old: RowSecurityPolicy { roles: vec![PolicyRole::Public], ..tenant_policy() },
	new: RowSecurityPolicy { roles: vec![PolicyRole::role("other")], ..tenant_policy() },
})]
fn validate_for_state_requires_definitions_to_match_the_recorded_policy(
	documents_state: ProjectState,
	#[case] operation: RowSecurityOperation,
) {
	// Arrange
	let state = with_policy(documents_state, tenant_policy());

	// Act
	let message = invalid_message(operation.validate_for_state(&state, true));

	// Assert
	assert_eq!(
		message,
		format!(
			"row security policy \"tenant_isolation\" on table \"documents\" differs from the recorded definition {:?}",
			tenant_policy()
		)
	);
}

#[rstest]
fn validate_for_state_accepts_dropping_an_unrecorded_policy(documents_state: ProjectState) {
	// Arrange
	let operation = RowSecurityOperation::DropPolicy {
		definition: tenant_policy(),
	};

	// Act
	let result = operation.validate_for_state(&documents_state, false);

	// Assert
	assert!(result.is_ok(), "{result:?}");
}

#[rstest]
#[case::enable_twice(Some(true), None, "enabled", "true")]
#[case::force_already_off(None, Some(false), "forced", "false")]
fn validate_for_state_requires_every_named_flag_to_change(
	documents_state: ProjectState,
	#[case] enabled: Option<bool>,
	#[case] forced: Option<bool>,
	#[case] flag: &str,
	#[case] value: &str,
) {
	// Arrange
	let mut state = documents_state;
	RowSecurityOperation::SetTableRowSecurity {
		table: "documents".into(),
		enabled: Some(true),
		forced: None,
	}
	.state_forwards(&mut state);
	let operation = RowSecurityOperation::SetTableRowSecurity {
		table: "documents".into(),
		enabled,
		forced,
	};

	// Act
	let message = invalid_message(operation.validate_for_state(&state, false));

	// Assert
	assert_eq!(
		message,
		format!(
			"SetTableRowSecurity on table \"documents\" sets {flag} to {value}, which it already is"
		)
	);
}

// =============================================================================
// Interaction with table and column operations
// =============================================================================

#[rstest]
fn drop_table_forgets_policies_and_flags(documents_state: ProjectState) {
	// Arrange
	let mut state = with_policy(documents_state, tenant_policy());
	RowSecurityOperation::SetTableRowSecurity {
		table: "documents".into(),
		enabled: Some(true),
		forced: None,
	}
	.state_forwards(&mut state);
	let mut replayed = state.clone();
	let drop = Operation::DropTable {
		name: "documents".into(),
	};

	// Act
	drop.state_forwards("docs", &mut state);
	replayed.apply_migration_operations(std::slice::from_ref(&drop), "docs");

	// Assert
	for state in [state, replayed] {
		assert!(state.row_security_policies.is_empty());
		assert!(state.table_row_security.is_empty());
	}
}

#[rstest]
fn rename_table_and_move_model_rekey_policies_and_flags(documents_state: ProjectState) {
	// Arrange
	let policy = RowSecurityPolicy::new(
		"documents",
		"own_rows",
		PolicyKind::Permissive,
		PolicyCommand::Select,
		vec![PolicyRole::Public],
	)
	.with_using("owner = current_user");
	let mut state = with_policy(documents_state, policy.clone());
	RowSecurityOperation::SetTableRowSecurity {
		table: "documents".into(),
		enabled: Some(true),
		forced: None,
	}
	.state_forwards(&mut state);
	let rename = Operation::RenameTable {
		old_name: "documents".into(),
		new_name: "papers".into(),
	};
	let move_model = Operation::MoveModel {
		model_name: "Document".into(),
		from_app: "docs".into(),
		to_app: "archive".into(),
		rename_table: true,
		old_table_name: Some("papers".into()),
		new_table_name: Some("archived_papers".into()),
	};

	// Act
	rename.validate_for_state(&state).unwrap();
	rename.state_forwards("docs", &mut state);
	let after_rename = state
		.row_security_policies
		.keys()
		.cloned()
		.collect::<Vec<_>>();
	move_model.validate_for_state(&state).unwrap();
	move_model.state_forwards("docs", &mut state);

	// Assert
	assert_eq!(
		after_rename,
		vec![("papers".to_string(), "own_rows".to_string())]
	);
	assert_eq!(
		state
			.row_security_policies
			.get(&("archived_papers".to_string(), "own_rows".to_string())),
		Some(&RowSecurityPolicy {
			table: "archived_papers".into(),
			..policy
		})
	);
	assert_eq!(
		state.table_row_security.keys().collect::<Vec<_>>(),
		vec!["archived_papers"]
	);
}

#[rstest]
#[case::same_table_column("documents", "tenant_id", true)]
#[case::quoted_column("documents", "Owner", true)]
#[case::unreferenced_column("documents", "id", false)]
#[case::subquery_column("members", "user_id", true)]
#[case::other_table_same_name("teams", "user_id", false)]
fn rename_column_is_rejected_when_a_policy_names_it(
	documents_state: ProjectState,
	#[case] table: &str,
	#[case] column: &str,
	#[case] rejected: bool,
) {
	// Arrange
	let policy = RowSecurityPolicy::new(
		"documents",
		"membership",
		PolicyKind::Permissive,
		PolicyCommand::Select,
		vec![PolicyRole::Public],
	)
	.with_using(
		"tenant_id = 1 AND \"Owner\" = current_user AND EXISTS (SELECT 1 FROM members WHERE members.user_id = 7)",
	);
	let state = with_policy(documents_state, policy);
	let rename = Operation::RenameColumn {
		table: table.into(),
		old_name: column.into(),
		new_name: "renamed".into(),
	};

	// Act
	let result = rename.validate_for_partial_state(&state);

	// Assert
	match result {
		Err(MigrationError::InvalidMigration(message)) => {
			assert!(rejected, "unexpected rejection: {message}");
			assert_eq!(
				message,
				format!(
					"cannot rename column \"{column}\" of table \"{table}\": the expressions of row security policy \"membership\" on table \"documents\" name it; drop the policy, rename the column, and create the policy again"
				)
			);
		}
		Ok(()) => assert!(!rejected, "rename of {table}.{column} was accepted"),
		Err(other) => panic!("unexpected error {other:?}"),
	}
}

#[rstest]
fn rename_table_is_rejected_when_a_policy_expression_names_it(documents_state: ProjectState) {
	// Arrange
	let policy = RowSecurityPolicy::new(
		"documents",
		"membership",
		PolicyKind::Permissive,
		PolicyCommand::Select,
		vec![PolicyRole::Public],
	)
	.with_using("EXISTS (SELECT 1 FROM members WHERE members.user_id = 7)");
	let state = with_policy(documents_state, policy);
	let rename = Operation::RenameTable {
		old_name: "members".into(),
		new_name: "memberships".into(),
	};

	// Act
	let message = match rename.validate_for_partial_state(&state) {
		Err(MigrationError::InvalidMigration(message)) => message,
		other => panic!("expected rejection, got {other:?}"),
	};

	// Assert
	assert_eq!(
		message,
		"cannot rename table \"members\": the expressions of row security policy \"membership\" on table \"documents\" name it; drop the policy, rename the table, and create the policy again"
	);
}

#[rstest]
fn state_backwards_undoes_each_operation(documents_state: ProjectState) {
	// Arrange
	let operations = [
		RowSecurityOperation::CreatePolicy {
			definition: tenant_policy(),
		},
		RowSecurityOperation::AlterPolicy {
			old: tenant_policy(),
			new: RowSecurityPolicy {
				roles: vec![PolicyRole::Public],
				..tenant_policy()
			},
		},
		RowSecurityOperation::SetTableRowSecurity {
			table: "documents".into(),
			enabled: Some(true),
			forced: Some(true),
		},
	]
	.map(|operation| Operation::RowSecurity { operation });
	let mut state = documents_state.clone();
	for operation in &operations {
		operation.state_forwards("docs", &mut state);
	}

	// Act
	for operation in operations.iter().rev() {
		operation.state_backwards("docs", &mut state);
	}

	// Assert
	assert_eq!(state, documents_state);
}

// =============================================================================
// Source round trip
// =============================================================================

#[rstest]
fn operations_round_trip_through_json_and_rendered_source() {
	// Arrange
	let migration = [
		RowSecurityOperation::CreatePolicy {
			definition: RowSecurityPolicy::new(
				"documents",
				"insert_own",
				PolicyKind::Restrictive,
				PolicyCommand::Insert,
				vec![
					PolicyRole::role("app_server"),
					PolicyRole::role("app \"quoted\""),
				],
			)
			.with_check("owner = current_user -- recorded verbatim\n"),
		},
		RowSecurityOperation::AlterPolicy {
			old: tenant_policy(),
			new: RowSecurityPolicy {
				roles: vec![PolicyRole::Public],
				..tenant_policy()
			},
		},
		RowSecurityOperation::DropPolicy {
			definition: tenant_policy(),
		},
		RowSecurityOperation::SetTableRowSecurity {
			table: "documents".into(),
			enabled: Some(true),
			forced: None,
		},
	]
	.into_iter()
	.fold(
		Migration::new("0002_row_security", "docs"),
		|migration, operation| migration.add_operation(Operation::RowSecurity { operation }),
	);

	// Act
	let json: Migration =
		serde_json::from_str(&serde_json::to_string(&migration).unwrap()).unwrap();
	let source = FilesystemRepository::new("/tmp/unused-6770-source")
		.render(
			&migration,
			MigrationRenderOptions {
				include_header: true,
			},
		)
		.unwrap();
	let loaded = crate::migrations::ast_parser::extract_migration_metadata_strict(
		&syn::parse_file(&source).unwrap(),
		"docs",
		"0002_row_security",
	)
	.unwrap();

	// Assert
	assert_eq!(json.operations, migration.operations);
	assert_eq!(loaded.operations, migration.operations);
}

#[rstest]
#[case::duplicate_using(
	"RowSecurityPolicy::new(\"t\", \"p\", PolicyKind::Permissive, PolicyCommand::All, vec![PolicyRole::Public]).with_using(\"a\").with_using(\"b\")",
	"with_using"
)]
#[case::unknown_setter(
	"RowSecurityPolicy::new(\"t\", \"p\", PolicyKind::Permissive, PolicyCommand::All, vec![PolicyRole::Public]).with_name(\"a\")",
	"with_name"
)]
#[case::unknown_command(
	"RowSecurityPolicy::new(\"t\", \"p\", PolicyKind::Permissive, PolicyCommand::Truncate, vec![PolicyRole::Public]).with_using(\"a\")",
	"command"
)]
#[case::computed_role(
	"RowSecurityPolicy::new(\"t\", \"p\", PolicyKind::Permissive, PolicyCommand::All, vec![PolicyRole::role(name())]).with_using(\"a\")",
	"roles"
)]
fn strict_parser_rejects_unknown_shapes(#[case] policy: &str, #[case] field: &str) {
	// Arrange
	let source = format!(
		r#"// reinhardt-migration-source: 1
fn migration() -> Migration {{
    Migration::new("0002_row_security", "docs")
        .add_operation(Operation::RowSecurity {{
            operation: RowSecurityOperation::CreatePolicy {{ definition: {policy} }},
        }})
}}
"#
	);

	// Act
	let error = crate::migrations::ast_parser::extract_migration_metadata_strict(
		&syn::parse_file(&source).unwrap(),
		"docs",
		"0002_row_security",
	)
	.unwrap_err();

	// Assert
	assert_eq!(
		error.to_string(),
		MigrationError::InvalidMigration(format!(
			"operations[0].RowSecurity.definition.{field} is unsupported or malformed"
		))
		.to_string()
	);
}

// =============================================================================
// Autodetector and squash neutrality
// =============================================================================

#[rstest]
fn autodetector_neither_emits_nor_diffs_row_security(documents_state: ProjectState) {
	// Arrange
	let mut secured = with_policy(documents_state.clone(), tenant_policy());
	RowSecurityOperation::SetTableRowSecurity {
		table: "documents".into(),
		enabled: Some(true),
		forced: Some(true),
	}
	.state_forwards(&mut secured);
	let recorded = (
		secured.row_security_policies.len(),
		secured.table_row_security.len(),
	);

	// Act
	let dropped =
		crate::migrations::MigrationAutodetector::new(secured.clone(), documents_state.clone())
			.generate_operations();
	let added = crate::migrations::MigrationAutodetector::new(documents_state, secured)
		.generate_operations();

	// Assert
	assert_eq!(recorded, (1, 1));
	assert_eq!(dropped, Vec::new());
	assert_eq!(added, Vec::new());
}

#[rstest]
fn squash_keeps_a_policy_between_a_created_and_dropped_table() {
	// Arrange
	let operations = vec![
		Operation::CreateTable {
			name: "documents".into(),
			columns: vec![crate::migrations::ColumnDefinition::new(
				"tenant_id",
				FieldType::Integer,
			)],
			constraints: Vec::new(),
			without_rowid: None,
			interleave_in_parent: None,
			partition: None,
		},
		Operation::RowSecurity {
			operation: RowSecurityOperation::CreatePolicy {
				definition: tenant_policy(),
			},
		},
		Operation::DropTable {
			name: "documents".into(),
		},
	];

	// Act
	let optimized =
		crate::migrations::squash::MigrationSquasher::new().optimize_operations(operations.clone());

	// Assert
	assert_eq!(optimized, operations);
}

#[rstest]
fn rename_rejects_dollar_identifiers_mentioned_by_policy_expressions() {
	// Arrange
	let policy = RowSecurityPolicy::new(
		"docs$tbl",
		"dollar_policy",
		PolicyKind::Permissive,
		PolicyCommand::Select,
		vec![PolicyRole::Public],
	)
	.with_using("tenant$id = 1");

	// Assert
	assert!(policy.mentions("tenant$id"));
	assert!(!policy.mentions("tenant"));
	assert!(!policy.mentions("id"));
}
