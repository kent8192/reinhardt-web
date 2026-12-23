//! Test: security requires an auth declaration

use reinhardt_macros::get;

#[get("/test", security = ["bearer_auth"])]
async fn handler() -> String {
	"Hello".to_string()
}

fn main() {}
