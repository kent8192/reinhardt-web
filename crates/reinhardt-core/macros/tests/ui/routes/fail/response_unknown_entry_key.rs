//! Test: unknown keys in a responses entry are rejected

use reinhardt_macros::get;

#[get("/test", responses((status = 404, descripton = "Missing")))]
async fn handler() -> String {
	"Hello".to_string()
}

fn main() {}
