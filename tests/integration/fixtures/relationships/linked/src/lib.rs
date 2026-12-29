#[cfg(test)]
mod tests {
	use app_a::ChannelAttachment;
	use reinhardt::db::migrations::global_registry;
	use reinhardt_apps::Apps;
	use rstest::rstest;
	use serial_test::serial;

	#[cfg(not(feature = "complete"))]
	#[rstest]
	#[serial(global_registry)]
	#[tokio::test]
	async fn isolated_source_cannot_substitute_the_local_user() {
		use reinhardt::db::{backends::DatabaseConnection, orm::DatabaseConnectionLease};

		// Arrange
		let registry = global_registry();
		let lease = DatabaseConnectionLease::register(
			DatabaseConnection::connect_sqlite("sqlite::memory:")
				.await
				.unwrap(),
		)
		.unwrap();
		let source = ChannelAttachment {
			id: 1,
			object_id: Some(2),
			wav_object_id: None,
			object: Default::default(),
			wav_object: Default::default(),
		};
		assert_eq!(
			registry.find_model_by_name("User").unwrap().app_label,
			"billing"
		);

		// Act
		let access = source.object(&mut lease.handle()).await.unwrap_err();
		let full = registry.validate_relationships().unwrap_err();
		let apps = Apps::new(vec!["billing".into()]);
		let startup = apps.populate().unwrap_err();

		// Assert
		assert!(!apps.is_ready());
		for error in [access.to_string(), full.to_string(), startup.to_string()] {
			// Each layer wraps the qualified diagnostic in its own error type.
			assert!(
				error.contains("billing.ChannelAttachment.object") && error.contains("auth.User"),
				"{error}"
			);
		}
	}

	#[cfg(feature = "complete")]
	#[rstest]
	#[case(false)]
	#[case(true)]
	#[serial(global_registry)]
	fn linked_targets_are_exact_in_either_order(#[case] reverse: bool) {
		use app_b::User as AuthUser;
		use reinhardt::db::{migrations::model_registry::ModelMetadata, orm::Model};
		use reinhardt_apps::registry::{get_reverse_relations_for_model, reset_global_registry};

		struct Restore(Vec<ModelMetadata>);
		impl Drop for Restore {
			fn drop(&mut self) {
				reset_global_registry();
				global_registry().clear();
				for model in self.0.drain(..) {
					global_registry().register_model(model);
				}
			}
		}

		// Arrange
		let registry = global_registry();
		assert_eq!(AuthUser::app_label(), "auth");
		assert_eq!(ChannelAttachment::app_label(), "billing");
		let mut saved = Restore(registry.try_get_models().unwrap());
		assert_eq!(saved.0.len(), 3);
		saved.0.sort_by_key(|m| m.table_name.clone());
		if reverse {
			saved.0.reverse();
		}
		registry.clear();
		for model in &saved.0 {
			registry.register_model(model.clone());
		}

		// Act
		let apps = Apps::new(vec!["auth".into(), "billing".into()]);
		apps.populate().unwrap();
		let mut names: Vec<_> = get_reverse_relations_for_model("auth.User")
			.into_iter()
			.map(|r| (r.accessor_name, r.related_model, r.through_field))
			.collect();
		names.sort();

		// Assert
		assert!(apps.is_ready());
		assert!(registry.find_model_by_name("User").is_none());
		assert!(get_reverse_relations_for_model("billing.User").is_empty());
		assert_eq!(
			names,
			[
				(
					"billing_channel_attachment_object_set".into(),
					"billing.ChannelAttachment",
					"object"
				),
				(
					"billing_channel_attachment_wav_object_set".into(),
					"billing.ChannelAttachment",
					"wav_object"
				),
			]
		);
		let reverse = get_reverse_relations_for_model("billing.ChannelAttachment");
		assert!(
			reverse
				.iter()
				.any(|r| r.related_model == "auth.User" && r.through_field == "attachment")
		);
	}
}
