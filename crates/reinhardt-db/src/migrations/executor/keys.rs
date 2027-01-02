use super::{
	Migration, MigrationError, Operation, ProjectState, Result, SchemaEditor, split_sql_statements,
};
use super::{
	SqliteDdlToken as Token, sqlite_token_identifier as identifier, sqlite_token_is_word as word,
	tokenize_sqlite_definition as tokenize,
};
use crate::backends::{DatabaseType, QueryValue};
use crate::migrations::{
	ColumnDefinition, Constraint, FieldType, autodetector::default_index_name,
};
use std::collections::{BTreeMap, BTreeSet};

type Key = (String, Vec<String>);

#[derive(Default)]
struct Evidence {
	/// The backend whose name rules apply. Names must match exactly without one.
	database: Option<DatabaseType>,
	unique: BTreeMap<(String, String), Vec<String>>,
	references: BTreeSet<Key>,
	deferrable: bool,
}

impl Evidence {
	fn new(database: DatabaseType) -> Self {
		Self {
			database: Some(database),
			..Self::default()
		}
	}

	/// Splits SQL into tokens. PostgreSQL folds the names which are not quoted.
	fn tokenize(&self, sql: &str) -> Vec<Token> {
		let mut tokens = tokenize(sql);
		if self.database == Some(DatabaseType::Postgres) {
			for token in &mut tokens {
				if let Token::Word(name) = token {
					name.make_ascii_lowercase();
				}
			}
		}
		tokens
	}

	fn add_key(&mut self, table: &str, name: &str, columns: &[String]) {
		if !columns.is_empty() {
			self.unique
				.insert((table.into(), name.into()), columns.to_vec());
		}
	}

	fn constraint(&mut self, table: &str, constraint: &Constraint) {
		match constraint {
			Constraint::PrimaryKey { name, columns } | Constraint::Unique { name, columns } => {
				self.add_key(table, name, columns)
			}
			Constraint::ForeignKey {
				referenced_table,
				referenced_columns,
				deferrable,
				..
			} => {
				self.references
					.insert((referenced_table.clone(), referenced_columns.clone()));
				self.deferrable |= deferrable.is_some();
			}
			Constraint::OneToOne {
				name,
				column,
				referenced_table,
				referenced_column,
				deferrable,
				..
			} => {
				self.add_key(
					table,
					&format!("{name}_unique"),
					std::slice::from_ref(column),
				);
				self.references
					.insert((referenced_table.clone(), vec![referenced_column.clone()]));
				self.deferrable |= deferrable.is_some();
			}
			_ => {}
		}
	}

	fn column(&mut self, table: &str, column: &ColumnDefinition) {
		if column.unique {
			self.add_key(table, &column.name, std::slice::from_ref(&column.name));
		}
		if let FieldType::Custom(sql) = &column.type_definition {
			self.reference_sql(&self.tokenize(sql));
		}
	}

	fn observe(&mut self, op: &Operation) {
		match op {
			Operation::CreateTable {
				name,
				columns,
				constraints,
				..
			} => {
				let primary: Vec<_> = columns
					.iter()
					.filter(|c| c.primary_key)
					.map(|c| c.name.clone())
					.collect();
				self.add_key(name, "PRIMARY", &primary);
				for column in columns {
					self.column(name, column);
				}
				for constraint in constraints {
					self.constraint(name, constraint);
				}
			}
			Operation::AddColumn { table, column, .. }
			| Operation::AlterColumn {
				table,
				new_definition: column,
				..
			} => {
				self.column(table, column);
				if column.primary_key {
					self.add_key(table, "PRIMARY", std::slice::from_ref(&column.name));
				}
			}
			Operation::CreateCompositePrimaryKey {
				table,
				columns,
				constraint_name,
			} => self.add_key(
				table,
				constraint_name.as_deref().unwrap_or("PRIMARY"),
				columns,
			),
			Operation::AddConstraintDefinition { table, constraint } => {
				self.constraint(table, constraint)
			}
			Operation::AddConstraint {
				table,
				constraint_sql,
			}
			| Operation::AddConstraintRepair {
				table,
				constraint_sql,
			} => self.constraint_sql(
				table,
				&self.tokenize(constraint_sql.trim().trim_end_matches(';')),
			),
			Operation::CreateIndex {
				table,
				columns,
				unique: true,
				where_clause: None,
				expressions: None,
				..
			} => self.add_key(table, &default_index_name(table, columns), columns),
			Operation::CreateNamedIndex {
				table,
				name,
				columns,
				unique: true,
				where_clause: None,
				expressions: None,
				..
			} => self.add_key(table, name, columns),
			Operation::DropIndex { table, columns } => {
				self.unique
					.remove(&(table.clone(), default_index_name(table, columns)));
			}
			Operation::DropNamedIndex { table, name, .. }
			| Operation::DropConstraint {
				table,
				constraint_name: name,
			} => {
				self.unique.remove(&(table.clone(), name.clone()));
			}
			Operation::DropConstraintDefinition { table, constraint } => {
				self.unique
					.remove(&(table.clone(), constraint.name().into()));
			}
			Operation::DropTable { name } => self.unique.retain(|(table, _), _| table != name),
			Operation::RunSQL { sql, .. } => {
				for statement in split_sql_statements(sql) {
					self.statement(statement.trim().trim_end_matches(';'));
				}
			}
			_ => {}
		}
	}

