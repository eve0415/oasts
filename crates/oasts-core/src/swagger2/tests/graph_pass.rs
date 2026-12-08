//! A Swagger 2.0 document that reads parameters, responses or schemas from another document is converted as if each object were written where it is named, and every problem is reported where it is written.

use std::fs;

use tempfile::TempDir;

use super::loading::{ENTRY, load, load_in_workspace, reported};
use crate::config::load_single;
use crate::diag::{Diagnostic, DiagnosticSink, Severity};
use crate::inputs::InputRecorder;
use crate::loader::DocumentGraph;
use crate::pipeline::compile;
use crate::source::FetcherHandle;

const OTHER: &str = "workspace/other.yaml";
const PARAMETERS: &str = "workspace/parameters.yaml";

/// The node at `pointer` in the converted tree of the entry, as JSON.
fn entry_node(graph: &DocumentGraph, pointer: &str) -> String {
    let node = graph
        .entry()
        .value
        .pointer(pointer)
        .unwrap_or_else(|| panic!("the entry holds {pointer}"));
    serde_json::to_string(node).expect("serializes")
}

/// A Swagger 2.0 entry with one `get /a` operation whose `parameters` are `parameters`, a YAML flow list.
fn operation_with(parameters: &str) -> String {
    format!(
        "swagger: '2.0'\ninfo: {{title: t, version: '1'}}\npaths:\n  /a:\n    get:\n      parameters: {parameters}\n      responses: {{'200': {{description: ok}}}}\n"
    )
}

#[test]
fn a_parameter_another_document_defines_converts_as_the_same_parameter_written_in_place() {
    let parameter = "{name: tags, in: query, type: array, items: {type: string}, collectionFormat: pipes, x-k: 1}";
    let (written_in_place, diagnostics) =
        load(&[("entry.yaml", &operation_with(&format!("[{parameter}]")))]);
    assert_eq!(reported(&diagnostics), []);
    let written_in_place = entry_node(
        &written_in_place.expect("the entry loads"),
        "/paths/~1a/get/parameters/0",
    );
    let root_less = format!("tags: {parameter}\n");
    let swagger = format!(
        "swagger: '2.0'\ninfo: {{title: o, version: '1'}}\npaths: {{}}\nparameters:\n  tags: {parameter}\n"
    );

    let (from_root_less, root_less_diagnostics) = load(&[
        (
            "entry.yaml",
            &operation_with("[{$ref: 'parameters.yaml#/tags'}]"),
        ),
        ("parameters.yaml", &root_less),
    ]);
    let (from_converted, converted_diagnostics) = load(&[
        (
            "entry.yaml",
            &operation_with("[{$ref: 'other.yaml#/parameters/tags'}]"),
        ),
        ("other.yaml", &swagger),
    ]);

    assert_eq!(
        written_in_place,
        r#"{"name":"tags","in":"query","schema":{"type":"array","items":{"type":"string"}},"style":"pipeDelimited","explode":false,"x-k":1}"#
    );
    assert_eq!(reported(&root_less_diagnostics), []);
    assert_eq!(reported(&converted_diagnostics), []);
    for graph in [from_root_less, from_converted] {
        let graph = graph.expect("the graph loads");
        assert_eq!(
            entry_node(&graph, "/paths/~1a/get/parameters/0"),
            written_in_place
        );
        // A pointer inside the copy names the element the user wrote, since no pointer into the entry names the other document.
        assert_eq!(
            graph.origin_pointers()[ENTRY].origin("/paths/~1a/get/parameters/0/schema/items"),
            "/paths/~1a/get/parameters/0"
        );
    }
}

