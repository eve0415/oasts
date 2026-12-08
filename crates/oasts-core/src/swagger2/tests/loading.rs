//! The loader detects a Swagger 2.0 entry, reads it as its OpenAPI 3.0 tree, and reports what it finds there at the 2.0 nodes the user wrote; referenced documents are read as written.

use std::fs;
use std::sync::Arc;

use sha2::{Digest, Sha256};
use tempfile::TempDir;

use crate::config::load_single;
use crate::diag::{Diagnostic, DiagnosticSink, Severity};
use crate::inputs::InputRecorder;
use crate::ir::OasVersion;
use crate::loader::{DocumentGraph, DocumentOrigin, load_graph};

const ENTRY: &str = "workspace/entry.yaml";

/// Loads the first of `files` as the entry from a workspace holding them all, returning the graph and every diagnostic in the order the loader reported them.
fn load(files: &[(&str, &str)]) -> (Option<DocumentGraph>, Vec<Diagnostic>) {
    let directory = TempDir::new().expect("a temporary directory");
    let workspace = directory.path().join("workspace");
    fs::create_dir_all(&workspace).expect("the workspace directory");
    for (name, contents) in files {
        fs::write(workspace.join(name), contents).expect("the document is written");
    }
    let config_path = directory.path().join("oasts.yaml");
    fs::write(
        &config_path,
        format!(
            "schemaVersion: 1\nworkspaceRoot: workspace\ninput: {{ path: {} }}\noutput: generated\n",
            files[0].0
        ),
    )
    .expect("the config is written");
    let config = load_single(Some(&config_path), directory.path()).expect("the config resolves");
    let mut sink = DiagnosticSink::new();
    let graph = load_graph(&config, &mut InputRecorder::off(), &mut sink);
    (graph, sink.as_slice().to_vec())
}

/// A diagnostic as code, severity, message, source and pointer.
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

fn is_converted(graph: &DocumentGraph) -> bool {
    matches!(graph.entry().origin, DocumentOrigin::Swagger2(_))
}

#[test]
fn an_entry_declaring_swagger_2_0_is_read_as_its_openapi_3_0_tree() {
    let raw = "swagger: '2.0'\ninfo: {title: t, version: '1'}\npaths: {}\ndefinitions:\n  A: {type: string, x-nullable: true}\n";
    let (graph, diagnostics) = load(&[("entry.yaml", raw)]);
    let graph = graph.expect("the converted entry loads");

    assert!(diagnostics.is_empty());
    let entry = graph.entry();
    assert_eq!(
        serde_json::to_string(&entry.value).expect("serializes"),
        r#"{"openapi":"3.0.4","info":{"title":"t","version":"1"},"paths":{},"components":{"schemas":{"A":{"type":"string","nullable":true}}}}"#
    );
    assert_eq!(entry.oas_version, Some(OasVersion::V3_0));
    // The digest stays the one of the bytes as written.
    assert_eq!(entry.sha256, <[u8; 32]>::from(Sha256::digest(raw)));
    let origins = graph.origin_pointers();
    assert_eq!(
        origins.keys().map(AsRef::as_ref).collect::<Vec<&str>>(),
        [ENTRY]
    );
    assert_eq!(
        origins[ENTRY].origin("/components/schemas/A/nullable"),
        "/definitions/A/x-nullable"
    );
    // Every stage shares the document's map rather than a copy of it.
    let DocumentOrigin::Swagger2(origin) = &entry.origin else {
        panic!("the entry is converted");
    };
    assert!(Arc::ptr_eq(&origins[ENTRY], &origin.reverse));
}

#[test]
fn an_entry_without_a_swagger_declaration_is_read_as_written() {
    let cases = [
        // No `swagger` member.
        "openapi: 3.0.3\ninfo: {title: t, version: '1'}\npaths: {}\n",
        // A schema-shaped `swagger` member beside `openapi` declares nothing.
        "openapi: 3.0.3\ninfo: {title: t, version: '1'}\npaths: {}\nswagger: {type: object}\n",
        "openapi: 3.0.3\ninfo: {title: t, version: '1'}\npaths: {}\nswagger: true\n",
        // Without `openapi`, the parser reports the missing field as it does today.
        "swagger: {type: object}\ninfo: {title: t, version: '1'}\npaths: {}\n",
        // A root that is not an object has no members at all.
        "- swagger: '2.0'\n",
    ];

    for raw in cases {
        let (graph, diagnostics) = load(&[("entry.yaml", raw)]);
        let graph = graph.expect("the entry loads as written");
        assert!(diagnostics.is_empty(), "{raw}");
        assert!(!is_converted(&graph), "{raw}");
        assert!(graph.origin_pointers().is_empty(), "{raw}");
        assert_eq!(
            graph.entry().value,
            crate::yaml::parse_yaml_document_value(raw).expect("the case is valid YAML"),
            "{raw}"
        );
    }
}

