#![deny(unexpected_cfgs)]

use reinhardt::db::associations::{ForeignKeyField, ManyToManyField, OneToOneField};
use reinhardt::macros::model;

#[model(app_label = "accounts")]
pub struct User {
	#[field(primary_key = true)]
	pub id: Option<i64>,
	#[field(max_length = 100)]
	pub name: String,
}

#[model(app_label = "billing")]
pub struct Invoice {
	#[field(primary_key = true)]
	pub id: Option<i64>,
	#[rel(foreign_key, related_name = "invoices")]
	pub customer: ForeignKeyField<User>,
	#[rel(one_to_one)]
	pub approver: OneToOneField<User>,
	#[rel(many_to_many)]
	pub reviewers: ManyToManyField<Invoice, User>,
}
