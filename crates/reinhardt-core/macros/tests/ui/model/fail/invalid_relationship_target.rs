use reinhardt_macros::model;
include!("../support.rs");

#[model(app_label = "posts")]
struct Post {
	#[field(primary_key = true)]
	id: i64,
	#[rel(foreign_key)]
	owner: db::associations::ForeignKeyField<"auth..User", i64>,
}

fn main() {}
