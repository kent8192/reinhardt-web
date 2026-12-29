#[cfg(feature = "db-mysql")]
use reinhardt_macros::model;
use serde::{Deserialize, Serialize};

#[cfg(feature = "db-mysql")]
#[model(app_label = "test", table_name = "counters")]
#[derive(Serialize, Deserialize)]
struct Counter {
	#[field(primary_key = true)]
	id: Option<i32>,

	#[field(unsigned = true)]
	count: i32,
}

fn main() {}
