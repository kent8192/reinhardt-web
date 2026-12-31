use reinhardt::{db::associations::ForeignKeyField, model};

#[model(app_label = "billing", table_name = "billing_users")]
pub struct User {
	#[field(primary_key = true)]
	pub id: i64,
}

#[model(app_label = "billing", table_name = "attachments")]
pub struct ChannelAttachment {
	#[field(primary_key = true)]
	pub id: i64,
	#[rel(foreign_key, null = true)]
	pub object: ForeignKeyField<"auth.User", i64>,
	#[rel(foreign_key, null = true)]
	pub wav_object: ForeignKeyField<"auth.User", i64>,
}
