//! A document of schemas a Swagger 2.0 document reads is read in the Swagger 2.0 dialect: its schemas are rewritten where they stand, and one an OpenAPI document reads too keeps its keywords as written.

use super::graph_pass::compiled;
use super::loading::{ENTRY, load, reported};
use crate::diag::{DiagnosticSink, Severity};
use crate::ir::SchemaNode;
use crate::loader::{DocumentGraph, DocumentOrigin};
use crate::parse::parse;

const SCHEMAS: &str = "workspace/schemas.yaml";
const SHARED: &str = "workspace/shared.yaml";

/// The tree of the document `source_id` in a graph, as JSON.
fn tree(graph: &DocumentGraph, source_id: &str) -> String {
    let document = graph
        .documents()
        .iter()
        .find(|document| document.source_id == source_id)
        .unwrap_or_else(|| panic!("the graph holds {source_id}"));
    serde_json::to_string(&document.value).expect("serializes")
}

/// Whether the document `source_id` was rewritten in the Swagger 2.0 dialect.
fn is_rewritten(graph: &DocumentGraph, source_id: &str) -> bool {
    graph.documents().iter().any(|document| {
        document.source_id == source_id
            && matches!(document.origin, DocumentOrigin::Swagger2Fragment(_))
    })
}

/// A Swagger 2.0 entry whose `definitions` are `definitions`, YAML flow map members.
fn entry_reading(definitions: &str) -> String {
    format!(
        "swagger: '2.0'\ninfo: {{title: t, version: '1'}}\npaths: {{}}\ndefinitions: {{{definitions}}}\n"
    )
}

const EVERY_KEYWORD: &str = "type: object
$id: schemas.yaml
properties:
  nullable: {type: string, x-nullable: true}
  notNullable: {type: string, x-nullable: false}
  file: {type: file, format: ignored}
  discriminated: {type: object, discriminator: kind, properties: {kind: {type: string}}}
  pair: {type: [string, 'null']}
  list: {type: [string, integer, 'null']}
  bare: {type: array}
  tuple: {type: array, items: [{type: string}, {type: integer}]}
  either: {oneOf: [{type: file}, {x-nullable: true, type: integer}]}
  any: {anyOf: [{type: [integer]}]}
  never: {not: {type: array}}
  patterned: {patternProperties: {'^a': {type: file}}}
  referring: {$ref: '#/definitions/Inner', x-nullable: true, properties: {sibling: {type: file}}}
  data:
    type: object
    x-holder: {type: file}
    example: {type: file}
    default: {type: file}
    enum: [{type: file}]
definitions:
  Inner: {type: array, items: {x-nullable: true}}
";

