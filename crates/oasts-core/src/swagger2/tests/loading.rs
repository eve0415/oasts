//! The loader detects every Swagger 2.0 document, reads it as its OpenAPI 3.0 tree, resolves references from other documents into it through its forward map, and reports what it finds there at the 2.0 nodes the user wrote.

use std::fs;
use std::sync::Arc;

use sha2::{Digest, Sha256};
use tempfile::TempDir;

use crate::config::load_single;
use crate::diag::{Diagnostic, DiagnosticSink, Severity};
use crate::inputs::InputRecorder;
use crate::ir::OasVersion;
use crate::loader::{DocumentGraph, DocumentOrigin, load_graph};
use crate::pipeline::compile;
use crate::source::FetcherHandle;

pub(super) const ENTRY: &str = "workspace/entry.yaml";

/// Loads the first of `files` as the entry from a workspace holding them all, returning the graph and every diagnostic in the order the loader reported them.
pub(super) fn load(files: &[(&str, &str)]) -> (Option<DocumentGraph>, Vec<Diagnostic>) {
    let (_, graph, diagnostics) = load_in_workspace(files);
    (graph, diagnostics)
}

/// Loads as [`load`] does, keeping the workspace, so the graph can still resolve a reference to a file in it.
pub(super) fn load_in_workspace(
    files: &[(&str, &str)],
) -> (TempDir, Option<DocumentGraph>, Vec<Diagnostic>) {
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
    (directory, graph, sink.as_slice().to_vec())
}

/// A diagnostic as code, severity, message, source and pointer.
pub(super) type Reported<'a> = (&'a str, Severity, &'a str, Option<&'a str>, Option<&'a str>);

pub(super) fn reported(diagnostics: &[Diagnostic]) -> Vec<Reported<'_>> {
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

const OTHER: &str = "workspace/other.yaml";

/// The edge the walk recorded for one `$ref` as written, as the document and pointer it reached.
fn edge_target<'graph>(
    graph: &'graph DocumentGraph,
    reference: &str,
) -> (&'graph str, &'graph str) {
    let edge = graph
        .edges()
        .iter()
        .find(|edge| edge.reference == reference)
        .unwrap_or_else(|| panic!("the walk followed '{reference}'"));
    (
        graph
            .document(edge.to.doc_id)
            .expect("an edge names a loaded document")
            .source_id
            .as_str(),
        edge.to.json_pointer.as_str(),
    )
}

#[test]
fn a_referenced_document_declaring_swagger_2_0_is_converted_and_its_definitions_resolve() {
    let entry = "openapi: 3.0.3\ninfo: {title: t, version: '1'}\npaths: {}\ncomponents:\n  schemas:\n    Pet: {$ref: 'other.yaml#/definitions/X'}\n";
    let other = "swagger: '2.0'\ninfo: {title: o, version: '1'}\npaths: {}\ndefinitions:\n  X: {type: string, x-nullable: true}\n";

    let (workspace, graph, diagnostics) =
        load_in_workspace(&[("entry.yaml", entry), ("other.yaml", other)]);

    assert_eq!(reported(&diagnostics), []);
    let graph = graph.expect("the reference into definitions resolves");
    let referenced = &graph.documents()[1];
    assert_eq!(referenced.source_id, OTHER);
    assert!(matches!(referenced.origin, DocumentOrigin::Swagger2(_)));
    assert_eq!(
        serde_json::to_string(&referenced.value).expect("serializes"),
        r#"{"openapi":"3.0.4","info":{"title":"o","version":"1"},"paths":{},"components":{"schemas":{"X":{"type":"string","nullable":true}}}}"#
    );
    assert_eq!(
        graph
            .origin_pointers()
            .keys()
            .map(AsRef::as_ref)
            .collect::<Vec<&str>>(),
        [OTHER]
    );
    // The walk and the parser's own resolution both reach the converted schema.
    assert_eq!(
        edge_target(&graph, "other.yaml#/definitions/X"),
        (OTHER, "/components/schemas/X")
    );
    let node = graph
        .resolve_from(
            graph.entry().id,
            "/components/schemas/Pet",
            "other.yaml#/definitions/X",
        )
        .expect("the parser resolves the reference");
    assert_eq!(
        (
            node.doc_id,
            node.json_pointer.as_str(),
            node.value.to_string()
        ),
        (
            referenced.id,
            "/components/schemas/X",
            r#"{"type":"string","nullable":true}"#.to_owned()
        )
    );
    drop(workspace);
}

