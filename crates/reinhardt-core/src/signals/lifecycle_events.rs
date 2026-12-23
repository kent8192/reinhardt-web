//! Model class and migration lifecycle events

use super::core::SignalName;
use super::registry::get_signal;
use super::signal::Signal;

// ========================================
// Migration lifecycle events
// ========================================

/// Pre-migrate signal - sent before running migrations
#[derive(Debug, Clone)]
pub struct MigrationEvent {
	/// Name of the application being migrated.
	pub app_name: String,
	/// Name of the migration being applied.
	pub migration_name: String,
	/// Ordered list of migration steps in the plan.
	pub plan: Vec<String>,
}

impl MigrationEvent {
	/// Creates a new migration event for the given app and migration.
	pub fn new(app_name: impl Into<String>, migration_name: impl Into<String>) -> Self {
		Self {
			app_name: app_name.into(),
			migration_name: migration_name.into(),
			plan: Vec::new(),
		}
	}

	/// Sets the migration plan steps.
	pub fn with_plan(mut self, plan: Vec<String>) -> Self {
		self.plan = plan;
		self
	}
}

/// Returns the pre-migrate signal.
pub fn pre_migrate() -> Signal<MigrationEvent> {
	get_signal::<MigrationEvent>(SignalName::PRE_MIGRATE)
}

/// Post-migrate signal - sent after running migrations
pub fn post_migrate() -> Signal<MigrationEvent> {
	get_signal::<MigrationEvent>(SignalName::POST_MIGRATE)
}

/// Class prepared signal - sent when a model class is prepared
#[derive(Debug, Clone)]
pub struct ClassPreparedEvent {
	/// Name of the model class that was prepared.
	pub model_name: String,
	/// Application label the model belongs to.
	pub app_label: String,
}

impl ClassPreparedEvent {
	/// Creates a new class-prepared event.
	pub fn new(model_name: impl Into<String>, app_label: impl Into<String>) -> Self {
		Self {
			model_name: model_name.into(),
			app_label: app_label.into(),
		}
	}
}

/// Returns the class-prepared signal.
pub fn class_prepared() -> Signal<ClassPreparedEvent> {
	get_signal::<ClassPreparedEvent>(SignalName::CLASS_PREPARED)
}