#[test]
fn every_schema_keyword_a_document_of_schemas_writes_in_the_swagger_2_0_dialect_is_rewritten_where_it_stands()
 {
    let (graph, diagnostics) = load(&[
        ("entry.yaml", &entry_reading("Root: {$ref: 'schemas.yaml'}")),
        ("schemas.yaml", EVERY_KEYWORD),
    ]);

    let graph = graph.expect("the graph loads");
    // A reference keeps naming the node where it stands, `$id` stays for the loader that registered it, and data is never read as a schema.
    assert_eq!(
        tree(&graph, SCHEMAS),
        concat!(
            r#"{"type":"object","$id":"schemas.yaml","properties":{"#,
            r#""nullable":{"type":"string","nullable":true},"notNullable":{"type":"string"},"#,
            r#""file":{"type":"string","format":"binary"},"#,
            r#""discriminated":{"type":"object","discriminator":{"propertyName":"kind"},"properties":{"kind":{"type":"string"}}},"#,
            r#""pair":{"type":"string","nullable":true},"list":{},"bare":{"type":"array","items":{}},"tuple":{"type":"array","items":{}},"#,
            r#""either":{"oneOf":[{"type":"string","format":"binary"},{"nullable":true,"type":"integer"}]},"#,
            r#""any":{"anyOf":[{"type":"integer"}]},"never":{"not":{"type":"array","items":{}}},"#,
            r#""patterned":{"patternProperties":{"^a":{"type":"string","format":"binary"}}},"#,
            r##""referring":{"$ref":"#/definitions/Inner","nullable":true,"properties":{"sibling":{"type":"string","format":"binary"}}},"##,
            r#""data":{"type":"object","x-holder":{"type":"file"},"example":{"type":"file"},"default":{"type":"file"},"enum":[{"type":"file"}]}},"#,
            r#""definitions":{"Inner":{"type":"array","items":{"nullable":true}}}}"#
        )
    );
    assert_eq!(
        reported(&diagnostics),
        [
            (
                "OASTS2331",
                Severity::Warning,
                "schema type lists ['string', 'integer', 'null'], which OpenAPI 3.0 cannot express; the type is dropped",
                Some(SCHEMAS),
                Some("/properties/list/type"),
            ),
            (
                "OASTS2332",
                Severity::Warning,
                "array items given as a list of schemas, which OpenAPI 3.0 cannot express; items accept any value",
                Some(SCHEMAS),
                Some("/properties/tuple/items"),
            ),
        ]
    );
    // A compile reports what it finds in the document through this map, as for a converted document.
    let origins = graph.origin_pointers();
    assert_eq!(
        origins.keys().map(AsRef::as_ref).collect::<Vec<&str>>(),
        [ENTRY, SCHEMAS]
    );
    let origins = &origins[SCHEMAS];
    assert_eq!(
        [
            "/properties/nullable/nullable",
            "/properties/file/format",
            "/properties/discriminated/discriminator/propertyName",
            "/properties/pair/nullable",
            "/properties/bare/items",
            "/properties/never/not/items",
            "/properties/referring/nullable",
            "/definitions/Inner/items/nullable",
            "/properties/data/x-holder/type",
        ]
        .map(|pointer| origins.origin(pointer).into_owned()),
        [
            "/properties/nullable/x-nullable",
            "/properties/file/type",
            "/properties/discriminated/discriminator",
            "/properties/pair/type",
            "/properties/bare",
            "/properties/never/not",
            "/properties/referring/x-nullable",
            "/definitions/Inner/items/x-nullable",
            "/properties/data/x-holder/type",
        ]
    );
}

#[test]
fn a_schema_inside_a_document_of_schemas_whose_root_is_a_list_is_rewritten_alone() {
    let (graph, diagnostics) = load(&[
        (
            "entry.yaml",
            &entry_reading("First: {$ref: 'list.yaml#/0'}"),
        ),
        (
            "list.yaml",
            "- {type: file}\n- {type: string, x-nullable: true}\n",
        ),
    ]);

    let graph = graph.expect("the graph loads");
    assert_eq!(reported(&diagnostics), []);
    assert_eq!(
        tree(&graph, "workspace/list.yaml"),
        r#"[{"type":"string","format":"binary"},{"type":"string","x-nullable":true}]"#
    );
    assert_eq!(
        graph
            .origin_pointers()
            .get("workspace/list.yaml")
            .map(|origins| origins.origin("/0/format").into_owned()),
        Some("/0/type".to_owned())
    );
}

#[test]
fn a_problem_inside_a_rewritten_schema_names_the_key_as_written() {
    let (graph, _) = load(&[
        (
            "entry.yaml",
            &entry_reading("Bare: {$ref: 'schemas.yaml#/properties/bare'}"),
        ),
        ("schemas.yaml", EVERY_KEYWORD),
    ]);
    let graph = graph.expect("the graph loads");
    let mut sink = DiagnosticSink::new();

    let ir = parse(&graph, &mut sink).expect("the graph parses");

    let bare = ir
        .schemas
        .iter()
        .find(|schema| schema.source.source_id == SCHEMAS)
        .expect("the schema the entry names is materialized");
    let SchemaNode::Array { items, .. } = &bare.schema else {
        panic!("{:?}", bare.schema);
    };
    // The `items` the rewrite synthesized stands for the array that lacked it.
    assert_eq!(
        (
            bare.source.display(),
            items.meta().source.json_pointer.as_str(),
            items.meta().source.display()
        ),
        (
            "workspace/schemas.yaml#/properties/bare".to_owned(),
            "/properties/bare/items",
            "workspace/schemas.yaml#/properties/bare".to_owned()
        )
    );
}

