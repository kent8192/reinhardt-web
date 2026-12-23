//! Test: duplicate statuses in responses are rejected

use reinhardt_macros::get;

#[get("/test", responses((status = 404, description = "A"), (status = 404, description = "B")))]
async fn handler() -> String {
	"Hello".to_string()
}

fn main() {}
