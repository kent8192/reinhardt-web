#![deny(unexpected_cfgs)]

use database_only_probe::User as AliasedUser;
use reinhardt::db::associations::{ForeignKeyField, ManyToManyField, OneToOneField};
use reinhardt::macros::model;

#[model(app_label = "sales")]
pub struct User {
	#[field(primary_key = true)]
	pub id: Option<i32>,
}

#[model(app_label = "sales")]
pub struct Receipt {
	#[field(primary_key = true)]
	pub id: Option<i64>,
	#[rel(foreign_key)]
	pub buyer: ForeignKeyField<AliasedUser>,
	#[rel(one_to_one, related_name = "first_receipt")]
	pub contact: OneToOneField<AliasedUser>,
	#[rel(many_to_many, through = "receipt_watchers", related_name = "watched")]
	pub watchers: ManyToManyField<Receipt, AliasedUser>,
}
