use reinhardt_macros::model;
include!("../support.rs");

#[model(app_label = "posts")]
struct Post {
	#[field(primary_key = true)]
	id: i64,
	tenant: Option<i64>,
	#[rel(one_to_one, shared_fields = ["tenant"])]
	owner: db::associations::OneToOneField<"auth.User", i64>,
}

fn main() {}
