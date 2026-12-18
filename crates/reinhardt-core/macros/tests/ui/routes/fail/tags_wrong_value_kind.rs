//! Test: tags must be an array of string literals

use reinhardt_macros::get;

#[get("/test", tags = "Threads")]
async fn handler() -> String {
	"Hello".to_string()
}

fn main() {}
