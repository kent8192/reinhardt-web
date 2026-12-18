//! Test: security must name at least one scheme

use reinhardt_macros::get;

#[get("/test", auth = "protected", security = [])]
async fn handler() -> String {
	"Hello".to_string()
}

fn main() {}