#[test]
fn a_body_parameter_another_document_defines_becomes_a_request_body_naming_its_schema_where_it_stands()
 {
    let entry = "swagger: '2.0'
info: {title: t, version: '1'}
consumes: [application/json, application/xml]
paths:
  /a:
    post:
      parameters: [{$ref: 'parameters.yaml#/pet'}]
      responses: {'200': {description: ok}}
  /b:
    post:
      parameters: [{$ref: 'body.yaml'}]
      responses: {'200': {description: ok}}
  /c:
    post:
      parameters: [{$ref: 'parameters.yaml#/bare'}]
      responses: {'200': {description: ok}}
";
    let parameters = "pet: {name: pet, in: body, required: true, description: A pet, x-k: 1, schema: {type: object}}\nbare: {name: bare, in: body}\n";
    let body = "name: whole\nin: body\nschema: {type: string}\n";

    let (workspace, graph, diagnostics) = load_in_workspace(&[
        ("entry.yaml", entry),
        ("parameters.yaml", parameters),
        ("body.yaml", body),
    ]);

    let graph = graph.expect("the graph loads");
    // What the copy reports about the parameter itself moves to where it is written, after what each document reports itself.
    assert_eq!(
        reported(&diagnostics),
        [
            (
                "OASTS2321",
                Severity::Warning,
                "Swagger 2.0 request body media 'application/xml' is XML, which Oasts does not support; it is omitted and the operation keeps its other media",
                Some(ENTRY),
                Some("/consumes/1"),
            ),
            (
                "OASTS2102",
                Severity::Error,
                "body parameter 'bare' has no 'schema'; Swagger 2.0 requires one, so the body accepts any value",
                Some(PARAMETERS),
                Some("/bare"),
            ),
        ]
    );
    assert_eq!(
        entry_node(&graph, "/paths"),
        concat!(
            r#"{"/a":{"post":{"requestBody":{"required":true,"description":"A pet","x-k":1,"content":{"application/json":{"schema":{"$ref":"parameters.yaml#/pet/schema"}}}},"responses":{"200":{"description":"ok"}}}},"#,
            r#""/b":{"post":{"requestBody":{"content":{"application/json":{"schema":{"$ref":"body.yaml#/schema"}}}},"responses":{"200":{"description":"ok"}}}},"#,
            r#""/c":{"post":{"requestBody":{"content":{"application/json":{}}},"responses":{"200":{"description":"ok"}}}}}"#
        )
    );
    let origins = &graph.origin_pointers()[ENTRY];
    assert_eq!(
        [
            "/paths/~1a/post/requestBody",
            "/paths/~1a/post/requestBody/content/application~1json/schema",
            "/paths/~1a/post/requestBody/content/application~1json/schema/$ref",
        ]
        .map(|pointer| origins.origin(pointer).into_owned()),
        ["/paths/~1a/post/parameters/0"; 3]
    );
    let node = graph
        .resolve_from(
            graph.entry().id,
            "/paths/~1a/post/requestBody/content/application~1json/schema",
            "parameters.yaml#/pet/schema",
        )
        .expect("the schema reference resolves");
    assert_eq!(node.value.to_string(), r#"{"type":"object"}"#);
    drop(workspace);
}

#[test]
fn a_form_field_another_document_defines_joins_the_form_body_of_each_operation() {
    let entry = "swagger: '2.0'
info: {title: t, version: '1'}
paths:
  /a:
    post:
      consumes: [application/json]
      parameters:
        - {name: q, in: query, type: string}
        - {$ref: 'other.yaml#/parameters/upload'}
      responses: {'200': {description: ok}}
    put:
      parameters:
        - {name: b, in: body, schema: {type: string}}
        - {$ref: 'other.yaml#/parameters/upload'}
      responses: {'200': {description: ok}}
";
    let other = "swagger: '2.0'
info: {title: o, version: '1'}
paths: {}
parameters:
  upload: {name: upload, in: formData, required: true, type: string}
";

    let (graph, diagnostics) = load(&[("entry.yaml", entry), ("other.yaml", other)]);

    let graph = graph.expect("the graph loads");
    assert_eq!(
        reported(&diagnostics),
        [
            (
                "OASTS2303",
                Severity::Warning,
                "formData parameters need 'consumes' to list multipart/form-data or application/x-www-form-urlencoded; the body is sent as application/x-www-form-urlencoded",
                Some(ENTRY),
                Some("/paths/~1a/post/consumes"),
            ),
            (
                "OASTS2301",
                Severity::Error,
                "body and form parameters cannot exist together for the same operation; the formData parameters are ignored",
                Some(ENTRY),
                Some("/paths/~1a/put/parameters/1"),
            ),
        ]
    );
    assert_eq!(
        entry_node(&graph, "/paths/~1a"),
        concat!(
            r#"{"post":{"parameters":[{"name":"q","in":"query","schema":{"type":"string"}}],"#,
            r#""requestBody":{"content":{"application/x-www-form-urlencoded":{"schema":{"type":"object","properties":{"upload":{"type":"string"}},"required":["upload"]}}},"required":true},"#,
            r#""responses":{"200":{"description":"ok"}}},"#,
            r#""put":{"requestBody":{"content":{"application/json":{"schema":{"type":"string"}}}},"responses":{"200":{"description":"ok"}}}}"#
        )
    );
    assert_eq!(
        graph.origin_pointers()[ENTRY].origin(
            "/paths/~1a/post/requestBody/content/application~1x-www-form-urlencoded/schema/properties/upload/type"
        ),
        "/paths/~1a/post/parameters/1"
    );
}

#[test]
fn a_response_another_document_defines_takes_the_media_of_the_referring_operation() {
    let entry = "swagger: '2.0'
info: {title: t, version: '1'}
produces: [application/json, text/plain]
paths:
  /a:
    get:
      responses:
        '200': {$ref: 'responses.yaml#/Ok'}
        '410': {$ref: 'responses.yaml#/Gone'}
        default: {$ref: 'other.yaml#/responses/Failed'}
";
    let responses = "Ok:
  description: ok
  headers: {X-Rate: {type: integer, description: per hour}}
  schema: {type: string}
  examples: {text/plain: fine}
Gone: {description: gone, headers: {X-Since: {type: string}}}
";
    let other = "swagger: '2.0'
info: {title: o, version: '1'}
paths: {}
responses:
  Failed: {description: failed, schema: {type: object}}
";

    let (graph, diagnostics) = load(&[
        ("entry.yaml", entry),
        ("responses.yaml", responses),
        ("other.yaml", other),
    ]);

    let graph = graph.expect("the graph loads");
    assert_eq!(
        reported(&diagnostics),
        [(
            "OASTS2322",
            Severity::Warning,
            "Swagger 2.0 response media 'text/plain' cannot carry the shared schema; it is typed as a string",
            Some(ENTRY),
            Some("/produces/1"),
        )]
    );
    assert_eq!(
        entry_node(&graph, "/paths/~1a/get/responses"),
        concat!(
            r#"{"200":{"description":"ok","headers":{"X-Rate":{"schema":{"type":"integer"},"description":"per hour"}},"#,
            r#""content":{"application/json":{"schema":{"$ref":"responses.yaml#/Ok/schema"}},"text/plain":{"schema":{"$ref":"responses.yaml#/Ok/schema"},"example":"fine"}}},"#,
            r#""410":{"description":"gone","headers":{"X-Since":{"schema":{"type":"string"}}}},"#,
            r#""default":{"description":"failed","content":{"application/json":{"schema":{"$ref":"other.yaml#/responses/Failed/schema"}},"text/plain":{"schema":{"type":"string"}}}}}"#
        )
    );
}

#[test]
fn a_path_level_reference_to_another_document_applies_to_every_operation_and_yields_to_its_own_parameter()
 {
    let entry = "swagger: '2.0'
info: {title: t, version: '1'}
paths:
  /a:
    parameters:
      - {$ref: 'parameters.yaml#/limit'}
      - {$ref: 'parameters.yaml#/pet'}
    get:
      parameters: [{name: pet, in: body, schema: {type: string}}]
      responses: {'200': {description: ok}}
    post:
      responses: {'200': {description: ok}}
";
    let parameters = "limit: {name: limit, in: query, type: integer}\npet: {name: pet, in: body, schema: {type: object}}\n";

    let (graph, diagnostics) = load(&[("entry.yaml", entry), ("parameters.yaml", parameters)]);

    assert_eq!(reported(&diagnostics), []);
    assert_eq!(
        entry_node(&graph.expect("the graph loads"), "/paths/~1a"),
        concat!(
            r#"{"parameters":[{"name":"limit","in":"query","schema":{"type":"integer"}}],"#,
            r#""get":{"requestBody":{"content":{"application/json":{"schema":{"type":"string"}}}},"responses":{"200":{"description":"ok"}}},"#,
            r#""post":{"responses":{"200":{"description":"ok"}},"requestBody":{"content":{"application/json":{"schema":{"$ref":"parameters.yaml#/pet/schema"}}}}}}"#
        )
    );
}

#[test]
fn a_chain_of_references_across_documents_names_the_schema_of_the_parameter_it_ends_at() {
    let entry = "swagger: '2.0'
info: {title: t, version: '1'}
paths:
  /a:
    post:
      parameters: [{$ref: 'first.yaml#/third'}]
      responses: {'200': {description: ok}}
  /b:
    post:
      parameters: [{$ref: 'first.yaml#/alias'}]
      responses: {'200': {description: ok}}
  /c:
    get:
      parameters: [{$ref: 'first.yaml#/query'}]
      responses: {'200': {description: ok}}
";
    let first = "third: {$ref: 'nested/second.yaml#/body'}\nalias: {$ref: '#/bodies/a%25b'}\nbodies:\n  a%b: {name: b, in: body, schema: {type: string}}\nquery: {$ref: 'nested/second.yaml#/query'}\n";
    let second = "body: {name: s, in: body, schema: {type: integer}}\nquery: {name: q, in: query, type: boolean}\n";
    let directory = TempDir::new().expect("a temporary directory");
    let workspace = directory.path().join("workspace");
    fs::create_dir_all(workspace.join("nested")).expect("the nested directory");
    fs::write(workspace.join("nested/second.yaml"), second).expect("written");

    let (graph, diagnostics) =
        load_with(&workspace, &[("entry.yaml", entry), ("first.yaml", first)]);

    assert_eq!(reported(&diagnostics), []);
    assert_eq!(
        entry_node(&graph.expect("the graph loads"), "/paths"),
        concat!(
            r#"{"/a":{"post":{"requestBody":{"content":{"application/json":{"schema":{"$ref":"nested/second.yaml#/body/schema"}}}},"responses":{"200":{"description":"ok"}}}},"#,
            r#""/b":{"post":{"requestBody":{"content":{"application/json":{"schema":{"$ref":"first.yaml#/bodies/a%25b/schema"}}}},"responses":{"200":{"description":"ok"}}}},"#,
            r#""/c":{"get":{"parameters":[{"name":"q","in":"query","schema":{"type":"boolean"}}],"responses":{"200":{"description":"ok"}}}}}"#
        )
    );
}

/// Loads as [`load`] does from a workspace that may already hold other files.
fn load_with(
    workspace: &std::path::Path,
    files: &[(&str, &str)],
) -> (Option<DocumentGraph>, Vec<Diagnostic>) {
    for (name, contents) in files {
        fs::write(workspace.join(name), contents).expect("the document is written");
    }
    let root = workspace.parent().expect("the workspace has a parent");
    let config_path = root.join("oasts.yaml");
    fs::write(
        &config_path,
        format!(
            "schemaVersion: 1\nworkspaceRoot: workspace\ninput: {{ path: {} }}\noutput: generated\n",
            files[0].0
        ),
    )
    .expect("the config is written");
    let config = load_single(Some(&config_path), root).expect("the config resolves");
    let mut sink = DiagnosticSink::new();
    let graph = crate::loader::load_graph(&config, &mut InputRecorder::off(), &mut sink);
    (graph, sink.as_slice().to_vec())
}

#[test]
fn a_parameter_reference_loop_across_documents_is_a_cycle_at_the_node_as_written() {
    let entry = "swagger: '2.0'
info: {title: t, version: '1'}
paths:
  /a:
    get:
      parameters: [{$ref: 'other.yaml#/parameters/P'}]
      responses: {'200': {description: ok}}
parameters:
  Q: {$ref: 'other.yaml#/parameters/P'}
";
    let other = "swagger: '2.0'
info: {title: o, version: '1'}
paths: {}
parameters:
  P: {$ref: 'entry.yaml#/parameters/Q'}
";

    let (graph, diagnostics) = load(&[("entry.yaml", entry), ("other.yaml", other)]);

    assert!(graph.is_none());
    assert_eq!(
        reported(&diagnostics),
        [(
            "OASTS2006",
            Severity::Error,
            "reference cycle passes through a non-schema OpenAPI position",
            Some(OTHER),
            Some("/parameters/P"),
        )]
    );
}

#[test]
fn a_problem_in_a_parameter_two_operations_name_is_reported_once_where_it_is_written() {
    let entry = "swagger: '2.0'
info: {title: t, version: '1'}
paths:
  /a/{ids}:
    get:
      parameters: [{$ref: 'parameters.yaml#/ids'}]
      responses: {'200': {description: ok}}
    delete:
      parameters: [{$ref: 'parameters.yaml#/ids'}]
      responses: {'200': {description: ok}}
";
    let parameters = "ids: {name: ids, in: path, required: true, type: array, items: {type: string}, collectionFormat: ssv}\n";

    let (graph, diagnostics) = load(&[("entry.yaml", entry), ("parameters.yaml", parameters)]);

    assert!(graph.is_some());
    assert_eq!(
        reported(&diagnostics),
        [(
            "OASTS2311",
            Severity::Warning,
            "parameter 'ids' uses collectionFormat 'ssv', which OpenAPI 3.0 cannot express on a path parameter; it becomes a string the caller serializes",
            Some(PARAMETERS),
            Some("/ids/collectionFormat"),
        )]
    );
}

#[test]
fn references_inside_a_copied_parameter_keep_naming_the_nodes_of_its_own_document() {
    let entry = operation_with(
        "[{$ref: 'other.yaml#/parameters/tags'}, {$ref: 'nested/parameters.yaml#/colours'}]",
    );
    let other = "swagger: '2.0'
info: {title: o, version: '1'}
paths: {}
parameters:
  tags: {name: tags, in: query, type: array, x-k: {$ref: '#/nothing'}, items: {$ref: '#/definitions/Tag'}}
definitions:
  Tag: {type: string, enum: [a, b]}
";
    let parameters = "colours: {name: colours, in: query, type: array, items: {allOf: [{$ref: '#/Colour'}, {$ref: 'colour.yaml'}]}}\nColour: {type: string}\n";
    let directory = TempDir::new().expect("a temporary directory");
    let workspace = directory.path().join("workspace");
    fs::create_dir_all(workspace.join("nested")).expect("the nested directory");
    fs::write(workspace.join("nested/parameters.yaml"), parameters).expect("written");
    fs::write(workspace.join("nested/colour.yaml"), "type: string\n").expect("written");

    let (graph, diagnostics) =
        load_with(&workspace, &[("entry.yaml", &entry), ("other.yaml", other)]);
    let graph = graph.map(|graph| (graph, directory));

    assert_eq!(reported(&diagnostics), []);
    let (graph, _directory) = graph.expect("the graph loads");
    assert_eq!(
        entry_node(&graph, "/paths/~1a/get/parameters"),
        concat!(
            r##"[{"name":"tags","in":"query","schema":{"type":"array","items":{"$ref":"other.yaml#/definitions/Tag"}},"x-k":{"$ref":"#/nothing"},"style":"form","explode":false},"##,
            r#"{"name":"colours","in":"query","schema":{"type":"array","items":{"allOf":[{"$ref":"nested/parameters.yaml#/Colour"},{"$ref":"nested/colour.yaml"}]}},"style":"form","explode":false}]"#
        )
    );
    let node = graph
        .resolve_from(
            graph.entry().id,
            "/paths/~1a/get/parameters/0/schema/items",
            "other.yaml#/definitions/Tag",
        )
        .expect("the rebased reference resolves");
    assert_eq!(
        (node.json_pointer.as_str(), node.value.to_string()),
        (
            "/components/schemas/Tag",
            r#"{"type":"string","enum":["a","b"]}"#.to_owned()
        )
    );
}

#[test]
fn a_schema_another_document_defines_decides_the_media_of_a_body_and_a_response() {
    let entry = "swagger: '2.0'
info: {title: t, version: '1'}
consumes: [application/json, text/plain]
produces: [application/json]
paths:
  /a:
    post:
      parameters: [{name: b, in: body, schema: {$ref: 'other.yaml#/definitions/Text'}}]
      responses: {'200': {$ref: 'responses.yaml#/File'}}
  /b:
    post:
      parameters: [{$ref: 'parameters.yaml#/text'}]
      responses: {'200': {description: ok, schema: {$ref: 'other.yaml#/definitions/Upload'}}}
";
    let other = "swagger: '2.0'
info: {title: o, version: '1'}
paths: {}
definitions:
  Text: {$ref: '#/definitions/Name'}
  Name: {type: string}
  Upload: {$ref: 'responses.yaml#/File/schema'}
";
    let responses = "File: {description: a file, schema: {type: file}}\n";
    let parameters = "text: {name: t, in: body, schema: {enum: [a, b]}}\n";

    let (graph, diagnostics) = load(&[
        ("entry.yaml", entry),
        ("other.yaml", other),
        ("responses.yaml", responses),
        ("parameters.yaml", parameters),
    ]);

    assert_eq!(reported(&diagnostics), []);
    assert_eq!(
        entry_node(&graph.expect("the graph loads"), "/paths"),
        concat!(
            r#"{"/a":{"post":{"requestBody":{"content":{"application/json":{"schema":{"$ref":"other.yaml#/definitions/Text"}},"text/plain":{"schema":{"$ref":"other.yaml#/definitions/Text"}}}},"#,
            r#""responses":{"200":{"description":"a file","content":{"application/octet-stream":{"schema":{"$ref":"responses.yaml#/File/schema"}}}}}}},"#,
            r#""/b":{"post":{"requestBody":{"content":{"application/json":{"schema":{"$ref":"parameters.yaml#/text/schema"}},"text/plain":{"schema":{"$ref":"parameters.yaml#/text/schema"}}}},"#,
            r#""responses":{"200":{"description":"ok","content":{"application/octet-stream":{"schema":{"$ref":"other.yaml#/definitions/Upload"}}}}}}}}"#
        )
    );
}

#[test]
fn a_reference_into_a_converted_list_resolves_past_an_element_the_pass_moved_into_the_request_body()
{
    let entry = "openapi: 3.0.3
info: {title: t, version: '1'}
paths:
  /x:
    get:
      parameters: [{$ref: 'swagger.yaml#/paths/~1a/post/parameters/2'}]
      responses: {'200': {description: ok}}
  /y: {$ref: 'swagger.yaml#/paths/~1a'}
";
    let swagger = "swagger: '2.0'
info: {title: s, version: '1'}
paths:
  /a:
    post:
      parameters:
        - {name: first, in: query, type: string}
        - {$ref: 'parameters.yaml#/pet'}
        - {name: third, in: header, type: integer}
      responses: {'200': {description: ok}}
";
    let parameters = "pet: {name: pet, in: body, schema: {type: object}}\n";

    let (workspace, graph, diagnostics) = load_in_workspace(&[
        ("entry.yaml", entry),
        ("swagger.yaml", swagger),
        ("parameters.yaml", parameters),
    ]);

    assert_eq!(reported(&diagnostics), []);
    let graph = graph.expect("the graph loads");
    let node = graph
        .resolve_from(
            graph.entry().id,
            "/paths/~1x/get/parameters/0",
            "swagger.yaml#/paths/~1a/post/parameters/2",
        )
        .expect("the parser resolves the reference");
    assert_eq!(
        (node.json_pointer.as_str(), node.value.to_string()),
        (
            "/paths/~1a/post/parameters/1",
            r#"{"name":"third","in":"header","schema":{"type":"integer"}}"#.to_owned()
        )
    );
    drop(workspace);
}

#[test]
fn a_referenced_swagger_2_0_document_reports_only_the_problems_of_what_the_graph_reads() {
    let entry = "openapi: 3.0.3
info: {title: t, version: '1'}
paths: {}
components:
  schemas:
    Pet: {$ref: 'defs.yaml#/definitions/A'}
";
    let defs = "swagger: '2.0'
info: {title: d, version: '1'}
consumes: [application/xml]
paths:
  /unread:
    get:
      parameters: [{name: c, in: cookie, type: string}]
      responses: {'200': {description: ok}}
definitions:
  A: {type: object, properties: {m: {$ref: '#/definitions/Missing'}}}
  B: {type: [string, integer]}
";

    let (graph, diagnostics) = load(&[("entry.yaml", entry), ("defs.yaml", defs)]);

    assert!(graph.is_some());
    assert_eq!(
        reported(&diagnostics),
        [(
            "OASTS2005",
            Severity::Error,
            "JSON Pointer '/definitions/Missing' does not resolve",
            Some("workspace/defs.yaml"),
            Some("/definitions/Missing"),
        )]
    );
}

#[test]
fn a_reference_that_ends_in_an_openapi_document_is_left_as_written() {
    let entry = operation_with("[{$ref: 'openapi.yaml#/components/parameters/P'}]");
    let openapi = "openapi: 3.0.3
info: {title: o, version: '1'}
paths: {}
components:
  parameters:
    P: {name: p, in: query, schema: {type: string}}
";

    let (graph, diagnostics) = load(&[("entry.yaml", &entry), ("openapi.yaml", openapi)]);

    assert_eq!(reported(&diagnostics), []);
    assert_eq!(
        entry_node(
            &graph.expect("the graph loads"),
            "/paths/~1a/get/parameters"
        ),
        r#"[{"$ref":"openapi.yaml#/components/parameters/P"}]"#
    );
}

/// Every converted tree and diagnostic of a graph, for comparing two loads.
fn snapshot(files: &[(&str, &str)]) -> (Vec<(String, String)>, Vec<[String; 4]>) {
    let (graph, diagnostics) = load(files);
    let graph = graph.expect("the graph loads");
    let mut documents = graph
        .documents()
        .iter()
        .map(|document| {
            (
                document.source_id.clone(),
                serde_json::to_string(&document.value).expect("serializes"),
            )
        })
        .collect::<Vec<_>>();
    documents.sort();
    let diagnostics = diagnostics
        .iter()
        .map(|diagnostic| {
            [
                diagnostic.code.to_owned(),
                diagnostic.message.clone(),
                diagnostic
                    .source_id
                    .as_deref()
                    .unwrap_or_default()
                    .to_owned(),
                diagnostic
                    .json_pointer
                    .as_deref()
                    .unwrap_or_default()
                    .to_owned(),
            ]
        })
        .collect();
    (documents, diagnostics)
}

#[test]
fn the_order_the_entry_names_documents_in_changes_neither_trees_nor_diagnostics() {
    let first = "swagger: '2.0'
info: {title: f, version: '1'}
paths:
  /f:
    get:
      parameters: [{$ref: 'shared.yaml#/q'}]
      responses: {'200': {description: ok}}
definitions:
  F: {type: [string, integer]}
";
    let second = "swagger: '2.0'
info: {title: s, version: '1'}
paths:
  /s:
    get:
      parameters: [{$ref: 'shared.yaml#/q'}, {$ref: 'first.yaml#/paths/~1f/get/parameters/0'}]
      responses: {'200': {description: ok}}
definitions:
  S: {type: [string, integer]}
";
    let shared =
        "q: {name: q, in: header, type: array, items: {type: string}, collectionFormat: tsv}\n";
    let entry = |order: [&str; 2]| {
        let definition = |document: &str| if document == "first.yaml" { "F" } else { "S" };
        let path = |document: &str| {
            if document == "first.yaml" {
                "~1f"
            } else {
                "~1s"
            }
        };
        format!(
            "swagger: '2.0'\ninfo: {{title: t, version: '1'}}\npaths:\n  /e:\n    get:\n      parameters: [{{$ref: '{}#/paths/{}/get/parameters/0'}}, {{$ref: '{}#/paths/{}/get/parameters/0'}}]\n      responses: {{'200': {{description: ok}}}}\ndefinitions:\n  A: {{$ref: '{}#/definitions/{}'}}\n  B: {{$ref: '{}#/definitions/{}'}}\n",
            order[0],
            path(order[0]),
            order[1],
            path(order[1]),
            order[0],
            definition(order[0]),
            order[1],
            definition(order[1]),
        )
    };
    let forwards = entry(["first.yaml", "second.yaml"]);
    let backwards = entry(["second.yaml", "first.yaml"]);

    let (forward_documents, forward_diagnostics) = snapshot(&[
        ("entry.yaml", &forwards),
        ("first.yaml", first),
        ("second.yaml", second),
        ("shared.yaml", shared),
    ]);
    let (backward_documents, backward_diagnostics) = snapshot(&[
        ("entry.yaml", &backwards),
        ("first.yaml", first),
        ("second.yaml", second),
        ("shared.yaml", shared),
    ]);

    assert_eq!(
        forward_documents
            .iter()
            .filter(|(source_id, _)| source_id != ENTRY)
            .collect::<Vec<_>>(),
        backward_documents
            .iter()
            .filter(|(source_id, _)| source_id != ENTRY)
            .collect::<Vec<_>>()
    );
    assert_eq!(forward_diagnostics, backward_diagnostics);
    let type_list = "schema type lists ['string', 'integer'], which OpenAPI 3.0 cannot express; the type is dropped";
    assert_eq!(
        forward_diagnostics,
        [
            ["OASTS2331", type_list, "workspace/first.yaml", "/definitions/F/type"],
            ["OASTS2331", type_list, "workspace/second.yaml", "/definitions/S/type"],
            [
                "OASTS2311",
                "parameter 'q' uses collectionFormat 'tsv', which OpenAPI 3.0 cannot express on a header parameter; it becomes a string the caller serializes",
                "workspace/shared.yaml",
                "/q/collectionFormat"
            ],
        ]
        .map(|fields| fields.map(str::to_owned))
    );
}

/// Compiles the first of `files` with `artifacts`, a YAML flow map, from a workspace holding them all.
pub(super) fn compiled(
    files: &[(&str, &str)],
    artifacts: &str,
) -> (Option<Vec<(String, String)>>, Vec<Diagnostic>) {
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
            "schemaVersion: 1\nworkspaceRoot: workspace\ninput: {{ path: {} }}\noutput: generated\ntypescript: {{ tsconfig: off }}\nartifacts: {artifacts}\n",
            files[0].0
        ),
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
    )
    .map(|files| {
        files
            .into_iter()
            .map(|file| (file.relative_path, file.content))
            .collect()
    });
    (files, sink.as_slice().to_vec())
}

