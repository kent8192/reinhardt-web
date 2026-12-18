//! Test: a responses entry needs a description

use reinhardt_macros::get;

#[get("/test", responses((status = 404)))]
async fn handler() -> String {
	"Hello".to_string()
}

fn main() {}
