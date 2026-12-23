//! Test: a route option key must not be a literal

use reinhardt_macros::get;

#[get("/test", "summary" = "List")]
async fn handler() -> String {
	"Hello".to_string()
}

fn main() {}
