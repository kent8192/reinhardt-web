//! Test: deprecated must be a boolean

use reinhardt_macros::get;

#[get("/test", deprecated = "yes")]
async fn handler() -> String {
	"Hello".to_string()
}

fn main() {}