#[test]
fn a_problem_inside_a_request_body_built_from_another_document_names_the_element_as_written() {
    let entry = "swagger: '2.0'
info: {title: t, version: '1'}
paths:
  /a:
    post:
      operationId: postA
      consumes: [application/json, 'not a media type']
      parameters: [{name: q, in: query, type: string}, {$ref: 'parameters.yaml#/pet'}]
      responses: {'200': {description: ok}}
";
    let parameters = "pet: {name: pet, in: body, schema: {type: object}}\n";

    let (files, diagnostics) = compiled(
        &[("entry.yaml", entry), ("parameters.yaml", parameters)],
        "{ types: true }",
    );

    assert!(files.is_some());
    assert_eq!(
        diagnostics
            .iter()
            .map(|diagnostic| (
                diagnostic.code,
                diagnostic.severity,
                diagnostic.message.as_str(),
                diagnostic.source_id.as_deref(),
                diagnostic.json_pointer.as_deref()
            ))
            .collect::<Vec<_>>(),
        [(
            "OASTS2111",
            Severity::Warning,
            "malformed content key 'not a media type'; expected an RFC 9110 type/subtype media type or wildcard range",
            Some(ENTRY),
            Some("/paths/~1a/post/parameters/1"),
        )]
    );
}

#[test]
fn generating_a_graph_that_reads_parameters_from_other_documents_twice_gives_the_same_files() {
    let entry = "swagger: '2.0'
info: {title: t, version: '1'}
paths:
  /a:
    post:
      operationId: postA
      parameters: [{$ref: 'parameters.yaml#/limit'}, {$ref: 'parameters.yaml#/pet'}]
      responses: {'200': {$ref: 'parameters.yaml#/ok'}}
";
    let parameters = "limit: {name: limit, in: query, type: integer}\npet: {name: pet, in: body, schema: {type: object, properties: {name: {type: string}}}}\nok: {description: ok, schema: {type: string}}\n";
    let files = [("entry.yaml", entry), ("parameters.yaml", parameters)];

    let (first, first_diagnostics) = compiled(&files, "{ types: true }");
    let (second, second_diagnostics) = compiled(&files, "{ types: true }");

    assert_eq!(first_diagnostics, []);
    assert_eq!(second_diagnostics, []);
    let first = first.expect("the compile emits");
    assert_eq!(Some(&first), second.as_ref());
    let operation = first
        .iter()
        .find(|(path, _)| path == "types/operations/posta.ts")
        .map(|(_, content)| content.as_str())
        .unwrap_or_else(|| {
            panic!(
                "{:?}",
                first.iter().map(|(path, _)| path).collect::<Vec<_>>()
            )
        });
    assert_eq!(
        operation,
        "// Generated by Oasts 0.0.6. Do not edit.\n// Config schema version: 1\n// Source digest: 9456078fe5c1f1f24fb05d75a4be42a034d72264806d585249065cebbbff2442\n\nimport type { OkSchema } from \"../components/ok-schema.js\";\nimport type { PetSchema } from \"../components/pet-schema.js\";\n\n// Source: workspace/entry.yaml#/paths/~1a/post\n/**\n * @remarks\n * Responses\n * \n * - 200: ok\n */\nexport type PostARequest = {\n  query?: {\n    limit?: number;\n  };\n  body?: PetSchema;\n};\n\n// Source: workspace/entry.yaml#/paths/~1a/post/responses/200\nexport type PostAResponse200 = OkSchema;\n\n// Source: workspace/entry.yaml#/paths/~1a/post\n/**\n * @remarks\n * Responses\n * \n * - 200: ok\n */\nexport type PostAResponse = PostAResponse200;\n"
    );
}

