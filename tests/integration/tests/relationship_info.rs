//! A linked model's Info serialization is the entire public dynamic surface.

use chrono::{DateTime, Utc};
use reinhardt::{Argon2Hasher, model, user};
use reinhardt_db::orm::{QueryRow, registry::global_model_registry};
use rstest::rstest;
use serde_json::{Value, json};

#[user(hasher = Argon2Hasher, username_field = "username", manager = false)]
#[model(app_label = "directory", table_name = "directory_members")]
#[derive(Default)]
struct Member {
	#[field(primary_key = true)]
	id: i64,
	#[serde(rename = "handle")]
	#[field(max_length = 100)]
	username: String,
	#[field(max_length = 255)]
	password_hash: Option<String>,
	last_login: Option<DateTime<Utc>>,
	is_active: bool,
	is_superuser: bool,
	#[field(skip_info = true, max_length = 64)]
	token: String,
	#[serde(default, skip_serializing)]
	#[field(max_length = 64)]
	internal: String,
}

#[model(app_label = "directory", info = false)]
struct Private {
	#[field(primary_key = true)]
	id: i64,
}

#[model(app_label = "directory", info_serde = false)]
struct Unserializable {
	#[field(primary_key = true)]
	id: i64,
}

#[rstest]
fn public_fields_follow_the_generated_user_info() {
	// Arrange
	let decode = global_model_registry()
		.runtime("directory", "Member")
		.unwrap()
		.decode_dynamic_record;
	let row = json!({
		"id": 1, "username": "alice", "password_hash": "hash-secret",
		"last_login": null, "is_active": true, "is_superuser": false,
		"token": "token-secret", "internal": "internal-secret"
	});
	let expected =
		json!({"id":1,"handle":"alice","last_login":null,"is_active":true,"is_superuser":false});

	// Act
	let record = decode(QueryRow::new(row.clone())).unwrap();
	let original = record.try_as_model::<Member>().unwrap();
	let info = MemberInfo::from(original.clone());
	let debug = format!("{record:?}");

	// Assert
	assert_eq!(serde_json::to_value(info).unwrap(), expected);
	assert_eq!(record.deserialize::<Value>().unwrap(), expected);
	assert_eq!(
		serde_json::to_value(record.deserialize::<MemberInfo>().unwrap()).unwrap(),
		expected
	);
	assert_eq!(record.get::<String>("handle").unwrap(), "alice");
	assert!(debug.contains("handle") && debug.contains("alice"));
	for name in ["username", "password_hash", "token", "internal"] {
		assert!(record.get::<Value>(name).is_err(), "{name}");
		assert!(!debug.contains(name), "{debug}");
	}
	assert!(!debug.contains("secret"), "{debug}");
	assert!(record.clone().try_into_model::<Private>().is_err());
	let recovered = record.try_into_model::<Member>().unwrap();
	assert_eq!(recovered.password_hash.as_deref(), Some("hash-secret"));
	assert_eq!(recovered.token, "token-secret");
	assert_eq!(recovered.internal, "internal-secret");

	let mut incomplete = row;
	incomplete.as_object_mut().unwrap().remove("token");
	let error = decode(QueryRow::new(incomplete)).unwrap_err();
	assert!(
		error
			.to_string()
			.contains("Incomplete directory.Member record, missing token"),
		"{error}"
	);
}

#[rstest]
#[case("Private")]
#[case("Unserializable")]
fn absent_info_never_exposes_a_database_row(#[case] model: &str) {
	// Arrange
	let decode = global_model_registry()
		.runtime("directory", model)
		.unwrap()
		.decode_dynamic_record;

	// Act
	let record = decode(QueryRow::new(json!({"id": 34567}))).unwrap();

	// Assert
	for error in [
		record.get::<Value>("id").unwrap_err(),
		record.deserialize::<Value>().unwrap_err(),
	] {
		assert!(
			error
				.to_string()
				.contains(&format!("directory.{model} Info unavailable")),
			"{error}"
		);
	}
	assert!(!format!("{record:?}").contains("34567"));
}