#[test]
fn a_schema_named_under_a_key_the_rewrite_of_its_holder_removes_goes_with_it() {
    let entry =
        entry_reading("A: {$ref: 'gone.yaml#/A'}, Inside: {$ref: 'gone.yaml#/A/x-nullable'}");
    let gone = "A: {type: string, x-nullable: {type: file}}\n";
    let (graph, diagnostics) = load(&[("entry.yaml", &entry), ("gone.yaml", gone)]);

    let graph = graph.expect("the graph loads");
    assert_eq!(reported(&diagnostics), []);
    assert_eq!(
        tree(&graph, "workspace/gone.yaml"),
        r#"{"A":{"type":"string"}}"#
    );
    // A compile reports the reference at the pointer it wrote, as a reference to a removed node within one Swagger 2.0 document is reported.
    let (files, diagnostics) = compiled(
        &[("entry.yaml", &entry), ("gone.yaml", gone)],
        "{ types: true }",
    );
    assert!(files.is_none());
    assert_eq!(
        reported(&diagnostics)[..2],
        [
            (
                "OASTS2005",
                Severity::Error,
                "JSON Pointer '/A/x-nullable' does not resolve",
                Some("workspace/gone.yaml"),
                Some("/A/x-nullable"),
            ),
            (
                "OASTS2211",
                Severity::Error,
                "schema reference 'gone.yaml#/A/x-nullable' could not be resolved",
                Some(ENTRY),
                Some("/definitions/Inside"),
            ),
        ]
    );
}

#[test]
fn the_schema_of_a_body_parameter_or_response_another_document_defines_is_rewritten_where_it_stands()
 {
    let entry = "swagger: '2.0'
info: {title: t, version: '1'}
paths:
  /a:
    post:
      parameters: [{$ref: 'parameters.yaml#/pet'}]
      responses: {'200': {$ref: 'parameters.yaml#/download'}}
";
    let parameters = "pet: {name: pet, in: body, schema: {type: object, properties: {name: {type: string, x-nullable: true}}}}
download: {description: ok, schema: {type: file}}
";
    let (_workspace, graph, diagnostics) = super::loading::load_in_workspace(&[
        ("entry.yaml", entry),
        ("parameters.yaml", parameters),
    ]);

    let graph = graph.expect("the graph loads");
    assert_eq!(reported(&diagnostics), []);
    assert_eq!(
        tree(&graph, "workspace/parameters.yaml"),
        concat!(
            r#"{"pet":{"name":"pet","in":"body","schema":{"type":"object","properties":{"name":{"type":"string","nullable":true}}}},"#,
            r#""download":{"description":"ok","schema":{"type":"string","format":"binary"}}}"#
        )
    );
    // The request body the entry builds names the schema where it stands, which now reads as OpenAPI 3.0.
    let schema = graph
        .resolve_from(
            graph.entry().id,
            "/paths/~1a/post/requestBody/content/application~1json/schema",
            "parameters.yaml#/pet/schema",
        )
        .expect("the schema reference resolves");
    assert_eq!(
        schema.value.to_string(),
        r#"{"type":"object","properties":{"name":{"type":"string","nullable":true}}}"#
    );
}

