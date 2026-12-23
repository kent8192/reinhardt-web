//! Test: a responses status must be a code, range, or default

use reinhardt_macros::get;

#[get("/test", responses((status = "4xx", description = "Client error")))]
async fn handler() -> String {
	"Hello".to_string()
}

fn main() {}