#[test]
fn a_copy_reports_its_problems_where_a_reference_within_one_document_reports_them() {
    let objects = "noIn: {name: n, type: string}
file: {name: f, in: query, type: file}
body: {name: b2, in: body, schema: {}}
rated: {description: ok, schema: {type: string}, headers: {X: {type: array, items: {type: string}, collectionFormat: bogus}}}
";
    let entry = format!(
        "swagger: '2.0'
info: {{title: t, version: '1'}}
paths:
  /same:
    post:
      parameters:
        - {{$ref: '#/parameters/noIn'}}
        - {{$ref: '#/parameters/file'}}
        - {{name: b1, in: body, schema: {{}}}}
        - {{$ref: '#/parameters/body'}}
      responses:
        '200': {{$ref: '#/responses/rated'}}
  /other:
    post:
      parameters:
        - {{$ref: 'parameters.yaml#/noIn'}}
        - {{$ref: 'parameters.yaml#/file'}}
        - {{name: b1, in: body, schema: {{}}}}
        - {{$ref: 'parameters.yaml#/body'}}
      responses:
        '200': {{$ref: 'parameters.yaml#/rated'}}
parameters:
{parameters}responses:
  rated: {{description: ok, schema: {{type: string}}, headers: {{X: {{type: array, items: {{type: string}}, collectionFormat: bogus}}}}}}
",
        parameters = objects
            .lines()
            .take(3)
            .map(|line| format!("  {line}\n"))
            .collect::<String>()
    );

    let (graph, diagnostics) = load(&[("entry.yaml", &entry), ("parameters.yaml", objects)]);

    assert!(graph.is_some());
    let missing_in =
        "parameter.in must be query, header, path, formData, or body; the parameter is ignored";
    let file =
        "parameter.type 'file' is allowed only on formData parameters; the parameter is ignored";
    let second_body =
        "operation declares a second body parameter 'b2'; Swagger 2.0 allows one, so it is ignored";
    let header = "header.collectionFormat must be csv, ssv, tsv, or pipes";
    // The same problems at the same places inside each object, and a second body at the element that names it.
    assert_eq!(
        reported(&diagnostics),
        [
            (
                "OASTS2302",
                Severity::Error,
                second_body,
                Some(ENTRY),
                Some("/paths/~1same/post/parameters/3")
            ),
            (
                "OASTS2102",
                Severity::Error,
                header,
                Some(ENTRY),
                Some("/responses/rated/headers/X/collectionFormat")
            ),
            (
                "OASTS2302",
                Severity::Error,
                second_body,
                Some(ENTRY),
                Some("/paths/~1other/post/parameters/3")
            ),
            (
                "OASTS2102",
                Severity::Error,
                missing_in,
                Some(ENTRY),
                Some("/parameters/noIn")
            ),
            (
                "OASTS2102",
                Severity::Error,
                file,
                Some(ENTRY),
                Some("/parameters/file/type")
            ),
            (
                "OASTS2102",
                Severity::Error,
                missing_in,
                Some(PARAMETERS),
                Some("/noIn")
            ),
            (
                "OASTS2102",
                Severity::Error,
                file,
                Some(PARAMETERS),
                Some("/file/type")
            ),
            (
                "OASTS2102",
                Severity::Error,
                header,
                Some(PARAMETERS),
                Some("/rated/headers/X/collectionFormat")
            ),
        ]
    );
}

