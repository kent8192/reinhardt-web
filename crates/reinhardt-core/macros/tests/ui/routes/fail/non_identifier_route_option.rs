//! Test: a route option key must be a plain identifier

use reinhardt_macros::get;

#[get("/test", docs::summary = "List")]
async fn handler() -> String {
	"Hello".to_string()
}

fn main() {}
