//! Test: #[param] cannot describe a tuple Path<(..)> extractor

use reinhardt_macros::get;

#[get("/test/{id}/")]
async fn handler(#[param(description = "Ids")] Path((org, id)): Path<(u64, u64)>) -> String {
	"Hello".to_string()
}

fn main() {}
