//! Test: #[param] cannot describe a multi-valued CookieStruct<T> extractor

use reinhardt_macros::get;

#[get("/test/{id}/")]
async fn handler(
	#[param(description = "Cookies")] CookieStruct(cookies): CookieStruct<Cookies>,
) -> String {
	"Hello".to_string()
}

fn main() {}