	fn statement(&mut self, sql: &str) {
		let tokens = self.tokenize(sql);
		let mut rest = tokens.as_slice();
		if consume(&mut rest, "CREATE")
			&& consume(&mut rest, "UNIQUE")
			&& consume(&mut rest, "INDEX")
		{
			consume(&mut rest, "CONCURRENTLY");
			if consume(&mut rest, "IF")
				&& !(consume(&mut rest, "NOT") && consume(&mut rest, "EXISTS"))
			{
				return;
			}
			let Some(name) = take_identifier(&mut rest) else {
				return;
			};
			if !consume(&mut rest, "ON") {
				return;
			}
			let Some(table) = take_identifier(&mut rest) else {
				return;
			};
			if consume(&mut rest, "USING") && !consume(&mut rest, "BTREE") {
				return;
			}
			if let Some(columns) = column_list(&mut rest)
				&& rest.is_empty()
			{
				self.add_key(&table, &name, &columns);
			}
		} else if consume(&mut rest, "ALTER") && consume(&mut rest, "TABLE") {
			consume(&mut rest, "ONLY");
			if let Some(table) = take_identifier(&mut rest)
				&& consume(&mut rest, "ADD")
			{
				self.constraint_sql(&table, rest);
			}
		}
	}

	fn constraint_sql(&mut self, table: &str, mut tokens: &[Token]) {
		let name = if consume(&mut tokens, "CONSTRAINT") {
			take_identifier(&mut tokens)
		} else {
			None
		};
		if consume(&mut tokens, "UNIQUE")
			|| (consume(&mut tokens, "PRIMARY") && consume(&mut tokens, "KEY"))
		{
			if let Some(columns) = column_list(&mut tokens)
				&& tokens.is_empty()
			{
				let name = name.unwrap_or_else(|| default_index_name(table, &columns));
				self.add_key(table, &name, &columns);
			}
		} else if consume(&mut tokens, "FOREIGN") && consume(&mut tokens, "KEY") {
			self.reference_sql(tokens);
		}
	}

	fn reference_sql(&mut self, tokens: &[Token]) {
		let Some(pos) = tokens.iter().position(|token| word(token, "REFERENCES")) else {
			return;
		};
		let mut tail = &tokens[pos + 1..];
		self.deferrable |= tail
			.iter()
			.enumerate()
			.any(|(i, token)| word(token, "DEFERRABLE") && (i == 0 || !word(&tail[i - 1], "NOT")));
		if let Some(table) = take_identifier(&mut tail)
			&& let Some(columns) = column_list(&mut tail)
		{
			self.references.insert((table, columns));
		}
	}

	fn proves(&self, table: &str, columns: &[String]) -> bool {
		self.unique.iter().any(|((owner, _), key)| {
			same_table(self.database, owner, table) && key_matches(self.database, key, columns)
		})
	}
}

/// Whether two names denote one table. MySQL leaves this to its file system.
fn same_table(database: Option<DatabaseType>, left: &str, right: &str) -> bool {
	left == right || (database == Some(DatabaseType::Sqlite) && left.eq_ignore_ascii_case(right))
}

