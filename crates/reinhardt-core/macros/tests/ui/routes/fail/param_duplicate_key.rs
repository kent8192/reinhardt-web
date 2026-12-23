//! Test: #[param] rejects duplicate keys

use reinhardt_macros::get;

#[get("/test/{id}/")]
async fn handler(
	#[param(description = "Id", description = "Thread id")] Path(id): Path<u64>,
) -> String {
	"Hello".to_string()
}

fn main() {}