#[test]
fn a_reference_into_a_converted_document_reaches_the_image_of_each_family() {
    let entry = "openapi: 3.0.3
info: {title: t, version: '1'}
paths:
  /x:
    get:
      parameters:
        - $ref: 'other.yaml#/parameters/P'
        - $ref: 'other.yaml#/paths/~1a/get/parameters/1'
      responses:
        '200': {$ref: 'other.yaml#/responses/R'}
components:
  schemas:
    Y: {$ref: 'other.yaml#/components/schemas/X'}
";
    let other = "swagger: '2.0'
info: {title: o, version: '1'}
paths:
  /a:
    get:
      parameters:
        - {name: b, in: body, schema: {type: string}}
        - {name: q, in: query, type: string}
      responses: {'200': {description: ok}}
parameters:
  P: {name: p, in: query, type: integer}
responses:
  R: {description: r}
definitions:
  X: {type: string}
";

    let (workspace, graph, diagnostics) =
        load_in_workspace(&[("entry.yaml", entry), ("other.yaml", other)]);

    assert_eq!(reported(&diagnostics), []);
    let graph = graph.expect("every reference resolves");
    assert_eq!(
        [
            "other.yaml#/parameters/P",
            "other.yaml#/paths/~1a/get/parameters/1",
            "other.yaml#/responses/R",
            "other.yaml#/components/schemas/X",
        ]
        .map(|reference| edge_target(&graph, reference)),
        [
            (OTHER, "/components/parameters/P"),
            (OTHER, "/paths/~1a/get/parameters/0"),
            (OTHER, "/components/responses/R"),
            (OTHER, "/components/schemas/X"),
        ]
    );
    let node = graph
        .resolve_from(
            graph.entry().id,
            "/paths/~1x/get/parameters/1",
            "other.yaml#/paths/~1a/get/parameters/1",
        )
        .expect("the parser resolves the reference");
    assert_eq!(
        node.value.to_string(),
        r#"{"name":"q","in":"query","schema":{"type":"string"}}"#
    );
    drop(workspace);
}

#[test]
fn a_reference_to_a_node_the_conversion_dropped_is_reported_where_it_points() {
    let entry = "openapi: 3.0.3\ninfo: {title: t, version: '1'}\npaths:\n  /x:\n    get:\n      parameters: [{$ref: 'other.yaml#/paths/~1a/get/parameters/1'}]\n      responses: {'200': {description: ok}}\n";
    let other = "swagger: '2.0'
info: {title: o, version: '1'}
paths:
  /a:
    get:
      parameters:
        - {name: b, in: body, schema: {type: string}}
        - {name: c, in: cookie, type: string}
      responses: {'200': {description: ok}}
";

    let (graph, diagnostics) = load(&[("entry.yaml", entry), ("other.yaml", other)]);

    assert!(graph.is_none());
    assert_eq!(
        reported(&diagnostics),
        [
            (
                "OASTS2102",
                Severity::Error,
                "parameter.in must be query, header, path, formData, or body; the parameter is ignored",
                Some(OTHER),
                Some("/paths/~1a/get/parameters/1/in"),
            ),
            (
                "OASTS2005",
                Severity::Error,
                "JSON Pointer '/paths/~1a/get/parameters/1' does not resolve",
                Some(OTHER),
                Some("/paths/~1a/get/parameters/1"),
            ),
        ]
    );
}

