//! Test: #[param] cannot describe a multi-valued HeaderStruct<T> extractor

use reinhardt_macros::get;

#[get("/test/{id}/")]
async fn handler(
	#[param(description = "Headers")] HeaderStruct(headers): HeaderStruct<Headers>,
) -> String {
	"Hello".to_string()
}

fn main() {}