#[test]
fn an_entry_declaring_another_swagger_version_is_refused_at_swagger() {
    let cases = [
        (
            "swagger: '1.2'\ninfo: {title: t, version: '1'}\n",
            "unsupported Swagger version '1.2'; expected the string '2.0'",
        ),
        (
            "swagger: 2.0\ninfo: {title: t, version: '1'}\n",
            "unsupported Swagger version 2.0; expected the string '2.0'",
        ),
        (
            "swagger: '3.0'\ninfo: {title: t, version: '1'}\n",
            "unsupported Swagger version '3.0'; expected the string '2.0'",
        ),
        (
            "swagger: '2.0'\nopenapi: 3.0.3\ninfo: {title: t, version: '1'}\n",
            "document declares both 'swagger' and 'openapi'; remove the one that does not name its version",
        ),
        (
            "openapi: {type: object}\nswagger: 7\n",
            "document declares both 'swagger' and 'openapi'; remove the one that does not name its version",
        ),
    ];

    for (raw, message) in cases {
        let (graph, diagnostics) = load(&[("entry.yaml", raw)]);
        assert!(graph.is_none(), "{raw}");
        assert_eq!(
            reported(&diagnostics),
            [(
                "OASTS2101",
                Severity::Error,
                message,
                Some(ENTRY),
                Some("/swagger")
            )],
            "{raw}"
        );
    }
}

#[test]
fn a_referenced_document_with_a_swagger_member_is_read_as_written() {
    let entry = "openapi: 3.0.3\ninfo: {title: t, version: '1'}\npaths: {}\ncomponents:\n  schemas:\n    Pet: {$ref: 'other.yaml#/definitions/X'}\n";
    let others = [
        "swagger: '2.0'\ninfo: {title: o, version: '1'}\npaths: {}\ndefinitions:\n  X: {type: string, x-nullable: true}\n",
        "swagger: '1.2'\ndefinitions:\n  X: {type: string}\n",
        "swagger: '2.0'\nopenapi: 3.0.3\ndefinitions:\n  X: {type: string}\n",
        "swagger: {type: object}\ndefinitions:\n  X: {type: string}\n",
    ];

    for other in others {
        let (graph, diagnostics) = load(&[("entry.yaml", entry), ("other.yaml", other)]);
        let graph = graph.expect("the reference into definitions resolves");
        assert!(diagnostics.is_empty(), "{other}");
        assert!(graph.origin_pointers().is_empty(), "{other}");
        let referenced = &graph.documents()[1];
        assert_eq!(referenced.source_id, "workspace/other.yaml");
        assert!(matches!(referenced.origin, DocumentOrigin::OpenApi));
        assert_eq!(
            referenced.value,
            crate::yaml::parse_yaml_document_value(other).expect("the case is valid YAML"),
            "{other}"
        );
    }
}

#[test]
fn a_reference_to_another_document_stops_the_load_with_only_that_error() {
    let (graph, diagnostics) = load(&[(
        "entry.yaml",
        "swagger: '2.0'
info: {title: t, version: '1'}
paths:
  /a:
    get:
      parameters:
        - {name: q, in: query, type: array, items: {type: string}, collectionFormat: tsv}
      responses: {'200': {description: ok}}
definitions:
  A: {$ref: 'other.yaml#/definitions/A'}
",
    )]);

    assert!(graph.is_none());
    assert_eq!(
        reported(&diagnostics),
        [(
            "OASTS9202",
            Severity::Error,
            "a $ref from a Swagger 2.0 document to another document is not supported yet; bundle the description into one document",
            Some(ENTRY),
            Some("/definitions/A/$ref"),
        )]
    );
}