/// Whether the referenced `columns` are those of a unique `key`.
fn key_matches(database: Option<DatabaseType>, key: &[String], columns: &[String]) -> bool {
	let normalize = |names: &[String]| {
		let mut names = names.to_vec();
		if matches!(database, Some(DatabaseType::Sqlite | DatabaseType::Mysql)) {
			names
				.iter_mut()
				.for_each(|name| name.make_ascii_lowercase());
		}
		// MySQL requires the referenced columns in index order.
		if database != Some(DatabaseType::Mysql) {
			names.sort_unstable();
		}
		names
	};
	normalize(key) == normalize(columns)
}

fn consume(tokens: &mut &[Token], keyword: &str) -> bool {
	if tokens.first().is_some_and(|token| word(token, keyword)) {
		*tokens = &tokens[1..];
		return true;
	}
	false
}

/// Takes one name. Schema-qualified names are left for the database to check.
fn take_identifier(tokens: &mut &[Token]) -> Option<String> {
	let token = tokens.first()?;
	if matches!(token, Token::Word(name) if name.contains('.')) {
		return None;
	}
	let name = identifier(token)?;
	*tokens = &tokens[1..];
	Some(name)
}

fn column_list(tokens: &mut &[Token]) -> Option<Vec<String>> {
	let [Token::OpenParen, rest @ ..] = *tokens else {
		return None;
	};
	*tokens = rest;
	let mut columns = Vec::new();
	loop {
		columns.push(take_identifier(tokens)?);
		match tokens.first()? {
			Token::Comma => *tokens = &tokens[1..],
			Token::CloseParen => {
				*tokens = &tokens[1..];
				return Some(columns);
			}
			_ => return None,
		}
	}
}

/// Returns unverified foreign key targets, including constraints and evidence
/// from physical-only migrations which do not contribute to ProjectState.
///
/// No backend is known here, so a key proves uniqueness in any column order.
/// Applying a migration also enforces the index order MySQL requires.
pub fn unverified_target_keys<'a>(
	state: &ProjectState,
	migrations: impl IntoIterator<Item = &'a Migration>,
) -> Vec<String> {
	let mut evidence = Evidence::default();
	for migration in migrations {
		if !migration.state_only {
			for operation in &migration.operations {
				evidence.observe(operation);
			}
		}
	}
	for model in state.models.values() {
		let table = &model.table_name;
		let mut primary = Vec::new();
		for (name, field) in &model.fields {
			if field.params.get("primary_key").is_some_and(|v| v == "true") {
				primary.push(name.clone());
			}
			if field.params.get("unique").is_some_and(|v| v == "true") {
				evidence.add_key(table, name, std::slice::from_ref(name));
			}
			if let Some(fk) = &field.foreign_key {
				let mut columns: Vec<_> = fk
					.shared_columns
					.iter()
					.map(|(_, remote)| remote.clone())
					.collect();
				columns.push(fk.referenced_column.clone());
				evidence
					.references
					.insert((fk.referenced_table.clone(), columns));
			}
		}
		evidence.add_key(table, "PRIMARY", &primary);
		for constraint in &model.constraints {
			evidence.constraint(table, &constraint.to_constraint());
		}
		for index in &model.indexes {
			#[cfg(feature = "pgvector")]
			if index.expressions.is_some() {
				continue;
			}
			if index.unique && index.where_clause.is_none() {
				evidence.add_key(table, &index.name, &index.fields);
			}
		}
	}
	evidence
		.references
		.iter()
		.filter(|(table, columns)| !evidence.proves(table, columns))
		.map(|(table, columns)| {
			format!(
				"Foreign key target {table}({}) has unverified uniqueness",
				columns.join(", ")
			)
		})
		.collect()
}

pub(super) fn requires_deferral(operation: &Operation) -> bool {
	let mut evidence = Evidence::default();
	evidence.observe(operation);
	evidence.deferrable
}

