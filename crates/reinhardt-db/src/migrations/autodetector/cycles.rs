use crate::migrations::{Constraint, Operation, executor::self_references_to_later_keys};
use std::collections::{BTreeMap, BTreeSet};

fn target(constraint: &Constraint) -> Option<&str> {
	match constraint {
		Constraint::ForeignKey {
			referenced_table, ..
		}
		| Constraint::OneToOne {
			referenced_table, ..
		} => Some(referenced_table),
		_ => None,
	}
}

fn referenced(constraint: &Constraint) -> &[String] {
	match constraint {
		Constraint::ForeignKey {
			referenced_columns, ..
		} => referenced_columns,
		Constraint::OneToOne {
			referenced_column, ..
		} => std::slice::from_ref(referenced_column),
		_ => &[],
	}
}

type Graph = BTreeMap<String, BTreeSet<String>>;

/// Sorted traversal makes the cut independent of registration order. An
/// inline self-reference introduces no ordering requirement between tables.
fn back_edges(graph: &Graph) -> Graph {
	fn visit<'a>(
		node: &'a str,
		graph: &'a Graph,
		seen: &mut BTreeSet<&'a str>,
		active: &mut BTreeSet<&'a str>,
		cut: &mut Graph,
	) {
		if !seen.insert(node) {
			return;
		}
		active.insert(node);
		for next in graph.get(node).into_iter().flatten() {
			if next == node {
				continue;
			}
			if active.contains(next.as_str()) {
				cut.entry(node.into()).or_default().insert(next.clone());
			} else {
				visit(next, graph, seen, active, cut);
			}
		}
		active.remove(node);
	}
	let mut seen = BTreeSet::new();
	let mut cut = Graph::new();
	for node in graph.keys() {
		visit(node, graph, &mut seen, &mut BTreeSet::new(), &mut cut);
	}
	cut
}

fn split(
	operations: &mut [Operation],
	defer: impl Fn(&str, &str, &Constraint) -> bool,
) -> Vec<Operation> {
	let mut deferred = Vec::new();
	for op in operations {
		let Operation::CreateTable {
			name: table,
			constraints,
			..
		} = op
		else {
			continue;
		};
		constraints.retain_mut(|constraint| {
			if !target(constraint).is_some_and(|to| defer(table, to, constraint)) {
				return true;
			}
			// OneToOne's local UNIQUE can itself be a target of an inline FK.
			let (foreign_key, keep) = match constraint {
				Constraint::OneToOne {
					name,
					column,
					referenced_table,
					referenced_column,
					on_delete,
					on_update,
					deferrable,
				} => {
					let fk = Constraint::ForeignKey {
						name: name.clone(),
						columns: vec![column.clone()],
						referenced_table: referenced_table.clone(),
						referenced_columns: vec![referenced_column.clone()],
						on_delete: *on_delete,
						on_update: *on_update,
						deferrable: *deferrable,
					};
					*constraint = Constraint::Unique {
						name: format!("{name}_unique"),
						columns: vec![column.clone()],
					};
					(fk, true)
				}
				_ => (constraint.clone(), false),
			};
			deferred.push(Operation::AddConstraintDefinition {
				table: table.clone(),
				constraint: foreign_key,
			});
			keep
		});
	}
	deferred
}

/// Adds a self-reference after the separate operation which makes its key unique.
///
/// Only SQLite accepts such a reference while creating the table.
fn defer_self_references(operations: &mut Vec<Operation>) {
	let keys = self_references_to_later_keys(operations);
	if keys.is_empty() {
		return;
	}
	let deferred = split(operations, |from, to, constraint| {
		from == to
			&& keys
				.iter()
				.any(|(table, columns)| table == to && referenced(constraint) == columns)
	});
	for constraint in deferred {
		let Operation::AddConstraintDefinition { table: owner, .. } = &constraint else {
			unreachable!("splitting tables only adds constraints");
		};
		let last = operations.iter().rposition(|operation| {
			matches!(
				operation,
				Operation::CreateTable { name: table, .. }
					| Operation::CreateIndex { table, .. }
					| Operation::CreateNamedIndex { table, .. }
					| Operation::AddConstraint { table, .. }
					| Operation::AddConstraintDefinition { table, .. }
					if table == owner
			)
		});
		operations.insert(last.map_or(operations.len(), |last| last + 1), constraint);
	}
}