#[test]
fn a_document_of_schemas_reached_through_another_is_rewritten_too() {
    let (graph, diagnostics) = load(&[
        (
            "entry.yaml",
            &entry_reading("A: {$ref: 'first.yaml#/A'}, E: {type: string}"),
        ),
        (
            "first.yaml",
            "A: {x-nullable: true, properties: {b: {$ref: 'second.yaml#/B'}, back: {$ref: 'entry.yaml#/definitions/E'}}}\n",
        ),
        ("second.yaml", "B: {type: file}\nUnread: {type: file}\n"),
    ]);

    let graph = graph.expect("the graph loads");
    assert_eq!(reported(&diagnostics), []);
    assert_eq!(
        tree(&graph, "workspace/first.yaml"),
        r##"{"A":{"nullable":true,"properties":{"b":{"$ref":"second.yaml#/B"},"back":{"$ref":"entry.yaml#/definitions/E"}}}}"##
    );
    assert_eq!(
        tree(&graph, "workspace/second.yaml"),
        r#"{"B":{"type":"string","format":"binary"},"Unread":{"type":"file"}}"#
    );
    assert_eq!(
        tree(&graph, ENTRY),
        r##"{"openapi":"3.0.4","info":{"title":"t","version":"1"},"paths":{},"components":{"schemas":{"A":{"$ref":"first.yaml#/A"},"E":{"type":"string"}}}}"##
    );
}

#[test]
fn a_document_of_schemas_only_an_openapi_document_reads_or_that_holds_nothing_to_rewrite_is_read_as_written()
 {
    let openapi = "openapi: 3.0.4
info: {title: o, version: '1'}
paths: {}
components:
  schemas:
    O: {$ref: 'only.yaml#/X'}
";
    let only = "X: {type: file, x-nullable: true, items: [{type: string}]}\n";
    let (graph, diagnostics) = load(&[
        (
            "entry.yaml",
            &entry_reading(
                "O: {$ref: 'openapi.yaml#/components/schemas/O'}, S: {$ref: 'schemas.yaml#/properties/file'}, P: {$ref: 'plain.yaml#/P'}",
            ),
        ),
        ("openapi.yaml", openapi),
        ("only.yaml", only),
        ("schemas.yaml", EVERY_KEYWORD),
        (
            "plain.yaml",
            "P: {type: string, properties: {q: {type: integer}}}\n",
        ),
    ]);

    let graph = graph.expect("the graph loads");
    assert_eq!(reported(&diagnostics), []);
    assert_eq!(
        tree(&graph, "workspace/only.yaml"),
        r#"{"X":{"type":"file","x-nullable":true,"items":[{"type":"string"}]}}"#
    );
    assert_eq!(
        tree(&graph, "workspace/plain.yaml"),
        r#"{"P":{"type":"string","properties":{"q":{"type":"integer"}}}}"#
    );
    // Only a document something was rewritten in maps pointers back to what the user wrote.
    assert_eq!(
        graph
            .origin_pointers()
            .keys()
            .map(AsRef::as_ref)
            .collect::<Vec<&str>>(),
        [ENTRY, SCHEMAS]
    );
}

const SHARED_SCHEMAS: &str = "Foo:
  type: object
  x-nullable: true
  properties:
    bar:
      type: file
      properties:
        inner: {x-nullable: true}
        plain: {type: string}
        tuple: {items: [{type: file}]}
        listed: {type: [string, 'null']}
        bare: {type: array}
        discriminated: {discriminator: kind}
        untyped: {description: d}
    other: {type: file}
Plain: {type: string, properties: {deep: {type: integer}}}
Solo: {type: file}
";

/// A Swagger 2.0 entry naming `definitions` in the order given, beside a second Swagger 2.0 document and two OpenAPI documents that read the same document of schemas.
fn shared_graph(definitions: &[&str]) -> Vec<(&'static str, String)> {
    let openapi = |title: &str| {
        format!(
            "openapi: 3.0.4\ninfo: {{title: {title}, version: '1'}}\npaths: {{}}\ncomponents:\n  schemas:\n    O: {{$ref: 'shared.yaml#/Foo'}}\n    P: {{$ref: 'shared.yaml#/Plain'}}\n"
        )
    };
    vec![
        ("entry.yaml", entry_reading(&definitions.join(", "))),
        (
            "beta.yaml",
            "swagger: '2.0'\ninfo: {title: b, version: '1'}\npaths: {}\ndefinitions:\n  S: {$ref: 'shared.yaml#/Foo/properties/bar'}\n".to_owned(),
        ),
        ("alpha.yaml", openapi("a")),
        ("zeta.yaml", openapi("z")),
        ("shared.yaml", SHARED_SCHEMAS.to_owned()),
    ]
}