/// Returns the self-references in `operations` whose key only becomes unique
/// through another operation, as `(table, referenced columns)`.
pub(in crate::migrations) fn self_references_to_later_keys(
	operations: &[Operation],
) -> BTreeSet<Key> {
	let mut all = Evidence::default();
	for operation in operations {
		all.observe(operation);
	}
	operations
		.iter()
		.filter_map(|operation| {
			let Operation::CreateTable { name, .. } = operation else {
				return None;
			};
			let mut inline = Evidence::default();
			inline.observe(operation);
			let references = std::mem::take(&mut inline.references);
			Some(
				references.into_iter().filter(move |(table, columns)| {
					table == name && !inline.proves(table, columns)
				}),
			)
		})
		.flatten()
		.filter(|(table, columns)| all.proves(table, columns))
		.collect()
}

/// Rejects `operation` when a foreign key target has no unique key.
///
/// SQLite resolves the target key when rows change, not when it creates the
/// reference, so there `later` operations of the same migration can add the key.
pub(super) async fn verify_targets(
	editor: &mut SchemaEditor,
	operation: &Operation,
	statement: Option<&str>,
	later: &[Option<Operation>],
) -> Result<()> {
	let database = editor.database_type();
	let mut evidence = Evidence::new(database);
	if let (Operation::RunSQL { .. }, Some(sql)) = (operation, statement) {
		evidence.statement(sql.trim().trim_end_matches(';'));
	} else {
		evidence.observe(operation);
	}
	for (table, columns) in &evidence.references {
		if matches!(operation, Operation::CreateTable { name, .. } if same_table(Some(database), name, table))
		{
			if evidence.proves(table, columns) {
				continue;
			}
		} else if physical_key_exists(editor, table, columns).await? {
			continue;
		}
		if database == DatabaseType::Sqlite {
			let mut added = Evidence::new(database);
			for operation in later.iter().flatten() {
				added.observe(operation);
			}
			if added.proves(table, columns) {
				continue;
			}
		}
		return Err(MigrationError::InvalidMigration(format!(
			"Foreign key target {table}({}) requires a PRIMARY KEY, UNIQUE constraint or non-partial UNIQUE index before adding the reference",
			columns.join(", ")
		)));
	}
	Ok(())
}

