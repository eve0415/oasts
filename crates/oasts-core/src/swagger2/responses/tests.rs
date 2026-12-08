use serde_json::{Map, Value, json};

use crate::diag::Severity;
use crate::swagger2::Conversion;
use crate::swagger2::tests::converted;

const SOURCE: &str = "workspace/openapi.yaml";

/// Converts a document whose one operation, `GET /p`, declares `responses` and, when given, `produces`.
fn get(produces: Option<Value>, responses: Value) -> Conversion {
    let mut operation = Map::new();
    if let Some(produces) = produces {
        operation.insert("produces".to_owned(), produces);
    }
    operation.insert("responses".to_owned(), responses);
    converted(json!({ "swagger": "2.0", "paths": { "/p": { "get": operation } } }))
}

fn text(value: &Value) -> String {
    serde_json::to_string(value).expect("serializes")
}

fn responses(conversion: &Conversion) -> String {
    text(&conversion.value["paths"]["/p"]["get"]["responses"])
}

fn diagnostics(conversion: &Conversion) -> Vec<(&str, Severity, String, &str)> {
    conversion
        .diagnostics
        .iter()
        .map(|diagnostic| {
            assert_eq!(diagnostic.source_id.as_deref(), Some(SOURCE));
            (
                diagnostic.code,
                diagnostic.severity,
                diagnostic.message.clone(),
                diagnostic.json_pointer.as_deref().unwrap_or_default(),
            )
        })
        .collect()
}

fn header_format(
    name: &str,
    format: &str,
    pointer: &'static str,
) -> (&'static str, Severity, String, &'static str) {
    (
        "OASTS2311",
        Severity::Warning,
        format!(
            "response header '{name}' uses collectionFormat '{format}', which OpenAPI 3.0 cannot express; it is read as a string"
        ),
        pointer,
    )
}

#[test]
fn a_response_schema_becomes_content_where_schema_stood_under_each_produces_media() {
    let conversion = converted(json!({
        "swagger": "2.0",
        "produces": ["application/json", "application/vnd.pets+json"],
        "paths": { "/p": { "get": { "responses": {
            "200": {
                "x-first": 1,
                "description": "pets",
                "schema": { "$ref": "#/definitions/Pet" },
                "content": { "text/plain": {} },
                "links": { "self": {} },
                "x-last": 2
            }
        } } } },
        "definitions": { "Pet": { "type": "object" } }
    }));

    assert_eq!(
        text(&conversion.value),
        concat!(
            r#"{"openapi":"3.0.4","paths":{"/p":{"get":{"responses":{"200":{"x-first":1,"description":"pets","content":{"#,
            r##""application/json":{"schema":{"$ref":"#/components/schemas/Pet"}},"##,
            r##""application/vnd.pets+json":{"schema":{"$ref":"#/components/schemas/Pet"}}},"##,
            r#""links":{"self":{}},"x-last":2}}}}},"components":{"schemas":{"Pet":{"type":"object"}}}}"#
        )
    );
    let origin = |pointer: &str| conversion.reverse.origin(pointer).into_owned();
    let response = "/paths/~1p/get/responses/200";
    assert_eq!(origin(&format!("{response}/content")), response);
    assert_eq!(
        origin(&format!("{response}/content/application~1json")),
        response
    );
    assert_eq!(
        origin(&format!(
            "{response}/content/application~1vnd.pets+json/schema"
        )),
        format!("{response}/schema")
    );
    assert_eq!(
        origin(&format!("{response}/content/application~1json/schema/$ref")),
        format!("{response}/schema/$ref")
    );
    assert_eq!(
        origin(&format!("{response}/description")),
        format!("{response}/description")
    );
    assert!(conversion.diagnostics.is_empty());
}

#[test]
fn the_operations_produces_overrides_the_roots_and_an_empty_one_clears_it() {
    let response = json!({ "200": { "description": "ok", "schema": { "type": "object" } } });
    let conversion = converted(json!({
        "swagger": "2.0",
        "produces": ["application/vnd.root+json"],
        "paths": { "/p": {
            "get": { "produces": ["application/vnd.own+json"], "responses": response.clone() },
            "put": { "produces": [], "responses": response.clone() },
            "post": { "responses": response }
        } }
    }));

    let content = |method: &str| {
        text(&conversion.value["paths"]["/p"][method]["responses"]["200"]["content"])
    };
    assert_eq!(
        content("get"),
        r#"{"application/vnd.own+json":{"schema":{"type":"object"}}}"#
    );
    assert_eq!(
        content("put"),
        r#"{"application/json":{"schema":{"type":"object"}}}"#
    );
    assert_eq!(
        content("post"),
        r#"{"application/vnd.root+json":{"schema":{"type":"object"}}}"#
    );
    assert_eq!(
        text(&conversion.value["paths"]["/p"]["get"]),
        r#"{"responses":{"200":{"description":"ok","content":{"application/vnd.own+json":{"schema":{"type":"object"}}}}}}"#
    );
}