#[test]
fn a_referenced_document_declaring_another_swagger_version_stops_the_load() {
    let entry = "openapi: 3.0.3\ninfo: {title: t, version: '1'}\npaths: {}\ncomponents:\n  schemas:\n    Pet: {$ref: 'other.yaml#/definitions/X'}\n";
    let cases = [
        (
            "swagger: '1.2'\ndefinitions:\n  X: {type: string}\n",
            "unsupported Swagger version '1.2'; expected the string '2.0'",
        ),
        (
            "swagger: 2.0\ndefinitions:\n  X: {type: string}\n",
            "unsupported Swagger version 2.0; expected the string '2.0'",
        ),
        (
            "swagger: '2.0'\nopenapi: 3.0.3\ndefinitions:\n  X: {type: string}\n",
            "document declares both 'swagger' and 'openapi'; remove the one that does not name its version",
        ),
    ];

    for (other, message) in cases {
        let (graph, diagnostics) = load(&[("entry.yaml", entry), ("other.yaml", other)]);
        assert!(graph.is_none(), "{other}");
        assert_eq!(
            reported(&diagnostics),
            [(
                "OASTS2101",
                Severity::Error,
                message,
                Some(OTHER),
                Some("/swagger")
            )],
            "{other}"
        );
    }
}

#[test]
fn a_referenced_document_whose_swagger_member_is_a_schema_is_read_as_written() {
    let entry = "openapi: 3.0.3\ninfo: {title: t, version: '1'}\npaths: {}\ncomponents:\n  schemas:\n    Pet: {$ref: 'other.yaml#/definitions/X'}\n";
    let other = "swagger: {type: object}\ndefinitions:\n  X: {type: string, x-nullable: true}\n";

    let (graph, diagnostics) = load(&[("entry.yaml", entry), ("other.yaml", other)]);

    assert_eq!(reported(&diagnostics), []);
    let graph = graph.expect("the reference into definitions resolves");
    assert!(graph.origin_pointers().is_empty());
    let referenced = &graph.documents()[1];
    assert!(matches!(referenced.origin, DocumentOrigin::OpenApi));
    assert_eq!(
        referenced.value,
        crate::yaml::parse_yaml_document_value(other).expect("the case is valid YAML")
    );
    assert_eq!(
        edge_target(&graph, "other.yaml#/definitions/X"),
        (OTHER, "/definitions/X")
    );
}

#[test]
fn a_converted_document_under_a_later_entry_line_is_named_as_swagger_2_0() {
    let entry = "openapi: 3.1.0\ninfo: {title: t, version: '1'}\npaths: {}\ncomponents:\n  schemas:\n    Pet: {$ref: 'other.yaml#/definitions/X'}\n";
    let other = "swagger: '2.0'\ninfo: {title: o, version: '1'}\npaths: {}\ndefinitions:\n  X: {type: string}\n";

    let (graph, diagnostics) = load(&[("entry.yaml", entry), ("other.yaml", other)]);

    assert_eq!(
        reported(&diagnostics),
        [(
            "OASTS2108",
            Severity::Warning,
            "document declares Swagger 2.0 but the entry document declares OpenAPI 3.1; it is interpreted under OpenAPI 3.1",
            Some(OTHER),
            Some("/swagger"),
        )]
    );
    assert!(graph.is_some());
}