// Preserve every index key slot so expressions and MySQL prefix indexes
// cannot accidentally prove uniqueness of a shorter list of columns.
async fn physical_key_exists(
	editor: &mut SchemaEditor,
	table: &str,
	columns: &[String],
) -> Result<bool> {
	let sql = match editor.database_type() {
		DatabaseType::Sqlite => r#"SELECT 'pk' AS key_name, name AS column_name, pk AS ordinal
			FROM pragma_table_info(?1) WHERE pk > 0
			UNION ALL
			SELECT 'idx:' || i.name, COALESCE(c.name, ''), c.seqno
			FROM pragma_index_list(?1) AS i JOIN pragma_index_info(i.name) AS c
			WHERE i."unique" = 1 AND i.partial = 0 ORDER BY key_name, ordinal"#,
		DatabaseType::Postgres => "SELECT i.indexrelid::text AS key_name, a.attname::text AS column_name
			FROM pg_catalog.pg_index AS i
			CROSS JOIN LATERAL unnest(i.indkey) WITH ORDINALITY AS k(attnum, ordinal)
			JOIN pg_catalog.pg_attribute AS a ON a.attrelid = i.indrelid AND a.attnum = k.attnum
			WHERE i.indrelid = to_regclass(quote_ident($1)) AND i.indisunique AND i.indisvalid AND i.indimmediate
				AND i.indpred IS NULL AND i.indexprs IS NULL AND k.ordinal <= i.indnkeyatts
			ORDER BY i.indexrelid, k.ordinal",
		DatabaseType::Mysql => "SELECT INDEX_NAME AS key_name, CASE WHEN SUB_PART IS NULL THEN COALESCE(COLUMN_NAME, '') ELSE '' END AS column_name
			FROM information_schema.statistics WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = ?
				AND NON_UNIQUE = 0 ORDER BY INDEX_NAME, SEQ_IN_INDEX",
	};
	let mut keys = BTreeMap::<String, Vec<String>>::new();
	for row in editor
		.fetch_all(sql, vec![QueryValue::String(table.into())])
		.await?
	{
		let name = row.get::<String>("key_name")?;
		keys.entry(name)
			.or_default()
			.push(row.get::<String>("column_name")?);
	}
	let database = Some(editor.database_type());
	Ok(keys.values().any(|key| key_matches(database, key, columns)))
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::migrations::{DeferrableOption, ForeignKeyAction};
	use rstest::rstest;

	fn scoped_reference() -> Migration {
		Migration::new("0002_attachment", "app").add_operation(Operation::CreateTable {
			name: "attachments".into(),
			columns: vec![
				ColumnDefinition::new("scope", FieldType::Integer),
				ColumnDefinition::new("object_id", FieldType::Integer),
			],
			constraints: vec![
				Constraint::Unique {
					name: "attachment_unique".into(),
					columns: vec!["scope".into(), "object_id".into()],
				},
				Constraint::ForeignKey {
					name: "attachment_fk".into(),
					columns: vec!["scope".into(), "object_id".into()],
					referenced_table: "objects".into(),
					referenced_columns: vec!["tenant".into(), "code".into()],
					on_delete: ForeignKeyAction::NoAction,
					on_update: ForeignKeyAction::Cascade,
					deferrable: Some(DeferrableOption::Immediate),
				},
			],
			without_rowid: None,
			interleave_in_parent: None,
			partition: None,
		})
	}

	fn raw(sql: &str) -> Operation {
		Operation::RunSQL {
			sql: sql.into(),
			reverse_sql: None,
		}
	}

	#[rstest]
	#[case("CREATE UNIQUE INDEX idx ON objects (tenant, code)", true)]
	#[case(
		"ALTER TABLE \"objects\" ADD CONSTRAINT \"key\" UNIQUE (\"tenant\", \"code\")",
		true
	)]
	#[case(
		"create unique index idx on objects (tenant, code) where tenant > 0",
		false
	)]
	#[case("CREATE UNIQUE INDEX idx ON objects (tenant, lower(code))", false)]
	#[case("CREATE UNIQUE INDEX idx ON objects (code)", false)]
	#[case("SELECT 'CREATE UNIQUE INDEX idx ON objects (tenant, code)'", false)]
	fn offline_sql_evidence_includes_only_unconditional_physical_keys(
		#[case] sql: &str,
		#[case] expected: bool,
	) {
		let physical = Migration::new("0001_keys", "app")
			.with_database_only(true)
			.add_operation(raw(sql));
		let target = scoped_reference();

		let warnings = unverified_target_keys(&ProjectState::new(), [&physical, &target]);

		if expected {
			assert!(warnings.is_empty(), "{warnings:?}");
		} else {
			assert_eq!(warnings.len(), 1);
			assert!(
				warnings[0].contains("unverified") && warnings[0].contains("objects(tenant, code)")
			);
		}
	}

	#[rstest]
	fn offline_evidence_checks_typed_and_legacy_operations() {
		let table = String::from("objects");
		let columns = vec!["tenant".into(), "code".into()];
		let index = Operation::CreateNamedIndex {
			table: table.clone(),
			name: "key".into(),
			columns: columns.clone(),
			unique: true,
			where_clause: None,
			index_type: None,
			concurrently: false,
			expressions: None,
			mysql_options: None,
			operator_class: None,
		};
		let target = scoped_reference();
		for operation in [
			index,
			Operation::AddConstraintDefinition {
				table: table.clone(),
				constraint: Constraint::Unique {
					name: "key".into(),
					columns: columns.clone(),
				},
			},
			Operation::AddConstraint {
				table: table.clone(),
				constraint_sql: "CONSTRAINT key PRIMARY KEY (tenant, code)".into(),
			},
		] {
			let physical = Migration::new("0001_keys", "app")
				.with_database_only(true)
				.add_operation(operation);
			assert!(unverified_target_keys(&ProjectState::new(), [&physical, &target]).is_empty());
			assert_eq!(
				unverified_target_keys(
					&ProjectState::new(),
					[&physical.with_state_only(true), &target]
				)
				.len(),
				1
			);
		}
	}

	#[rstest]
	#[case("NOT DEFERRABLE", false)]
	#[case("deferrable initially immediate", true)]
	#[case("DEFERRABLE INITIALLY DEFERRED", true)]
	fn legacy_constraints_preserve_explicit_timing(#[case] timing: &str, #[case] expected: bool) {
		let op = Operation::AddConstraint {
			table: "attachments".into(),
			constraint_sql: format!(
				"CONSTRAINT \"fk\" FOREIGN KEY (code) REFERENCES objects(code) {timing}"
			),
		};
		assert_eq!(requires_deferral(&op), expected);
	}

	#[rstest]
	#[case(&["tenant", "code"], [true, true, true])]
	#[case(&["code", "tenant"], [true, true, false])]
	#[case(&["Tenant", "CODE"], [true, false, true])]
	#[case(&["CODE", "tenant"], [true, false, false])]
	#[case(&["code"], [false, false, false])]
	#[case(&["tenant", "code", "id"], [false, false, false])]
	#[case(&["tenant", "tenant"], [false, false, false])]
	#[case(&["tenant", ""], [false, false, false])]
	fn key_columns_follow_the_backend_rules(#[case] key: &[&str], #[case] expected: [bool; 3]) {
		let names = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
		let columns = names(&["tenant", "code"]);
		let actual = [
			DatabaseType::Sqlite,
			DatabaseType::Postgres,
			DatabaseType::Mysql,
		]
		.map(|database| key_matches(Some(database), &names(key), &columns));

		assert_eq!(actual, expected);
	}

	#[cfg(feature = "sqlite")]
	#[rstest]
	#[case("CREATE UNIQUE INDEX key_idx ON objects (tenant, code)", true)]
	#[case("CREATE UNIQUE INDEX key_idx ON objects (code, tenant)", true)]
	#[case("CREATE UNIQUE INDEX key_idx ON objects (code)", false)]
	#[case(
		"CREATE UNIQUE INDEX key_idx ON objects (tenant, code) WHERE code > 0",
		false
	)]
	#[case("CREATE INDEX key_idx ON objects (tenant, code)", false)]
	#[tokio::test]
	async fn physical_keys_are_checked_in_execution_order(
		#[case] sql: &str,
		#[case] expected: bool,
	) {
		use crate::migrations::{DatabaseConnection, DatabaseMigrationExecutor};
		let db = DatabaseConnection::connect_sqlite("sqlite::memory:")
			.await
			.unwrap();
		let mut executor = DatabaseMigrationExecutor::new(db.clone());
		let physical = Migration::new("0001_keys", "app")
			.with_database_only(true)
			.add_operation(raw(
				"CREATE TABLE objects (tenant INTEGER NOT NULL, code INTEGER NOT NULL)",
			))
			.add_operation(raw(sql));
		let source = scoped_reference().add_dependency("app", "0001_keys");

		let result = executor.apply_migrations(&[source, physical]).await;

		if expected {
			assert_eq!(result.unwrap().applied.len(), 2);
			db.execute("INSERT INTO objects VALUES (1, 10), (2, 10)", vec![])
				.await
				.unwrap();
			db.execute("INSERT INTO attachments VALUES (1, 10), (2, 10)", vec![])
				.await
				.unwrap();
			let err = db
				.execute("INSERT INTO attachments VALUES (1, 10)", vec![])
				.await
				.unwrap_err();
			assert!(err.to_string().contains("UNIQUE"), "{err}");
		} else {
			let err = result.unwrap_err();
			assert!(
				matches!(err, MigrationError::InvalidMigration(ref message) if message.contains("objects(tenant, code)")),
				"{err}"
			);
		}
	}

	#[cfg(feature = "sqlite")]
	#[rstest]
	#[case::named_index("CREATE UNIQUE INDEX node_code ON nodes (code)", true)]
	#[case::partial_index("CREATE UNIQUE INDEX node_code ON nodes (code) WHERE code > 0", false)]
	#[case::other_column("CREATE UNIQUE INDEX node_code ON nodes (id)", false)]
	#[tokio::test]
	async fn sqlite_accepts_references_proven_later_in_the_migration(
		#[case] index: &str,
		#[case] expected: bool,
	) {
		use crate::migrations::{DatabaseConnection, DatabaseMigrationExecutor};
		// Arrange
		let db = DatabaseConnection::connect_sqlite("sqlite::memory:")
			.await
			.unwrap();
		let mut executor = DatabaseMigrationExecutor::new(db.clone());
		let table = |name: &str, columns: &[&str], local: &str| Operation::CreateTable {
			name: name.into(),
			columns: columns
				.iter()
				.map(|column| ColumnDefinition::new(*column, FieldType::Integer))
				.collect(),
			constraints: vec![Constraint::ForeignKey {
				name: format!("{name}_fk"),
				columns: vec![local.into()],
				referenced_table: "nodes".into(),
				referenced_columns: vec!["code".into()],
				on_delete: ForeignKeyAction::NoAction,
				on_update: ForeignKeyAction::NoAction,
				deferrable: None,
			}],
			without_rowid: None,
			interleave_in_parent: None,
			partition: None,
		};
		let migration = Migration::new("0001_nodes", "app")
			.add_operation(table("leaves", &["node_code"], "node_code"))
			.add_operation(table(
				"nodes",
				&["id", "code", "parent_code"],
				"parent_code",
			))
			.add_operation(raw(index));

		// Act
		let result = executor.apply_migrations(&[migration]).await;

		// Assert
		if expected {
			assert_eq!(result.unwrap().applied.len(), 1);
			for (sql, accepted) in [
				("INSERT INTO nodes VALUES (1, 10, NULL)", true),
				("INSERT INTO nodes VALUES (2, 20, 10)", true),
				("INSERT INTO nodes VALUES (3, 30, 99)", false),
				("INSERT INTO leaves VALUES (20)", true),
				("INSERT INTO leaves VALUES (99)", false),
			] {
				assert_eq!(db.execute(sql, vec![]).await.is_ok(), accepted, "{sql}");
			}
		} else {
			let error = result.unwrap_err();
			assert!(
				matches!(error, MigrationError::InvalidMigration(ref message) if message.contains("nodes(code)")),
				"{error}"
			);
		}
	}

	#[cfg(feature = "sqlite")]
	#[rstest]
	#[case::existing_table(&["CREATE TABLE parents (id INTEGER PRIMARY KEY)"], "children", &[])]
	#[case::self_reference(&[], "parents", &[])]
	#[case::later_key(
		&["CREATE TABLE parents (id INTEGER)"],
		"children",
		&["CREATE UNIQUE INDEX parent_id ON parents (id)"]
	)]
	#[tokio::test]
	async fn sqlite_ignores_the_case_of_referenced_names(
		#[case] before: &[&str],
		#[case] source: &str,
		#[case] after: &[&str],
	) {
		use crate::migrations::{DatabaseConnection, DatabaseMigrationExecutor};
		// Arrange
		let db = DatabaseConnection::connect_sqlite("sqlite::memory:")
			.await
			.unwrap();
		let mut id = ColumnDefinition::new("id", FieldType::Integer);
		id.primary_key = true;
		let reference = Operation::CreateTable {
			name: source.into(),
			columns: vec![id, ColumnDefinition::new("parent", FieldType::Integer)],
			constraints: vec![Constraint::ForeignKey {
				name: "parent_fk".into(),
				columns: vec!["parent".into()],
				referenced_table: "Parents".into(),
				referenced_columns: vec!["ID".into()],
				on_delete: ForeignKeyAction::NoAction,
				on_update: ForeignKeyAction::NoAction,
				deferrable: None,
			}],
			without_rowid: None,
			interleave_in_parent: None,
			partition: None,
		};
		let mut migration = Migration::new("0001_parents", "app");
		migration.operations = before.iter().map(|sql| raw(sql)).collect();
		migration.operations.push(reference);
		migration
			.operations
			.extend(after.iter().map(|sql| raw(sql)));

		// Act
		DatabaseMigrationExecutor::new(db.clone())
			.apply_migrations(&[migration])
			.await
			.unwrap();

		// Assert
		db.execute("INSERT INTO parents (id) VALUES (1)", vec![])
			.await
			.unwrap();
		for (parent, accepted) in [(1, true), (9, false)] {
			let sql = format!("INSERT INTO {source} (id, parent) VALUES ({parent} + 1, {parent})");
			assert_eq!(db.execute(&sql, vec![]).await.is_ok(), accepted, "{sql}");
		}
	}
}
