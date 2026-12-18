//! Test: status_code must be from 100 to 599

use reinhardt_macros::get;

#[get("/test", status_code = 99)]
async fn handler() -> String {
	"Hello".to_string()
}

fn main() {}
