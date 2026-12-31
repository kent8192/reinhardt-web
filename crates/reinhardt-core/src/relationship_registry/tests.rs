use super::*;
use rstest::*;
use std::any::type_name;

const ID: DeclaredField = DeclaredField {
	name: "id",
	db_column: "id",
	is_primary_key: true,
	nullable: false,
	key_type: Some(type_name::<i64>),
};
const fn model(
	qualified_name: &'static str,
	app_label: &'static str,
	model_name: &'static str,
	relationships: &'static [DeclaredRelationshipEdge],
) -> ModelDeclaration {
	ModelDeclaration {
		app_label,
		model_name,
		qualified_name,
		table_name: model_name,
		type_id_fn: None,
		type_path: qualified_name,
		origin: "models.rs:1",
		fields: &[ID],
		relationships,
	}
}
const fn fk(field_name: &'static str, to_model: &'static str) -> DeclaredRelationshipEdge {
	DeclaredRelationshipEdge {
		field_name,
		to_model,
		relationship_type: RelationshipType::ForeignKey,
		related_name: None,
		db_column: Some("fk_id"),
		through_table: None,
		to_field: None,
		shared_fields: &[],
		required: true,
		deferrable: None,
		reference_key_type: Some(type_name::<i64>),
	}
}
const USER: ModelDeclaration = model("auth.User", "auth", "User", &[]);
const POST: ModelDeclaration = model("blog.Post", "blog", "Post", &[fk("author", "auth.User")]);

#[rstest]
fn partial_registries_distinguish_empty_unknown_and_unresolved() {
	// Arrange
	let partial = RegistrySnapshot::new(&[POST]);
	let full = RegistrySnapshot::new(&[USER, USER, POST]);
	let unresolved = RelationshipLookupError::UnresolvedTarget {
		model: "blog.Post",
		field: "author",
		target: "auth.User",
	};

	// Act
	let missing = full.resolve_model("billing.User").unwrap_err();
	let edge = partial.relationships_for_model("blog.Post").unwrap_err();

	// Assert
	assert_eq!(
		missing,
		RelationshipLookupError::ModelNotFound {
			model: "billing.User".into()
		}
	);
	assert_eq!(edge, unresolved);
	assert_eq!(partial.validate_registry().unwrap_err(), unresolved);
	assert_eq!(full.relationships_for_model("User").unwrap(), vec![]);
	assert_eq!(
		full.relationships_to_model("auth.User").unwrap(),
		[POST.relationships[0].metadata("blog.Post")]
	);
	assert_eq!(full.detect_relationship_cycles().unwrap(), vec![]);
}

#[rstest]
fn qualified_names_are_exact_and_definitions_are_order_independent() {
	// Arrange
	let billing = model("billing.User", "billing", "User", &[]);
	let other = ModelDeclaration {
		type_path: "other::User",
		origin: "other.rs:2",
		..USER
	};
	let first = RegistrySnapshot::new(&[POST, USER, other]);
	let second = RegistrySnapshot::new(&[other, USER, POST]);

	// Act
	let ambiguous = RegistrySnapshot::new(&[USER, billing])
		.resolve_model("User")
		.unwrap_err();
	let collision = first.resolve_model("auth.User").unwrap_err();

	// Assert
	assert_eq!(
		ambiguous,
		RelationshipLookupError::AmbiguousModel {
			model: "User".into(),
			candidates: vec!["auth.User", "billing.User"]
		}
	);
	assert_eq!(
		collision,
		RelationshipLookupError::DuplicateModel {
			model: "auth.User",
			definitions: vec![("auth.User", "models.rs:1"), ("other::User", "other.rs:2")]
		}
	);
	assert_eq!(second.validate_registry().unwrap_err(), collision);
	assert_eq!(
		first.relationships_for_model("Post").unwrap_err(),
		collision
	);
}

#[rstest]
fn repeated_type_id_is_idempotent() {
	// Arrange
	let first = ModelDeclaration {
		type_id_fn: Some(TypeId::of::<u32>),
		..USER
	};
	let again = ModelDeclaration {
		origin: "alias.rs:7",
		type_path: "alias::User",
		..first
	};
	// Act
	let registry = RegistrySnapshot::new(&[first, again, POST, POST]);
	// Assert
	assert_eq!(registry.relationships_to_model("User").unwrap().len(), 1);
}

