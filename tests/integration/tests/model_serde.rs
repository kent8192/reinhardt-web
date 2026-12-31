//! Serialization at the model attribute boundary, including independent opt-outs.
use reinhardt::model;
use rstest::*;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{from_value, json, to_value};

#[model(app_label = "wire")]
struct Automatic {
	#[field(primary_key = true)]
	id: i64,
	#[field(max_length = 100)]
	#[serde(rename = "display")]
	name: String,
	#[field(max_length = 100)]
	#[serde(skip_serializing, default)]
	token: String,
	#[field(max_length = 100)]
	#[serde(skip_deserializing)]
	server_value: String,
	#[field(max_length = 100, skip_info = true)]
	internal: String,
}

#[derive(Serialize, Deserialize)]
#[model(app_label = "wire", serde = false)]
struct Earlier {
	#[field(primary_key = true)]
	id: i64,
}

#[model(app_label = "wire", serde = false, info_serde = true)]
struct Manual {
	#[field(primary_key = true)]
	#[serde(rename = "number")]
	id: i64,
}

#[model(app_label = "wire", info_serde = false)]
struct ModelOnly {
	#[field(primary_key = true)]
	#[serde(rename = "number")]
	id: i64,
}

#[model(app_label = "wire")]
#[derive(Serialize, Deserialize)]
#[serde(crate = "serde")]
struct Explicit {
	#[field(primary_key = true)]
	id: i64,
}

// A duplicate impl here is a compile-time failure if either opt-out regresses.
macro_rules! scalar_wire {
	($ty:ty) => {
		impl Serialize for $ty {
			fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
				self.id.serialize(serializer)
			}
		}
		impl<'de> Deserialize<'de> for $ty {
			fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
				Ok(Self {
					id: i64::deserialize(deserializer)?,
				})
			}
		}
	};
}
scalar_wire!(EarlierInfo);
scalar_wire!(Manual);
scalar_wire!(ModelOnlyInfo);

#[rstest]
fn automatic_serde_preserves_field_rules() {
	// Arrange
	let model: Automatic = from_value(json!({"id":1,"display":"Ada","token":"secret",
		"server_value":"untrusted","internal":"local"}))
	.unwrap();

	// Act
	let stored = to_value(&model).unwrap();
	let wire = to_value(AutomaticInfo::from(model)).unwrap();
	let received: AutomaticInfo = from_value(wire.clone()).unwrap();

	// Assert
	assert_eq!(
		stored,
		json!({"id":1,"display":"Ada","server_value":"","internal":"local"})
	);
	assert_eq!(wire, json!({"id":1,"display":"Ada","server_value":""}));
	assert_eq!(
		(received.name, received.token),
		("Ada".into(), String::new())
	);
}

#[rstest]
#[case::earlier(to_value(Earlier {id: 3}), to_value(EarlierInfo {id:3}), json!({"id":3}), json!(3))]
#[case::manual(to_value(Manual {id: 3}), to_value(ManualInfo {id:3}), json!(3), json!({"number":3}))]
#[case::model_only(to_value(ModelOnly {id: 3}), to_value(ModelOnlyInfo {id:3}), json!({"number":3}), json!(3))]
#[case::explicit(to_value(Explicit {id: 3}), to_value(ExplicitInfo {id:3}), json!({"id":3}), json!({"id":3}))]
fn independent_derives(
	#[case] model: serde_json::Result<serde_json::Value>,
	#[case] info: serde_json::Result<serde_json::Value>,
	#[case] expected_model: serde_json::Value,
	#[case] expected_info: serde_json::Value,
) {
	assert_eq!(model.unwrap(), expected_model);
	assert_eq!(info.unwrap(), expected_info);
}