const SHARED_DEFINITIONS: [&str; 6] = [
    "Z: {$ref: 'zeta.yaml#/components/schemas/O'}",
    "S: {$ref: 'shared.yaml#/Foo/properties/bar'}",
    "Plain: {$ref: 'shared.yaml#/Plain'}",
    "Solo: {$ref: 'shared.yaml#/Solo'}",
    "B: {$ref: 'beta.yaml#/definitions/S'}",
    "A: {$ref: 'alpha.yaml#/components/schemas/O'}",
];

#[test]
fn a_schema_an_openapi_document_reads_too_keeps_its_swagger_2_0_keywords_and_reports_them() {
    let files = shared_graph(&SHARED_DEFINITIONS);
    let files = files
        .iter()
        .map(|(name, contents)| (*name, contents.as_str()))
        .collect::<Vec<_>>();

    let (graph, diagnostics) = load(&files);

    let graph = graph.expect("the graph loads");
    let shared = |pointer: &'static str| {
        (
            "OASTS2342",
            Severity::Error,
            "schema is reached from the Swagger 2.0 document 'workspace/beta.yaml' and the OpenAPI document 'workspace/alpha.yaml', so its Swagger 2.0 keywords would change what the OpenAPI document reads; split it into two documents",
            Some(SHARED),
            Some(pointer),
        )
    };
    // The OpenAPI documents read `/Foo` and so everything inside it; what only they read is left alone, and what both read and holds nothing to rewrite is shared silently.
    assert_eq!(
        reported(&diagnostics),
        [
            shared("/Foo/properties/bar"),
            shared("/Foo/properties/bar/properties/inner"),
            shared("/Foo/properties/bar/properties/tuple"),
            shared("/Foo/properties/bar/properties/tuple/items/0"),
            shared("/Foo/properties/bar/properties/listed"),
            shared("/Foo/properties/bar/properties/bare"),
            shared("/Foo/properties/bar/properties/discriminated"),
        ]
    );
    assert_eq!(
        tree(&graph, SHARED),
        concat!(
            r#"{"Foo":{"type":"object","x-nullable":true,"properties":{"bar":{"type":"file","properties":{"inner":{"x-nullable":true},"plain":{"type":"string"},"tuple":{"items":[{"type":"file"}]},"listed":{"type":["string","null"]},"bare":{"type":"array"},"discriminated":{"discriminator":"kind"},"untyped":{"description":"d"}}},"other":{"type":"file"}}},"#,
            r#""Plain":{"type":"string","properties":{"deep":{"type":"integer"}}},"Solo":{"type":"string","format":"binary"}}"#
        )
    );
    assert!(is_rewritten(&graph, SHARED));
}

#[test]
fn the_order_the_entry_names_documents_in_changes_neither_trees_nor_diagnostics() {
    let snapshot = |definitions: &[&str]| {
        let files = shared_graph(definitions);
        let files = files
            .iter()
            .map(|(name, contents)| (*name, contents.as_str()))
            .collect::<Vec<_>>();
        let (graph, diagnostics) = load(&files);
        let graph = graph.expect("the graph loads");
        let trees = [
            "workspace/alpha.yaml",
            "workspace/beta.yaml",
            SHARED,
            "workspace/zeta.yaml",
        ]
        .map(|source_id| tree(&graph, source_id));
        let diagnostics = reported(&diagnostics)
            .into_iter()
            .map(|(code, _, message, source, pointer)| {
                (
                    code.to_owned(),
                    message.to_owned(),
                    source.map(str::to_owned),
                    pointer.map(str::to_owned),
                )
            })
            .collect::<Vec<_>>();
        (trees, diagnostics)
    };
    let mut reversed = SHARED_DEFINITIONS;
    reversed.reverse();

    let (forward_trees, forward_diagnostics) = snapshot(&SHARED_DEFINITIONS);
    let (backward_trees, backward_diagnostics) = snapshot(&reversed);

    assert_eq!(forward_trees, backward_trees);
    assert_eq!(forward_diagnostics, backward_diagnostics);
    assert_eq!(
        forward_diagnostics
            .iter()
            .map(|(_, message, _, _)| message.as_str())
            .collect::<Vec<_>>(),
        ["schema is reached from the Swagger 2.0 document 'workspace/beta.yaml' and the OpenAPI document 'workspace/alpha.yaml', so its Swagger 2.0 keywords would change what the OpenAPI document reads; split it into two documents";
            7]
    );
}

