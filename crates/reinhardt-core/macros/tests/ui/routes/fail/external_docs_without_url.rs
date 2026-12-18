//! Test: external_docs requires url

use reinhardt_macros::get;

#[get("/test", external_docs(description = "Guide"))]
async fn handler() -> String {
	"Hello".to_string()
}

fn main() {}
