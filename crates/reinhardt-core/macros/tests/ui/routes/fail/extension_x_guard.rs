//! Test: x-guard is reserved for the guard option

use reinhardt_macros::get;

#[get("/test", extensions("x-guard" = "admin"))]
async fn handler() -> String {
	"Hello".to_string()
}

fn main() {}
