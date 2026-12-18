use reinhardt_http::{Response, ViewResult};
use reinhardt_macros::get;

struct Undocumented;

#[get("/items/", response = Undocumented)]
async fn item_list() -> ViewResult<Response> {
	Ok(Response::ok())
}

fn main() {}
