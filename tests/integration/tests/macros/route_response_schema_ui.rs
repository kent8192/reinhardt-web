//! Compile-time tests for the `response = Type` and `body = Type` route options.
//!
//! Declared response bodies require `ToSchema`, so a type without a schema is
//! a compile error instead of a placeholder in the document.

#[test]
fn response_types_without_to_schema_fail_to_compile() {
	let t = trybuild::TestCases::new();
	t.compile_fail("tests/macros/ui/route_response_schema/fail/*.rs");
}
