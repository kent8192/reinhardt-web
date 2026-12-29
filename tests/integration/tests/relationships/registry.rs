use reinhardt_db::migrations::{
	SequenceDefinition,
	model_registry::{ModelMetadata, global_registry},
};

pub(crate) struct ModelRegistryGuard {
	pub previous: Vec<ModelMetadata>,
	previous_sequences: Vec<SequenceDefinition>,
}

impl ModelRegistryGuard {
	pub(crate) fn snapshot() -> Self {
		let previous = global_registry().get_models();
		let previous_sequences = global_registry()
			.try_get_sequences()
			.unwrap()
			.into_values()
			.collect();
		Self {
			previous,
			previous_sequences,
		}
	}
}

impl Drop for ModelRegistryGuard {
	fn drop(&mut self) {
		global_registry().clear();
		for metadata in &self.previous {
			global_registry().register_model(metadata.clone());
		}
		for sequence in &self.previous_sequences {
			global_registry()
				.register_sequence(sequence.clone())
				.unwrap();
		}
	}
}
