//! Test: #[param] rejects a value of the wrong kind

use reinhardt_macros::get;

#[get("/test/{id}/")]
async fn handler(#[param(deprecated = "yes")] Path(id): Path<u64>) -> String {
	"Hello".to_string()
}

fn main() {}