#[test]
fn a_response_without_schema_has_no_content_and_drops_its_examples() {
    let conversion = get(
        Some(json!(["application/json"])),
        json!({ "204": { "description": "gone", "examples": { "application/json": { "a": 1 } } } }),
    );

    assert_eq!(responses(&conversion), r#"{"204":{"description":"gone"}}"#);
}

#[test]
fn examples_move_into_content_for_the_media_present_and_the_others_are_dropped() {
    let conversion = get(
        Some(json!(["application/json", "text/csv", "application/xml"])),
        json!({ "200": {
            "examples": {
                "application/xml": "<pet/>",
                "text/csv": "id,name",
                "application/yaml": "id: 1",
                "application/json": { "id": 1, "$ref": "#/definitions/Pet" }
            },
            "description": "a pet",
            "schema": { "type": "string" }
        } }),
    );

    assert_eq!(
        responses(&conversion),
        concat!(
            r#"{"200":{"description":"a pet","content":{"#,
            r##""application/json":{"schema":{"type":"string"},"example":{"id":1,"$ref":"#/definitions/Pet"}},"##,
            r#""text/csv":{"schema":{"type":"string"},"example":"id,name"}}}}"#
        )
    );
    assert_eq!(
        conversion
            .reverse
            .origin("/paths/~1p/get/responses/200/content/text~1csv/example"),
        "/paths/~1p/get/responses/200/examples/text~1csv"
    );
    assert_eq!(
        conversion
            .reverse
            .origin("/paths/~1p/get/responses/200/content/application~1json/example/id"),
        "/paths/~1p/get/responses/200/examples/application~1json/id"
    );
}

#[test]
fn examples_that_are_not_a_map_are_dropped() {
    let conversion = get(
        None,
        json!({ "200": { "description": "ok", "schema": {}, "examples": ["a"] } }),
    );

    assert_eq!(
        responses(&conversion),
        r#"{"200":{"description":"ok","content":{"application/json":{"schema":{}}}}}"#
    );
}

#[test]
fn a_file_response_with_only_json_family_produces_is_application_octet_stream() {
    let file = json!({ "200": { "description": "a file", "schema": { "type": "file", "format": "png" } } });
    let absent = get(None, file.clone());
    let empty = get(Some(json!([])), file.clone());
    let json_only = get(
        Some(json!(["application/json", "Application/Problem+JSON"])),
        file,
    );

    let octet_stream = r#"{"200":{"description":"a file","content":{"application/octet-stream":{"schema":{"type":"string","format":"binary"}}}}}"#;
    assert_eq!(responses(&absent), octet_stream);
    assert_eq!(responses(&empty), octet_stream);
    assert_eq!(responses(&json_only), octet_stream);
    assert_eq!(
        absent
            .reverse
            .origin("/paths/~1p/get/responses/200/content/application~1octet-stream/schema/format"),
        "/paths/~1p/get/responses/200/schema/type"
    );
    assert!(json_only.diagnostics.is_empty());
}

#[test]
fn a_file_response_gives_each_media_but_json_family_ones_the_binary_schema() {
    let conversion = get(
        Some(json!([
            "image/png",
            "application/json",
            "text/plain",
            "application/xml"
        ])),
        json!({ "200": { "description": "a file", "schema": { "type": "file" } } }),
    );
    let xml_only = get(
        Some(json!(["application/json", "text/xml"])),
        json!({ "200": { "description": "a file", "schema": { "type": "file" } } }),
    );

    assert_eq!(
        responses(&conversion),
        concat!(
            r#"{"200":{"description":"a file","content":{"#,
            r#""image/png":{"schema":{"type":"string","format":"binary"}},"#,
            r#""text/plain":{"schema":{"type":"string","format":"binary"}},"#,
            r#""application/xml":{"schema":{"type":"string","format":"binary"}}}}}"#
        )
    );
    assert_eq!(
        responses(&xml_only),
        r#"{"200":{"description":"a file","content":{"text/xml":{"schema":{"type":"string","format":"binary"}}}}}"#
    );
    assert!(conversion.diagnostics.is_empty());
    assert!(xml_only.diagnostics.is_empty());
}

#[test]
fn a_file_schema_behind_a_reference_chain_is_a_file_response() {
    let conversion = converted(json!({
        "swagger": "2.0",
        "paths": { "/p": { "get": {
            "produces": ["application/problem+json", "application/json"],
            "responses": {
                "200": { "description": "a file", "schema": { "$ref": "#/definitions/Alias" } }
            }
        } } },
        "definitions": { "Alias": { "$ref": "#/definitions/File" }, "File": { "type": "file" } }
    }));

    assert_eq!(
        text(&conversion.value),
        concat!(
            r#"{"openapi":"3.0.4","paths":{"/p":{"get":{"responses":{"200":{"description":"a file","content":{"#,
            r##""application/octet-stream":{"schema":{"$ref":"#/components/schemas/Alias"}}}}}}}},"##,
            r##""components":{"schemas":{"Alias":{"$ref":"#/components/schemas/File"},"File":{"type":"string","format":"binary"}}}}"##
        )
    );
    assert!(conversion.diagnostics.is_empty());
}

#[test]
fn the_media_rule_reports_a_media_once_across_status_codes_and_reads_urlencoded_as_text() {
    let conversion = get(
        Some(json!([
            "application/json",
            "application/x-www-form-urlencoded",
            "application/xml"
        ])),
        json!({
            "200": { "description": "ok", "schema": { "type": "object" } },
            "default": { "description": "error", "schema": { "type": "object" } }
        }),
    );

    let content = concat!(
        r#""content":{"application/json":{"schema":{"type":"object"}},"#,
        r#""application/x-www-form-urlencoded":{"schema":{"type":"string"}}}"#
    );
    assert_eq!(
        responses(&conversion),
        format!(
            r#"{{"200":{{"description":"ok",{content}}},"default":{{"description":"error",{content}}}}}"#
        )
    );
    assert_eq!(
        diagnostics(&conversion),
        vec![
            (
                "OASTS2322",
                Severity::Warning,
                "Swagger 2.0 response media 'application/x-www-form-urlencoded' cannot carry the shared schema; it is typed as a string".to_owned(),
                "/paths/~1p/get/produces/1"
            ),
            (
                "OASTS2321",
                Severity::Warning,
                "Swagger 2.0 response media 'application/xml' is XML, which Oasts does not support; it is omitted and the operation keeps its other media".to_owned(),
                "/paths/~1p/get/produces/2"
            ),
        ]
    );
    assert_eq!(
        conversion.reverse.origin(
            "/paths/~1p/get/responses/default/content/application~1x-www-form-urlencoded/schema"
        ),
        "/paths/~1p/get/responses/default/schema"
    );
}

#[test]
fn a_produces_that_is_not_a_list_of_strings_is_reported_once_and_ignored() {
    let conversion = get(
        Some(json!("application/json")),
        json!({
            "200": { "description": "ok", "schema": {} },
            "201": { "description": "made", "schema": {} }
        }),
    );

    assert_eq!(
        responses(&conversion),
        concat!(
            r#"{"200":{"description":"ok","content":{"application/json":{"schema":{}}}},"#,
            r#""201":{"description":"made","content":{"application/json":{"schema":{}}}}}"#
        )
    );
    assert_eq!(
        diagnostics(&conversion),
        vec![(
            "OASTS2102",
            Severity::Error,
            "'produces' must be a list of media type strings; the value is ignored".to_owned(),
            "/paths/~1p/get/produces"
        )]
    );
}

#[test]
fn header_type_keywords_move_into_schema_where_type_stood() {
    let conversion = get(
        None,
        json!({ "200": { "description": "ok", "headers": {
            "x-next": { "description": "next page", "type": "string", "format": "uri", "x-owner": "team" },
            "X-Rate": {
                "x-first": 1, "type": "integer", "maximum": 10, "required": true, "x-example": 5,
                "x-nullable": true, "collectionFormat": "ssv", "style": "simple", "schema": {}, "content": {},
                "explode": true, "example": 1, "allowEmptyValue": true
            },
            "X-Untyped": { "description": "d", "enum": ["a"], "default": "a" },
            "X-Odd": "not a header"
        } } }),
    );

    assert_eq!(
        text(&conversion.value["paths"]["/p"]["get"]["responses"]["200"]["headers"]),
        concat!(
            r#"{"x-next":{"description":"next page","schema":{"type":"string","format":"uri"},"x-owner":"team"},"#,
            r#""X-Rate":{"x-first":1,"schema":{"type":"integer","maximum":10,"nullable":true},"example":5,"allowEmptyValue":true},"#,
            r#""X-Untyped":{"description":"d","schema":{"enum":["a"],"default":"a"}},"#,
            r#""X-Odd":"not a header"}"#
        )
    );
    let origin = |pointer: &str| conversion.reverse.origin(pointer).into_owned();
    let headers = "/paths/~1p/get/responses/200/headers";
    assert_eq!(
        origin(&format!("{headers}/x-next/schema")),
        format!("{headers}/x-next")
    );
    assert_eq!(
        origin(&format!("{headers}/X-Rate/schema/maximum")),
        format!("{headers}/X-Rate/maximum")
    );
    assert_eq!(
        origin(&format!("{headers}/X-Rate/schema/nullable")),
        format!("{headers}/X-Rate/x-nullable")
    );
    assert_eq!(
        origin(&format!("{headers}/X-Rate/example")),
        format!("{headers}/X-Rate/x-example")
    );
    assert!(conversion.diagnostics.is_empty());
}

#[test]
fn headers_that_are_not_a_map_are_copied_for_the_parser_to_report() {
    let conversion = get(
        None,
        json!({ "200": { "description": "ok", "headers": ["X-A"] } }),
    );

    assert_eq!(
        responses(&conversion),
        r#"{"200":{"description":"ok","headers":["X-A"]}}"#
    );
}

#[test]
fn an_array_header_in_csv_keeps_its_schema_and_writes_no_style() {
    let conversion = get(
        None,
        json!({ "200": { "description": "ok", "headers": {
            "X-Csv": { "type": "array", "items": { "type": "string" }, "collectionFormat": "csv" },
            "X-Absent": { "type": "array", "items": { "type": "integer" } },
            "X-Scalar": { "type": "string", "collectionFormat": "pipes" }
        } } }),
    );

    assert_eq!(
        text(&conversion.value["paths"]["/p"]["get"]["responses"]["200"]["headers"]),
        concat!(
            r#"{"X-Csv":{"schema":{"type":"array","items":{"type":"string"}}},"#,
            r#""X-Absent":{"schema":{"type":"array","items":{"type":"integer"}}},"#,
            r#""X-Scalar":{"schema":{"type":"string"}}}"#
        )
    );
    assert!(conversion.diagnostics.is_empty());
}

#[test]
fn an_array_header_another_collection_format_would_split_is_read_as_a_string() {
    let conversion = get(
        None,
        json!({ "200": { "description": "ok", "headers": {
            "X-Ssv": { "description": "spaces", "type": "array", "items": { "type": "string" }, "collectionFormat": "ssv" },
            "X-Pipes": { "type": "array", "items": { "type": "string" }, "collectionFormat": "pipes" },
            "X-Tsv": { "type": "array", "items": { "type": "string" }, "collectionFormat": "tsv" },
            "X-Nested": {
                "type": "array",
                "items": { "type": "array", "items": { "type": "string" }, "collectionFormat": "pipes" }
            }
        } } }),
    );

    let string_form = |description: &str| {
        format!(
            r#"{{{description}"content":{{"text/plain":{{"schema":{{"type":"array","items":{{"type":"string"}}}}}}}}}}"#
        )
    };
    assert_eq!(
        text(&conversion.value["paths"]["/p"]["get"]["responses"]["200"]["headers"]),
        format!(
            r#"{{"X-Ssv":{},"X-Pipes":{},"X-Tsv":{},"X-Nested":{{"content":{{"text/plain":{{"schema":{{"type":"array","items":{{"type":"array","items":{{"type":"string"}}}}}}}}}}}}}}"#,
            string_form(r#""description":"spaces","#),
            string_form(""),
            string_form("")
        )
    );
    let headers = "/paths/~1p/get/responses/200/headers";
    assert_eq!(
        diagnostics(&conversion),
        vec![
            header_format(
                "X-Ssv",
                "ssv",
                "/paths/~1p/get/responses/200/headers/X-Ssv/collectionFormat"
            ),
            header_format(
                "X-Pipes",
                "pipes",
                "/paths/~1p/get/responses/200/headers/X-Pipes/collectionFormat"
            ),
            header_format(
                "X-Tsv",
                "tsv",
                "/paths/~1p/get/responses/200/headers/X-Tsv/collectionFormat"
            ),
            (
                "OASTS2311",
                Severity::Warning,
                "response header 'X-Nested' nests a collectionFormat inside items, which OpenAPI 3.0 cannot express; it is read as a string".to_owned(),
                "/paths/~1p/get/responses/200/headers/X-Nested/items/collectionFormat"
            ),
        ]
    );
    let origin = |pointer: &str| conversion.reverse.origin(pointer).into_owned();
    assert_eq!(
        origin(&format!("{headers}/X-Ssv/content")),
        format!("{headers}/X-Ssv")
    );
    assert_eq!(
        origin(&format!("{headers}/X-Ssv/content/text~1plain")),
        format!("{headers}/X-Ssv")
    );
    assert_eq!(
        origin(&format!("{headers}/X-Ssv/content/text~1plain/schema/items")),
        format!("{headers}/X-Ssv/items")
    );
}

#[test]
fn an_invalid_header_collection_format_is_reported_and_read_as_csv() {
    let conversion = get(
        None,
        json!({ "200": { "description": "ok", "headers": {
            "X-Multi": { "type": "array", "items": { "type": "string" }, "collectionFormat": "multi" },
            "X-Pipe": { "type": "array", "items": { "type": "string" }, "collectionFormat": "pipe" }
        } } }),
    );

    assert_eq!(
        text(&conversion.value["paths"]["/p"]["get"]["responses"]["200"]["headers"]),
        concat!(
            r#"{"X-Multi":{"schema":{"type":"array","items":{"type":"string"}}},"#,
            r#""X-Pipe":{"schema":{"type":"array","items":{"type":"string"}}}}"#
        )
    );
    let invalid = |pointer| {
        (
            "OASTS2102",
            Severity::Error,
            "header.collectionFormat must be csv, ssv, tsv, or pipes".to_owned(),
            pointer,
        )
    };
    assert_eq!(
        diagnostics(&conversion),
        vec![
            invalid("/paths/~1p/get/responses/200/headers/X-Multi/collectionFormat"),
            invalid("/paths/~1p/get/responses/200/headers/X-Pipe/collectionFormat"),
        ]
    );
}

#[test]
fn a_header_that_is_not_an_array_drops_its_collection_format_and_reports_an_invalid_one() {
    let conversion = get(
        None,
        json!({ "200": { "description": "ok", "headers": {
            "X-Multi": { "type": "string", "collectionFormat": "multi" },
            "X-Ssv": { "type": "integer", "collectionFormat": "ssv" }
        } } }),
    );

    assert_eq!(
        text(&conversion.value["paths"]["/p"]["get"]["responses"]["200"]["headers"]),
        r#"{"X-Multi":{"schema":{"type":"string"}},"X-Ssv":{"schema":{"type":"integer"}}}"#
    );
    assert_eq!(
        diagnostics(&conversion),
        vec![(
            "OASTS2102",
            Severity::Error,
            "header.collectionFormat must be csv, ssv, tsv, or pipes".to_owned(),
            "/paths/~1p/get/responses/200/headers/X-Multi/collectionFormat"
        )]
    );
}

#[test]
fn responses_keep_extensions_and_default_and_copy_what_is_not_a_response() {
    let conversion = get(
        None,
        json!({
            "x-ext": { "description": "data", "schema": { "$ref": "#/definitions/Missing" } },
            "200": "not a response",
            "default": { "description": "error" }
        }),
    );
    let not_a_map = get(None, json!(["200"]));

    assert_eq!(
        responses(&conversion),
        r##"{"x-ext":{"description":"data","schema":{"$ref":"#/definitions/Missing"}},"200":"not a response","default":{"description":"error"}}"##
    );
    assert_eq!(responses(&not_a_map), r#"["200"]"#);
}

#[test]
fn a_root_response_without_schema_becomes_a_component_its_references_name() {
    let conversion = converted(json!({
        "swagger": "2.0",
        "responses": {
            "NotFound": { "description": "missing", "headers": { "X-Trace": { "type": "string" } } },
            "Alias": { "$ref": "#/responses/NotFound" },
            "Gone": { "$ref": "#/responses/Missing" }
        },
        "paths": { "/p": { "get": { "responses": {
            "404": { "$ref": "#/responses/NotFound" },
            "410": { "$ref": "#/responses/Alias" },
            "500": { "$ref": "#/responses/Missing" },
            "503": { "$ref": "#/responses/Gone" }
        } } } }
    }));

    assert_eq!(
        text(&conversion.value),
        concat!(
            r#"{"openapi":"3.0.4","components":{"responses":{"#,
            r#""NotFound":{"description":"missing","headers":{"X-Trace":{"schema":{"type":"string"}}}},"#,
            r##""Alias":{"$ref":"#/components/responses/NotFound"}}},"##,
            r##""paths":{"/p":{"get":{"responses":{"404":{"$ref":"#/components/responses/NotFound"},"##,
            r##""410":{"$ref":"#/components/responses/NotFound"}}}}}}"##
        )
    );
    // A reference to nothing names no response, so every entry whose chain reaches it is dropped, and it is reported once.
    assert_eq!(
        diagnostics(&conversion),
        vec![(
            "OASTS2005",
            Severity::Error,
            "JSON Pointer '/responses/Missing' does not resolve".to_owned(),
            "/responses/Missing"
        )]
    );
    let origin = |pointer: &str| conversion.reverse.origin(pointer).into_owned();
    assert_eq!(origin("/components/responses"), "/responses");
    assert_eq!(
        origin("/components/responses/NotFound/headers/X-Trace/schema"),
        "/responses/NotFound/headers/X-Trace"
    );
}

#[test]
fn a_root_response_with_schema_is_inlined_per_operation_and_kept_as_a_component() {
    let conversion = converted(json!({
        "swagger": "2.0",
        "produces": ["application/json", "application/xml"],
        "paths": { "/p": {
            "get": { "responses": { "200": { "$ref": "#/responses/Pets" } } },
            "put": { "produces": ["text/csv"], "responses": { "200": { "$ref": "#/responses/Pets" } } }
        } },
        "responses": {
            "Pets": {
                "description": "pets",
                "schema": { "type": "array", "items": { "type": ["string", "integer", "null"] } },
                "examples": { "application/json": [] },
                "headers": { "X-Page": { "type": "integer" } }
            }
        }
    }));

    let schema = r#"{"type":"array","items":{}}"#;
    assert_eq!(
        text(&conversion.value),
        format!(
            concat!(
                r#"{{"openapi":"3.0.4","paths":{{"/p":{{"#,
                r#""get":{{"responses":{{"200":{{"description":"pets","content":{{"application/json":{{"schema":{schema},"example":[]}}}},"headers":{{"X-Page":{{"schema":{{"type":"integer"}}}}}}}}}}}},"#,
                r#""put":{{"responses":{{"200":{{"description":"pets","content":{{"text/csv":{{"schema":{schema}}}}},"headers":{{"X-Page":{{"schema":{{"type":"integer"}}}}}}}}}}}}}}}},"#,
                r#""components":{{"responses":{{"Pets":{{"description":"pets","content":{{"application/json":{{"schema":{schema},"example":[]}}}},"headers":{{"X-Page":{{"schema":{{"type":"integer"}}}}}}}}}}}}}}"#
            ),
            schema = schema
        )
    );
    assert_eq!(
        diagnostics(&conversion),
        vec![
            (
                "OASTS2321",
                Severity::Warning,
                "Swagger 2.0 response media 'application/xml' is XML, which Oasts does not support; it is omitted and the operation keeps its other media".to_owned(),
                "/produces/1"
            ),
            (
                "OASTS2331",
                Severity::Warning,
                "schema type lists ['string', 'integer', 'null'], which OpenAPI 3.0 cannot express; the type is dropped".to_owned(),
                "/responses/Pets/schema/items/type"
            ),
        ]
    );
    let origin = |pointer: &str| conversion.reverse.origin(pointer).into_owned();
    assert_eq!(origin("/paths/~1p/get/responses/200"), "/responses/Pets");
    assert_eq!(
        origin("/paths/~1p/get/responses/200/description"),
        "/responses/Pets/description"
    );
    assert_eq!(
        origin("/paths/~1p/put/responses/200/content/text~1csv/schema/items"),
        "/responses/Pets/schema/items"
    );
    assert_eq!(
        origin("/paths/~1p/get/responses/200/content/application~1json/example"),
        "/responses/Pets/examples/application~1json"
    );
    assert_eq!(
        origin("/paths/~1p/put/responses/200/headers/X-Page/schema"),
        "/responses/Pets/headers/X-Page"
    );
    assert_eq!(
        origin("/components/responses/Pets/content/application~1json/schema"),
        "/responses/Pets/schema"
    );
}

#[test]
fn a_reference_chain_inlines_the_response_with_schema_it_ends_at() {
    let conversion = converted(json!({
        "swagger": "2.0",
        "responses": {
            "Alias": { "$ref": "#/responses/Pet" },
            "Pet": { "description": "a pet", "schema": { "type": "object" } },
            "Loop": { "$ref": "#/responses/Loop" },
            "Odd": { "$ref": "#/responses/Text" },
            "Text": "not a response"
        },
        "paths": {
            "/p": { "get": { "responses": {
                "200": { "$ref": "#/responses/Alias" },
                "201": { "$ref": "#/paths/~1q/get/responses/200" },
                "202": { "$ref": "#/paths/~1q/get/responses/204" },
                "203": { "$ref": "#/responses/Loop" },
                "204": { "$ref": "#/responses/Odd" },
                "205": { "$ref": "#/responses/Pet/description" }
            } } },
            "/q": { "get": { "produces": ["application/vnd.q+json"], "responses": {
                "200": { "description": "q", "schema": { "type": "string" } },
                "204": { "description": "none" }
            } } }
        }
    }));

    assert_eq!(
        text(&conversion.value["components"]["responses"]),
        concat!(
            r#"{"Alias":{"description":"a pet","content":{"application/json":{"schema":{"type":"object"}}}},"#,
            r#""Pet":{"description":"a pet","content":{"application/json":{"schema":{"type":"object"}}}},"#,
            r##""Loop":{"$ref":"#/components/responses/Loop"},"Odd":{"$ref":"#/components/responses/Text"},"Text":"not a response"}"##
        )
    );
    assert_eq!(
        responses(&conversion),
        concat!(
            r#"{"200":{"description":"a pet","content":{"application/json":{"schema":{"type":"object"}}}},"#,
            r#""201":{"description":"q","content":{"application/json":{"schema":{"type":"string"}}}},"#,
            r##""202":{"$ref":"#/paths/~1q/get/responses/204"},"203":{"$ref":"#/components/responses/Loop"},"##,
            r##""204":{"$ref":"#/components/responses/Odd"},"205":{"$ref":"#/responses/Pet/description"}}"##
        )
    );
    let origin = |pointer: &str| conversion.reverse.origin(pointer).into_owned();
    assert_eq!(origin("/components/responses/Alias"), "/responses/Pet");
    assert_eq!(
        origin("/paths/~1p/get/responses/201/content/application~1json/schema"),
        "/paths/~1q/get/responses/200/schema"
    );
}

#[test]
fn root_responses_that_are_not_a_map_are_copied_for_the_parser_to_report() {
    let conversion = converted(json!({ "swagger": "2.0", "responses": ["NotFound"] }));

    assert_eq!(
        text(&conversion.value),
        r#"{"openapi":"3.0.4","components":{"responses":["NotFound"]}}"#
    );
}

#[test]
fn references_into_a_response_schema_follow_it_to_the_first_media_that_keeps_it() {
    let conversion = converted(json!({
        "swagger": "2.0",
        "produces": ["application/xml", "application/json"],
        "responses": {
            "Pet": { "description": "a pet", "schema": { "properties": { "a": { "type": "string" } } } },
            "File": { "description": "a file", "schema": { "type": "file" } },
            "Alias": { "$ref": "#/responses/Pet" }
        },
        "paths": {
            "x-ext": {},
            "/s": "not a path item",
            "/p": {
                "parameters": [],
                "get": {
                    "produces": ["text/plain", "application/json"],
                    "responses": {
                        "200": { "description": "ok", "schema": { "type": "object" } },
                        "201": { "$ref": "#/responses/Pet" },
                        "x-ext": { "schema": { "type": "object" } }
                    }
                },
                "put": "not an operation",
                "post": { "responses": "not a map" },
                "patch": {}
            },
            "/f": { "get": { "produces": ["application/json"], "responses": {
                "200": { "description": "a file", "schema": { "type": "file" } }
            } } }
        },
        "definitions": {
            "FromRoot": { "$ref": "#/responses/Pet/schema/properties/a" },
            "FromFile": { "$ref": "#/responses/File/schema" },
            "FromJsonFile": { "$ref": "#/paths/~1f/get/responses/200/schema" },
            "FromOperation": { "$ref": "#/paths/~1p/get/responses/200/schema" },
            "ThroughReference": { "$ref": "#/paths/~1p/get/responses/201/schema" },
            "Extension": { "$ref": "#/paths/~1p/get/responses/x-ext/schema" },
            "Alias": { "$ref": "#/responses/Alias/schema" }
        }
    }));

    assert_eq!(
        text(&conversion.value["components"]["schemas"]),
        concat!(
            r##"{"FromRoot":{"$ref":"#/components/responses/Pet/content/application~1json/schema/properties/a"},"##,
            r##""FromFile":{"$ref":"#/components/responses/File/content/application~1xml/schema"},"##,
            r##""FromJsonFile":{"$ref":"#/paths/~1f/get/responses/200/content/application~1octet-stream/schema"},"##,
            r##""FromOperation":{"$ref":"#/paths/~1p/get/responses/200/content/application~1json/schema"},"##,
            r##""ThroughReference":{},"##,
            r##""Extension":{"$ref":"#/paths/~1p/get/responses/x-ext/schema"},"##,
            r##""Alias":{}}"##
        )
    );
    // The root file response keeps the binary schema under its XML media, which the reference follows.
    assert_eq!(
        text(&conversion.value["components"]["responses"]["File"]),
        r#"{"description":"a file","content":{"application/xml":{"schema":{"type":"string","format":"binary"}}}}"#
    );
}

#[test]
fn a_response_schema_of_any_value_or_string_enum_keeps_its_text_media() {
    let conversion = get(
        Some(json!(["application/json", "text/plain"])),
        json!({
            "200": { "description": "ok", "schema": {} },
            "201": { "description": "ok", "schema": { "enum": ["a"] } },
            "202": { "description": "ok", "schema": { "enum": [1] } }
        }),
    );

    assert_eq!(
        responses(&conversion),
        concat!(
            r#"{"200":{"description":"ok","content":{"application/json":{"schema":{}},"text/plain":{"schema":{}}}},"#,
            r#""201":{"description":"ok","content":{"application/json":{"schema":{"enum":["a"]}},"text/plain":{"schema":{"enum":["a"]}}}},"#,
            r#""202":{"description":"ok","content":{"application/json":{"schema":{"enum":[1]}},"text/plain":{"schema":{"type":"string"}}}}}"#
        )
    );
    assert_eq!(
        diagnostics(&conversion),
        vec![(
            "OASTS2322",
            Severity::Warning,
            "Swagger 2.0 response media 'text/plain' cannot carry the shared schema; it is typed as a string".to_owned(),
            "/paths/~1p/get/produces/1"
        )]
    );
}

#[test]
fn a_kept_response_reference_holds_only_its_ref() {
    let conversion = converted(json!({
        "swagger": "2.0",
        "responses": { "E": { "description": "d" } },
        "x-alias": { "$ref": "#/responses/E" },
        "paths": { "/p": { "get": { "responses": {
            "200": { "$ref": "#/responses/E", "description": "beside" },
            "201": { "$ref": "#/x-alias" },
            "202": { "$ref": "#/missing", "description": "beside" }
        } } } }
    }));

    assert_eq!(
        responses(&conversion),
        r##"{"200":{"$ref":"#/components/responses/E"},"201":{"$ref":"#/components/responses/E"}}"##
    );
    assert_eq!(
        diagnostics(&conversion),
        vec![(
            "OASTS2005",
            Severity::Error,
            "JSON Pointer '/missing' does not resolve".to_owned(),
            "/missing"
        )]
    );
}

#[test]
fn a_response_naming_another_document_keeps_only_its_reference() {
    let entry = json!({ "$ref": "frag.yaml#/ok", "schema": { "$ref": "missing2.yaml" } });
    let conversion = converted(json!({
        "swagger": "2.0",
        "paths": { "/p": { "get": { "responses": { "200": entry } } } },
        "responses": { "Ok": entry }
    }));

    assert_eq!(
        text(&conversion.value),
        concat!(
            r#"{"openapi":"3.0.4","paths":{"/p":{"get":{"responses":{"200":{"$ref":"frag.yaml#/ok"}}}}},"#,
            r#""components":{"responses":{"Ok":{"$ref":"frag.yaml#/ok"}}}}"#
        )
    );
    assert_eq!(diagnostics(&conversion), []);
}

#[test]
fn references_into_response_headers_follow_their_keywords_into_schema() {
    let conversion = converted(json!({
        "swagger": "2.0",
        "responses": {
            "R": { "description": "r", "headers": {
                "X-Rate": { "type": "array", "items": { "type": "integer" }, "description": "d" },
                "X-Ssv": { "type": "array", "items": { "type": "string" }, "collectionFormat": "ssv" }
            } }
        },
        "paths": { "/p": { "get": { "responses": {
            "200": { "description": "ok", "headers": { "X-Inline": { "type": "array", "items": { "type": "string" } } } }
        } } } },
        "definitions": {
            "Root": { "$ref": "#/responses/R/headers/X-Rate/items" },
            "Spaced": { "$ref": "#/responses/R/headers/X-Ssv/items" },
            "Inline": { "$ref": "#/paths/~1p/get/responses/200/headers/X-Inline/items" }
        }
    }));

    assert_eq!(
        text(&conversion.value["components"]["schemas"]),
        concat!(
            r##"{"Root":{"$ref":"#/components/responses/R/headers/X-Rate/schema/items"},"##,
            r##""Spaced":{"$ref":"#/components/responses/R/headers/X-Ssv/content/text~1plain/schema/items"},"##,
            r##""Inline":{"$ref":"#/paths/~1p/get/responses/200/headers/X-Inline/schema/items"}}"##
        )
    );
}