#[test]
fn a_walk_error_inside_the_converted_tree_names_the_node_as_written() {
    let (graph, diagnostics) = load(&[(
        "entry.yaml",
        "swagger: '2.0'\ninfo: {title: t, version: '1'}\npaths: {}\ndefinitions:\n  A: {$ref: 5}\n",
    )]);

    assert!(graph.is_none());
    assert_eq!(
        reported(&diagnostics),
        [(
            "OASTS2004",
            Severity::Error,
            "$ref must be a string URI reference",
            Some(ENTRY),
            Some("/definitions/A/$ref"),
        )]
    );
}

#[test]
fn an_identifier_error_while_seating_the_entry_names_the_node_as_written() {
    let (graph, diagnostics) = load(&[(
        "entry.yaml",
        "swagger: '2.0'\ninfo: {title: t, version: '1'}\npaths: {}\ndefinitions:\n  A: {type: object, $anchor: 1}\n",
    )]);

    assert!(graph.is_none());
    assert_eq!(
        reported(&diagnostics),
        [(
            "OASTS2004",
            Severity::Error,
            "Schema Object $anchor must be a valid plain name",
            Some(ENTRY),
            Some("/definitions/A/$anchor"),
        )]
    );
}

#[test]
fn conversion_diagnostics_come_before_the_loader_warnings() {
    let (graph, diagnostics) = load(&[(
        "entry.yaml",
        "swagger: '2.0'
$self: https://example.com/api
info: {title: t, version: '1'}
paths: {}
definitions:
  A: {type: [string, integer]}
",
    )]);

    assert!(graph.is_some());
    assert_eq!(
        reported(&diagnostics),
        [
            (
                "OASTS2331",
                Severity::Warning,
                "schema type lists ['string', 'integer'], which OpenAPI 3.0 cannot express; the type is dropped",
                Some(ENTRY),
                Some("/definitions/A/type"),
            ),
            (
                "OASTS2201",
                Severity::Warning,
                "'$self' requires OpenAPI 3.2 and is ignored",
                Some(ENTRY),
                Some("/$self"),
            ),
        ]
    );
}

#[test]
fn a_loader_warning_without_a_pointer_is_kept_as_it_is() {
    let (graph, diagnostics) = load(&[(
        "entry.json",
        "swagger: '2.0'\ninfo: {title: t, version: '1'}\npaths: {}\n",
    )]);

    assert!(is_converted(&graph.expect("the entry loads")));
    assert_eq!(
        reported(&diagnostics),
        [(
            "OASTS2007",
            Severity::Warning,
            "document 'workspace/entry.json' has extension '.json' but parsed as YAML",
            Some("workspace/entry.json"),
            None,
        )]
    );
}

#[test]
fn a_parameter_chain_failing_past_its_first_hop_is_reported_where_it_fails() {
    let (graph, diagnostics) = load(&[(
        "entry.yaml",
        "swagger: '2.0'
info: {title: t, version: '1'}
paths:
  /p:
    get:
      parameters:
        - {name: b, in: body, schema: {}}
        - $ref: '#/parameters/Alias'
      responses: {'200': {description: ok}}
parameters:
  Alias: {$ref: '#/parameters/Missing'}
",
    )]);

    assert!(graph.is_some());
    assert_eq!(
        reported(&diagnostics),
        [(
            "OASTS2005",
            Severity::Error,
            "JSON Pointer '/parameters/Missing' does not resolve",
            Some(ENTRY),
            Some("/parameters/Missing"),
        )]
    );
}

#[test]
fn a_parameter_reference_cycle_through_a_shifted_index_is_a_cycle() {
    let (graph, diagnostics) = load(&[(
        "entry.yaml",
        "swagger: '2.0'
info: {title: t, version: '1'}
paths:
  /p:
    get:
      parameters:
        - {name: b, in: body, schema: {}}
        - $ref: '#/paths/~1p/get/parameters/1'
      responses: {'200': {description: ok}}
",
    )]);

    assert!(graph.is_none());
    assert_eq!(
        reported(&diagnostics),
        [(
            "OASTS2006",
            Severity::Error,
            "reference cycle passes through a non-schema OpenAPI position",
            Some(ENTRY),
            Some("/paths/~1p/get/parameters/1"),
        )]
    );
}

