//! Test: security cannot be declared on a public operation

use reinhardt_macros::get;

#[get("/test", auth = "public", security = ["bearer_auth"])]
async fn handler() -> String {
	"Hello".to_string()
}

fn main() {}
