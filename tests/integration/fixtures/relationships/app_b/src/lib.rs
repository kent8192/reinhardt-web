use reinhardt::{db::associations::ForeignKeyField, model};

#[model(app_label = "auth", table_name = "auth_users")]
pub struct User {
	#[field(primary_key = true)]
	pub id: i64,
	#[rel(foreign_key)]
	pub attachment: ForeignKeyField<"billing.ChannelAttachment", i64>,
}
