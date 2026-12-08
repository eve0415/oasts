//! `fixtures/petstore-equivalence-2.0` is the Swagger 2.0 form of `fixtures/petstore-3.0`: it converts to that document and generates the same output, apart from naming each source in the document as written.

use serde_json::Value;

use crate::diag::{Diagnostic, Severity};
use crate::emit::GeneratedFile;
use crate::swagger2::pointer_map::PointerMap;
use crate::swagger2::tests::converted;
use crate::swagger2::tests::fixtures::{compile_fixture, document};

const TWIN: &str = "petstore-equivalence-2.0";
const OPENAPI: &str = "petstore-3.0";
const SOURCE_PREFIX: &str = "workspace/openapi.yaml#";

/// The configs of `fixtures/petstore-3.0`, which the twin copies verbatim.
pub(super) const CONFIGS: [&str; 7] = [
    "oasts.yaml",
    "oasts-client.yaml",
    "oasts-msw.yaml",
    "oasts-tanstack.yaml",
    "oasts-validators.yaml",
    "oasts-zod.yaml",
    "oasts-zod-mini.yaml",
];

fn twin_map() -> PointerMap {
    converted(document(TWIN)).reverse
}

#[test]
fn the_twin_converts_to_the_openapi_petstore() {
    let mut expected = document(OPENAPI);
    expected["openapi"] = Value::from("3.0.4");

    let conversion = converted(document(TWIN));

    assert_eq!(conversion.value, expected);
    assert!(conversion.diagnostics.is_empty());
    let origin = |pointer: &str| conversion.reverse.origin(pointer).into_owned();
    assert_eq!(
        origin("/paths/~1pets/post/requestBody/content/application~1json/schema"),
        "/paths/~1pets/post/parameters/0/schema"
    );
    assert_eq!(
        origin("/paths/~1pets/post/requestBody"),
        "/paths/~1pets/post/parameters/0"
    );
    assert_eq!(origin("/components/schemas/Pet"), "/definitions/Pet");
}

/// `text` with each pointer that follows `marker` and runs to `end` replaced by its origin in the twin.
fn map_pointers(text: &str, marker: &str, end: char, map: &PointerMap) -> String {
    let mut mapped = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(marker) {
        let (before, after) = rest.split_at(start + marker.len());
        mapped.push_str(before);
        let length = after.find(end).unwrap_or(after.len());
        let (pointer, tail) = after.split_at(length);
        mapped.push_str(&map.origin(pointer));
        rest = tail;
    }
    mapped.push_str(rest);
    mapped
}

/// A file of the OpenAPI petstore's output as the twin's output would read: no source digest, and every source pointer mapped to the twin's node.
fn as_written(file: &GeneratedFile, map: &PointerMap) -> GeneratedFile {
    let content = file
        .content
        .split_inclusive('\n')
        .filter(|line| !line.starts_with("// Source digest: "))
        .map(|line| match line.strip_prefix("// Source: ") {
            Some(source) => format!(
                "// Source: {}",
                map_pointers(source, SOURCE_PREFIX, '\n', map)
            ),
            None => map_pointers(line, "jsonPointer: \"", '"', map),
        })
        .collect();
    GeneratedFile {
        relative_path: file.relative_path.clone(),
        content,
    }
}

fn without_digest(file: &GeneratedFile) -> GeneratedFile {
    GeneratedFile {
        relative_path: file.relative_path.clone(),
        content: file
            .content
            .split_inclusive('\n')
            .filter(|line| !line.starts_with("// Source digest: "))
            .collect(),
    }
}

/// What a diagnostic reports, with its pointer passed through `map`.
fn report(
    diagnostic: &Diagnostic,
    map: Option<&PointerMap>,
) -> (
    &'static str,
    Severity,
    String,
    Option<String>,
    Option<String>,
) {
    let pointer = diagnostic.json_pointer.as_deref().map(|pointer| match map {
        Some(map) => map.origin(pointer).into_owned(),
        None => pointer.to_owned(),
    });
    (
        diagnostic.code,
        diagnostic.severity,
        diagnostic.message.clone(),
        diagnostic.source_id.as_deref().map(str::to_owned),
        pointer,
    )
}

#[test]
fn the_twin_generates_the_openapi_petstore_output_under_every_config() {
    let map = twin_map();
    for config in CONFIGS {
        let (twin_files, twin_diagnostics) = compile_fixture(TWIN, config);
        let (openapi_files, openapi_diagnostics) = compile_fixture(OPENAPI, config);

        let twin = twin_files.iter().map(without_digest).collect::<Vec<_>>();
        let openapi = openapi_files
            .iter()
            .map(|file| as_written(file, &map))
            .collect::<Vec<_>>();
        assert_eq!(
            twin.iter()
                .map(|file| &file.relative_path)
                .collect::<Vec<_>>(),
            openapi
                .iter()
                .map(|file| &file.relative_path)
                .collect::<Vec<_>>(),
            "{config}"
        );
        for (twin, openapi) in twin.iter().zip(&openapi) {
            assert_eq!(
                twin.content, openapi.content,
                "{config}: {}",
                twin.relative_path
            );
        }
        assert_eq!(
            twin_diagnostics
                .iter()
                .map(|diagnostic| report(diagnostic, None))
                .collect::<Vec<_>>(),
            openapi_diagnostics
                .iter()
                .map(|diagnostic| report(diagnostic, Some(&map)))
                .collect::<Vec<_>>(),
            "{config}"
        );
        // A pointer left as the converted tree reads it would match on both sides of the comparison above, so the twin's own output must name none.
        for file in &twin {
            for converted_only in ["/components/schemas/", "/requestBody"] {
                assert!(
                    !file.content.contains(converted_only),
                    "{config}: {} names {converted_only}",
                    file.relative_path
                );
            }
        }
    }
}