pub(super) fn order_indexes(operations: &mut Vec<Operation>) {
	defer_self_references(operations);
	let mut created = BTreeMap::new();
	let mut first_reference = BTreeMap::new();
	for (index, operation) in operations.iter().enumerate() {
		match operation {
			Operation::CreateTable {
				name, constraints, ..
			} => {
				created.insert(name.clone(), index);
				for table in constraints.iter().filter_map(target) {
					first_reference.entry(table).or_insert(index);
				}
			}
			Operation::AddConstraintDefinition { constraint, .. } => {
				if let Some(table) = target(constraint) {
					first_reference.entry(table).or_insert(index);
				}
			}
			_ => {}
		}
	}
	let mut moves = BTreeMap::new();
	for (index, operation) in operations.iter().enumerate() {
		if let Operation::CreateIndex { table, unique, .. }
		| Operation::CreateNamedIndex { table, unique, .. } = operation
			&& let Some(&owner) = created.get(table)
			&& (owner > index
				|| (*unique
					&& first_reference
						.get(table.as_str())
						.is_some_and(|&fk| owner < fk && fk < index)))
		{
			moves.insert(index, owner);
		}
	}
	if !moves.is_empty() {
		let mut indexed: Vec<_> = operations.drain(..).enumerate().collect();
		indexed.sort_by_key(|(index, _)| {
			moves
				.get(index)
				.map_or((*index, false), |&owner| (owner, true))
		});
		operations.extend(indexed.into_iter().map(|(_, operation)| operation));
	}
}

pub(super) fn split_tables(operations: &mut [Operation]) -> Vec<Operation> {
	let graph = operations
		.iter()
		.filter_map(|op| match op {
			Operation::CreateTable {
				name, constraints, ..
			} => Some((
				name.clone(),
				constraints
					.iter()
					.filter_map(target)
					.map(str::to_owned)
					.collect(),
			)),
			_ => None,
		})
		.collect();
	let cut = back_edges(&graph);
	split(operations, |from, to, _| {
		cut.get(from).is_some_and(|targets| targets.contains(to))
	})
}