#[rstest]
fn reverse_aliases_are_unique_and_never_retargeted() {
	// Arrange
	const TARGET: ModelDeclaration = model(
		"workspaces.CollectionRow",
		"workspaces",
		"CollectionRow",
		&[],
	);
	const ONE: ModelDeclaration = model(
		"workspaces.CollectionRuleRow",
		"workspaces",
		"CollectionRuleRow",
		&[fk("collection", "workspaces.CollectionRow")],
	);
	const TWO: ModelDeclaration = ModelDeclaration {
		relationships: &[
			fk("target_collection", "workspaces.CollectionRow"),
			fk("collection", "workspaces.CollectionRow"),
		],
		..ONE
	};
	let single = RegistrySnapshot::new(&[TARGET, ONE]);
	let both = RegistrySnapshot::new(&[TARGET, TWO]);
	let reversed = RegistrySnapshot::new(&[
		ModelDeclaration {
			relationships: const { &[TWO.relationships[1], TWO.relationships[0]] },
			..TWO
		},
		TARGET,
	]);
	// Act
	let alias = single
		.resolve_reverse_accessor("CollectionRow", "collectionrulerow_set")
		.unwrap()
		.unwrap();
	let accessors = both.reverse_accessors_for_model("CollectionRow").unwrap();
	// Assert
	assert_eq!(
		alias.canonical_name,
		"workspaces_collection_rule_row_collection_set"
	);
	assert_eq!(alias.relationship.field_name, "collection");
	assert_eq!(
		both.resolve_reverse_accessor("CollectionRow", "collectionrulerow_set")
			.unwrap(),
		None
	);
	assert_eq!(
		accessors,
		reversed
			.reverse_accessors_for_model("CollectionRow")
			.unwrap()
	);
	assert_eq!(
		accessors
			.iter()
			.map(|a| (a.canonical_name.as_str(), a.relationship.field_name))
			.collect::<Vec<_>>(),
		[
			(
				"workspaces_collection_rule_row_collection_set",
				"collection"
			),
			(
				"workspaces_collection_rule_row_target_collection_set",
				"target_collection"
			)
		]
	);
}

#[rstest]
fn normalized_collisions_preserve_unrelated_names_and_destinations() {
	// Arrange
	const X: ModelDeclaration = model("app_a.Foo", "app_a", "Foo", &[fk("bar", "auth.User")]);
	const Y: ModelDeclaration = model("app.AFoo", "app", "AFoo", &[fk("bar", "auth.User")]);
	let registry = RegistrySnapshot::new(&[USER, POST, X, Y]);
	// Act
	let accessors = registry.reverse_accessors_for_model("User").unwrap();
	let reversed = RegistrySnapshot::new(&[Y, X, POST, USER])
		.reverse_accessors_for_model("User")
		.unwrap();
	// Assert
	assert_eq!(accessors, reversed);
	assert_eq!(accessors.len(), 3);
	assert_ne!(accessors[0].canonical_name, accessors[1].canonical_name);
	for a in &accessors[..2] {
		assert_eq!(
			a.canonical_name
				.strip_prefix("app_a_foo_bar_set_")
				.unwrap()
				.len(),
			12
		);
		assert_eq!(
			registry
				.resolve_reverse_accessor("User", &a.canonical_name)
				.unwrap()
				.unwrap()
				.relationship,
			a.relationship
		);
	}
	assert_eq!(accessors[2].canonical_name, "blog_post_author_set");
}

const fn named(field: &'static str, name: &'static str) -> DeclaredRelationshipEdge {
	DeclaredRelationshipEdge {
		related_name: Some(name),
		..fk(field, "auth.User")
	}
}
#[rstest]
#[case::field(const { &[named("owner","id")] })]
#[case::physical(const { &[named("owner","parent_key")] })]
#[case::generated(const { &[named("owner","parent_id")] })]
#[case::duplicate(const { &[named("owner","items"),named("author","items")] })]
fn explicit_names_must_be_available(#[case] edges: &'static [DeclaredRelationshipEdge]) {
	// Arrange
	const TARGET: ModelDeclaration = ModelDeclaration {
		relationships: &[DeclaredRelationshipEdge {
			db_column: Some("parent_key"),
			..fk("parent", "auth.User")
		}],
		..USER
	};
	let snapshot = RegistrySnapshot::new(&[
		TARGET,
		ModelDeclaration {
			relationships: edges,
			..POST
		},
	]);
	// Act
	let error = snapshot.validate_registry().unwrap_err();
	// Assert
	assert_eq!(
		error,
		RelationshipLookupError::InvalidRelationship {
			reason: format!(
				"Reverse name 'auth.User.{}' requested by blog.Post.owner conflicts with a field or explicit reverse name",
				edges[0].related_name.unwrap()
			)
		}
	);
}

