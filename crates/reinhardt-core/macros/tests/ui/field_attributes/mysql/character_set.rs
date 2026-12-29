#[cfg(feature = "db-mysql")]
use reinhardt_macros::model;
use serde::{Deserialize, Serialize};

#[cfg(feature = "db-mysql")]
#[model(app_label = "test", table_name = "articles")]
#[derive(Serialize, Deserialize)]
struct Article {
	#[field(primary_key = true)]
	id: Option<i32>,

	#[field(
		max_length = 200,
		character_set = "utf8mb4",
		collate = "utf8mb4_unicode_ci"
	)]
	title: String,
}

fn main() {}
