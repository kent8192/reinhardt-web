//! Test: #[param] cannot describe a multi-valued Query<T> extractor

use reinhardt_macros::get;

#[get("/test/{id}/")]
async fn handler(#[param(description = "Page")] Query(page): Query<Page>) -> String {
	"Hello".to_string()
}

fn main() {}
