use super::*;
use rstest::rstest;

const CART: &str = "collection_test.Cart";
const ITEM: &str = "collection_test.Item";

const fn collection(field_name: &'static str) -> CollectionMetadata {
	CollectionMetadata {
		from_model: CART,
		field_name,
		to_model: || ITEM.into(),
		foreign_key: "cart_id",
		to_field: None,
	}
}

// The dev-dependencies link a second copy of this crate, and linkme rejects a
// slice which two copies declare. The tests pass their collections explicitly.
static TEST_COLLECTIONS: [CollectionMetadata; 2] = [
	collection("items"),
	collection("collection_test_item_other_set"),
];

const fn reference(
	from_model: &'static str,
	to_model: &'static str,
	field_name: &'static str,
	db_column: &'static str,
	related_name: Option<&'static str>,
) -> RelationshipMetadata {
	RelationshipMetadata::new(
		from_model,
		to_model,
		RelationshipType::ForeignKey,
		field_name,
		related_name,
		Some(db_column),
		None,
	)
}

fn names(declarations: &[RelationshipMetadata], target: &str) -> Result<Vec<String>, String> {
	reverse_accessors_with(declarations, &TEST_COLLECTIONS, target, BTreeSet::new())
		.map(|names| names.into_iter().map(|(name, _)| name).collect())
}

#[rstest]
#[case::same_column(ITEM, "basket", "cart_id", true)]
#[case::same_field(ITEM, "cart", "cart_ref", true)]
#[case::other_field(ITEM, "basket", "basket_id", false)]
#[case::other_model("collection_test.Coupon", "cart", "cart_id", false)]
fn related_names_only_share_the_collection_they_reverse(
	#[case] from: &'static str,
	#[case] field: &'static str,
	#[case] column: &'static str,
	#[case] accepted: bool,
) {
	// Arrange
	let declarations = [reference(from, CART, field, column, Some("items"))];

	// Act
	let names = names(&declarations, CART);

	// Assert
	assert_eq!(names.ok(), accepted.then(|| vec!["items".to_owned()]));
}

#[rstest]
fn generated_reverse_names_avoid_explicit_collections() {
	// Arrange
	let declarations = [reference(ITEM, CART, "other", "other_id", None)];

	// Act
	let names = names(&declarations, CART).unwrap();

	// Assert
	assert_eq!(names.len(), 2);
	assert!(names[0].starts_with("collection_test_item_other_set_"));
	assert_eq!(names[1], "item_set");
}

#[rstest]
#[case::named_sibling(Some("drafts"), &["drafts", "files_post_author_set", "post_set"])]
#[case::generated_sibling(None, &["files_post_author_set", "files_post_editor_set"])]
fn only_generated_names_compete_for_the_alias(
	#[case] editor: Option<&'static str>,
	#[case] expected: &[&str],
) {
	// Arrange
	let declarations = [
		reference("files.Post", "auth.User", "author", "author_id", None),
		reference("files.Post", "auth.User", "editor", "editor_id", editor),
	];

	// Act
	let mut names = names(&declarations, "auth.User").unwrap();

	// Assert
	names.sort();
	assert_eq!(names, expected);
}

#[rstest]
fn hidden_reverse_names_publish_nothing_and_never_conflict() {
	// Arrange
	let hidden = Some(HIDDEN_REVERSE_NAME);
	let declarations = [
		reference("files.Post", "auth.User", "author", "author_id", hidden),
		reference("files.Post", "auth.User", "editor", "editor_id", hidden),
	];

	// Act
	let names = names(&declarations, "auth.User").unwrap();

	// Assert
	assert_eq!(names, Vec::<String>::new());
}

#[rstest]
fn reverse_names_do_not_depend_on_declaration_order() {
	// Arrange
	let user = "auth.User";
	let mut declarations = [
		reference("files.HTTPPost", user, "author", "author_id", None),
		reference("files.HTTPPost", user, "editor", "editor_id", None),
		reference("files.HttpPost", user, "editor", "editor_id", None),
		reference("files.Story", user, "author", "author_id", None),
		reference(
			"files.Article",
			user,
			"editor",
			"editor_id",
			Some("files_http_post_author_set"),
		),
	];

	// Act
	let forward = names(&declarations, user).unwrap();
	declarations.reverse();
	let backward = names(&declarations, user).unwrap();

	// Assert
	assert_eq!(forward, backward);
	assert_eq!(forward.iter().collect::<BTreeSet<_>>().len(), 6);
	assert!(forward.contains(&"story_set".to_owned()));
	assert!(!forward.contains(&"httppost_set".to_owned()));
	let reserved = BTreeSet::from(["files_http_post_author_set".to_owned()]);
	assert!(reverse_accessors_with(&declarations, &TEST_COLLECTIONS, user, reserved).is_err());
}
