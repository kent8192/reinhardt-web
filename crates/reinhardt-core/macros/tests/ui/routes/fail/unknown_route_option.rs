//! Test: an unknown route option lists the valid keys

use reinhardt_macros::get;

#[get("/test", summery = "List")]
async fn handler() -> String {
	"Hello".to_string()
}

fn main() {}