#[rstest]
fn explicit_and_physical_names_take_precedence_over_generated_names() {
	// Arrange
	const TARGET: ModelDeclaration = ModelDeclaration {
		fields: &[
			ID,
			DeclaredField {
				name: "other",
				db_column: "post_set",
				is_primary_key: false,
				..ID
			},
		],
		..USER
	};
	const OTHER: ModelDeclaration = model(
		"blog.News",
		"blog",
		"News",
		&[named("editor", "blog_post_author_set")],
	);
	let registry = RegistrySnapshot::new(&[POST, TARGET, OTHER]);
	// Act
	let accessors = registry.reverse_accessors_for_model("User").unwrap();
	// Assert
	assert_eq!(accessors[0].canonical_name, "blog_post_author_set");
	assert_eq!(accessors[0].legacy_alias, None);
	assert_ne!(accessors[1].canonical_name, accessors[0].canonical_name);
	assert_eq!(accessors[1].legacy_alias, None);
}

const A: ModelDeclaration = model("t.A", "t", "A", &[fk("b", "t.B")]);
const B: ModelDeclaration = model("t.B", "t", "B", &[fk("a", "t.A")]);
const C: ModelDeclaration = model("t.C", "t", "C", &[fk("a", "t.A")]);
const BC: ModelDeclaration = ModelDeclaration {
	relationships: &[fk("c", "t.C")],
	..B
};
const OPTIONAL: DeclaredRelationshipEdge = DeclaredRelationshipEdge {
	required: false,
	shared_fields: &["tenant"],
	..fk("a", "t.A")
};
const DEFERRED: DeclaredRelationshipEdge = DeclaredRelationshipEdge {
	deferrable: Some(Deferrable::Deferred),
	..fk("a", "t.A")
};

#[rstest]
#[case::self_reference(const { &[ModelDeclaration{relationships:&[fk("a","t.A")],..A}] },"t.A.a -> t.A")]
#[case::mutual(const { &[B,A] },"t.A.b -> t.B.a -> t.A")]
#[case::longer(const { &[BC,A,C] },"t.A.b -> t.B.c -> t.C.a -> t.A")]
fn valid_cycles_are_diagnostics(#[case] models: &[ModelDeclaration], #[case] expected: &str) {
	// Arrange
	let registry = RegistrySnapshot::new(models);
	// Act
	let cycles = registry.detect_relationship_cycles().unwrap();
	let warnings = registry.validate_registry().unwrap().warnings;
	// Assert
	assert_eq!(cycles.len(), 1);
	assert_eq!(cycles[0].to_string(), expected);
	assert_eq!(warnings.len(), 1);
	assert_eq!(warnings[0].cycle, cycles[0]);
}

#[rstest]
#[case::optional(const { &[OPTIONAL] })]
#[case::deferred(const { &[DEFERRED] })]
fn optional_or_deferred_breaks_the_only_loop(#[case] edges: &'static [DeclaredRelationshipEdge]) {
	// Arrange
	let snapshot = RegistrySnapshot::new(&[
		A,
		ModelDeclaration {
			relationships: edges,
			..B
		},
	]);
	// Act
	let report = snapshot.validate_registry().unwrap();
	// Assert
	assert_eq!(report.warnings, vec![]);
	assert_eq!(snapshot.detect_relationship_cycles().unwrap().len(), 1);
}

