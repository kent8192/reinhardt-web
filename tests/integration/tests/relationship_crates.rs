//! Keep the model crates outside the workspace so feature unification cannot mask a dependency.

use rstest::rstest;
use std::{path::Path, process::Command};

#[rstest]
fn database_only_crates_compile_in_isolation_then_link() {
	// Arrange
	let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/relationships");
	let exe = std::env::current_exe().unwrap();
	let target = exe.ancestors().nth(3).unwrap();

	// Act
	for args in [
		&["build", "-p", "app_a"][..],
		&["build", "-p", "app_b"],
		&["test", "-p", "linked", "--lib"],
		&["test", "-p", "linked", "--lib", "--features", "complete"],
	] {
		let output = Command::new(env!("CARGO"))
			.current_dir(&fixture)
			.args(args)
			.arg("--target-dir")
			.arg(target)
			.output()
			.unwrap();

		// Assert
		assert!(
			output.status.success(),
			"{args:?}\n{}\n{}",
			String::from_utf8_lossy(&output.stdout),
			String::from_utf8_lossy(&output.stderr)
		);
	}
}
