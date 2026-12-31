#[path = "registry.rs"]
mod registry;
pub(crate) use registry::ModelRegistryGuard;

use reinhardt_db::migrations::global_registry;
use rstest::fixture;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

impl ModelRegistryGuard {
	pub(crate) fn clear() -> Self {
		let previous = Self::snapshot();
		global_registry().clear();
		previous
	}
}

pub(crate) struct ProjectDirGuard {
	previous: PathBuf,
}

impl ProjectDirGuard {
	pub(crate) fn enter(path: &Path) -> Self {
		let previous = std::env::current_dir().expect("current directory should be readable");
		std::env::set_current_dir(path).expect("temporary project should be enterable");
		Self { previous }
	}
}

impl Drop for ProjectDirGuard {
	fn drop(&mut self) {
		std::env::set_current_dir(&self.previous).expect("working directory should be restored");
	}
}

#[fixture]
pub(crate) fn project() -> TempDir {
	let project = TempDir::new_in("/tmp").expect("temporary project should be created");
	std::fs::create_dir_all(project.path().join("src/bin")).expect("src/bin should be created");
	std::fs::write(project.path().join("src/bin/manage.rs"), "fn main() {}\n")
		.expect("manage.rs should be written");
	project
}
