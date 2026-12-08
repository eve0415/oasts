//! The Swagger 2.0 fixtures under `fixtures/`, converted and compiled as the CLI reads them.

use std::path::PathBuf;

use serde_json::Value;

use crate::config::load_single;
use crate::diag::{Diagnostic, DiagnosticSink};
use crate::emit::GeneratedFile;
use crate::inputs::InputRecorder;
use crate::pipeline::compile;
use crate::source::FetcherHandle;
use crate::swagger2::tests::converted;
use crate::yaml::parse_yaml_value;

pub(super) fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures")
        .join(name)
}

/// The fixture's `openapi.yaml`, parsed with its key order kept.
pub(super) fn document(name: &str) -> Value {
    let text = std::fs::read_to_string(fixture(name).join("openapi.yaml"))
        .expect("the fixture document is readable");
    parse_yaml_value(&text).expect("the fixture document is valid YAML")
}

/// The files and diagnostics of one compile of the fixture under one of its configs.
pub(super) fn compile_fixture(name: &str, config: &str) -> (Vec<GeneratedFile>, Vec<Diagnostic>) {
    let directory = fixture(name);
    let config = load_single(Some(&directory.join(config)), &directory).expect("fixture config");
    let mut sink = DiagnosticSink::new();
    let files = compile(
        &config,
        FetcherHandle::None,
        true,
        &mut InputRecorder::off(),
        &mut sink,
    )
    .unwrap_or_else(|| panic!("{name}: {:#?}", sink.as_slice()));
    (files, sink.into_sorted_vec())
}

#[test]
fn swagger_fixtures_convert_and_compile_byte_identically_twice() {
    for (name, configs) in [
        (
            "petstore-2.0",
            ["oasts.yaml", "oasts-client.yaml"].as_slice(),
        ),
        (
            "petstore-equivalence-2.0",
            super::equivalence::CONFIGS.as_slice(),
        ),
    ] {
        let document = document(name);
        let first = converted(document.clone());
        let second = converted(document);
        assert_eq!(
            serde_json::to_string(&first.value).expect("serializes"),
            serde_json::to_string(&second.value).expect("serializes"),
            "{name}"
        );
        assert_eq!(first.reverse, second.reverse, "{name}");
        for config in configs {
            let first = compile_fixture(name, config);
            assert!(!first.0.is_empty(), "{name} {config}");
            assert_eq!(first, compile_fixture(name, config), "{name} {config}");
        }
    }
}
