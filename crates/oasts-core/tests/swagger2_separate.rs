//! `fixtures/petstore-separate-2.0`, the official Swagger 2.0 example split across files, compiles through the public pipeline with its schemas named by the documents that hold them and its referenced parameters converted as Swagger 2.0.

use oasts_core::config::load_config;
use oasts_core::diag::{Diagnostic, DiagnosticSink, Severity};
use oasts_core::emit::GeneratedFile;
use oasts_core::inputs::InputRecorder;
use oasts_core::pipeline::compile;
use oasts_core::source::FetcherHandle;

mod common;

use common::workspace_root;

/// Compiles the fixture under one of its configs, in place.
fn compile_with(config: &str) -> (Vec<GeneratedFile>, Vec<Diagnostic>) {
    let directory = workspace_root().join("fixtures/petstore-separate-2.0");
    let workspace =
        load_config(Some(&directory.join(config)), &directory).expect("fixture config loads");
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

fn file<'a>(files: &'a [GeneratedFile], path: &str) -> &'a str {
    files
        .iter()
        .find(|file| file.relative_path == path)
        .map(|file| file.content.as_str())
        .unwrap_or_else(|| panic!("{path} is emitted"))
}

/// A diagnostic as `(code, severity, message, source id, pointer)`.
type Reported<'a> = (&'a str, Severity, &'a str, Option<&'a str>, Option<&'a str>);

fn reported(diagnostics: &[Diagnostic]) -> Vec<Reported<'_>> {
    diagnostics
        .iter()
        .map(|diagnostic| {
            (
                diagnostic.code,
                diagnostic.severity,
                diagnostic.message.as_str(),
                diagnostic.source_id.as_deref(),
                diagnostic.json_pointer.as_deref(),
            )
        })
        .collect()
}

/// `NewPet.yaml` requires `name` in an `allOf` branch whose own `properties` lack it, which an OpenAPI 3.0 document holding the same schema reports too.
const NEW_PET_REQUIRED: Reported<'static> = (
    "OASTS2203",
    Severity::Warning,
    "required lists property 'name' that is not defined in properties",
    Some("workspace/spec/NewPet.yaml"),
    Some("/allOf/1/required"),
);

#[test]
fn both_configs_report_only_the_example_s_own_required_warning() {
    for config in ["oasts.yaml", "oasts-client.yaml"] {
        let (files, diagnostics) = compile_with(config);

        assert!(!files.is_empty(), "{config}");
        assert_eq!(reported(&diagnostics), [NEW_PET_REQUIRED], "{config}");
    }
}

#[test]
fn each_schema_names_the_document_that_holds_it() {
    for config in ["oasts.yaml", "oasts-client.yaml"] {
        let (files, _) = compile_with(config);

        let sources = [
            "types/components/error.ts",
            "types/components/newpet.ts",
            "types/components/pet.ts",
        ]
        .map(|path| {
            (
                path,
                file(&files, path)
                    .lines()
                    .filter(|line| line.starts_with("// Source: "))
                    .collect::<Vec<_>>(),
            )
        });
        assert_eq!(
            sources,
            [
                (
                    "types/components/error.ts",
                    vec!["// Source: workspace/common/Error.yaml#"]
                ),
                (
                    "types/components/newpet.ts",
                    vec!["// Source: workspace/spec/NewPet.yaml#"]
                ),
                (
                    "types/components/pet.ts",
                    vec!["// Source: workspace/spec/Pet.yaml#"]
                ),
            ],
            "{config}"
        );
    }
}

#[test]
fn a_referenced_csv_query_array_is_sent_unexploded() {
    let (files, _) = compile_with("oasts-client.yaml");

    let params = file(&files, "client/operations/findpets.ts")
        .lines()
        .filter(|line| line.trim_start().starts_with("{ name: "))
        .collect::<Vec<_>>();
    assert_eq!(
        params,
        [
            r#"    { name: "tags", location: "query", required: false, serialize: serializeQueryForm, allowReserved: false },"#,
            r#"    { name: "limit", location: "query", required: false, serialize: serializeQueryFormExplode, allowReserved: false },"#,
        ]
    );
}

#[test]
fn an_operation_id_with_spaces_names_the_operation_in_camel_case() {
    let (files, _) = compile_with("oasts-client.yaml");

    // Each client operation file with the operationId its descriptor sends and the functions it exports.
    let named = files
        .iter()
        .filter(|file| file.relative_path.starts_with("client/operations/"))
        .map(|file| {
            let names = file
                .content
                .lines()
                .filter_map(|line| {
                    line.strip_prefix("  operationId: ").or_else(|| {
                        line.strip_prefix("export async function ")?
                            .split_once('<')
                            .map(|(name, _)| name)
                    })
                })
                .collect::<Vec<_>>();
            (file.relative_path.as_str(), names)
        })
        .collect::<Vec<_>>();
    assert_eq!(
        named,
        [
            (
                "client/operations/addpet.ts",
                vec![r#""addPet","#, "addPet", "addPetOrThrow"]
            ),
            (
                "client/operations/deletepet.ts",
                vec![r#""deletePet","#, "deletePet", "deletePetOrThrow"]
            ),
            (
                "client/operations/find-pet-by-id.ts",
                vec![r#""find pet by id","#, "findPetById", "findPetByIdOrThrow"]
            ),
            (
                "client/operations/findpets.ts",
                vec![r#""findPets","#, "findPets", "findPetsOrThrow"]
            ),
        ]
    );
}