pub(in crate::migrations) fn split_apps(
	by_app: &mut BTreeMap<String, Vec<Operation>>,
) -> BTreeMap<String, Vec<Operation>> {
	let mut providers = BTreeMap::new();
	for (app, operations) in by_app.iter() {
		for op in operations {
			if let Operation::CreateTable { name, .. } = op {
				providers.insert(name.clone(), app.clone());
			}
		}
	}
	let mut graph = Graph::new();
	for (app, operations) in by_app.iter() {
		for op in operations {
			if let Operation::CreateTable { constraints, .. } = op {
				graph.entry(app.clone()).or_default().extend(
					constraints
						.iter()
						.filter_map(target)
						.filter_map(|table| providers.get(table).cloned()),
				);
			}
		}
	}
	let mut stages = BTreeMap::new();
	for (app, targets) in back_edges(&graph) {
		let operations = split(
			by_app.get_mut(&app).expect("source app is in the graph"),
			|_, table, _| {
				providers
					.get(table)
					.is_some_and(|provider| targets.contains(provider))
			},
		);
		stages.insert(app, operations);
	}
	stages
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::migrations::{
		ConstraintDefinition, DeferrableOption, FieldState, FieldType, ForeignKeyAction,
		ForeignKeyConstraintInfo, ForeignKeyInfo, Migration, MigrationAutodetector, MigrationGraph,
		MigrationKey, ModelState, ProjectState,
	};
	use rstest::rstest;

	fn mutual(cross_app: bool) -> Vec<Migration> {
		let mut state = ProjectState::new();
		for (app, model, table, target) in [
			("workspaces", "Workspace", "workspaces", "executions"),
			(
				if cross_app { "execution" } else { "workspaces" },
				"Execution",
				"executions",
				"workspaces",
			),
		] {
			let mut model = ModelState::new(app, model);
			model.table_name = table.into();
			let mut id = FieldState::new("id", FieldType::Integer, false);
			id.params.insert("primary_key".into(), "true".into());
			model.add_field(id);
			model.add_field(FieldState::with_foreign_key(
				"other_id",
				FieldType::Integer,
				false,
				ForeignKeyInfo {
					referenced_table: target.into(),
					referenced_column: "id".into(),
					shared_columns: Vec::new(),
					constraint_name: Some(format!("{table}_peer_fk")),
					on_delete: ForeignKeyAction::NoAction,
					on_update: ForeignKeyAction::Cascade,
					deferrable: Some(DeferrableOption::Deferred),
				},
			));
			model.add_foreign_key_constraint_from_field("other_id");
			state.add_model(model);
		}
		MigrationAutodetector::new(ProjectState::new(), state)
			.try_generate_migrations()
			.unwrap()
	}

	#[rstest]
	#[case(false)]
	#[case(true)]
	fn cyclic_migrations_preserve_constraints_and_have_an_execution_order(#[case] cross_app: bool) {
		let migrations = mutual(cross_app);
		let mut graph = MigrationGraph::new();
		for migration in &migrations {
			graph.add_migration(
				MigrationKey::new(&migration.app_label, &migration.name),
				migration
					.dependencies
					.iter()
					.map(|(app, name)| MigrationKey::new(app, name))
					.collect(),
			);
		}

		let order = graph.topological_sort().unwrap();

		assert_eq!(order.len(), if cross_app { 3 } else { 1 });
		let last = migrations
			.iter()
			.find(|m| {
				m.name == order.last().unwrap().name
					&& m.app_label == order.last().unwrap().app_label
			})
			.unwrap();
		if cross_app {
			assert_eq!(last.dependencies.len(), 2);
			assert!(
				last.dependencies
					.contains(&("workspaces".into(), "autodetected".into()))
			);
			assert!(
				last.dependencies
					.contains(&("execution".into(), "autodetected".into()))
			);
		}
		assert!(
			matches!(last.operations.last(), Some(Operation::AddConstraintDefinition {
			table, constraint: Constraint::ForeignKey { name, referenced_table, on_update: ForeignKeyAction::Cascade, on_delete: ForeignKeyAction::NoAction, deferrable: Some(DeferrableOption::Deferred), .. }
		}) if table == "workspaces" && name == "workspaces_peer_fk" && referenced_table == "executions")
		);
		let inline: Vec<_> = migrations
			.iter()
			.flat_map(|m| &m.operations)
			.filter_map(|op| match op {
				Operation::CreateTable { constraints, .. } => Some(constraints),
				_ => None,
			})
			.flatten()
			.filter_map(target)
			.collect();
		assert_eq!(inline, ["workspaces"]);
	}

	#[rstest]
	fn splitting_one_to_one_keeps_local_uniqueness_and_orders_target_indexes() {
		use crate::migrations::ColumnDefinition;
		let table = |name: &str, to: &str| Operation::CreateTable {
			name: name.into(),
			columns: vec![ColumnDefinition::new("code", FieldType::Integer)],
			constraints: vec![Constraint::OneToOne {
				name: format!("{name}_peer"),
				column: "code".into(),
				referenced_table: to.into(),
				referenced_column: "code".into(),
				on_delete: ForeignKeyAction::Cascade,
				on_update: ForeignKeyAction::Restrict,
				deferrable: Some(DeferrableOption::Immediate),
			}],
			without_rowid: None,
			interleave_in_parent: None,
			partition: None,
		};
		let mut ops = vec![
			table("a", "b"),
			table("b", "a"),
			Operation::CreateNamedIndex {
				table: "b".into(),
				name: "b_code".into(),
				columns: vec!["code".into()],
				unique: true,
				where_clause: None,
				index_type: None,
				concurrently: false,
				expressions: None,
				mysql_options: None,
				operator_class: None,
			},
		];

		MigrationAutodetector::order_create_tables_by_foreign_keys(&mut ops);

		assert!(
			matches!(&ops[0], Operation::CreateTable { name, constraints, .. }
			if name == "b" && matches!(constraints.as_slice(), [Constraint::Unique { columns, .. }] if columns == &["code"]))
		);
		assert!(matches!(&ops[1], Operation::CreateNamedIndex { name, .. } if name == "b_code"));
		assert!(matches!(&ops[2], Operation::CreateTable { name, .. } if name == "a"));
		assert!(
			matches!(&ops[3], Operation::AddConstraintDefinition { table, constraint: Constraint::ForeignKey {
			name, on_delete: ForeignKeyAction::Cascade, on_update: ForeignKeyAction::Restrict, deferrable: Some(DeferrableOption::Immediate), ..
		} } if table == "b" && name == "b_peer")
		);
	}

	fn one_to_one_peers(on_delete: ForeignKeyAction) -> ProjectState {
		let mut state = ProjectState::new();
		for (name, target) in [("a", "b"), ("b", "a"), ("c", "c")] {
			let mut model = ModelState::new("app", name.to_uppercase());
			model.table_name = name.into();
			let mut id = FieldState::new("id", FieldType::Integer, false);
			id.params.insert("primary_key".into(), "true".into());
			model.add_field(id);
			model.add_field(FieldState::new("peer_id", FieldType::Integer, true));
			model.add_constraint(ConstraintDefinition {
				name: format!("{name}_peer"),
				constraint_type: "one_to_one".into(),
				fields: vec!["peer_id".into()],
				expression: None,
				foreign_key_info: Some(ForeignKeyConstraintInfo {
					deferrable: None,
					referenced_table: target.into(),
					referenced_columns: vec!["id".into()],
					on_delete,
					on_update: ForeignKeyAction::Cascade,
				}),
			});
			state.add_model(model);
		}
		state
	}

	#[rstest]
	fn replaying_split_one_to_one_constraints_leaves_no_changes() {
		// Arrange
		let declared = one_to_one_peers(ForeignKeyAction::Cascade);
		let migrations = MigrationAutodetector::new(ProjectState::new(), declared.clone())
			.try_generate_migrations()
			.unwrap();
		let split = migrations
			.iter()
			.flat_map(|migration| &migration.operations)
			.filter(|operation| matches!(operation, Operation::AddConstraintDefinition { .. }))
			.count();
		assert_eq!(split, 1);

		// Act
		let replayed = ProjectState::from_migrations(&migrations);
		let repeated = MigrationAutodetector::new(replayed, declared)
			.try_generate_migrations()
			.unwrap();

		// Assert
		assert!(repeated.is_empty(), "{repeated:?}");
	}

	/// Creates the peers, changes an action of their keys, removes the keys and
	/// adds them to the existing tables.
	fn one_to_one_history() -> Vec<Migration> {
		let mut removed = one_to_one_peers(ForeignKeyAction::Cascade);
		for model in removed.models.values_mut() {
			model.constraints.clear();
		}
		let mut history: Vec<Migration> = Vec::new();
		for (index, state) in [
			one_to_one_peers(ForeignKeyAction::Cascade),
			one_to_one_peers(ForeignKeyAction::Restrict),
			removed,
			one_to_one_peers(ForeignKeyAction::Cascade),
		]
		.into_iter()
		.enumerate()
		{
			let changes =
				MigrationAutodetector::new(ProjectState::from_migrations(&history), state)
					.try_generate_migrations()
					.unwrap();
			assert_eq!(changes.len(), 1);
			for mut migration in changes {
				migration.name = format!("{index:04}_peers");
				if let Some(last) = history.last() {
					migration.dependencies = vec![("app".into(), last.name.clone())];
				}
				history.push(migration);
			}
		}
		history
	}

	#[rstest]
	fn changing_split_one_to_one_constraints_replaces_only_the_foreign_key() {
		// Arrange
		let history = one_to_one_history();

		// Act
		let names = |migration: &Migration, table: &str| {
			migration
				.operations
				.iter()
				.filter_map(|operation| match operation {
					Operation::DropConstraintDefinition {
						table: owner,
						constraint,
					} if owner == table => Some(format!("drop {}", constraint.name())),
					Operation::AddConstraint {
						table: owner,
						constraint_sql,
					} if owner == table => {
						let name = constraint_sql.split(' ').nth(1).unwrap();
						Some(format!("add {name}"))
					}
					_ => None,
				})
				.collect::<Vec<_>>()
		};

		// Assert
		for table in ["a", "b", "c"] {
			assert_eq!(
				names(&history[1], table),
				[format!("drop {table}_peer"), format!("add {table}_peer")]
			);
			assert_eq!(
				names(&history[2], table),
				[
					format!("drop {table}_peer"),
					format!("drop {table}_peer_unique")
				]
			);
			assert_eq!(
				names(&history[3], table),
				[
					format!("add {table}_peer_unique"),
					format!("add {table}_peer")
				]
			);
		}
		for (length, declared) in [
			(1, ForeignKeyAction::Cascade),
			(2, ForeignKeyAction::Restrict),
			(4, ForeignKeyAction::Cascade),
		] {
			let replayed = ProjectState::from_migrations(&history[..length]);
			let repeated = MigrationAutodetector::new(replayed, one_to_one_peers(declared))
				.try_generate_migrations()
				.unwrap();
			assert!(repeated.is_empty(), "{repeated:?}");
		}
	}

	/// Applies and rolls back every step of [`one_to_one_history`].
	#[cfg(any(feature = "mysql", feature = "postgres", feature = "sqlite"))]
	async fn check_one_to_one_history(db: crate::migrations::DatabaseConnection) {
		let history = one_to_one_history();
		let mut executor = crate::migrations::DatabaseMigrationExecutor::new(db.clone());
		let insert = |id: i32| format!("INSERT INTO b(id, peer_id) VALUES ({id}, 1)");
		for step in 0..history.len() {
			executor.apply_migrations(&history[..=step]).await.unwrap();
			if step == 0 {
				db.execute("INSERT INTO a(id) VALUES (1)", vec![])
					.await
					.unwrap();
				db.execute(&insert(1), vec![]).await.unwrap();
			}
			let duplicate = db.execute(&insert(2), vec![]).await;
			let missing = db
				.execute("INSERT INTO b(id, peer_id) VALUES (3, 99)", vec![])
				.await;
			let constrained = step != 2;
			assert_eq!(
				duplicate.is_err(),
				constrained,
				"step {step}: {duplicate:?}"
			);
			assert_eq!(missing.is_err(), constrained, "step {step}: {missing:?}");
			db.execute("DELETE FROM b WHERE id > 1", vec![])
				.await
				.unwrap();
		}

		for migration in history.iter().rev() {
			executor
				.rollback_migrations(std::slice::from_ref(migration))
				.await
				.unwrap();
		}

		executor.apply_migrations(&history[..1]).await.unwrap();
		db.execute("INSERT INTO a(id) VALUES (1)", vec![])
			.await
			.unwrap();
		db.execute(&insert(1), vec![]).await.unwrap();
		assert!(db.execute(&insert(2), vec![]).await.is_err());
	}

	#[cfg(feature = "sqlite")]
	#[rstest]
	#[tokio::test]
	async fn sqlite_runs_the_one_to_one_history() {
		let db = crate::migrations::DatabaseConnection::connect_sqlite("sqlite::memory:")
			.await
			.unwrap();
		check_one_to_one_history(db).await;
	}

	#[cfg(feature = "mysql")]
	#[rstest]
	#[tokio::test]
	async fn mysql_runs_the_one_to_one_history() {
		let (_container, db) = mysql().await;
		check_one_to_one_history(db).await;
	}

	#[cfg(feature = "postgres")]
	#[rstest]
	#[tokio::test]
	async fn postgres_runs_the_one_to_one_history() {
		let (_container, db) = postgres().await;
		check_one_to_one_history(db).await;
	}

	#[cfg(feature = "sqlite")]
	#[rstest]
	#[case(true)]
	#[case(false)]
	#[tokio::test]
	async fn generated_mutual_migrations_enforce_both_deferred_keys(#[case] cross_app: bool) {
		use crate::migrations::{DatabaseConnection, DatabaseMigrationExecutor};
		let db = DatabaseConnection::connect_sqlite("sqlite::memory:")
			.await
			.unwrap();
		let mut executor = DatabaseMigrationExecutor::new(db.clone());
		let migrations = mutual(cross_app);

		let result = executor.apply_migrations(&migrations).await.unwrap();
		assert_eq!(result.applied.len(), migrations.len());
		let mut tx = db.begin().await.unwrap();
		tx.execute("INSERT INTO workspaces(id, other_id) VALUES (1, 2)", vec![])
			.await
			.unwrap();
		tx.execute("INSERT INTO executions(id, other_id) VALUES (2, 1)", vec![])
			.await
			.unwrap();
		tx.commit().await.unwrap();

		for table in ["workspaces", "executions"] {
			let mut tx = db.begin().await.unwrap();
			tx.execute(
				&format!("INSERT INTO {table}(id, other_id) VALUES (3, 99)"),
				vec![],
			)
			.await
			.unwrap();
			let error = tx.commit().await.unwrap_err();
			assert!(
				error.to_string().to_lowercase().contains("foreign key"),
				"{error}"
			);
		}
	}

	#[cfg(feature = "mysql")]
	async fn mysql() -> (
		testcontainers::ContainerAsync<testcontainers_modules::mysql::Mysql>,
		crate::migrations::DatabaseConnection,
	) {
		use testcontainers::{ImageExt, runners::AsyncRunner};
		let container = testcontainers_modules::mysql::Mysql::default()
			.with_tag("8.0")
			.with_startup_timeout(std::time::Duration::from_secs(180))
			.start()
			.await
			.unwrap();
		let host = container.get_host().await.unwrap();
		let port = container.get_host_port_ipv4(3306).await.unwrap();
		let url = format!("mysql://root@{host}:{port}/test");
		let db = crate::migrations::DatabaseConnection::connect_mysql(&url)
			.await
			.unwrap();
		(container, db)
	}

	#[cfg(feature = "postgres")]
	async fn postgres() -> (
		testcontainers::ContainerAsync<testcontainers_modules::postgres::Postgres>,
		crate::migrations::DatabaseConnection,
	) {
		use testcontainers::{ImageExt, runners::AsyncRunner};
		let container = testcontainers_modules::postgres::Postgres::default()
			.with_tag("16-alpine")
			.start()
			.await
			.unwrap();
		let host = container.get_host().await.unwrap();
		let port = container.get_host_port_ipv4(5432).await.unwrap();
		let url = format!("postgres://postgres:postgres@{host}:{port}/postgres");
		let db = crate::migrations::DatabaseConnection::connect_postgres(&url)
			.await
			.unwrap();
		(container, db)
	}

	/// Generates a table whose self-reference relies on a separate unique index.
	fn self_reference() -> Vec<Migration> {
		use crate::migrations::IndexDefinition;
		let mut model = ModelState::new("trees", "Node");
		model.table_name = "nodes".into();
		let mut id = FieldState::new("id", FieldType::Integer, false);
		id.params.insert("primary_key".into(), "true".into());
		model.add_field(id);
		model.add_field(FieldState::new("code", FieldType::Integer, false));
		model.add_field(FieldState::with_foreign_key(
			"parent_code",
			FieldType::Integer,
			true,
			ForeignKeyInfo {
				referenced_table: "nodes".into(),
				referenced_column: "code".into(),
				shared_columns: Vec::new(),
				constraint_name: Some("nodes_parent_fk".into()),
				on_delete: ForeignKeyAction::NoAction,
				on_update: ForeignKeyAction::NoAction,
				deferrable: None,
			},
		));
		model.add_foreign_key_constraint_from_field("parent_code");
		model.indexes.push(IndexDefinition {
			name: "nodes_code_key".into(),
			fields: vec!["code".into()],
			unique: true,
			where_clause: None,
			#[cfg(feature = "pgvector")]
			index_type: None,
			#[cfg(feature = "pgvector")]
			expressions: None,
			#[cfg(feature = "pgvector")]
			operator_class: None,
		});
		let mut state = ProjectState::new();
		state.add_model(model);
		MigrationAutodetector::new(ProjectState::new(), state)
			.try_generate_migrations()
			.unwrap()
	}

	async fn assert_self_reference_is_enforced(db: crate::migrations::DatabaseConnection) {
		let mut executor = crate::migrations::DatabaseMigrationExecutor::new(db.clone());
		let result = executor.apply_migrations(&self_reference()).await.unwrap();
		assert_eq!(result.applied.len(), 1);
		for (values, accepted) in [
			("1, 10, NULL", true),
			("2, 20, 10", true),
			("3, 30, 99", false),
			("4, 10, NULL", false),
		] {
			let sql = format!("INSERT INTO nodes (id, code, parent_code) VALUES ({values})");
			let result = db.execute(&sql, vec![]).await;
			assert_eq!(result.is_ok(), accepted, "{sql}: {result:?}");
		}
	}

	/// Tells whether `operation` creates the unique index on `nodes.code`.
	///
	/// Only builds with `pgvector` keep the name of an ordinary index.
	fn creates_the_code_index(operation: &Operation) -> bool {
		match operation {
			#[cfg(feature = "pgvector")]
			Operation::CreateNamedIndex {
				table,
				name,
				columns,
				unique,
				..
			} => table == "nodes" && name == "nodes_code_key" && columns == &["code"] && *unique,
			#[cfg(not(feature = "pgvector"))]
			Operation::CreateIndex {
				table,
				columns,
				unique,
				..
			} => table == "nodes" && columns == &["code"] && *unique,
			_ => false,
		}
	}

	#[rstest]
	fn self_references_follow_the_unique_index_they_need() {
		let migrations = self_reference();

		assert_eq!(migrations.len(), 1);
		assert!(
			matches!(
				migrations[0].operations.as_slice(),
				[
					Operation::CreateTable { constraints, .. },
					index,
					Operation::AddConstraintDefinition {
						constraint: Constraint::ForeignKey { name, .. },
						..
					},
				] if constraints.iter().all(|constraint| target(constraint).is_none())
					&& creates_the_code_index(index)
					&& name == "nodes_parent_fk"
			),
			"{:?}",
			migrations[0].operations
		);
	}

	#[cfg(feature = "sqlite")]
	#[rstest]
	#[tokio::test]
	async fn sqlite_applies_a_self_reference_to_a_unique_index() {
		let db = crate::migrations::DatabaseConnection::connect_sqlite("sqlite::memory:")
			.await
			.unwrap();
		assert_self_reference_is_enforced(db).await;
	}

	#[cfg(feature = "postgres")]
	#[rstest]
	#[tokio::test]
	async fn postgres_applies_a_self_reference_to_a_unique_index() {
		let (_container, db) = postgres().await;
		assert_self_reference_is_enforced(db).await;
	}

	#[cfg(feature = "mysql")]
	#[rstest]
	#[tokio::test]
	async fn mysql_applies_a_self_reference_to_a_unique_index() {
		let (_container, db) = mysql().await;
		assert_self_reference_is_enforced(db).await;
	}

	#[cfg(feature = "mysql")]
	#[rstest]
	#[tokio::test]
	async fn mysql_rejects_late_deferral_before_ddl_and_applies_ordinary_cycles() {
		use crate::migrations::{DatabaseMigrationExecutor, SchemaEditor};
		let (_container, db) = mysql().await;
		let mut executor = DatabaseMigrationExecutor::new(db.clone());
		let mut migrations = mutual(true);
		for migration in &mut migrations {
			for operation in &mut migration.operations {
				if let Operation::CreateTable { constraints, .. } = operation {
					for constraint in constraints {
						if let Constraint::ForeignKey { deferrable, .. } = constraint {
							*deferrable = None;
						}
					}
				}
			}
		}
		for timing in [DeferrableOption::Immediate, DeferrableOption::Deferred] {
			let Operation::AddConstraintDefinition {
				constraint: Constraint::ForeignKey { deferrable, .. },
				..
			} = &mut migrations.last_mut().unwrap().operations[0]
			else {
				panic!("expected deferred FK stage")
			};
			*deferrable = Some(timing);
			let error = executor.apply_migrations(&migrations).await.unwrap_err();
			assert!(
				error
					.to_string()
					.contains("MySQL does not support DEFERRABLE"),
				"{error}"
			);
			let mut editor = SchemaEditor::new(db.clone(), false, db.database_type())
				.await
				.unwrap();
			for table in ["reinhardt_migrations", "executions", "workspaces"] {
				assert!(!editor.table_exists(table).await.unwrap());
			}
		}
		if let Operation::AddConstraintDefinition {
			constraint: Constraint::ForeignKey { deferrable, .. },
			..
		} = &mut migrations.last_mut().unwrap().operations[0]
		{
			*deferrable = None;
		}
		assert_eq!(
			executor
				.apply_migrations(&migrations)
				.await
				.unwrap()
				.applied
				.len(),
			3
		);
	}

	#[cfg(feature = "postgres")]
	#[rstest]
	#[tokio::test]
	async fn postgres_checks_the_pair_at_commit_in_both_migration_stages() {
		use crate::migrations::DatabaseMigrationExecutor;
		let (_container, db) = postgres().await;
		let mut executor = DatabaseMigrationExecutor::new(db.clone());
		executor.apply_migrations(&mutual(true)).await.unwrap();
		let mut tx = db.begin().await.unwrap();
		tx.execute("INSERT INTO workspaces(id, other_id) VALUES (1, 2)", vec![])
			.await
			.unwrap();
		tx.execute("INSERT INTO executions(id, other_id) VALUES (2, 1)", vec![])
			.await
			.unwrap();
		tx.commit().await.unwrap();

		for table in ["workspaces", "executions"] {
			let mut tx = db.begin().await.unwrap();
			tx.execute(
				&format!("INSERT INTO {table}(id, other_id) VALUES (3, 99)"),
				vec![],
			)
			.await
			.unwrap();
			assert!(tx.commit().await.is_err());
		}
	}
}
