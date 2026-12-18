//! Test: a merged entry cannot declare a description

use reinhardt_macros::get;

#[get("/test", status_code = 201, responses((status = 201, description = "Created")))]
async fn handler() -> String {
	"Hello".to_string()
}

fn main() {}