#[test]
fn a_list_of_items_an_openapi_document_reads_into_is_kept_and_reported() {
    let openapi = "openapi: 3.0.4
info: {title: o, version: '1'}
paths: {}
components:
  schemas:
    O: {$ref: 'tuple.yaml#/T/items/0'}
";
    let (graph, diagnostics) = load(&[
        (
            "entry.yaml",
            &entry_reading(
                "T: {$ref: 'tuple.yaml#/T'}, O: {$ref: 'openapi.yaml#/components/schemas/O'}",
            ),
        ),
        ("openapi.yaml", openapi),
        (
            "tuple.yaml",
            "T: {type: array, items: [{type: string}, {type: file}]}\nU: {type: array, items: [{type: string}]}\n",
        ),
    ]);

    let graph = graph.expect("the graph loads");
    let shared = |pointer| {
        (
            "OASTS2342",
            Severity::Error,
            "schema is reached from the Swagger 2.0 document 'workspace/entry.yaml' and the OpenAPI document 'workspace/openapi.yaml', so its Swagger 2.0 keywords would change what the OpenAPI document reads; split it into two documents",
            Some("workspace/tuple.yaml"),
            Some(pointer),
        )
    };
    // Rewriting `/T` would drop the list the OpenAPI document reads into, so `/T` keeps it, and an element the OpenAPI document does not read is still rewritten.
    assert_eq!(reported(&diagnostics), [shared("/T")]);
    assert_eq!(
        tree(&graph, "workspace/tuple.yaml"),
        r#"{"T":{"type":"array","items":[{"type":"string"},{"type":"string","format":"binary"}]},"U":{"type":"array","items":[{"type":"string"}]}}"#
    );
}

#[test]
fn a_parameter_an_openapi_document_reads_from_a_document_of_parameters_reaches_schemas_by_openapi_rules()
 {
    let entry = "openapi: 3.0.3
info: {title: t, version: '1'}
paths:
  /a:
    get:
      parameters: [{$ref: 'parameters.yaml#/p'}]
      responses: {'200': {description: ok}}
components:
  schemas:
    Pet: {$ref: 'v2.yaml#/definitions/Pet'}
";
    let parameters = "p: {name: p, in: query, content: {application/json: {schema: {$ref: 'shared.yaml#/S'}}}}\n";
    let swagger = "swagger: '2.0'\ninfo: {title: v, version: '1'}\npaths: {}\ndefinitions:\n  Pet: {$ref: 'shared.yaml#/S'}\n";

    let (graph, diagnostics) = load(&[
        ("entry.yaml", entry),
        ("parameters.yaml", parameters),
        ("v2.yaml", swagger),
        ("shared.yaml", "S: {type: string, x-nullable: true}\n"),
    ]);

    let graph = graph.expect("the graph loads");
    // The parameter is OpenAPI 3.0, so the schema under its `content` is one the OpenAPI document reads too.
    assert_eq!(
        reported(&diagnostics),
        [(
            "OASTS2342",
            Severity::Error,
            "schema is reached from the Swagger 2.0 document 'workspace/v2.yaml' and the OpenAPI document 'workspace/entry.yaml', so its Swagger 2.0 keywords would change what the OpenAPI document reads; split it into two documents",
            Some(SHARED),
            Some("/S"),
        )]
    );
    assert_eq!(
        tree(&graph, SHARED),
        r#"{"S":{"type":"string","x-nullable":true}}"#
    );
}