#[test]
fn a_referenced_document_keeps_a_problem_one_of_the_constructs_raising_it_is_read_in() {
    let entry = "openapi: 3.0.3
info: {title: t, version: '1'}
paths:
  /b: {$ref: 'swagger.yaml#/paths/~1b'}
";
    let swagger = "swagger: '2.0'
info: {title: s, version: '1'}
consumes: [application/json, 5]
paths:
  /a:
    post:
      parameters: [{name: x, in: body, schema: {}}]
      responses: {'200': {description: ok}}
  /b:
    post:
      parameters: [{name: x, in: body, schema: {}}]
      responses: {'200': {description: ok}}
";

    let (graph, diagnostics) = load(&[("entry.yaml", entry), ("swagger.yaml", swagger)]);

    assert!(graph.is_some());
    assert_eq!(
        reported(&diagnostics),
        [(
            "OASTS2102",
            Severity::Error,
            "'consumes' must be a list of media type strings; the entry is ignored",
            Some("workspace/swagger.yaml"),
            Some("/consumes/1"),
        )]
    );
}

#[test]
fn a_path_item_reference_in_a_document_converted_again_is_refused_once() {
    let entry = "swagger: '2.0'
info: {title: t, version: '1'}
paths:
  /a: {$ref: 'items.yaml#/a'}
  /b:
    get:
      parameters: [{$ref: 'parameters.yaml#/q'}]
      responses: {'200': {description: ok}}
";

    let (graph, diagnostics) = load(&[
        ("entry.yaml", entry),
        ("parameters.yaml", "q: {name: q, in: query, type: string}\n"),
    ]);

    assert_eq!(
        entry_node(&graph.expect("the graph loads"), "/paths"),
        r#"{"/b":{"get":{"parameters":[{"name":"q","in":"query","schema":{"type":"string"}}],"responses":{"200":{"description":"ok"}}}}}"#
    );
    assert_eq!(
        reported(&diagnostics),
        [(
            "OASTS2341",
            Severity::Error,
            "path item reference from a Swagger 2.0 document to another document cannot be converted, because its body, form and media types depend on the referencing document's consumes and produces; move the path item into this document",
            Some(ENTRY),
            Some("/paths/~1a/$ref"),
        )]
    );
}