#[test]
fn a_swagger_2_0_entry_loads_the_documents_its_schemas_parameters_and_responses_name() {
    let entry = "swagger: '2.0'
info: {title: t, version: '1'}
paths:
  /a:
    get:
      parameters:
        - $ref: 'parameters.yaml#/limit'
        - {name: q, in: query, type: array, items: {type: string}, collectionFormat: tsv}
      responses:
        '200': {description: ok, schema: {$ref: 'other.yaml#/definitions/A'}}
        default: {$ref: 'other.yaml#/responses/Error'}
parameters:
  Shared: {$ref: 'parameters.yaml#/offset'}
responses:
  Failed: {$ref: 'other.yaml#/responses/Failed'}
definitions:
  A: {$ref: 'other.yaml#/definitions/A'}
  Self: {$ref: 'entry.yaml#/definitions/A'}
";
    let other = "swagger: '2.0'
info: {title: o, version: '1'}
paths: {}
definitions:
  A: {type: string}
responses:
  Error: {description: failed}
  Failed: {description: failed}
";
    let parameters = "limit: {name: limit, in: query, type: integer}\noffset: {name: offset, in: query, type: integer}\n";

    let (graph, diagnostics) = load(&[
        ("entry.yaml", entry),
        ("other.yaml", other),
        ("parameters.yaml", parameters),
    ]);

    assert_eq!(
        reported(&diagnostics),
        [(
            "OASTS2311",
            Severity::Warning,
            "parameter 'q' uses collectionFormat 'tsv', which OpenAPI 3.0 cannot express on a query parameter; it becomes a string the caller serializes",
            Some(ENTRY),
            Some("/paths/~1a/get/parameters/1/collectionFormat"),
        )]
    );
    let graph = graph.expect("every referenced document loads");
    assert_eq!(
        graph
            .documents()
            .iter()
            .map(|document| (
                document.source_id.as_str(),
                matches!(document.origin, DocumentOrigin::Swagger2(_))
            ))
            .collect::<Vec<_>>(),
        [
            (ENTRY, true),
            ("workspace/parameters.yaml", false),
            (OTHER, true)
        ]
    );
    assert_eq!(
        [
            "parameters.yaml#/limit",
            "parameters.yaml#/offset",
            "other.yaml#/definitions/A",
            "other.yaml#/responses/Error",
            "other.yaml#/responses/Failed",
            "entry.yaml#/definitions/A",
        ]
        .map(|reference| edge_target(&graph, reference)),
        [
            ("workspace/parameters.yaml", "/limit"),
            ("workspace/parameters.yaml", "/offset"),
            (OTHER, "/components/schemas/A"),
            (OTHER, "/components/responses/Error"),
            (OTHER, "/components/responses/Failed"),
            // A document naming itself by file name is read in 2.0 vocabulary too.
            (ENTRY, "/components/schemas/A"),
        ]
    );
}

