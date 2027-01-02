//! External-consumer compile coverage for the `#[non_exhaustive]` migration types.
//!
//! The trybuild pass case proves that downstream crates can build migration
//! state, introspection, registry metadata, and migration enums through
//! constructors and builders, and can match the migration enums and their
//! fielded struct and tuple variants with `..` plus an explicit-error wildcard
//! arm. The fail cases prove that exhaustive `Operation` matches, external
//! struct/tuple variant literals, patterns omitting `..`, and `TableInfo` /
//! `DatabaseSchema` struct expressions are rejected outside `reinhardt-db`
//! (and `reinhardt-query` for `SchemaExpr`).

#[cfg(feature = "migrations")]
#[test]
fn migration_types_require_builders_and_wildcard_matches_downstream() {
	let tests = trybuild::TestCases::new();
	tests.pass("tests/ui/migration_non_exhaustive/pass/builders_and_wildcards.rs");
	tests.compile_fail("tests/ui/migration_non_exhaustive/fail/operation_exhaustive_match.rs");
	tests.compile_fail("tests/ui/migration_non_exhaustive/fail/table_info_struct_literal.rs");
	tests.compile_fail("tests/ui/migration_non_exhaustive/fail/database_schema_struct_update.rs");
	tests.compile_fail("tests/ui/migration_non_exhaustive/fail/variant_struct_literals.rs");
	tests.compile_fail("tests/ui/migration_non_exhaustive/fail/variant_tuple_literals.rs");
	tests.compile_fail("tests/ui/migration_non_exhaustive/fail/variant_patterns_without_rest.rs");
}
