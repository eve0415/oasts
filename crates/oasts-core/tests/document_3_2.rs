//! `fixtures/document-3.2` compiles through the public pipeline with only the diagnostic it is built to draw, and its Example Objects reach TSDoc in the form each one was written.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use oasts_core::config::load_config;
use oasts_core::diag::{DiagnosticSink, Severity};
use oasts_core::inputs::InputRecorder;
use oasts_core::pipeline::compile;
use oasts_core::source::FetcherHandle;
use tempfile::TempDir;

mod common;

use common::workspace_root;

/// The `@example` blocks of the `listPets` operation: a `dataValue`, then a named example given as `$ref` and resolved.
const LIST_PETS_EXAMPLES: &str = concat!(
    " * @example\n",
    " * Source: response 200 data (application/json)\n",
    " * \n",
    " * ```json\n",
    " * [\n",
    " *   {\n",
    " *     \"id\": 1,\n",
    " *     \"name\": \"Rex\"\n",
    " *   }\n",
    " * ]\n",
    " * ```\n",
    " * \n",
    " * @example\n",
    " * Source: response 200 referenced (application/json)\n",
    " * \n",
    " * ```json\n",
    " * [\n",
    " *   {\n",
    " *     \"id\": 4,\n",
    " *     \"name\": \"Luna\"\n",
    " *   }\n",
    " * ]\n",
    " * ```\n",
    " */\n",
);

/// The `@example` blocks of the `createPet` operation: a `serializedValue` shown as written, then an example carrying both forms shown by its `dataValue`.
const CREATE_PET_EXAMPLES: &str = concat!(
    " * @example\n",
    " * Source: request body serialized (application/x-www-form-urlencoded)\n",
    " * \n",
    " * ```text\n",
    " * id=2&name=Fido%20Jr\n",
    " * ```\n",
    " * \n",
    " * @example\n",
    " * Source: request body both (application/json)\n",
    " * \n",
    " * ```json\n",
    " * {\n",
    " *   \"id\": 3,\n",
    " *   \"name\": \"Spot\"\n",
    " * }\n",
    " * ```\n",
    " */\n",
);

#[test]
fn document_fixture_compiles_with_its_examples_in_tsdoc() {
    let temp = TempDir::new().expect("temp directory");
    let directory = temp.path().join("document-3.2");
    copy_tree(&workspace_root().join("fixtures/document-3.2"), &directory);
    let workspace =
        load_config(Some(&directory.join("oasts.yaml")), &directory).expect("fixture config loads");
    let [spec] = workspace.specs.as_slice() else {
        panic!("the fixture config declares one spec");
    };
    let mut sink = DiagnosticSink::new();
    let files = compile(
        &spec.config,
        FetcherHandle::None,
        true,
        &mut InputRecorder::off(),
        &mut sink,
    )
    .expect("fixture compiles");

    let reported = sink
        .as_slice()
        .iter()
        .map(|diagnostic| {
            (
                diagnostic.code,
                diagnostic.severity,
                diagnostic.json_pointer.as_deref(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        reported,
        [(
            "OASTS2206",
            Severity::Warning,
            Some("/components/schemas/LegacyName/$schema")
        )]
    );

    let files = files
        .into_iter()
        .map(|file| (file.relative_path, file.content))
        .collect::<BTreeMap<_, _>>();
    let file = |path: &str| {
        files
            .get(path)
            .unwrap_or_else(|| panic!("{path} is emitted: {:?}", files.keys()))
    };
    // Each operation's request and response alias carry the operation's TSDoc.
    assert_eq!(
        file("types/operations/listpets.ts")
            .matches(LIST_PETS_EXAMPLES)
            .count(),
        2
    );
    assert_eq!(
        file("types/operations/createpet.ts")
            .matches(CREATE_PET_EXAMPLES)
            .count(),
        2
    );
    // The relative server URL is emitted as written: `$self` is the document's identity and never the base of an API URL.
    assert!(
        file("client/operations/listpets.ts")
            .contains("servers: [{ url: \"./v1\", variables: [] }]"),
    );
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("destination directory");
    for entry in fs::read_dir(from).expect("fixture directory is readable") {
        let entry = entry.expect("fixture entry is readable");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("entry type").is_dir() {
            if entry.file_name() != "generated" {
                copy_tree(&entry.path(), &target);
            }
        } else {
            fs::copy(entry.path(), target).expect("fixture file copies");
        }
    }
}
