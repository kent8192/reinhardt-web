//! Test: #[param] rejects unknown keys

use reinhardt_macros::get;

#[get("/test/{id}/")]
async fn handler(#[param(alias = "thread")] Path(id): Path<u64>) -> String {
	"Hello".to_string()
}

fn main() {}
