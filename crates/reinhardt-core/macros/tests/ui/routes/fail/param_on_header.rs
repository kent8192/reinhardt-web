//! Test: #[param] cannot describe Header<T>, whose wire name is not in the signature

use reinhardt_macros::get;

#[get("/test/{id}/")]
async fn handler(#[param(description = "Id")] id: Header<String>) -> String {
	"Hello".to_string()
}

fn main() {}