#[test]
fn a_schema_reference_cycle_across_documents_reads_as_no_string() {
    let entry = "swagger: '2.0'
info: {title: t, version: '1'}
consumes: [application/json, text/plain]
paths:
  /a:
    post:
      parameters: [{name: b, in: body, schema: {$ref: 'other.yaml#/definitions/X'}}]
      responses: {'200': {description: ok}}
";
    let other = "swagger: '2.0'
info: {title: o, version: '1'}
paths: {}
definitions:
  X: {$ref: '#/definitions/Y'}
  Y: {$ref: 'other.yaml#/definitions/X'}
";

    let (graph, diagnostics) = load(&[("entry.yaml", entry), ("other.yaml", other)]);

    assert!(graph.is_some());
    assert_eq!(
        reported(&diagnostics),
        [(
            "OASTS2322",
            Severity::Warning,
            "Swagger 2.0 request body media 'text/plain' cannot carry the shared schema; it is typed as a string",
            Some(ENTRY),
            Some("/consumes/1"),
        )]
    );
}

#[test]
fn a_root_parameter_or_response_naming_another_document_becomes_the_component_it_names() {
    let entry = "swagger: '2.0'
info: {title: t, version: '1'}
paths:
  /a:
    post:
      parameters: [{$ref: '#/parameters/Shared'}, {$ref: '#/parameters/BodyAlias'}]
      responses: {'200': {$ref: '#/responses/Ok'}}
parameters:
  Shared: {$ref: 'parameters.yaml#/offset'}
  BodyAlias: {$ref: 'parameters.yaml#/pet'}
responses:
  Ok: {$ref: 'parameters.yaml#/ok'}
";
    let parameters = "offset: {name: offset, in: query, type: integer}\npet: {name: pet, in: body, schema: {type: object}}\nok: {description: ok, schema: {type: string}}\n";

    let (graph, diagnostics) = load(&[("entry.yaml", entry), ("parameters.yaml", parameters)]);

    assert_eq!(reported(&diagnostics), []);
    let graph = graph.expect("the graph loads");
    assert_eq!(
        entry_node(&graph, ""),
        concat!(
            r#"{"openapi":"3.0.4","info":{"title":"t","version":"1"},"#,
            r##""paths":{"/a":{"post":{"parameters":[{"$ref":"#/components/parameters/Shared"}],"##,
            r#""requestBody":{"content":{"application/json":{"schema":{"$ref":"parameters.yaml#/pet/schema"}}}},"#,
            r#""responses":{"200":{"description":"ok","content":{"application/json":{"schema":{"$ref":"parameters.yaml#/ok/schema"}}}}}}}},"#,
            r#""components":{"parameters":{"Shared":{"name":"offset","in":"query","schema":{"type":"integer"}}},"#,
            r#""requestBodies":{"BodyAlias":{"content":{"application/json":{"schema":{"$ref":"parameters.yaml#/pet/schema"}}}}},"#,
            r#""responses":{"Ok":{"description":"ok","content":{"application/json":{"schema":{"$ref":"parameters.yaml#/ok/schema"}}}}}}}"#
        )
    );
    let crate::loader::DocumentOrigin::Swagger2(origin) = &graph.entry().origin else {
        panic!("the entry is converted");
    };
    assert_eq!(
        [
            "/parameters/Shared",
            "/parameters/BodyAlias",
            "/responses/Ok/schema"
        ]
        .map(|pointer| origin
            .forward
            .image(pointer)
            .map(std::borrow::Cow::into_owned)),
        [
            Some("/components/parameters/Shared".to_owned()),
            Some("/components/requestBodies/BodyAlias".to_owned()),
            Some("/components/responses/Ok/content/application~1json/schema".to_owned()),
        ]
    );
}

#[test]
fn what_swagger_2_0_reads_as_data_in_a_parameter_or_response_another_document_defines_is_never_followed()
 {
    let entry = "swagger: '2.0'
info: {title: t, version: '1'}
paths:
  /a:
    get:
      produces: [application/json]
      parameters: [{$ref: 'parameters.yaml#/q'}, {$ref: 'parameters.yaml#/list'}]
      responses: {'200': {$ref: 'parameters.yaml#/ok'}}
";
    let parameters = "q: {name: q, in: query, type: string, default: {$ref: 'default.yaml'}, enum: [{$ref: 'enum.yaml'}]}
list: {name: list, in: query, type: array, items: {type: string, default: {$ref: 'items-default.yaml'}}}
ok: {description: ok, schema: {type: object}, examples: {application/json: {$ref: 'example.yaml'}}}
";

    let (graph, diagnostics) = load(&[("entry.yaml", entry), ("parameters.yaml", parameters)]);

    assert_eq!(reported(&diagnostics), []);
    let graph = graph.expect("the graph loads");
    assert_eq!(
        entry_node(&graph, "/paths/~1a/get"),
        concat!(
            r#"{"parameters":[{"name":"q","in":"query","schema":{"type":"string","default":{"$ref":"default.yaml"},"enum":[{"$ref":"enum.yaml"}]}},"#,
            r#"{"name":"list","in":"query","schema":{"type":"array","items":{"type":"string","default":{"$ref":"items-default.yaml"}}},"style":"form","explode":false}],"#,
            r#""responses":{"200":{"description":"ok","content":{"application/json":{"schema":{"$ref":"parameters.yaml#/ok/schema"},"example":{"$ref":"example.yaml"}}}}}}"#
        )
    );
    assert_eq!(
        graph
            .documents()
            .iter()
            .map(|document| document.source_id.as_str())
            .collect::<Vec<_>>(),
        [ENTRY, PARAMETERS]
    );
}