#[rstest]
fn overlapping_cycles_use_only_required_immediate_fields() {
	// Arrange
	const BOTH: ModelDeclaration = ModelDeclaration {
		relationships: &[fk("b", "t.B"), fk("c", "t.C")],
		..A
	};
	const BACK: ModelDeclaration = ModelDeclaration {
		relationships: &[
			DeclaredRelationshipEdge {
				relationship_type: RelationshipType::OneToOne,
				deferrable: Some(Deferrable::Immediate),
				..fk("a", "t.A")
			},
			fk("c", "t.C"),
		],
		..B
	};
	const OPTIONAL_BACK: ModelDeclaration = ModelDeclaration {
		relationships: &[
			OPTIONAL,
			DeclaredRelationshipEdge {
				field_name: "alternate",
				..DEFERRED
			},
		],
		..C
	};
	// Act
	let report = RegistrySnapshot::new(&[BACK, BOTH, OPTIONAL_BACK])
		.validate_registry()
		.unwrap();
	// Assert
	assert_eq!(report.warnings.len(), 1);
	assert_eq!(
		report.warnings[0].cycle.to_string(),
		"t.A.b -> t.B.a -> t.A"
	);
}

const MISSING: DeclaredRelationshipEdge = DeclaredRelationshipEdge {
	to_field: Some("gone"),
	..fk("b", "t.B")
};
const INCOMPATIBLE: DeclaredRelationshipEdge = DeclaredRelationshipEdge {
	reference_key_type: Some(type_name::<u32>),
	..fk("b", "t.B")
};
#[rstest]
#[case::missing(const { &[MISSING] },"missing target field t.B.gone")]
#[case::mismatch(const { &[INCOMPATIBLE] },"incompatible reference type u32 and target t.B.primary key of type i64")]
fn invalid_long_cycles_report_the_field_path(
	#[case] edges: &'static [DeclaredRelationshipEdge],
	#[case] reason: &str,
) {
	// Arrange
	let registry = RegistrySnapshot::new(&[
		ModelDeclaration {
			relationships: edges,
			..A
		},
		BC,
		C,
	]);
	// Act
	let error = registry.validate_registry().unwrap_err();
	// Assert
	assert_eq!(
		error.to_string(),
		format!("t.A.b -> t.B.c -> t.C.a -> t.A: {reason}")
	);
}

const fn inferred(
	name: &'static str,
	target: &'static str,
	field: &'static str,
) -> DeclaredRelationshipEdge {
	DeclaredRelationshipEdge {
		to_field: Some(field),
		reference_key_type: None,
		..fk(name, target)
	}
}
#[rstest]
#[case::two(const { &[ModelDeclaration{relationships:&[inferred("b","t.B","a")],..A},ModelDeclaration{relationships:&[inferred("a","t.A","b")],..B}] },
"t.A.b -> t.B.a -> t.A: circular key inference with unresolved key types in t.B.a -> t.A.b -> t.B.a")]
#[case::three(const { &[ModelDeclaration{relationships:&[inferred("b","t.B","c")],..A},ModelDeclaration{relationships:&[inferred("c","t.C","a")],..B},ModelDeclaration{relationships:&[inferred("a","t.A","b")],..C}] },
"t.A.b -> t.B.c -> t.C.a -> t.A: circular key inference with unresolved key types in t.B.c -> t.C.a -> t.A.b -> t.B.c")]
fn key_inference_needs_a_concrete_anchor(
	#[case] models: &[ModelDeclaration],
	#[case] expected: &str,
) {
	// Arrange
	let snapshot = RegistrySnapshot::new(models);
	// Act
	let error = snapshot.validate_registry().unwrap_err();
	// Assert
	assert_eq!(error.to_string(), expected);
}

#[rstest]
fn missing_primary_key_reports_the_mutual_cycle() {
	// Arrange
	let registry = RegistrySnapshot::new(&[A, ModelDeclaration { fields: &[], ..B }]);
	// Act
	let error = registry.validate_registry().unwrap_err();
	// Assert
	assert_eq!(
		error.to_string(),
		"t.A.b -> t.B.a -> t.A: t.B has no primary key"
	);
}

#[rstest]
fn every_required_cycle_is_reported_once_in_field_order() {
	// Arrange
	const MULTIPLE: ModelDeclaration = ModelDeclaration {
		relationships: &[fk("c", "t.C"), fk("b", "t.B"), fk("alternate", "t.B")],
		..A
	};
	let registry = RegistrySnapshot::new(&[C, B, MULTIPLE]);
	// Act
	let report = registry.validate_registry().unwrap();
	// Assert
	assert_eq!(
		report
			.warnings
			.iter()
			.map(|warning| warning.cycle.to_string())
			.collect::<Vec<_>>(),
		[
			"t.A.alternate -> t.B.a -> t.A",
			"t.A.b -> t.B.a -> t.A",
			"t.A.c -> t.C.a -> t.A",
		]
	);
}