#[test]
fn an_openapi_document_under_a_converted_entry_is_named_against_swagger_2_0() {
    let entry = "swagger: '2.0'\ninfo: {title: t, version: '1'}\npaths: {}\ndefinitions:\n  A: {$ref: 'later.yaml#/components/schemas/X'}\n  B: {$ref: 'same.yaml#/components/schemas/X'}\n  C: {$ref: 'converted.yaml#/definitions/X'}\n";
    let later = "openapi: 3.1.0\ninfo: {title: l, version: '1'}\npaths: {}\ncomponents:\n  schemas:\n    X: {type: string}\n";
    let same = "openapi: 3.0.3\ninfo: {title: s, version: '1'}\npaths: {}\ncomponents:\n  schemas:\n    X: {type: string}\n";
    let converted = "swagger: '2.0'\ninfo: {title: c, version: '1'}\npaths: {}\ndefinitions:\n  X: {type: string}\n";

    let (graph, diagnostics) = load(&[
        ("entry.yaml", entry),
        ("later.yaml", later),
        ("same.yaml", same),
        ("converted.yaml", converted),
    ]);

    // A 3.0 document and a converted one under a converted entry read on the same line.
    assert_eq!(
        reported(&diagnostics),
        [(
            "OASTS2108",
            Severity::Warning,
            "document declares OpenAPI 3.1 but the entry document declares Swagger 2.0; it is interpreted under OpenAPI 3.0",
            Some("workspace/later.yaml"),
            Some("/openapi"),
        )]
    );
    assert!(graph.is_some());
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
fn a_reference_to_another_document_inside_a_copied_callback_is_refused_and_never_followed() {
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

    assert_eq!(
        reported(&diagnostics),
        [(
            "OASTS2343",
            Severity::Error,
            "$ref 'other.yaml' to another document stands where Swagger 2.0 allows no reference, since only a schema, a parameter, a response or a path item may be one; the object holding it is ignored",
            Some(ENTRY),
            Some("/paths/x-group/get/callbacks/onEvent/x-hidden/$ref"),
        )]
    );
    let graph = graph.expect("the entry loads without the refused reference");
    assert_eq!(graph.documents().len(), 1);
    assert_eq!(
        serde_json::to_string(&graph.entry().value["paths"]).expect("serializes"),
        r#"{"x-group":{"get":{"callbacks":{"onEvent":{}}}}}"#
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

#[test]
fn an_openapi_entry_reading_definitions_from_a_swagger_2_0_document_generates_what_it_did_before_the_document_was_converted()
 {
    let directory = TempDir::new().expect("a temporary directory");
    let workspace = directory.path().join("workspace");
    fs::create_dir_all(&workspace).expect("the workspace directory");
    fs::write(
        workspace.join("entry.yaml"),
        "openapi: 3.0.3
info: {title: t, version: '1'}
paths:
  /pets:
    get:
      operationId: listPets
      responses:
        '200':
          description: ok
          content:
            application/json:
              schema: {type: array, items: {$ref: 'other.yaml#/definitions/Pet'}}
components:
  schemas:
    Owner: {type: object, properties: {pet: {$ref: 'other.yaml#/definitions/Pet'}}}
",
    )
    .expect("the entry is written");
    fs::write(
        workspace.join("other.yaml"),
        "swagger: '2.0'
info: {title: o, version: '1'}
paths: {}
definitions:
  Pet:
    type: object
    required: [name]
    properties:
      name: {type: string}
      tag: {$ref: '#/definitions/Tag'}
  Tag: {type: string, enum: [a, b]}
",
    )
    .expect("the referenced document is written");
    let config_path = directory.path().join("oasts.yaml");
    fs::write(
        &config_path,
        "schemaVersion: 1\nworkspaceRoot: workspace\ninput: { path: entry.yaml }\noutput: generated\ntypescript: { tsconfig: off }\nartifacts: { types: true }\n",
    )
    .expect("the config is written");
    let config = load_single(Some(&config_path), directory.path()).expect("the config resolves");
    let mut sink = DiagnosticSink::new();

    let files = compile(
        &config,
        FetcherHandle::None,
        true,
        &mut InputRecorder::off(),
        &mut sink,
    );

    assert_eq!(reported(sink.as_slice()), []);
    let files = files.expect("the compile emits");
    let files = files
        .iter()
        .map(|file| (file.relative_path.as_str(), file.content.as_str()))
        .collect::<Vec<_>>();
    // As generated while the referenced document was read as written: its definitions are the same schemas once converted, and their sources still name them as written.
    assert_eq!(
        files,
        [
            (
                "types/components/pet.ts",
                "// Generated by Oasts 0.0.7. Do not edit.\n// Config schema version: 1\n// Source digest: d65e5dd88c408957b5e3ec88968ac7240e5be1498033e25da4486a1e1560b827\n\nimport type { Tag } from \"./tag.js\";\n\n// Source: workspace/other.yaml#/definitions/Pet\nexport interface Pet {\n  name: string;\n  tag?: Tag;\n}\n"
            ),
            (
                "types/components/tag.ts",
                "// Generated by Oasts 0.0.7. Do not edit.\n// Config schema version: 1\n// Source digest: d65e5dd88c408957b5e3ec88968ac7240e5be1498033e25da4486a1e1560b827\n\n// Source: workspace/other.yaml#/definitions/Tag\nexport type Tag = \"a\" | \"b\";\n"
            ),
            (
                "types/operations/listpets.ts",
                "// Generated by Oasts 0.0.7. Do not edit.\n// Config schema version: 1\n// Source digest: d65e5dd88c408957b5e3ec88968ac7240e5be1498033e25da4486a1e1560b827\n\nimport type { Pet } from \"../components/pet.js\";\n\n// Source: workspace/entry.yaml#/paths/~1pets/get\n/**\n * @remarks\n * Responses\n * \n * - 200: ok\n */\nexport type ListPetsRequest = {};\n\n// Source: workspace/entry.yaml#/paths/~1pets/get/responses/200\nexport type ListPetsResponse200 = Pet[];\n\n// Source: workspace/entry.yaml#/paths/~1pets/get\n/**\n * @remarks\n * Responses\n * \n * - 200: ok\n */\nexport type ListPetsResponse = ListPetsResponse200;\n"
            ),
        ]
    );
}
