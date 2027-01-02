// reinhardt-migration-source: 2
use reinhardt_db::migrations::prelude::*;

pub fn migration() -> Migration {
	Migration::new("0001_frozen_format2_base", "corpus")
		.add_operation(
			Operation::create_table("accounts")
				.with_columns(vec![
					ColumnDefinition::new("id", FieldType::BigInteger)
						.with_not_null(true)
						.with_primary_key(true)
						.with_auto_increment(true),
					ColumnDefinition::new("code", FieldType::char(8))
						.with_unique(true)
						.with_default("INIT"),
					ColumnDefinition::new("email", FieldType::varchar(255)).with_not_null(true),
					ColumnDefinition::new("balance", FieldType::decimal(12, 2)),
					ColumnDefinition::new("tags", FieldType::array(FieldType::varchar(32))),
					ColumnDefinition::new("status", FieldType::enum_values(vec!["draft", "live"]))
						.with_domain(FieldDomain::enum_domain(
							ModelEnumRepr::String,
							vec![
								ModelEnumValue::string("draft"),
								ModelEnumValue::string("live"),
							],
						)),
					ColumnDefinition::new("rank", FieldType::Integer).with_domain(
						FieldDomain::enum_domain(
							ModelEnumRepr::I32,
							vec![ModelEnumValue::i32(1), ModelEnumValue::i32(2)],
						),
					),
					ColumnDefinition::new("flags", FieldType::set(vec!["a", "b"])),
					ColumnDefinition::new(
						"org_id",
						FieldType::foreign_key("orgs", "id", ForeignKeyAction::Cascade),
					),
					ColumnDefinition::new(
						"profile_id",
						FieldType::one_to_one(
							"profiles",
							ForeignKeyAction::SetNull,
							ForeignKeyAction::Restrict,
						),
					),
					ColumnDefinition::new(
						"roles",
						FieldType::many_to_many("roles").with_through("account_roles"),
					),
					ColumnDefinition::new("raw_meta", FieldType::custom("JSONB")),
					ColumnDefinition::new("identity_num", FieldType::BigInteger).with_identity(
						IdentityDefinition::new(IdentityGeneration::Always)
							.with_sequence_name(
								QualifiedName::new("accounts_identity_seq").with_schema("public"),
							)
							.with_options(
								SequenceOptions::new()
									.with_data_type(SequenceDataType::BigInteger)
									.with_increment(2)
									.with_start(10)
									.with_min_value(SequenceBound::value(1))
									.with_max_value(SequenceBound::Default)
									.with_cache(4)
									.with_cycle(true),
							),
					),
					ColumnDefinition::new("seq_default", FieldType::Integer).with_sequence_default(
						SequenceDefault::new(
							SequenceKey::new("corpus", "account_numbers"),
							QualifiedName::new("account_numbers_seq"),
						),
					),
					ColumnDefinition::new("computed_raw", FieldType::Text).with_generated(
						GeneratedColumnDefinition::raw_sql(
							"lower(email)",
							GeneratedStorage::Virtual,
						),
					),
					ColumnDefinition::new("computed_typed", FieldType::Text).with_generated(
						GeneratedColumnDefinition::typed(
							SchemaExpr::concat(vec![
								SchemaExpr::col("code"),
								SchemaExpr::val("-"),
								SchemaExpr::coalesce(vec![
									SchemaExpr::col("email"),
									SchemaExpr::null_string(),
								]),
							])
							.cast(ColumnType::string_len(128)),
							GeneratedStorage::Stored,
						),
					),
					ColumnDefinition::new("computed_math", FieldType::BigInteger).with_generated(
						GeneratedColumnDefinition::typed(
							SchemaExpr::col("id")
								.binary(SchemaBinOper::Add, SchemaExpr::val(1_i64))
								.binary(SchemaBinOper::Sub, SchemaExpr::val(2_i32))
								.binary(SchemaBinOper::Mul, SchemaExpr::val(3_i16))
								.binary(SchemaBinOper::Div, SchemaExpr::val(4_i8))
								.cast(ColumnType::BigInteger),
							GeneratedStorage::Stored,
						),
					),
					ColumnDefinition::new("computed_func", FieldType::Text).with_generated(
						GeneratedColumnDefinition::typed(
							SchemaExpr::function(
								SchemaFunc::Concat,
								vec![
									SchemaExpr::null_bool().cast(ColumnType::Boolean),
									SchemaExpr::null_i8().cast(ColumnType::TinyInteger),
									SchemaExpr::null_i16().cast(ColumnType::SmallInteger),
									SchemaExpr::null_i32().cast(ColumnType::Integer),
									SchemaExpr::null_i64().cast(ColumnType::BigInteger),
									SchemaExpr::null_u8().cast(ColumnType::char_len(4)),
									SchemaExpr::null_u16().cast(ColumnType::char_unbounded()),
									SchemaExpr::null_u32().cast(ColumnType::string_unbounded()),
									SchemaExpr::null_u64().cast(ColumnType::decimal_len(10, 2)),
									SchemaExpr::null_f32().cast(ColumnType::decimal_unbounded()),
									SchemaExpr::null_f64().cast(ColumnType::binary_len(16)),
									SchemaExpr::null_char().cast(ColumnType::binary_unbounded()),
									SchemaExpr::col("code").cast(ColumnType::var_binary(32)),
									SchemaExpr::col("tags")
										.cast(ColumnType::array(ColumnType::Text)),
									SchemaExpr::col("raw_meta").cast(ColumnType::custom("CITEXT")),
								],
							),
							GeneratedStorage::Virtual,
						),
					),
				])
				.with_constraints(Vec::<Constraint>::from([
					Constraint::primary_key("accounts_pk", vec!["id"]).into(),
					Constraint::foreign_key(
						"accounts_org_fk",
						vec!["org_id"],
						"orgs",
						vec!["id"],
						ForeignKeyAction::Cascade,
						ForeignKeyAction::Restrict,
					)
					.with_deferrable(DeferrableOption::Deferred)
					.into(),
					Constraint::unique("accounts_email_uq", vec!["email"]).into(),
					Constraint::check("accounts_balance_chk", "balance >= 0").into(),
					Constraint::enum_domain(
						"accounts_status_dom",
						"status",
						FieldDomain::enum_domain(
							ModelEnumRepr::String,
							vec![
								ModelEnumValue::string("draft"),
								ModelEnumValue::string("live"),
							],
						),
					)
					.into(),
					Constraint::one_to_one(
						"accounts_profile_o2o",
						"profile_id",
						"profiles",
						"id",
						ForeignKeyAction::SetNull,
						ForeignKeyAction::NoAction,
					)
					.with_deferrable(DeferrableOption::Immediate)
					.into(),
					Constraint::many_to_many(
						"accounts_roles_m2m",
						"account_roles",
						"account_id",
						"role_id",
						"roles",
					)
					.into(),
					Constraint::exclude("accounts_code_excl", vec![("code", "=")])
						.with_using("gist")
						.with_where_clause("code IS NOT NULL")
						.into(),
				]))
				.with_without_rowid(true)
				.with_interleave_in_parent(InterleaveSpec::new("tenants", vec!["tenant_id"]))
				.with_partition(PartitionOptions::new(
					PartitionType::Range,
					"created_at",
					vec![
						PartitionDef::new("p_2025", PartitionValues::less_than("2026-01-01")),
						PartitionDef::less_than("p_2026", "2027-01-01"),
						PartitionDef::maxvalue("p_max"),
					],
				)),
		)
		.add_operation(Operation::create_table("events_list").with_partition(
			PartitionOptions::list(
				"region",
				vec![
					PartitionDef::new("p_us", PartitionValues::list_in(vec!["us-east", "us-west"])),
					PartitionDef::list_in("p_eu", vec!["eu-central"]),
				],
			),
		))
		.add_operation(Operation::create_table("events_range").with_partition(
			PartitionOptions::range("bucket", vec![PartitionDef::less_than("p_0", "100")]),
		))
		.add_operation(
			Operation::create_table("events_hash")
				.with_partition(PartitionOptions::hash("user_id", 4)),
		)
		.add_operation(
			Operation::create_table("events_key")
				.with_partition(PartitionOptions::key("tenant_id", 8)),
		)
		.add_operation(Operation::create_table("events_modulo").with_partition(
			PartitionOptions::new(
				PartitionType::Hash,
				"tenant_id",
				vec![PartitionDef::new("", PartitionValues::modulo_count(16))],
			),
		))
		.add_operation(Operation::drop_table("legacy_accounts"))
		.add_operation(
			Operation::add_column(
				"accounts",
				ColumnDefinition::new("nickname", FieldType::varchar(64)),
			)
			.with_mysql_options(
				AlterTableOptions::new()
					.with_algorithm(MySqlAlgorithm::Inplace)
					.with_lock(MySqlLock::None),
			),
		)
		.add_operation(
			Operation::drop_column("accounts", "legacy_col")
				.with_old_definition(ColumnDefinition::new("legacy_col", FieldType::Text)),
		)
		.add_operation(
			Operation::alter_column(
				"accounts",
				"nickname",
				ColumnDefinition::new("nickname", FieldType::varchar(128)).with_not_null(true),
			)
			.with_old_definition(ColumnDefinition::new("nickname", FieldType::varchar(64)))
			.with_mysql_options(
				AlterTableOptions::new()
					.with_algorithm(MySqlAlgorithm::Copy)
					.with_lock(MySqlLock::Shared),
			),
		)
		.add_operation(Operation::rename_table("old_orgs", "orgs"))
		.add_operation(Operation::rename_column(
			"accounts",
			"nickname",
			"display_name",
		))
		.add_operation(Operation::add_constraint(
			"accounts",
			"CHECK (length(display_name) > 0)",
		))
		.add_operation(Operation::add_constraint_definition(
			"accounts",
			Constraint::check("display_nonempty", "display_name <> ''"),
		))
		.add_operation(Operation::add_constraint_repair(
			"accounts",
			"CHECK (id > 0)",
		))
		.add_operation(Operation::restore_constraint_on_rollback(
			"accounts",
			"CHECK (id >= 0)",
		))
		.add_operation(Operation::drop_constraint("accounts", "old_constraint"))
		.add_operation(Operation::drop_constraint_definition(
			"accounts",
			Constraint::unique("old_email_uq", vec!["email"]),
		))
		.add_operation(
			Operation::create_index("accounts")
				.with_columns(vec!["email"])
				.with_unique(true)
				.with_index_type(IndexType::BTree)
				.with_where_clause("email IS NOT NULL")
				.with_concurrently(true)
				.with_expressions(vec!["lower(email)"])
				.with_mysql_options(
					AlterTableOptions::new()
						.with_algorithm(MySqlAlgorithm::Inplace)
						.with_lock(MySqlLock::None),
				)
				.with_operator_class("varchar_pattern_ops"),
		)
		.add_operation(
			Operation::create_named_index("accounts", "accounts_code_idx")
				.with_columns(vec!["code"])
				.with_unique(true)
				.with_index_type(IndexType::Hash)
				.with_where_clause("code <> ''")
				.with_concurrently(true)
				.with_expressions(vec!["upper(code)"])
				.with_mysql_options(AlterTableOptions::new().with_lock(MySqlLock::Default))
				.with_operator_class("text_pattern_ops"),
		)
		.add_operation(
			Operation::create_index_repair("accounts")
				.with_name("accounts_repair_idx")
				.with_columns(vec!["org_id"])
				.with_unique(false)
				.with_index_type(IndexType::Gin)
				.with_where_clause("org_id IS NOT NULL")
				.with_concurrently(true)
				.with_expressions(vec!["org_id"])
				.with_mysql_options(
					AlterTableOptions::new().with_algorithm(MySqlAlgorithm::Default),
				)
				.with_operator_class("gin_trgm_ops"),
		)
		.add_operation(
			Operation::restore_index_on_rollback("accounts")
				.with_name("accounts_rollback_idx")
				.with_columns(vec!["status"])
				.with_unique(false)
				.with_index_type(IndexType::Brin)
				.with_where_clause("status = 'live'")
				.with_concurrently(false)
				.with_expressions(vec!["status"])
				.with_mysql_options(AlterTableOptions::new().with_lock(MySqlLock::Exclusive))
				.with_operator_class("brin_minmax_ops"),
		)
		.add_operation(Operation::drop_index("accounts", vec!["legacy_col"]))
		.add_operation(
			Operation::drop_named_index("accounts", "accounts_old_idx")
				.with_columns(vec!["email"])
				.with_unique(true)
				.with_index_type(IndexType::BTree)
				.with_where_clause("email IS NOT NULL")
				.with_concurrently(true)
				.with_expressions(vec!["lower(email)"])
				.with_mysql_options(
					AlterTableOptions::new().with_algorithm(MySqlAlgorithm::Inplace),
				)
				.with_operator_class("text_ops"),
		)
		.add_operation(
			Operation::run_sql("UPDATE accounts SET balance = 0")
				.with_reverse_sql("UPDATE accounts SET balance = 1"),
		)
		.add_operation(
			Operation::alter_table_comment("accounts").with_comment("Primary account records"),
		)
		.add_operation(
			Operation::alter_unique_together("accounts")
				.with_unique_together(vec![vec!["org_id", "code"]]),
		)
		.add_operation(
			Operation::alter_model_options("accounts")
				.with_options(vec![("ordering", "id"), ("verbose_name", "Account")]),
		)
		.add_operation(
			Operation::create_inherited_table("vip_accounts", "accounts", "account_id")
				.with_columns(vec![ColumnDefinition::new("tier", FieldType::SmallInteger)]),
		)
		.add_operation(Operation::add_discriminator_column(
			"accounts",
			"account_kind",
			"standard",
		))
		.add_operation(
			Operation::move_model("Account", "legacy_app", "corpus")
				.with_rename_table(true)
				.with_old_table_name("legacy_accounts")
				.with_new_table_name("accounts"),
		)
		.add_operation(Operation::create_schema("analytics").with_if_not_exists(true))
		.add_operation(
			Operation::drop_schema("staging")
				.with_cascade(true)
				.with_if_exists(false),
		)
		.add_operation(
			Operation::create_extension("pg_trgm")
				.with_if_not_exists(false)
				.with_schema("public"),
		)
		.add_operation(
			Operation::drop_extension("citext")
				.with_if_exists(false)
				.with_cascade(true),
		)
		.add_operation(
			Operation::bulk_load("accounts", BulkLoadSource::file("seed/accounts.csv"))
				.with_format(BulkLoadFormat::Csv)
				.with_options(
					BulkLoadOptions::new()
						.with_delimiter(',')
						.with_null_string("\\N")
						.with_header(true)
						.with_columns(vec!["id", "email"])
						.with_local(true)
						.with_quote('"')
						.with_escape('\\')
						.with_line_terminator("\n")
						.with_encoding("UTF8"),
				),
		)
		.add_operation(Operation::bulk_load("accounts", BulkLoadSource::Stdin))
		.add_operation(
			Operation::bulk_load("accounts", BulkLoadSource::program("gzip -dc seed.dat"))
				.with_format(BulkLoadFormat::Binary),
		)
		.add_operation(Operation::set_auto_increment_value("accounts", "id", 1000))
		.add_operation(
			Operation::create_composite_primary_key("account_roles", vec!["account_id", "role_id"])
				.with_constraint_name("account_roles_pk"),
		)
		.add_operation(Operation::row_security(
			RowSecurityOperation::create_policy(
				RowSecurityPolicy::new(
					"accounts",
					"tenant_isolation",
					PolicyKind::Permissive,
					PolicyCommand::All,
					vec![PolicyRole::role("app_user")],
				)
				.with_using("org_id = current_setting('app.org_id')::bigint")
				.with_check("org_id > 0"),
			),
		))
		.add_operation(Operation::row_security(RowSecurityOperation::alter_policy(
			RowSecurityPolicy::new(
				"accounts",
				"tenant_isolation",
				PolicyKind::Restrictive,
				PolicyCommand::Update,
				vec![PolicyRole::role("app_user")],
			)
			.with_using("true")
			.with_check("true"),
			RowSecurityPolicy::new(
				"accounts",
				"tenant_isolation",
				PolicyKind::Restrictive,
				PolicyCommand::Update,
				vec![PolicyRole::role("app_admin")],
			)
			.with_using("org_id > 0")
			.with_check("org_id > 0"),
		)))
		.add_operation(Operation::row_security(RowSecurityOperation::drop_policy(
			RowSecurityPolicy::new(
				"accounts",
				"legacy_policy",
				PolicyKind::Permissive,
				PolicyCommand::Delete,
				vec![PolicyRole::Public],
			)
			.with_using("true"),
		)))
		.add_operation(Operation::row_security(
			RowSecurityOperation::set_table_row_security("accounts")
				.with_enabled(true)
				.with_forced(true),
		))
		.add_operation(Operation::sequence(SequenceOperation::create(
			SequenceDefinition::new(
				SequenceKey::new("corpus", "account_numbers"),
				QualifiedName::new("account_numbers_seq").with_schema("public"),
			)
			.with_options(
				SequenceOptions::new()
					.with_data_type(SequenceDataType::Integer)
					.with_increment(1)
					.with_start(1)
					.with_min_value(SequenceBound::value(1))
					.with_max_value(SequenceBound::value(999999))
					.with_cache(10)
					.with_cycle(false),
			)
			.with_owned_by(SequenceOwner::new(
				QualifiedName::new("accounts").with_schema("public"),
				"seq_default",
			)),
		)))
		.add_operation(Operation::sequence(SequenceOperation::alter(
			SequenceDefinition::new(
				SequenceKey::new("corpus", "account_numbers"),
				QualifiedName::new("account_numbers_seq"),
			),
			SequenceDefinition::new(
				SequenceKey::new("corpus", "account_numbers"),
				QualifiedName::new("account_numbers_seq"),
			)
			.with_options(SequenceOptions::new().with_cache(20)),
		)))
		.add_operation(Operation::sequence(SequenceOperation::drop(
			SequenceDefinition::new(
				SequenceKey::new("corpus", "old_seq"),
				QualifiedName::new("old_seq"),
			),
		)))
		.add_operation(Operation::sequence(SequenceOperation::rename(
			SequenceKey::new("corpus", "account_numbers"),
			QualifiedName::new("account_numbers_seq"),
			QualifiedName::new("account_nums_seq"),
		)))
		.add_operation(Operation::sequence(
			SequenceOperation::ownership(
				SequenceKey::new("corpus", "account_numbers"),
				QualifiedName::new("account_nums_seq"),
			)
			.with_old(SequenceOwner::new(
				QualifiedName::new("accounts"),
				"seq_default",
			))
			.with_new(SequenceOwner::new(QualifiedName::new("accounts"), "id")),
		))
		.add_operation(Operation::sequence(SequenceOperation::rename_declaration(
			SequenceKey::new("corpus", "account_numbers"),
			SequenceKey::new("corpus", "account_nums"),
		)))
		.add_operation(Operation::sequence(
			SequenceOperation::restart(QualifiedName::new("account_nums_seq"), 500)
				.with_reverse_value(1),
		))
		.add_operation(Operation::identity(
			IdentityOperation::new(
				QualifiedName::new("accounts").with_schema("public"),
				"identity_num",
				FieldType::BigInteger,
			)
			.with_old(
				IdentityDefinition::new(IdentityGeneration::Always)
					.with_sequence_name(QualifiedName::new("accounts_identity_seq")),
			)
			.with_new(
				IdentityDefinition::new(IdentityGeneration::ByDefault)
					.with_sequence_name(QualifiedName::new("accounts_identity_seq"))
					.with_options(SequenceOptions::new().with_cache(8)),
			)
			.with_old_field_type(FieldType::Integer),
		))
		.add_operation(Operation::privilege(PrivilegeOperation::grant(
			ObjectPrivileges::new(
				PrivilegeTarget::table("accounts"),
				vec![
					PrivilegeEntry::new(PrivilegeKind::Select),
					PrivilegeEntry::new(PrivilegeKind::Update).with_columns(vec!["display_name"]),
				],
				vec![PrivilegeGrantee::role("app_writer")],
			)
			.with_grant_option(true)
			.with_option_only(false),
		)))
		.add_operation(Operation::privilege(
			PrivilegeOperation::revoke(
				ObjectPrivileges::new(
					PrivilegeTarget::sequence("account_nums_seq"),
					vec![PrivilegeEntry::new(PrivilegeKind::Usage)],
					vec![PrivilegeGrantee::role("app_reader")],
				)
				.with_grant_option(true)
				.with_option_only(true),
			)
			.with_cascade(true),
		))
		.add_operation(Operation::privilege(PrivilegeOperation::grant_default(
			DefaultPrivileges::new(
				vec!["app_owner"],
				DefaultPrivilegeTarget::Tables,
				vec![PrivilegeKind::Select],
				vec![PrivilegeGrantee::role("app_reader")],
			)
			.with_schemas(vec!["public", "analytics"])
			.with_grant_option(true)
			.with_option_only(false),
		)))
		.add_operation(Operation::privilege(PrivilegeOperation::revoke_default(
			DefaultPrivileges::new(
				vec!["app_owner"],
				DefaultPrivilegeTarget::Sequences,
				vec![PrivilegeKind::Usage],
				vec![PrivilegeGrantee::role("app_reader")],
			)
			.with_schemas(vec!["analytics"])
			.with_grant_option(true)
			.with_option_only(true),
		)))
		.add_operation(Operation::privilege(PrivilegeOperation::grant(
			ObjectPrivileges::new(
				PrivilegeTarget::schema("analytics"),
				vec![PrivilegeEntry::new(PrivilegeKind::Usage)],
				vec![
					PrivilegeGrantee::role("app_reader"),
					PrivilegeGrantee::Public,
				],
			),
		)))
		.add_dependency("auth", "0001_initial")
		.add_replacement("corpus", "0000_legacy")
		.with_atomic(false)
		.with_initial(true)
		.with_state_only(true)
		.with_database_only(true)
		.add_swappable_dependency(SwappableDependency::new(
			"AUTH_USER_MODEL",
			"auth",
			"User",
			"0001_initial",
		))
		.add_optional_dependency(OptionalDependency::new(
			"analytics",
			"0001_initial",
			DependencyCondition::app_installed("analytics"),
		))
		.add_optional_dependency(OptionalDependency::new(
			"audit",
			"0001_initial",
			DependencyCondition::setting_enabled("ENABLE_AUDIT"),
		))
		.add_optional_dependency(OptionalDependency::new(
			"fts",
			"0001_initial",
			DependencyCondition::feature_enabled("fulltext"),
		))
}

fn main() {
	let _ = migration();
}
