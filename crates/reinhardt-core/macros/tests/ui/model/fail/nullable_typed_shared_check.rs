use reinhardt_macros::model;
include!("../support.rs");

#[model(app_label = "execution")]
struct TaskPod {
	#[field(primary_key = true)]
	id: i64,
	#[field(check = "(task_id IS NULL) = (layer_id IS NULL)")]
	task_id: Option<i64>,
	#[rel(foreign_key, null = true, shared_fields = ["task_id"])]
	layer: db::associations::ForeignKeyField<Layer>,
}

#[model(app_label = "execution")]
struct Layer {
	#[field(primary_key = true)]
	id: i64,
	task_id: i64,
}

fn main() {}
