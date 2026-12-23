use reinhardt_http::{Response, ViewResult};
use reinhardt_macros::get;

struct Problem;

#[get("/items/", responses((status = 409, description = "Conflict", body = Problem)))]
async fn item_list() -> ViewResult<Response> {
	Ok(Response::ok())
}

fn main() {}
