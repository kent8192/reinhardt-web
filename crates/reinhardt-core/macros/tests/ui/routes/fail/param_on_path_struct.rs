//! Test: #[param] cannot describe a multi-valued PathStruct<T> extractor

use reinhardt_macros::get;

#[get("/test/{id}/")]
async fn handler(#[param(description = "Ids")] PathStruct(ids): PathStruct<Ids>) -> String {
	"Hello".to_string()
}

fn main() {}
