use reinhardt_macros::model;
include!("../support.rs");

#[model(app_label = "attachments")]
struct Attachment {
	#[field(primary_key = true)]
	id: i64,
	tenant: i64,
	#[rel(foreign_key, null = true, shared_fields = ["tenant"], deferrable = Deferred)]
	object: db::associations::ForeignKeyField<"execution.Object", i64>,
	#[rel(one_to_one, shared_fields = ["tenant"], to_field = "code", deferrable = Immediate)]
	owner: db::associations::OneToOneField<"Owner", String>,
}

fn main() {
	let row = Attachment {
		id: 3,
		tenant: 8,
		object: Default::default(),
		owner: Default::default(),
		object_id: None,
		owner_id: "alpha".into(),
	};
	let info = AttachmentInfo::from(row);
	assert_eq!(
		serde_json::to_value(&info).unwrap()["owner"],
		serde_json::json!({"id":"alpha"})
	);
	let restored = Attachment::from(info);
	assert_eq!(restored.owner_id, "alpha");
	assert_eq!(restored.object_id, None);
}
