//! Test: a duplicate route option is rejected

use reinhardt_macros::get;

#[get("/test", summary = "A", summary = "B")]
async fn handler() -> String {
	"Hello".to_string()
}

fn main() {}