#[test]
fn a_load_that_stops_keeps_every_conversion_diagnostic_before_its_error() {
    let (graph, diagnostics) = load(&[(
        "entry.yaml",
        "swagger: '2.0'
info: {title: t, version: '1'}
paths:
  /p:
    get:
      parameters:
        - {name: ids, in: query, type: array, items: {type: string}, collectionFormat: bogus}
        - {name: f, in: query, type: file}
        - {name: b, in: body, schema: {}}
        - $ref: '#/paths/~1p/get/parameters/3'
      responses: {'200': {description: ok}}
",
    )]);

    assert!(graph.is_none());
    assert_eq!(
        reported(&diagnostics),
        [
            (
                "OASTS2102",
                Severity::Error,
                "parameter.collectionFormat must be csv, ssv, tsv, pipes, or multi",
                Some(ENTRY),
                Some("/paths/~1p/get/parameters/0/collectionFormat"),
            ),
            (
                "OASTS2102",
                Severity::Error,
                "parameter.type 'file' is allowed only on formData parameters; the parameter is ignored",
                Some(ENTRY),
                Some("/paths/~1p/get/parameters/1/type"),
            ),
            (
                "OASTS2006",
                Severity::Error,
                "reference cycle passes through a non-schema OpenAPI position",
                Some(ENTRY),
                Some("/paths/~1p/get/parameters/3"),
            ),
        ]
    );
}

#[test]
fn a_reference_to_nothing_is_reported_where_it_points_and_never_resolves_in_the_converted_tree() {
    let (graph, diagnostics) = load(&[(
        "entry.yaml",
        "swagger: '2.0'
info: {title: t, version: '1'}
paths:
  /p:
    post:
      parameters:
        - {name: b, in: body, schema: {$ref: '#/paths/~1p/post/parameters/1/x-k'}}
        - {name: q, in: query, type: string}
        - {name: h, in: header, type: string, x-k: {type: integer}}
      responses: {'200': {description: ok, schema: {$ref: '#/components/schemas/B'}}}
  /e: {$ref: '#/components/schemas/B'}
definitions:
  B: {type: object, properties: {get: {type: string}}}
",
    )]);

    // In the converted tree the first pointer names the header, which moved to index 1, and the second names `definitions.B`.
    let graph = graph.expect("the converted entry loads");
    let paths = &graph.entry().value["paths"];
    assert_eq!(
        serde_json::to_string(&paths["/p"]["post"]["requestBody"]).expect("serializes"),
        r#"{"content":{"application/json":{"schema":{}}}}"#
    );
    assert_eq!(
        serde_json::to_string(&paths["/p"]["post"]["responses"]).expect("serializes"),
        r#"{"200":{"description":"ok","content":{"application/json":{"schema":{}}}}}"#
    );
    assert_eq!(
        serde_json::to_string(&paths["/e"]).expect("serializes"),
        "{}"
    );
    assert_eq!(
        reported(&diagnostics),
        [
            (
                "OASTS2005",
                Severity::Error,
                "JSON Pointer '/paths/~1p/post/parameters/1/x-k' does not resolve",
                Some(ENTRY),
                Some("/paths/~1p/post/parameters/1/x-k"),
            ),
            (
                "OASTS2005",
                Severity::Error,
                "JSON Pointer '/components/schemas/B' does not resolve",
                Some(ENTRY),
                Some("/components/schemas/B"),
            ),
        ]
    );
}

#[test]
fn a_reference_to_another_document_inside_a_copied_callback_stops_the_load() {
    let (graph, diagnostics) = load(&[
        (
            "entry.yaml",
            "swagger: '2.0'
info: {title: t, version: '1'}
paths:
  x-group:
    get:
      callbacks:
        onEvent:
          x-hidden: {$ref: 'other.yaml'}
",
        ),
        (
            "other.yaml",
            "get: {responses: {'200': {description: ok}}}\n",
        ),
    ]);

    assert!(graph.is_none());
    assert_eq!(
        reported(&diagnostics),
        [(
            "OASTS9202",
            Severity::Error,
            "a $ref from a Swagger 2.0 document to another document is not supported yet; bundle the description into one document",
            Some(ENTRY),
            Some("/paths/x-group/get/callbacks/onEvent/x-hidden/$ref"),
        )]
    );
}

#[test]
fn a_schema_id_does_not_move_the_base_of_the_references_inside_it() {
    let (graph, diagnostics) = load(&[(
        "entry.yaml",
        "swagger: '2.0'
info: {title: t, version: '1'}
paths: {}
definitions:
  A: {$id: sub/other.yaml, properties: {b: {$ref: '#/definitions/B'}}}
  B: {type: string}
",
    )]);

    assert!(graph.is_some());
    assert_eq!(reported(&diagnostics), []);
}
