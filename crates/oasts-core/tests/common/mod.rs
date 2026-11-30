//! Helpers shared by the integration tests.

use std::path::{Path, PathBuf};

/// The repository root, two levels above this crate.
pub fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("oasts-core is inside the workspace crates directory")
        .to_owned()
}