#[test]
fn a_header_reference_inside_a_response_another_document_defines_is_refused_where_it_is_written() {
    let entry = "swagger: '2.0'
info: {title: t, version: '1'}
paths:
  /a:
    get:
      produces: [application/json]
      responses: {'200': {$ref: 'parameters.yaml#/ok'}}
";
    let parameters = "ok: {description: ok, schema: {type: object}, headers: {X-Rate: {$ref: 'header.yaml'}, X-Tags: {type: array, items: {$ref: 'items.yaml#/Tag'}}}}\n";

    let (_workspace, graph, diagnostics) = load_in_workspace(&[
        ("entry.yaml", entry),
        ("parameters.yaml", parameters),
        ("items.yaml", "Tag: {type: string}\n"),
    ]);

    // The header is refused as it is in a response the entry writes itself, and the load goes on.
    assert_eq!(
        reported(&diagnostics),
        [(
            "OASTS2343",
            Severity::Error,
            "$ref 'header.yaml' to another document stands where Swagger 2.0 allows no reference, since only a schema, a parameter, a response or a path item may be one; the object holding it is ignored",
            Some(PARAMETERS),
            Some("/ok/headers/X-Rate/$ref"),
        )]
    );
    let graph = graph.expect("the graph loads");
    assert_eq!(
        entry_node(&graph, "/paths/~1a/get/responses"),
        r#"{"200":{"description":"ok","content":{"application/json":{"schema":{"$ref":"parameters.yaml#/ok/schema"}}},"headers":{"X-Tags":{"schema":{"type":"array","items":{"$ref":"items.yaml#/Tag"}}}}}}"#
    );
    // A header's items are a schema, so their reference is followed.
    let items = graph
        .resolve_from(
            graph.entry().id,
            "/paths/~1a/get/responses/200/headers/X-Tags/schema/items",
            "items.yaml#/Tag",
        )
        .map(|node| node.value.to_string())
        .map_err(|diagnostic| diagnostic.code);
    assert_eq!(items, Ok(r#"{"type":"string"}"#.to_owned()));
}

#[test]
fn a_parameter_another_document_defines_reads_the_schema_its_items_name_in_the_swagger_2_0_dialect()
{
    let entry = operation_with("[{$ref: 'parameters.yaml#/tags'}]");
    let parameters =
        "tags: {name: tags, in: query, type: array, items: {$ref: 'items.yaml#/Tag'}}\n";
    let items = "Tag: {type: string, x-nullable: true}\n";

    let (_workspace, graph, diagnostics) = load_in_workspace(&[
        ("entry.yaml", &entry),
        ("parameters.yaml", parameters),
        ("items.yaml", items),
    ]);

    assert_eq!(reported(&diagnostics), []);
    let graph = graph.expect("the graph loads");
    assert_eq!(
        entry_node(&graph, "/paths/~1a/get/parameters"),
        r#"[{"name":"tags","in":"query","schema":{"type":"array","items":{"$ref":"items.yaml#/Tag"}},"style":"form","explode":false}]"#
    );
    let node = graph
        .resolve_from(
            graph.entry().id,
            "/paths/~1a/get/parameters/0/schema/items",
            "items.yaml#/Tag",
        )
        .expect("the reference the copy writes resolves");
    // The items are a schema the Swagger 2.0 document reads, so they are rewritten in its dialect.
    assert_eq!(
        node.value.to_string(),
        r#"{"type":"string","nullable":true}"#
    );
}

#[test]
fn a_chain_from_a_document_of_parameters_into_a_converted_document_reads_it_as_openapi_3_0() {
    let entry = "swagger: '2.0'
info: {title: t, version: '1'}
paths:
  /a:
    get:
      produces: [application/json]
      responses: {'200': {$ref: 'parameters.yaml#/ok'}}
";
    let parameters = "ok: {$ref: 'other.yaml#/responses/Listed'}\n";
    let other = "swagger: '2.0'
info: {title: o, version: '1'}
paths: {}
responses:
  Listed: {description: listed, headers: {X-Tags: {type: array, items: {$ref: 'items.yaml#/Tag'}}}}
";
    let items = "Tag: {type: string}\n";

    let (_workspace, graph, diagnostics) = load_in_workspace(&[
        ("entry.yaml", entry),
        ("parameters.yaml", parameters),
        ("other.yaml", other),
        ("items.yaml", items),
    ]);

    assert_eq!(reported(&diagnostics), []);
    let graph = graph.expect("the graph loads");
    assert_eq!(
        entry_node(&graph, "/paths/~1a/get/responses"),
        r#"{"200":{"description":"listed","headers":{"X-Tags":{"schema":{"type":"array","items":{"$ref":"items.yaml#/Tag"}}}}}}"#
    );
    // Read as OpenAPI 3.0, the converted header's schema names the items, so the walk loads their document.
    let items = graph
        .resolve_from(
            graph.entry().id,
            "/paths/~1a/get/responses/200/headers/X-Tags/schema/items",
            "items.yaml#/Tag",
        )
        .map(|node| node.value.to_string())
        .map_err(|diagnostic| diagnostic.code);
    assert_eq!(items, Ok(r#"{"type":"string"}"#.to_owned()));
}

#[test]
fn a_problem_the_parser_finds_inside_a_copied_response_or_parameter_names_the_element_as_written() {
    let entry = "swagger: '2.0'
info: {title: t, version: '1'}
paths:
  /a:
    get:
      operationId: getA
      produces: [application/json]
      parameters: [{$ref: 'parameters.yaml#/type'}, {$ref: 'other.yaml#/parameters/auth'}]
      responses:
        '200': {$ref: 'parameters.yaml#/ok'}
        '201': {description: same, headers: {Content-Type: {type: string}}, schema: {type: string}}
";
    let parameters = "type: {name: Content-Type, in: header, type: string}
ok: {description: ok, headers: {Content-Type: {type: string}}, schema: {type: string}}
";
    let other = "swagger: '2.0'
info: {title: o, version: '1'}
paths: {}
parameters:
  auth: {name: Authorization, in: header, type: string}
";

    let (files, diagnostics) = compiled(
        &[
            ("entry.yaml", entry),
            ("parameters.yaml", parameters),
            ("other.yaml", other),
        ],
        "{ types: true }",
    );

    assert!(files.is_some());
    // The response written in place keeps the pointer of its header, and one copied from another document names the element.
    assert_eq!(
        reported(&diagnostics),
        [
            (
                "OASTS2113",
                Severity::Warning,
                "header parameter 'Content-Type' is ignored because OpenAPI reserves Accept, Content-Type, and Authorization",
                Some(ENTRY),
                Some("/paths/~1a/get/parameters/0"),
            ),
            (
                "OASTS2113",
                Severity::Warning,
                "header parameter 'Authorization' is ignored because OpenAPI reserves Accept, Content-Type, and Authorization",
                Some(ENTRY),
                Some("/paths/~1a/get/parameters/1"),
            ),
            (
                "OASTS2114",
                Severity::Warning,
                "response header 'Content-Type' is defined by the media type and is ignored",
                Some(ENTRY),
                Some("/paths/~1a/get/responses/200"),
            ),
            (
                "OASTS2114",
                Severity::Warning,
                "response header 'Content-Type' is defined by the media type and is ignored",
                Some(ENTRY),
                Some("/paths/~1a/get/responses/201/headers/Content-Type"),
            ),
        ]
    );
}

#[test]
fn every_pointer_inside_a_path_level_copy_names_the_element_as_written_in_each_operation() {
    let entry = "swagger: '2.0'
info: {title: t, version: '1'}
paths:
  /a:
    parameters: [{$ref: 'parameters.yaml#/pet'}]
    post:
      responses: {'200': {$ref: 'parameters.yaml#/ok'}}
    put:
      responses: {'200': {description: ok}}
  /b:
    parameters: [{$ref: 'parameters.yaml#/field'}]
    post:
      responses: {'200': {description: ok}}
    put:
      responses: {'200': {description: ok}}
";
    let parameters = "pet: {name: pet, in: body, schema: {type: object}}\nok: {description: ok, headers: {X-Id: {type: string}}}\nfield: {name: field, in: formData, type: integer}\n";

    let (graph, diagnostics) = load(&[("entry.yaml", entry), ("parameters.yaml", parameters)]);

    assert_eq!(reported(&diagnostics), []);
    let graph = graph.expect("the graph loads");
    assert_eq!(
        [
            "/paths/~1a/post/requestBody/content/application~1json/schema",
            "/paths/~1a/put/requestBody/content/application~1json/schema",
            "/paths/~1a/post/responses/200/headers/X-Id/schema",
            "/paths/~1a/post/responses/200/headers/X-Id",
            "/paths/~1a/post/responses/200/description",
            "/paths/~1a/put/responses/200/description",
            "/paths/~1b/post/requestBody/content/application~1x-www-form-urlencoded/schema/properties/field/type",
            "/paths/~1b/put/requestBody/content/application~1x-www-form-urlencoded/schema/properties/field/type",
        ]
        .map(|pointer| graph.origin_pointers()[ENTRY].origin(pointer).into_owned()),
        [
            "/paths/~1a/parameters/0",
            "/paths/~1a/parameters/0",
            "/paths/~1a/post/responses/200",
            "/paths/~1a/post/responses/200",
            "/paths/~1a/post/responses/200",
            "/paths/~1a/put/responses/200/description",
            "/paths/~1b/parameters/0",
            "/paths/~1b/parameters/0",
        ]
    );
}

const REFERENCED_PARAMETERS: &str = "swagger: '2.0'
info: {title: other, version: '1'}
paths:
  /unused:
    get:
      parameters:
        - {name: q, in: query, type: array, items: {type: string}, collectionFormat: nope}
      responses: {'200': {description: ok}}
parameters:
  Body: {name: body, in: body, schema: {type: object}}
  Body2: {name: body2, in: body, schema: {type: object}}
  bad: {name: bad, in: query, type: array, items: {type: string}, collectionFormat: tsv}
  unusedbad: {name: u, in: query, type: array, items: {type: string}, collectionFormat: zzz}
";

/// An entry naming three parameters of `other.yaml` and one of `frag.yaml`, with `definitions` given as YAML flow map members.
fn entry_naming_parameters(definitions: &str) -> String {
    format!(
        "swagger: '2.0'
info: {{title: t, version: '1'}}
paths:
  /pets:
    post:
      operationId: addPet
      parameters:
        - $ref: 'other.yaml#/parameters/Body'
        - $ref: 'other.yaml#/parameters/Body2'
        - $ref: 'other.yaml#/parameters/bad'
        - $ref: 'frag.yaml#/bad'
      responses: {{'201': {{description: ok}}}}
definitions: {{{definitions}}}
"
    )
}

const FRAGMENT_PARAMETER: &str =
    "bad: {name: fbad, in: header, type: array, items: {type: string}, collectionFormat: ssv}\n";

#[test]
fn a_load_that_stops_reports_a_referenced_document_only_where_the_walk_read_it_before_it_stopped() {
    let entry = entry_naming_parameters(
        "X: {$ref: 'other.yaml#/definitions/Missing'}, Y: {type: [string, integer]}",
    );

    let (graph, diagnostics) = load(&[
        ("entry.yaml", &entry),
        ("other.yaml", REFERENCED_PARAMETERS),
        ("frag.yaml", FRAGMENT_PARAMETER),
    ]);

    assert!(graph.is_none());
    // The entry reports everything, though the walk stopped before reaching `Y`; the referenced document only what the walk had read, so neither its unread path nor `unusedbad`.
    assert_eq!(
        reported(&diagnostics),
        [
            (
                "OASTS2331",
                Severity::Warning,
                "schema type lists ['string', 'integer'], which OpenAPI 3.0 cannot express; the type is dropped",
                Some(ENTRY),
                Some("/definitions/Y/type"),
            ),
            (
                "OASTS2311",
                Severity::Warning,
                "parameter 'bad' uses collectionFormat 'tsv', which OpenAPI 3.0 cannot express on a query parameter; it becomes a string the caller serializes",
                Some(OTHER),
                Some("/parameters/bad/collectionFormat"),
            ),
            (
                "OASTS2005",
                Severity::Error,
                "JSON Pointer '/definitions/Missing' does not resolve",
                Some(OTHER),
                Some("/definitions/Missing"),
            ),
        ]
    );
}

#[test]
fn a_load_that_stops_in_the_entry_reports_a_referenced_document_only_where_the_walk_read_it() {
    let entry = entry_naming_parameters("X: {$ref: 'missing.yaml'}, Y: {type: [string, integer]}");

    let (workspace, graph, diagnostics) = load_in_workspace(&[
        ("entry.yaml", &entry),
        ("other.yaml", REFERENCED_PARAMETERS),
        ("frag.yaml", FRAGMENT_PARAMETER),
    ]);

    assert!(graph.is_none());
    let missing = format!(
        "failed to canonicalize document '{}': No such file or directory (os error 2)",
        workspace.path().join("workspace/missing.yaml").display()
    );
    assert_eq!(
        reported(&diagnostics),
        [
            (
                "OASTS2331",
                Severity::Warning,
                "schema type lists ['string', 'integer'], which OpenAPI 3.0 cannot express; the type is dropped",
                Some(ENTRY),
                Some("/definitions/Y/type"),
            ),
            (
                "OASTS2311",
                Severity::Warning,
                "parameter 'bad' uses collectionFormat 'tsv', which OpenAPI 3.0 cannot express on a query parameter; it becomes a string the caller serializes",
                Some(OTHER),
                Some("/parameters/bad/collectionFormat"),
            ),
            (
                "OASTS1003",
                Severity::Error,
                missing.as_str(),
                Some(ENTRY),
                Some("/definitions/X/$ref"),
            ),
        ]
    );
}

#[test]
fn a_load_that_succeeds_reports_a_referenced_document_only_where_the_graph_reads_it() {
    let entry = entry_naming_parameters("Y: {type: [string, integer]}");

    let (graph, diagnostics) = load(&[
        ("entry.yaml", &entry),
        ("other.yaml", REFERENCED_PARAMETERS),
        ("frag.yaml", FRAGMENT_PARAMETER),
    ]);

    assert!(graph.is_some());
    assert_eq!(
        reported(&diagnostics),
        [
            (
                "OASTS2302",
                Severity::Error,
                "operation declares a second body parameter 'body2'; Swagger 2.0 allows one, so it is ignored",
                Some(ENTRY),
                Some("/paths/~1pets/post/parameters/1"),
            ),
            (
                "OASTS2331",
                Severity::Warning,
                "schema type lists ['string', 'integer'], which OpenAPI 3.0 cannot express; the type is dropped",
                Some(ENTRY),
                Some("/definitions/Y/type"),
            ),
            (
                "OASTS2311",
                Severity::Warning,
                "parameter 'bad' uses collectionFormat 'tsv', which OpenAPI 3.0 cannot express on a query parameter; it becomes a string the caller serializes",
                Some(OTHER),
                Some("/parameters/bad/collectionFormat"),
            ),
            (
                "OASTS2311",
                Severity::Warning,
                "parameter 'fbad' uses collectionFormat 'ssv', which OpenAPI 3.0 cannot express on a header parameter; it becomes a string the caller serializes",
                Some("workspace/frag.yaml"),
                Some("/bad/collectionFormat"),
            ),
        ]
    );
}

const REFERENCED_OBJECTS: &str =
    "q: {name: q, in: query, type: string}\nok: {description: ok, schema: {type: string}}\n";

/// The diagnostics, as code, message and pointer, and the converted entry of a load of `entry` beside `frag.yaml`, which defines [`REFERENCED_OBJECTS`].
fn loaded_with_fragment(entry: &str) -> (Vec<[String; 3]>, Option<String>) {
    let (graph, diagnostics) = load(&[("entry.yaml", entry), ("frag.yaml", REFERENCED_OBJECTS)]);
    (
        diagnostics
            .iter()
            .map(|diagnostic| {
                [
                    diagnostic.code.to_owned(),
                    diagnostic.message.clone(),
                    diagnostic
                        .json_pointer
                        .as_deref()
                        .unwrap_or_default()
                        .to_owned(),
                ]
            })
            .collect(),
        graph.map(|graph| entry_node(&graph, "")),
    )
}

#[test]
fn members_beside_a_reference_to_another_documents_parameter_or_response_are_never_read() {
    let beside = ", description: beside, schema: {$ref: 'missing2.yaml'}";
    let head = "swagger: '2.0'\ninfo: {title: t, version: '1'}\npaths:\n  /a:\n    get:\n";
    let sites = [
        (
            "a parameters list element",
            "      parameters: [{$ref: 'frag.yaml#/q'BESIDE}]\n      responses: {'200': {description: ok}}\n",
            r#"{"openapi":"3.0.4","info":{"title":"t","version":"1"},"paths":{"/a":{"get":{"parameters":[{"name":"q","in":"query","schema":{"type":"string"}}],"responses":{"200":{"description":"ok"}}}}}}"#,
        ),
        (
            "an operation response",
            "      responses: {'200': {$ref: 'frag.yaml#/ok'BESIDE}}\n",
            r#"{"openapi":"3.0.4","info":{"title":"t","version":"1"},"paths":{"/a":{"get":{"responses":{"200":{"description":"ok","content":{"application/json":{"schema":{"$ref":"frag.yaml#/ok/schema"}}}}}}}}}"#,
        ),
        (
            "a root parameter",
            "      parameters: [{$ref: '#/parameters/Q'}]\n      responses: {'200': {description: ok}}\nparameters:\n  Q: {$ref: 'frag.yaml#/q'BESIDE}\n",
            r##"{"openapi":"3.0.4","info":{"title":"t","version":"1"},"paths":{"/a":{"get":{"parameters":[{"$ref":"#/components/parameters/Q"}],"responses":{"200":{"description":"ok"}}}}},"components":{"parameters":{"Q":{"name":"q","in":"query","schema":{"type":"string"}}}}}"##,
        ),
        (
            "a root response",
            "      responses: {'200': {$ref: '#/responses/Ok'}}\nresponses:\n  Ok: {$ref: 'frag.yaml#/ok'BESIDE}\n",
            r#"{"openapi":"3.0.4","info":{"title":"t","version":"1"},"paths":{"/a":{"get":{"responses":{"200":{"description":"ok","content":{"application/json":{"schema":{"$ref":"frag.yaml#/ok/schema"}}}}}}}},"components":{"responses":{"Ok":{"description":"ok","content":{"application/json":{"schema":{"$ref":"frag.yaml#/ok/schema"}}}}}}}"#,
        ),
    ];

    let outcomes = sites.map(|(site, written, _)| {
        let load = |members: &str| {
            loaded_with_fragment(&format!("{head}{}", written.replace("BESIDE", members)))
        };
        (site, load(beside), load(""))
    });

    assert_eq!(
        outcomes,
        sites.map(|(site, _, expected)| {
            let outcome = (Vec::new(), Some(expected.to_owned()));
            (site, outcome.clone(), outcome)
        })
    );
}
