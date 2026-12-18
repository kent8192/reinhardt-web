//! Test: duplicate keys in a responses entry are rejected

use reinhardt_macros::get;

#[get("/test", responses((status = 404, description = "A", description = "B")))]
async fn handler() -> String {
	"Hello".to_string()
}

fn main() {}
