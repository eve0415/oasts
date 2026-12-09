//! `fixtures/swagger2-showcase-2.0` compiles through the public pipeline with only the warnings it is built to draw, each at the Swagger 2.0 node the user wrote, and its generated sources and naming overrides speak in the same pointers.

use std::fs;

use oasts_core::config::{load_config, load_config_from_json};
use oasts_core::diag::{Diagnostic, DiagnosticSink, Severity};
use oasts_core::emit::GeneratedFile;
use oasts_core::inputs::InputRecorder;
use oasts_core::pipeline::compile;
use oasts_core::source::FetcherHandle;
use serde_json::json;
use tempfile::TempDir;

mod common;

use common::workspace_root;

/// The warnings the showcase draws under every config, in reporting order, which is the order of the nodes in the file.
const CONVERSION_WARNINGS: [(&str, &str); 11] = [
    ("OASTS2321", "/paths/~1pets/get/produces/1"),
    ("OASTS2322", "/paths/~1pets/get/produces/2"),
    (
        "OASTS2311",
        "/paths/~1pets/get/parameters/6/collectionFormat",
    ),
    (
        "OASTS2311",
        "/paths/~1pets/get/parameters/7/items/collectionFormat",
    ),
    (
        "OASTS2311",
        "/paths/~1pets/get/responses/200/headers/X-Page-Tags/collectionFormat",
    ),
    (
        "OASTS2311",
        "/paths/~1pets~1{petId}~1photo/post/parameters/3/collectionFormat",
    ),
    (
        "OASTS2311",
        "/paths/~1searches/post/parameters/4/collectionFormat",
    ),
    ("OASTS2322", "/paths/~1reports/get/produces/1"),
    ("OASTS2222", "/definitions/Pet/discriminator"),
    ("OASTS2331", "/definitions/Pet/properties/extra/type"),
    ("OASTS2332", "/definitions/Pet/properties/position/items"),
];

/// The client's warnings beyond those: one per parameter the conversion made caller-serialized.
const CLIENT_WARNINGS: [(&str, &str); 2] = [
    ("OASTS5006", "/paths/~1pets/get/parameters/6"),
    ("OASTS5006", "/paths/~1pets/get/parameters/7"),
];

fn fixture() -> std::path::PathBuf {
    workspace_root().join("fixtures/swagger2-showcase-2.0")
}

/// Compiles the fixture under one of its configs, in place.
fn compile_with(config: &str) -> (Vec<GeneratedFile>, Vec<Diagnostic>) {
    let directory = fixture();
    let workspace =
        load_config(Some(&directory.join(config)), &directory).expect("fixture config loads");
    compile_spec(&workspace)
}

fn compile_spec(
    workspace: &oasts_core::config::ResolvedWorkspace,
) -> (Vec<GeneratedFile>, Vec<Diagnostic>) {
    let [spec] = workspace.specs.as_slice() else {
        panic!("the config declares one spec");
    };
    let mut sink = DiagnosticSink::new();
    let files = compile(
        &spec.config,
        FetcherHandle::None,
        true,
        &mut InputRecorder::off(),
        &mut sink,
    )
    .unwrap_or_default();
    (files, sink.into_sorted_vec())
}

fn reported(diagnostics: &[Diagnostic]) -> Vec<(&str, Severity, Option<&str>)> {
    diagnostics
        .iter()
        .map(|diagnostic| {
            (
                diagnostic.code,
                diagnostic.severity,
                diagnostic.json_pointer.as_deref(),
            )
        })
        .collect()
}

fn warnings(
    entries: &[(&'static str, &'static str)],
) -> Vec<(&'static str, Severity, Option<&'static str>)> {
    entries
        .iter()
        .map(|&(code, pointer)| (code, Severity::Warning, Some(pointer)))
        .collect()
}

#[test]
fn the_types_config_draws_only_the_conversion_warnings() {
    let (files, diagnostics) = compile_with("oasts.yaml");

    assert!(!files.is_empty());
    assert_eq!(reported(&diagnostics), warnings(&CONVERSION_WARNINGS));
}

#[test]
fn the_client_config_adds_one_caller_serialized_warning_per_converted_parameter() {
    let (files, diagnostics) = compile_with("oasts-client.yaml");

    assert!(!files.is_empty());
    // Each is reported at its parameter, so just before the conversion warning inside that parameter.
    let mut expected = warnings(&CONVERSION_WARNINGS);
    expected.insert(3, warnings(&CLIENT_WARNINGS)[1]);
    expected.insert(2, warnings(&CLIENT_WARNINGS)[0]);
    assert_eq!(reported(&diagnostics), expected);
}

#[test]
fn generated_sources_name_the_definitions_as_written() {
    let (files, _) = compile_with("oasts.yaml");

    let pet = files
        .iter()
        .find(|file| file.relative_path == "types/components/pet.ts")
        .expect("the Pet component is emitted");
    assert_eq!(
        pet.content
            .lines()
            .filter(|line| line.starts_with("// Source: "))
            .collect::<Vec<_>>(),
        [
            "// Source: workspace/openapi.yaml#/definitions/Pet",
            "// Source: workspace/openapi.yaml#/definitions/Pet",
        ]
    );
}

/// The fixture compiled under the types config with one `schemasBySource` entry.
fn compile_with_source_override(key: &str) -> (Vec<GeneratedFile>, Vec<Diagnostic>) {
    let temp = TempDir::new().expect("temp directory");
    fs::copy(
        fixture().join("openapi.yaml"),
        temp.path().join("openapi.yaml"),
    )
    .expect("the fixture copies");
    let config = json!({
        "schemaVersion": 1,
        "input": { "path": "./openapi.yaml" },
        "output": "./generated",
        "naming": { "overrides": { "schemasBySource": { key: "Keeper" } } },
    });
    let config_path = temp.path().join("oasts.json");
    let workspace = load_config_from_json(
        &config_path,
        &serde_json::to_vec(&config).expect("the config serializes"),
    )
    .expect("the config loads");
    compile_spec(&workspace)
}

fn paths(files: &[GeneratedFile]) -> Vec<&str> {
    files
        .iter()
        .map(|file| file.relative_path.as_str())
        .filter(|path| path.starts_with("types/components/"))
        .collect()
}

#[test]
fn a_source_override_matches_the_definition_pointer_and_not_the_converted_one() {
    let (files, diagnostics) =
        compile_with_source_override("workspace/openapi.yaml#/definitions/Owner");
    assert_eq!(reported(&diagnostics), warnings(&CONVERSION_WARNINGS));
    assert_eq!(
        paths(&files),
        [
            "types/components/cat.ts",
            "types/components/deletereason.ts",
            "types/components/error.ts",
            "types/components/keeper.ts",
            "types/components/pet.ts",
            "types/components/photo.ts",
            "types/components/report.ts",
        ]
    );

    let (_, diagnostics) =
        compile_with_source_override("workspace/openapi.yaml#/components/schemas/Owner");
    let unmatched = diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.code == "OASTS0202")
        .map(|diagnostic| {
            (
                diagnostic.severity,
                diagnostic.message.as_str(),
                diagnostic.json_pointer.as_deref(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        unmatched,
        [(
            Severity::Error,
            "naming override key 'workspace/openapi.yaml#/components/schemas/Owner' matches no schema in the document",
            Some(
                "/naming/overrides/schemasBySource/workspace~1openapi.yaml#~1components~1schemas~1Owner"
            ),
        )]
    );
}
