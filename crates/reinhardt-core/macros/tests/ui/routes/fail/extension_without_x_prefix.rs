//! Test: extension keys must start with x-

use reinhardt_macros::get;

#[get("/test", extensions("idempotent" = true))]
async fn handler() -> String {
	"Hello".to_string()
}

fn main() {}
