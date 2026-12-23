//! Test: security requires protected or optional auth

use reinhardt_macros::get;

#[get("/test", auth = "none", security = ["bearer_auth"])]
async fn handler() -> String {
	"Hello".to_string()
}

fn main() {}
