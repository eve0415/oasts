use serde_json::{Map, Value, json};

use super::{Direction, MediaPlacement, Placement, place_shared_schema};
use crate::diag::Severity;
use crate::swagger2::paths::MediaList;
use crate::swagger2::tests::converted;
use crate::swagger2::{Conversion, Converter};

const SOURCE: &str = "workspace/openapi.yaml";
const XML_OMITTED: &str =
    "is XML, which Oasts does not support; it is omitted and the operation keeps its other media";
const TEXT_RETYPED: &str = "cannot carry the shared schema; it is typed as a string";
const NOT_MEDIA: &str = "'consumes' must be a list of media type strings; the value is ignored";
const NOT_MEDIA_ENTRY: &str =
    "'consumes' must be a list of media type strings; the entry is ignored";

/// Converts a document whose one operation, `POST /p`, declares `parameters` and, when given, `consumes`.
fn post(consumes: Option<Value>, parameters: Value) -> Conversion {
    let mut operation = Map::new();
    if let Some(consumes) = consumes {
        operation.insert("consumes".to_owned(), consumes);
    }
    operation.insert("parameters".to_owned(), parameters);
    operation.insert("responses".to_owned(), json!({}));
    converted(json!({ "swagger": "2.0", "paths": { "/p": { "post": operation } } }))
}

fn text(value: &Value) -> String {
    serde_json::to_string(value).expect("serializes")
}

fn request_body(conversion: &Conversion) -> String {
    text(&conversion.value["paths"]["/p"]["post"]["requestBody"])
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

fn xml_omitted(
    media: &str,
    pointer: &'static str,
) -> (&'static str, Severity, String, &'static str) {
    (
        "OASTS2321",
        Severity::Warning,
        format!("Swagger 2.0 request body media '{media}' {XML_OMITTED}"),
        pointer,
    )
}

fn text_retyped(
    media: &str,
    pointer: &'static str,
) -> (&'static str, Severity, String, &'static str) {
    (
        "OASTS2322",
        Severity::Warning,
        format!("Swagger 2.0 request body media '{media}' {TEXT_RETYPED}"),
        pointer,
    )
}

fn form_field(
    name: &str,
    format: &str,
    media: &str,
    pointer: &'static str,
) -> (&'static str, Severity, String, &'static str) {
    (
        "OASTS2311",
        Severity::Warning,
        format!(
            "form field '{name}' uses collectionFormat '{format}', which OpenAPI 3.0 cannot express in {media}; it becomes a string the caller serializes"
        ),
        pointer,
    )
}

#[test]
fn a_body_parameter_becomes_a_request_body_with_content_where_schema_stood() {
    let conversion = converted(json!({
        "swagger": "2.0",
        "paths": { "/p": { "post": {
            "parameters": [{
                "x-first": 1, "name": "pet", "description": "the pet", "in": "body",
                "schema": { "$ref": "#/definitions/Pet" }, "required": true, "x-last": 2, "allowEmptyValue": true
            }],
            "responses": {}
        } } },
        "definitions": { "Pet": { "type": "object" } }
    }));

    assert_eq!(
        text(&conversion.value["paths"]["/p"]["post"]),
        concat!(
            r#"{"requestBody":{"x-first":1,"description":"the pet","#,
            r##""content":{"application/json":{"schema":{"$ref":"#/components/schemas/Pet"}}},"##,
            r#""required":true,"x-last":2},"responses":{}}"#
        )
    );
    let origin = |pointer: &str| conversion.reverse.origin(pointer).into_owned();
    assert_eq!(
        origin("/paths/~1p/post/requestBody"),
        "/paths/~1p/post/parameters/0"
    );
    assert_eq!(
        origin("/paths/~1p/post/requestBody/description"),
        "/paths/~1p/post/parameters/0"
    );
    assert_eq!(
        origin("/paths/~1p/post/requestBody/content/application~1json/schema"),
        "/paths/~1p/post/parameters/0/schema"
    );
    assert_eq!(
        origin("/paths/~1p/post/requestBody/content/application~1json/schema/$ref"),
        "/paths/~1p/post/parameters/0/schema/$ref"
    );
    assert!(conversion.diagnostics.is_empty());
}

#[test]
fn an_absent_required_stays_absent_and_a_written_one_is_copied() {
    let absent = post(None, json!([{ "name": "b", "in": "body", "schema": {} }]));
    let written = post(
        None,
        json!([{ "name": "b", "in": "body", "required": false, "schema": {} }]),
    );

    assert_eq!(
        request_body(&absent),
        r#"{"content":{"application/json":{"schema":{}}}}"#
    );
    assert_eq!(
        request_body(&written),
        r#"{"required":false,"content":{"application/json":{"schema":{}}}}"#
    );
}

#[test]
fn request_body_follows_the_parameters_that_stay_and_a_written_request_body_is_dropped() {
    let conversion = converted(json!({
        "swagger": "2.0",
        "paths": { "/p": { "post": {
            "summary": "s",
            "parameters": [
                { "name": "b", "in": "body", "schema": {} },
                { "name": "q", "in": "query", "type": "string" }
            ],
            "responses": {},
            "requestBody": { "content": {} }
        } } }
    }));

    assert_eq!(
        text(&conversion.value["paths"]["/p"]["post"]),
        concat!(
            r#"{"summary":"s","parameters":[{"name":"q","in":"query","schema":{"type":"string"}}],"#,
            r#""requestBody":{"content":{"application/json":{"schema":{}}}},"responses":{}}"#
        )
    );
}

#[test]
fn the_operations_consumes_overrides_the_roots_and_an_empty_one_clears_it() {
    let document = |operation_consumes: Option<Value>| {
        let mut operation = Map::new();
        if let Some(consumes) = operation_consumes {
            operation.insert("consumes".to_owned(), consumes);
        }
        operation.insert(
            "parameters".to_owned(),
            json!([{ "name": "b", "in": "body", "schema": { "type": "object" } }]),
        );
        converted(json!({
            "swagger": "2.0",
            "consumes": ["text/csv"],
            "paths": { "/p": { "post": operation } }
        }))
    };
    let overridden = document(Some(json!(["text/plain"])));
    let cleared = document(Some(json!([])));
    let inherited = document(None);

    assert_eq!(
        text(&overridden.value),
        r#"{"openapi":"3.0.4","paths":{"/p":{"post":{"requestBody":{"content":{"text/plain":{"schema":{"type":"object"}}}}}}}}"#
    );
    assert_eq!(
        request_body(&cleared),
        r#"{"content":{"application/json":{"schema":{"type":"object"}}}}"#
    );
    assert_eq!(
        request_body(&inherited),
        r#"{"content":{"text/csv":{"schema":{"type":"object"}}}}"#
    );
}

#[test]
fn the_media_rule_omits_xml_and_retypes_text_beside_structured_media() {
    let object = r#"{"schema":{"type":"object"}}"#;
    let string = r#"{"schema":{"type":"string"}}"#;
    let cases = [
        (
            json!(["application/json", "application/xml"]),
            format!(r#"{{"application/json":{object}}}"#),
            vec![xml_omitted("application/xml", "/paths/~1p/post/consumes/1")],
        ),
        (
            json!(["application/xml", "text/plain"]),
            format!(r#"{{"text/plain":{object}}}"#),
            vec![xml_omitted("application/xml", "/paths/~1p/post/consumes/0")],
        ),
        (
            json!(["application/json", "text/plain"]),
            format!(r#"{{"application/json":{object},"text/plain":{string}}}"#),
            vec![text_retyped("text/plain", "/paths/~1p/post/consumes/1")],
        ),
        (
            json!(["text/json", "application/json"]),
            format!(r#"{{"text/json":{string},"application/json":{object}}}"#),
            vec![text_retyped("text/json", "/paths/~1p/post/consumes/0")],
        ),
        (
            json!(["application/json", "text/event-stream"]),
            format!(r#"{{"application/json":{object},"text/event-stream":{object}}}"#),
            vec![],
        ),
        (
            json!(["application/x-www-form-urlencoded", "application/json"]),
            format!(
                r#"{{"application/x-www-form-urlencoded":{object},"application/json":{object}}}"#
            ),
            vec![],
        ),
        (
            json!(["text/plain", "text/csv"]),
            format!(r#"{{"text/plain":{object},"text/csv":{object}}}"#),
            vec![],
        ),
        (
            json!(["application/xml"]),
            format!(r#"{{"application/xml":{object}}}"#),
            vec![],
        ),
        (
            json!(["application/xml", "text/xml", "application/atom+xml"]),
            format!(
                r#"{{"application/xml":{object},"text/xml":{object},"application/atom+xml":{object}}}"#
            ),
            vec![],
        ),
        (
            json!(["application/octet-stream", "text/plain"]),
            format!(r#"{{"application/octet-stream":{object},"text/plain":{string}}}"#),
            vec![text_retyped("text/plain", "/paths/~1p/post/consumes/1")],
        ),
        (
            json!(["Application/XML; charset=utf-8", "application/json"]),
            format!(r#"{{"application/json":{object}}}"#),
            vec![xml_omitted(
                "Application/XML; charset=utf-8",
                "/paths/~1p/post/consumes/0",
            )],
        ),
        (
            json!([" application/xml", "application/json"]),
            format!(r#"{{"application/json":{object}}}"#),
            vec![xml_omitted(
                " application/xml",
                "/paths/~1p/post/consumes/0",
            )],
        ),
        (
            json!(["text/vnd.x+json", "application/json"]),
            format!(r#"{{"text/vnd.x+json":{object},"application/json":{object}}}"#),
            vec![],
        ),
        (
            json!(["application/json", "text/plain; charset"]),
            format!(r#"{{"application/json":{object},"text/plain; charset":{string}}}"#),
            vec![text_retyped(
                "text/plain; charset",
                "/paths/~1p/post/consumes/1",
            )],
        ),
        (
            json!(["text/plain", "application/xml", "application/json"]),
            format!(r#"{{"text/plain":{string},"application/json":{object}}}"#),
            vec![
                text_retyped("text/plain", "/paths/~1p/post/consumes/0"),
                xml_omitted("application/xml", "/paths/~1p/post/consumes/1"),
            ],
        ),
        (
            json!([
                "application/json",
                "application/json",
                "application/xml",
                "application/xml"
            ]),
            format!(r#"{{"application/json":{object}}}"#),
            vec![xml_omitted("application/xml", "/paths/~1p/post/consumes/2")],
        ),
    ];

    for (consumes, content, expected) in cases {
        let conversion = post(
            Some(consumes.clone()),
            json!([{ "name": "b", "in": "body", "schema": { "type": "object" } }]),
        );

        assert_eq!(
            request_body(&conversion),
            format!(r#"{{"content":{content}}}"#),
            "{consumes}"
        );
        assert_eq!(diagnostics(&conversion), expected, "{consumes}");
    }
}

#[test]
fn a_retyped_text_media_maps_to_the_shared_schema() {
    let conversion = post(
        Some(json!(["application/json", "text/plain"])),
        json!([{ "name": "b", "in": "body", "schema": { "type": "object" } }]),
    );

    assert_eq!(
        conversion
            .reverse
            .origin("/paths/~1p/post/requestBody/content/text~1plain/schema/type"),
        "/paths/~1p/post/parameters/0/schema"
    );
}

#[test]
fn a_string_projecting_schema_is_kept_beside_structured_media() {
    let definitions = json!({
        "S": { "type": "string" },
        "R": { "$ref": "#/definitions/S" },
        "A": { "$ref": "#/definitions/B" },
        "B": { "$ref": "#/definitions/A" }
    });
    let cases = [
        (
            json!({ "type": "string", "format": "date" }),
            r#"{"type":"string","format":"date"}"#,
            true,
        ),
        (
            json!({ "type": "file" }),
            r#"{"type":"string","format":"binary"}"#,
            true,
        ),
        (
            json!({ "type": ["null", "string"] }),
            r#"{"type":"string","nullable":true}"#,
            true,
        ),
        (
            json!({ "$ref": "#/definitions/R" }),
            r##"{"$ref":"#/components/schemas/R"}"##,
            true,
        ),
        (
            json!({ "$ref": "#/definitions/A" }),
            r##"{"$ref":"#/components/schemas/A"}"##,
            false,
        ),
        (json!({ "type": "integer" }), r#"{"type":"integer"}"#, false),
    ];

    for (schema, converted_schema, projecting) in cases {
        let conversion = converted(json!({
            "swagger": "2.0",
            "paths": { "/p": { "post": {
                "consumes": ["application/json", "text/plain"],
                "parameters": [{ "name": "b", "in": "body", "schema": schema.clone() }]
            } } },
            "definitions": definitions.clone()
        }));
        let text_schema = if projecting {
            converted_schema
        } else {
            r#"{"type":"string"}"#
        };

        assert_eq!(
            request_body(&conversion),
            format!(
                r#"{{"content":{{"application/json":{{"schema":{converted_schema}}},"text/plain":{{"schema":{text_schema}}}}}}}"#
            ),
            "{schema}"
        );
        let expected = if projecting {
            vec![]
        } else {
            vec![text_retyped("text/plain", "/paths/~1p/post/consumes/1")]
        };
        assert_eq!(diagnostics(&conversion), expected, "{schema}");
    }
}

#[test]
fn a_consumes_that_is_not_a_list_of_strings_is_reported_and_ignored() {
    let body = json!([{ "name": "b", "in": "body", "schema": { "type": "object" } }]);
    let scalar = post(Some(json!("application/json")), body.clone());
    let mixed = post(Some(json!(["application/json", 7, "text/plain"])), body);
    let shape = |pointer| ("OASTS2102", Severity::Error, NOT_MEDIA.to_owned(), pointer);

    assert_eq!(
        request_body(&scalar),
        r#"{"content":{"application/json":{"schema":{"type":"object"}}}}"#
    );
    assert_eq!(
        diagnostics(&scalar),
        vec![shape("/paths/~1p/post/consumes")]
    );
    assert_eq!(
        request_body(&mixed),
        r#"{"content":{"application/json":{"schema":{"type":"object"}},"text/plain":{"schema":{"type":"string"}}}}"#
    );
    assert_eq!(
        diagnostics(&mixed),
        vec![
            (
                "OASTS2102",
                Severity::Error,
                NOT_MEDIA_ENTRY.to_owned(),
                "/paths/~1p/post/consumes/1"
            ),
            text_retyped("text/plain", "/paths/~1p/post/consumes/2"),
        ]
    );
}

#[test]
fn a_body_without_schema_gives_each_media_any_value_and_still_omits_xml() {
    let conversion = post(
        Some(json!(["application/json", "text/plain", "application/xml"])),
        json!([{ "name": "b", "in": "body", "description": "d" }]),
    );

    assert_eq!(
        request_body(&conversion),
        r#"{"description":"d","content":{"application/json":{},"text/plain":{}}}"#
    );
    assert_eq!(
        diagnostics(&conversion),
        vec![
            xml_omitted("application/xml", "/paths/~1p/post/consumes/2"),
            (
                "OASTS2102",
                Severity::Error,
                "body parameter 'b' has no 'schema'; Swagger 2.0 requires one, so the body accepts any value".to_owned(),
                "/paths/~1p/post/parameters/0"
            ),
        ]
    );
}

#[test]
fn a_root_body_without_schema_is_reported_once_at_the_parameter() {
    let conversion = converted(json!({
        "swagger": "2.0",
        "parameters": { "Bare": { "name": "bare", "in": "body" } },
        "paths": {
            "/a": { "post": { "parameters": [{ "$ref": "#/parameters/Bare" }] } },
            "/b": { "put": { "parameters": [{ "$ref": "#/parameters/Bare" }] } }
        }
    }));

    assert_eq!(
        text(&conversion.value["components"]["requestBodies"]),
        r#"{"Bare":{"content":{"application/json":{}}}}"#
    );
    assert_eq!(
        text(&conversion.value["paths"]["/b"]["put"]["requestBody"]),
        r#"{"content":{"application/json":{}}}"#
    );
    assert_eq!(
        diagnostics(&conversion),
        vec![(
            "OASTS2102",
            Severity::Error,
            "body parameter 'bare' has no 'schema'; Swagger 2.0 requires one, so the body accepts any value".to_owned(),
            "/parameters/Bare"
        )]
    );
}

#[test]
fn a_root_media_list_read_only_by_root_components_is_reported_once() {
    let conversion = converted(json!({
        "swagger": "2.0",
        "consumes": ["application/json", 1],
        "produces": "application/json",
        "parameters": {
            "One": { "name": "one", "in": "body", "schema": {} },
            "Two": { "name": "two", "in": "body", "schema": {} },
            "Query": { "name": "q", "in": "query", "type": "string" }
        },
        "responses": {
            "Ok": { "description": "ok", "schema": {} },
            "Done": { "description": "done", "schema": {} },
            "Empty": { "description": "empty" }
        }
    }));

    assert_eq!(
        diagnostics(&conversion),
        vec![
            (
                "OASTS2102",
                Severity::Error,
                NOT_MEDIA_ENTRY.to_owned(),
                "/consumes/1"
            ),
            (
                "OASTS2102",
                Severity::Error,
                "'produces' must be a list of media type strings; the value is ignored".to_owned(),
                "/produces"
            ),
        ]
    );
}

#[test]
fn root_media_lists_are_not_read_without_a_root_body_or_response_schema() {
    let conversion = converted(json!({
        "swagger": "2.0",
        "consumes": "application/json",
        "produces": "application/json",
        "parameters": { "Query": { "name": "q", "in": "query", "type": "string" } },
        "responses": { "Empty": { "description": "empty" } }
    }));

    assert_eq!(diagnostics(&conversion), vec![]);
}

#[test]
fn a_second_body_after_the_path_level_merge_is_reported_and_ignored() {
    let conversion = converted(json!({
        "swagger": "2.0",
        "paths": { "/p": {
            "parameters": [{ "name": "a", "in": "body", "schema": { "type": "string" } }],
            "post": { "parameters": [
                { "name": "b", "in": "body", "schema": { "type": "integer" } },
                { "name": "c", "in": "body", "schema": {} }
            ] },
            "put": { "parameters": [{ "name": "a", "in": "body", "schema": { "type": "integer" } }] }
        } }
    }));
    let second = |name: &str, pointer| {
        (
            "OASTS2302",
            Severity::Error,
            format!(
                "operation declares a second body parameter '{name}'; Swagger 2.0 allows one, so it is ignored"
            ),
            pointer,
        )
    };

    assert_eq!(
        request_body(&conversion),
        r#"{"content":{"application/json":{"schema":{"type":"string"}}}}"#
    );
    assert_eq!(
        text(&conversion.value["paths"]["/p"]["put"]["requestBody"]),
        r#"{"content":{"application/json":{"schema":{"type":"integer"}}}}"#
    );
    assert_eq!(
        diagnostics(&conversion),
        vec![
            second("b", "/paths/~1p/post/parameters/0"),
            second("c", "/paths/~1p/post/parameters/1"),
        ]
    );
    let origin = |pointer: &str| conversion.reverse.origin(pointer).into_owned();
    assert_eq!(
        origin("/paths/~1p/post/requestBody"),
        "/paths/~1p/parameters/0"
    );
    assert_eq!(
        origin("/paths/~1p/post/requestBody/content/application~1json/schema/type"),
        "/paths/~1p/parameters/0/schema/type"
    );
}

#[test]
fn a_body_beside_form_parameters_is_kept_and_the_first_form_parameter_reported() {
    let conversion = converted(json!({
        "swagger": "2.0",
        "paths": { "/p": {
            "parameters": [{ "name": "f", "in": "formData", "type": "string" }],
            "post": { "parameters": [
                { "name": "b", "in": "body", "schema": { "type": "object" } },
                { "name": "g", "in": "formData", "type": "string" }
            ] }
        } }
    }));

    assert_eq!(
        request_body(&conversion),
        r#"{"content":{"application/json":{"schema":{"type":"object"}}}}"#
    );
    assert_eq!(
        diagnostics(&conversion),
        vec![(
            "OASTS2301",
            Severity::Error,
            "body and form parameters cannot exist together for the same operation; the formData parameters are ignored".to_owned(),
            "/paths/~1p/parameters/0"
        )]
    );
}

#[test]
fn form_parameters_become_one_object_schema_with_required_names() {
    let conversion = post(
        None,
        json!([
            {
                "name": "id", "in": "formData", "type": "integer", "format": "int64", "required": true,
                "description": "the id", "x-example": 5, "x-a": 1, "allowEmptyValue": true, "minimum": 1
            },
            { "name": "tag", "in": "formData", "type": "string", "x-nullable": true },
            { "name": "note", "in": "formData", "type": "string", "required": false, "collectionFormat": "multi" },
            { "name": "other", "in": "formData", "type": "string", "required": true }
        ]),
    );

    assert_eq!(
        request_body(&conversion),
        concat!(
            r#"{"content":{"application/x-www-form-urlencoded":{"schema":{"type":"object","properties":{"#,
            r#""id":{"type":"integer","format":"int64","description":"the id","example":5,"x-a":1,"minimum":1},"#,
            r#""tag":{"type":"string","nullable":true},"note":{"type":"string"},"other":{"type":"string"}},"#,
            r#""required":["id","other"]}}},"required":true}"#
        )
    );
    let origin = |pointer: &str| conversion.reverse.origin(pointer).into_owned();
    let schema = "/paths/~1p/post/requestBody/content/application~1x-www-form-urlencoded/schema";
    assert_eq!(origin("/paths/~1p/post/requestBody"), "/paths/~1p/post");
    assert_eq!(origin(&format!("{schema}/type")), "/paths/~1p/post");
    assert_eq!(
        origin(&format!("{schema}/properties/id")),
        "/paths/~1p/post/parameters/0"
    );
    assert_eq!(
        origin(&format!("{schema}/properties/id/minimum")),
        "/paths/~1p/post/parameters/0/minimum"
    );
    assert_eq!(
        origin(&format!("{schema}/properties/id/example")),
        "/paths/~1p/post/parameters/0/x-example"
    );
    assert_eq!(
        origin(&format!("{schema}/properties/tag/nullable")),
        "/paths/~1p/post/parameters/1/x-nullable"
    );
    assert_eq!(
        origin(&format!("{schema}/required/1")),
        "/paths/~1p/post/parameters/0/required"
    );
    assert!(conversion.diagnostics.is_empty());
}

#[test]
fn form_media_come_from_consumes_or_from_whether_a_field_is_a_file() {
    let string = json!({ "name": "n", "in": "formData", "type": "string" });
    let file = json!({ "name": "f", "in": "formData", "type": "file" });
    let urlencoded = r#""application/x-www-form-urlencoded":{"schema":{"type":"object","properties":{"n":{"type":"string"}}}}"#;
    let multipart_file = r#""multipart/form-data":{"schema":{"type":"object","properties":{"f":{"type":"string","format":"binary"}}}}"#;
    let cases = [
        (None, string.clone(), urlencoded.to_owned()),
        (None, file.clone(), multipart_file.to_owned()),
        (Some(json!([])), file.clone(), multipart_file.to_owned()),
        (
            Some(json!(["multipart/form-data"])),
            string.clone(),
            r#""multipart/form-data":{"schema":{"type":"object","properties":{"n":{"type":"string"}}}}"#.to_owned(),
        ),
        (
            Some(json!(["application/x-www-form-urlencoded"])),
            file.clone(),
            r#""application/x-www-form-urlencoded":{"schema":{"type":"object","properties":{"f":{"type":"string","format":"byte"}}}}"#.to_owned(),
        ),
        (
            Some(json!(["application/json", "Multipart/Form-Data"])),
            file.clone(),
            r#""Multipart/Form-Data":{"schema":{"type":"object","properties":{"f":{"type":"string","format":"binary"}}}}"#.to_owned(),
        ),
        (
            Some(json!([" application/x-www-form-urlencoded"])),
            string.clone(),
            r#"" application/x-www-form-urlencoded":{"schema":{"type":"object","properties":{"n":{"type":"string"}}}}"#.to_owned(),
        ),
    ];

    for (consumes, field, content) in cases {
        let conversion = post(consumes.clone(), json!([field]));

        assert_eq!(
            request_body(&conversion),
            format!(r#"{{"content":{{{content}}}}}"#),
            "{consumes:?}"
        );
        assert!(conversion.diagnostics.is_empty(), "{consumes:?}");
    }
}

#[test]
fn both_form_media_declared_give_both_arms_with_their_file_formats() {
    let conversion = post(
        Some(json!([
            "application/x-www-form-urlencoded",
            "multipart/form-data"
        ])),
        json!([
            { "name": "f", "in": "formData", "type": "file" },
            { "name": "n", "in": "formData", "type": "string" }
        ]),
    );

    assert_eq!(
        request_body(&conversion),
        concat!(
            r#"{"content":{"#,
            r#""application/x-www-form-urlencoded":{"schema":{"type":"object","properties":{"f":{"type":"string","format":"byte"},"n":{"type":"string"}}}},"#,
            r#""multipart/form-data":{"schema":{"type":"object","properties":{"f":{"type":"string","format":"binary"},"n":{"type":"string"}}}}}}"#
        )
    );
    assert_eq!(
        conversion.reverse.origin(
            "/paths/~1p/post/requestBody/content/multipart~1form-data/schema/properties/f/format"
        ),
        "/paths/~1p/post/parameters/0/type"
    );
}

#[test]
fn consumes_without_form_media_falls_back_with_a_warning() {
    let operation = post(
        Some(json!(["application/json"])),
        json!([{ "name": "n", "in": "formData", "type": "string" }]),
    );
    let root = converted(json!({
        "swagger": "2.0",
        "consumes": ["text/plain"],
        "paths": { "/p": { "post": { "parameters": [{ "name": "f", "in": "formData", "type": "file" }] } } }
    }));
    let scalar = post(
        Some(json!("multipart/form-data")),
        json!([{ "name": "n", "in": "formData", "type": "string" }]),
    );
    let fallback = |media: &str, pointer| {
        (
            "OASTS2303",
            Severity::Warning,
            format!(
                "formData parameters need 'consumes' to list multipart/form-data or application/x-www-form-urlencoded; the body is sent as {media}"
            ),
            pointer,
        )
    };

    assert_eq!(
        request_body(&operation),
        r#"{"content":{"application/x-www-form-urlencoded":{"schema":{"type":"object","properties":{"n":{"type":"string"}}}}}}"#
    );
    assert_eq!(
        diagnostics(&operation),
        vec![fallback(
            "application/x-www-form-urlencoded",
            "/paths/~1p/post/consumes"
        )]
    );
    assert_eq!(
        request_body(&root),
        r#"{"content":{"multipart/form-data":{"schema":{"type":"object","properties":{"f":{"type":"string","format":"binary"}}}}}}"#
    );
    assert_eq!(
        diagnostics(&root),
        vec![fallback("multipart/form-data", "/consumes")]
    );
    assert_eq!(
        request_body(&scalar),
        r#"{"content":{"application/x-www-form-urlencoded":{"schema":{"type":"object","properties":{"n":{"type":"string"}}}}}}"#
    );
    assert_eq!(
        diagnostics(&scalar),
        vec![(
            "OASTS2102",
            Severity::Error,
            NOT_MEDIA.to_owned(),
            "/paths/~1p/post/consumes"
        )]
    );
}

#[test]
fn a_form_field_that_is_not_an_array_drops_its_collection_format_and_reports_an_invalid_one() {
    let conversion = post(
        None,
        json!([
            { "name": "g", "in": "formData", "type": "string", "collectionFormat": "pipe" },
            { "name": "h", "in": "formData", "type": "integer", "collectionFormat": "multi", "items": { "type": "string", "collectionFormat": "multi" } }
        ]),
    );

    assert_eq!(
        request_body(&conversion),
        concat!(
            r#"{"content":{"application/x-www-form-urlencoded":{"schema":{"type":"object","properties":{"#,
            r#""g":{"type":"string"},"h":{"type":"integer","items":{"type":"string"}}}}}}}"#
        )
    );
    assert_eq!(
        diagnostics(&conversion),
        vec![
            (
                "OASTS2102",
                Severity::Error,
                "parameter.collectionFormat must be csv, ssv, tsv, pipes, or multi".to_owned(),
                "/paths/~1p/post/parameters/0/collectionFormat"
            ),
            (
                "OASTS2102",
                Severity::Error,
                "items.collectionFormat must be csv, ssv, tsv, or pipes".to_owned(),
                "/paths/~1p/post/parameters/1/items/collectionFormat"
            ),
        ]
    );
}

#[test]
fn urlencoded_collection_formats_become_encoding_styles() {
    let field = |name: &str, format: Option<&str>| {
        let mut field = json!({ "name": name, "in": "formData", "type": "array", "items": { "type": "string" } });
        if let Some(format) = format {
            field["collectionFormat"] = json!(format);
        }
        field
    };
    let conversion = post(
        None,
        json!([
            field("a", Some("csv")),
            field("b", None),
            field("c", Some("multi")),
            field("d", Some("ssv")),
            field("e", Some("pipes")),
            field("f", Some("tsv")),
            { "name": "g", "in": "formData", "type": "string", "collectionFormat": "pipes" }
        ]),
    );
    let array = r#"{"type":"array","items":{"type":"string"}}"#;

    assert_eq!(
        request_body(&conversion),
        format!(
            concat!(
                r#"{{"content":{{"application/x-www-form-urlencoded":{{"schema":{{"type":"object","properties":{{"#,
                r#""a":{array},"b":{array},"c":{array},"d":{array},"e":{array},"f":{{"type":"string"}},"g":{{"type":"string"}}}}}},"#,
                r#""encoding":{{"a":{{"style":"form","explode":false}},"b":{{"style":"form","explode":false}},"#,
                r#""c":{{"style":"form","explode":true}},"d":{{"style":"spaceDelimited","explode":false}},"#,
                r#""e":{{"style":"pipeDelimited","explode":false}}}}}}}}}}"#
            ),
            array = array
        )
    );
    assert_eq!(
        diagnostics(&conversion),
        vec![form_field(
            "f",
            "tsv",
            "application/x-www-form-urlencoded",
            "/paths/~1p/post/parameters/5/collectionFormat"
        )]
    );
    let origin = |pointer: &str| conversion.reverse.origin(pointer).into_owned();
    let media = "/paths/~1p/post/requestBody/content/application~1x-www-form-urlencoded";
    assert_eq!(
        origin(&format!("{media}/encoding/a/style")),
        "/paths/~1p/post/parameters/0/collectionFormat"
    );
    assert_eq!(
        origin(&format!("{media}/encoding/b")),
        "/paths/~1p/post/parameters/1"
    );
    assert_eq!(
        origin(&format!("{media}/schema/properties/f/type")),
        "/paths/~1p/post/parameters/5/type"
    );
}

#[test]
fn multipart_repeats_multi_parts_and_turns_other_arrays_into_strings() {
    let conversion = post(
        Some(json!(["multipart/form-data"])),
        json!([
            { "name": "m", "in": "formData", "type": "array", "items": { "type": "string" }, "collectionFormat": "multi" },
            {
                "name": "s", "in": "formData", "description": "d", "type": "array", "items": { "type": "string" },
                "collectionFormat": "ssv", "x-k": 1, "x-example": ["a"], "x-nullable": true
            },
            { "name": "n", "in": "formData", "type": "array", "items": { "type": "integer" }, "x-nullable": false }
        ]),
    );

    assert_eq!(
        request_body(&conversion),
        concat!(
            r#"{"content":{"multipart/form-data":{"schema":{"type":"object","properties":{"#,
            r#""m":{"type":"array","items":{"type":"string"}},"s":{"description":"d","type":"string","x-k":1,"nullable":true},"n":{"type":"string"}}}}}}"#
        )
    );
    assert_eq!(
        conversion.reverse.origin(
            "/paths/~1p/post/requestBody/content/multipart~1form-data/schema/properties/s/nullable"
        ),
        "/paths/~1p/post/parameters/1/x-nullable"
    );
    assert_eq!(
        diagnostics(&conversion),
        vec![
            form_field(
                "s",
                "ssv",
                "multipart/form-data",
                "/paths/~1p/post/parameters/1/collectionFormat"
            ),
            form_field(
                "n",
                "csv",
                "multipart/form-data",
                "/paths/~1p/post/parameters/2"
            ),
        ]
    );
}

#[test]
fn collection_formats_are_checked_once_and_judged_per_form_media() {
    let conversion = post(
        Some(json!([
            "application/x-www-form-urlencoded",
            "multipart/form-data"
        ])),
        json!([
            { "name": "p", "in": "formData", "type": "array", "items": { "type": "string" }, "collectionFormat": "pipes" },
            { "name": "q", "in": "formData", "type": "array", "items": { "type": "string" }, "collectionFormat": "pipe" },
            { "name": "t", "in": "formData", "type": "array", "items": { "type": "string" }, "collectionFormat": "tsv" },
            {
                "name": "r", "in": "formData", "type": "array",
                "items": { "type": "array", "collectionFormat": "csv", "items": { "type": "string" } }
            }
        ]),
    );
    let urlencoded = "application/x-www-form-urlencoded";
    let multipart = "multipart/form-data";

    assert_eq!(
        request_body(&conversion),
        concat!(
            r#"{"content":{"application/x-www-form-urlencoded":{"schema":{"type":"object","properties":{"#,
            r#""p":{"type":"array","items":{"type":"string"}},"q":{"type":"array","items":{"type":"string"}},"#,
            r#""t":{"type":"string"},"r":{"type":"string"}}},"#,
            r#""encoding":{"p":{"style":"pipeDelimited","explode":false},"q":{"style":"form","explode":false}}},"#,
            r#""multipart/form-data":{"schema":{"type":"object","properties":{"#,
            r#""p":{"type":"string"},"q":{"type":"string"},"t":{"type":"string"},"r":{"type":"string"}}}}}}"#
        )
    );
    assert_eq!(
        diagnostics(&conversion),
        vec![
            (
                "OASTS2102",
                Severity::Error,
                "parameter.collectionFormat must be csv, ssv, tsv, pipes, or multi".to_owned(),
                "/paths/~1p/post/parameters/1/collectionFormat"
            ),
            (
                "OASTS2311",
                Severity::Warning,
                "parameter 'r' nests a collectionFormat inside items, which OpenAPI 3.0 cannot express; it becomes a string the caller serializes".to_owned(),
                "/paths/~1p/post/parameters/3/items/collectionFormat"
            ),
            form_field(
                "t",
                "tsv",
                urlencoded,
                "/paths/~1p/post/parameters/2/collectionFormat"
            ),
            form_field(
                "p",
                "pipes",
                multipart,
                "/paths/~1p/post/parameters/0/collectionFormat"
            ),
            form_field(
                "q",
                "csv",
                multipart,
                "/paths/~1p/post/parameters/1/collectionFormat"
            ),
            form_field(
                "t",
                "tsv",
                multipart,
                "/paths/~1p/post/parameters/2/collectionFormat"
            ),
            form_field(
                "r",
                "csv",
                multipart,
                "/paths/~1p/post/parameters/3"
            ),
        ]
    );
    assert_eq!(
        conversion.reverse.origin(
            "/paths/~1p/post/requestBody/content/application~1x-www-form-urlencoded/encoding/q"
        ),
        "/paths/~1p/post/parameters/1/collectionFormat"
    );
}

#[test]
fn a_root_body_parameter_is_inlined_per_operation_and_kept_as_a_component() {
    let conversion = converted(json!({
        "swagger": "2.0",
        "consumes": ["application/xml", "application/json"],
        "parameters": {
            "pet": { "name": "pet", "in": "body", "description": "a pet", "schema": { "$ref": "#/definitions/Pet" } },
            "ref": { "$ref": "#/parameters/pet" },
            "odd": 1
        },
        "paths": {
            "/a": { "post": { "consumes": ["text/plain"], "parameters": [{ "$ref": "#/parameters/pet" }] } },
            "/b": { "put": { "parameters": [{ "$ref": "#/parameters/pet" }] } }
        },
        "definitions": { "Pet": { "type": "object" } }
    }));

    assert_eq!(
        text(&conversion.value),
        concat!(
            r#"{"openapi":"3.0.4","components":{"parameters":{"odd":1},"requestBodies":{"pet":{"description":"a pet","#,
            r##""content":{"application/json":{"schema":{"$ref":"#/components/schemas/Pet"}}}}},"##,
            r#""schemas":{"Pet":{"type":"object"}}},"paths":{"#,
            r##""/a":{"post":{"requestBody":{"description":"a pet","content":{"text/plain":{"schema":{"$ref":"#/components/schemas/Pet"}}}}}},"##,
            r##""/b":{"put":{"requestBody":{"description":"a pet","content":{"application/json":{"schema":{"$ref":"#/components/schemas/Pet"}}}}}}}}"##
        )
    );
    assert_eq!(
        diagnostics(&conversion),
        vec![xml_omitted("application/xml", "/consumes/0")]
    );
    let origin = |pointer: &str| conversion.reverse.origin(pointer).into_owned();
    assert_eq!(origin("/components/requestBodies"), "/parameters");
    assert_eq!(origin("/components/requestBodies/pet"), "/parameters/pet");
    assert_eq!(
        origin("/components/requestBodies/pet/description"),
        "/parameters/pet"
    );
    assert_eq!(
        origin("/components/requestBodies/pet/content/application~1json/schema/$ref"),
        "/parameters/pet/schema/$ref"
    );
    assert_eq!(
        origin("/paths/~1a/post/requestBody"),
        "/paths/~1a/post/parameters/0"
    );
    assert_eq!(
        origin("/paths/~1a/post/requestBody/content/text~1plain/schema"),
        "/parameters/pet/schema"
    );
}

#[test]
fn a_root_form_parameter_is_inlined_and_kept_in_its_2_0_shape() {
    let conversion = converted(json!({
        "swagger": "2.0",
        "parameters": { "file": { "name": "file", "in": "formData", "type": "file", "required": true } },
        "paths": { "/p": { "post": { "parameters": [
            { "$ref": "#/parameters/file" },
            { "name": "n", "in": "formData", "type": "string" }
        ] } } }
    }));

    assert_eq!(
        text(&conversion.value),
        concat!(
            r#"{"openapi":"3.0.4","components":{"parameters":{"file":{"name":"file","in":"formData","type":"file","required":true}}},"#,
            r#""paths":{"/p":{"post":{"requestBody":{"content":{"multipart/form-data":{"schema":{"type":"object","properties":{"#,
            r#""file":{"type":"string","format":"binary"},"n":{"type":"string"}},"required":["file"]}}},"required":true}}}}}"#
        )
    );
    let origin = |pointer: &str| conversion.reverse.origin(pointer).into_owned();
    let schema = "/paths/~1p/post/requestBody/content/multipart~1form-data/schema";
    assert_eq!(
        origin(&format!("{schema}/properties/file")),
        "/parameters/file"
    );
    assert_eq!(
        origin(&format!("{schema}/required")),
        "/parameters/file/required"
    );
    assert!(conversion.diagnostics.is_empty());
}

#[test]
fn references_into_a_body_schema_follow_it_to_the_first_media_that_keeps_it() {
    let conversion = converted(json!({
        "swagger": "2.0",
        "consumes": ["application/xml", "application/json"],
        "parameters": {
            "Body": { "name": "Body", "in": "body", "schema": { "type": "object", "properties": { "a": { "type": "string" } } } },
            "Bare": { "name": "Bare", "in": "body" }
        },
        "paths": {
            "x-ext": {},
            "/s": "not a path item",
            "/p": { "post": {
                "consumes": ["text/plain", "application/json"],
                "parameters": [
                    { "name": "x", "in": "body", "schema": { "type": "object" } },
                    { "name": "y", "in": "body", "schema": { "type": "object" } }
                ]
            } },
            "/q": {
                "parameters": [{ "name": "z", "in": "body", "schema": { "properties": { "b": { "type": "string" } } } }],
                "x-note": 1,
                "get": {},
                "put": { "consumes": ["text/csv"] }
            },
            "/t": { "get": "not an operation", "post": { "parameters": [{ "name": "n", "in": "body" }] } },
            "/u": { "get": { "parameters": [{ "$ref": "#/parameters/Body" }] } },
            "/v": { "get": {} },
            "/w%": { "post": { "parameters": [{ "name": "w", "in": "body", "schema": {} }] } }
        },
        "definitions": {
            "FromRoot": { "$ref": "#/parameters/Body/schema/properties/a" },
            "FromOperation": { "$ref": "#/paths/~1p/post/parameters/0/schema" },
            "FromPath": { "$ref": "#/paths/~1q/parameters/0/schema/properties/b" },
            "Encoded": { "$ref": "#/paths/~1w%25/post/parameters/0/schema" },
            "MissingTail": { "$ref": "#/parameters/Body/schema/properties/zz" },
            "Ignored": { "$ref": "#/paths/~1p/post/parameters/1/schema" }
        }
    }));

    assert_eq!(
        text(&conversion.value["components"]["schemas"]),
        concat!(
            r##"{"FromRoot":{"$ref":"#/components/requestBodies/Body/content/application~1json/schema/properties/a"},"##,
            r##""FromOperation":{"$ref":"#/paths/~1p/post/requestBody/content/application~1json/schema"},"##,
            r##""FromPath":{"$ref":"#/paths/~1q/get/requestBody/content/application~1json/schema/properties/b"},"##,
            r##""Encoded":{"$ref":"#/paths/~1w%25/post/requestBody/content/application~1json/schema"},"##,
            r##""MissingTail":{},"##,
            r##""Ignored":{}}"##
        )
    );
}

#[test]
fn a_node_converted_at_several_positions_reports_each_problem_once() {
    let conversion = converted(json!({
        "swagger": "2.0",
        "consumes": ["application/json", "application/xml"],
        "paths": { "/p": {
            "parameters": [{ "name": "b", "in": "body", "schema": { "type": ["string", "integer", "null"] } }],
            "get": {},
            "put": {}
        } }
    }));

    assert_eq!(
        text(&conversion.value["paths"]["/p"]["put"]["requestBody"]),
        r#"{"content":{"application/json":{"schema":{}}}}"#
    );
    assert_eq!(
        diagnostics(&conversion),
        vec![
            xml_omitted("application/xml", "/consumes/1"),
            (
                "OASTS2331",
                Severity::Warning,
                "schema type lists ['string', 'integer', 'null'], which OpenAPI 3.0 cannot express; the type is dropped".to_owned(),
                "/paths/~1p/parameters/0/schema/type"
            ),
        ]
    );
}

#[test]
fn the_response_side_reads_urlencoded_as_text_and_names_produces() {
    let produces = json!([
        "application/json",
        "application/x-www-form-urlencoded",
        "application/xml"
    ]);
    let list = MediaList {
        media: &produces,
        pointer: "/produces".to_owned(),
    };
    let placement = |media, pointer: &str, placement| MediaPlacement {
        media,
        pointer: pointer.to_owned(),
        placement,
    };

    assert_eq!(
        place_shared_schema(Some(&list), Direction::Response, "application/json", false),
        vec![
            placement("application/json", "/produces/0", Placement::Shared),
            placement(
                "application/x-www-form-urlencoded",
                "/produces/1",
                Placement::String
            ),
            placement("application/xml", "/produces/2", Placement::Omitted),
        ]
    );
    assert_eq!(
        place_shared_schema(None, Direction::Response, "application/octet-stream", false),
        vec![placement("application/octet-stream", "", Placement::Shared)]
    );

    let scalar = json!("application/json");
    let schema = json!({ "type": "object" });
    let document = json!({ "swagger": "2.0" });
    let root = document.as_object().expect("a test document is an object");
    let mut converter = Converter::new(root, SOURCE, None);
    converter.shared_schema_media(
        Some(&list),
        Direction::Response,
        "application/json",
        Some(&schema),
    );
    converter.shared_schema_media(
        Some(&MediaList {
            media: &scalar,
            pointer: "/produces".to_owned(),
        }),
        Direction::Response,
        "application/json",
        None,
    );
    let reported = converter
        .diagnostics
        .iter()
        .map(|diagnostic| {
            (
                diagnostic.code,
                diagnostic.message.as_str(),
                diagnostic.json_pointer.as_deref().unwrap_or_default(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        reported,
        vec![
            (
                "OASTS2322",
                "Swagger 2.0 response media 'application/x-www-form-urlencoded' cannot carry the shared schema; it is typed as a string",
                "/produces/1"
            ),
            (
                "OASTS2321",
                "Swagger 2.0 response media 'application/xml' is XML, which Oasts does not support; it is omitted and the operation keeps its other media",
                "/produces/2"
            ),
            (
                "OASTS2102",
                "'produces' must be a list of media type strings; the value is ignored",
                "/produces"
            ),
        ]
    );
}

#[test]
fn a_body_schema_referring_to_nothing_is_reported_and_its_text_media_typed_as_a_string() {
    let conversion = converted(json!({
        "swagger": "2.0",
        "paths": { "/p": { "post": {
            "consumes": ["application/json", "text/plain"],
            "parameters": [{ "name": "b", "in": "body", "schema": { "$ref": "#/definitions/Missing" } }]
        } } }
    }));

    // The media rule reads the schema as written, which projects no string, while the converted schema accepts any value.
    assert_eq!(
        request_body(&conversion),
        r#"{"content":{"application/json":{"schema":{}},"text/plain":{"schema":{"type":"string"}}}}"#
    );
    assert_eq!(
        diagnostics(&conversion),
        vec![
            text_retyped("text/plain", "/paths/~1p/post/consumes/1"),
            (
                "OASTS2005",
                Severity::Error,
                "JSON Pointer '/definitions/Missing' does not resolve".to_owned(),
                "/definitions/Missing"
            ),
        ]
    );
}

#[test]
fn a_reference_into_a_body_an_operation_reaches_through_a_parameter_reference_follows_it_there() {
    let conversion = converted(json!({
        "swagger": "2.0",
        "x-shared": { "body": { "name": "s", "in": "body", "schema": { "properties": { "a": { "type": "string", "x-nullable": true } } } } },
        "paths": {
            "/bare": { "parameters": [{ "name": "b", "in": "body", "schema": { "type": "string" } }] },
            "/use": { "post": { "parameters": [{ "$ref": "#/paths/~1bare/parameters/0" }], "responses": {} } },
            "/again": { "put": { "parameters": [{ "$ref": "#/paths/~1bare/parameters/0" }], "responses": {} } },
            "/x": { "post": { "parameters": [{ "$ref": "#/x-shared/body" }], "responses": {} } }
        },
        "definitions": {
            "D": { "$ref": "#/paths/~1bare/parameters/0/schema" },
            "E": { "$ref": "#/x-shared/body/schema/properties/a" }
        }
    }));

    assert_eq!(
        text(&conversion.value["components"]["schemas"]),
        concat!(
            r##"{"D":{"$ref":"#/paths/~1use/post/requestBody/content/application~1json/schema"},"##,
            r##""E":{"$ref":"#/paths/~1x/post/requestBody/content/application~1json/schema/properties/a"}}"##
        )
    );
    assert_eq!(
        text(&conversion.value["paths"]["/x"]["post"]["requestBody"]),
        r#"{"content":{"application/json":{"schema":{"properties":{"a":{"type":"string","nullable":true}}}}}}"#
    );
    assert_eq!(
        text(&conversion.value["x-shared"]),
        r#"{"body":{"name":"s","in":"body","schema":{"properties":{"a":{"type":"string","x-nullable":true}}}}}"#
    );
    let origin = |pointer: &str| conversion.reverse.origin(pointer).into_owned();
    assert_eq!(
        origin(
            "/paths/~1x/post/requestBody/content/application~1json/schema/properties/a/nullable"
        ),
        "/x-shared/body/schema/properties/a/x-nullable"
    );
    assert_eq!(
        origin("/paths/~1use/post/requestBody/content/application~1json/schema/type"),
        "/paths/~1bare/parameters/0/schema/type"
    );
    assert!(conversion.diagnostics.is_empty());
}

#[test]
fn a_reference_into_a_body_schema_no_operation_keeps_is_reported_and_reads_any_value() {
    let conversion = converted(json!({
        "swagger": "2.0",
        "paths": {
            "/redeclared": {
                "parameters": [
                    { "name": "b", "in": "body", "schema": { "properties": { "a": { "type": "string" } } } },
                    { "name": "q", "in": "query", "type": "string" }
                ],
                "get": { "parameters": [{ "name": "b", "in": "body", "schema": {} }], "responses": {} }
            },
            "/bare": { "parameters": [{ "name": "b", "in": "body", "schema": { "type": "string" } }] },
            "/twice": { "post": { "parameters": [
                { "name": "first", "in": "body", "schema": { "type": "string" } },
                { "name": "second", "in": "body", "schema": { "type": "integer" } }
            ], "responses": {} } }
        },
        "definitions": {
            "Redeclared": { "$ref": "#/paths/~1redeclared/parameters/0/schema/properties/a", "description": "d" },
            "Bare": { "$ref": "#/paths/~1bare/parameters/0/schema" },
            "Second": { "$ref": "#/paths/~1twice/post/parameters/1/schema" },
            "First": { "$ref": "#/paths/~1twice/post/parameters/0/schema" },
            "Malformed": { "$ref": "#/paths/~1bare/parameters/~2" }
        }
    }));

    assert_eq!(
        text(&conversion.value["components"]["schemas"]),
        concat!(
            r##"{"Redeclared":{},"Bare":{},"Second":{},"##,
            r##""First":{"$ref":"#/paths/~1twice/post/requestBody/content/application~1json/schema"},"##,
            r##""Malformed":{"$ref":"#/paths/~1bare/parameters/~2"}}"##
        )
    );
    let orphan = |reference: &str, pointer| {
        (
            "OASTS2102",
            Severity::Warning,
            format!(
                "$ref '{reference}' names the schema of a body parameter that no operation keeps; it cannot be converted, so it accepts any value"
            ),
            pointer,
        )
    };
    assert_eq!(
        diagnostics(&conversion),
        vec![
            (
                "OASTS2302",
                Severity::Error,
                "operation declares a second body parameter 'second'; Swagger 2.0 allows one, so it is ignored".to_owned(),
                "/paths/~1twice/post/parameters/1"
            ),
            orphan(
                "#/paths/~1redeclared/parameters/0/schema/properties/a",
                "/definitions/Redeclared/$ref"
            ),
            orphan("#/paths/~1bare/parameters/0/schema", "/definitions/Bare/$ref"),
            orphan(
                "#/paths/~1twice/post/parameters/1/schema",
                "/definitions/Second/$ref"
            ),
        ]
    );
}

#[test]
fn a_schema_the_client_reads_as_a_string_keeps_its_place_beside_json() {
    let cases = [
        (json!({}), true),
        (
            json!({ "description": "anything", "x-nullable": true }),
            true,
        ),
        (json!({ "enum": ["a", "b"] }), true),
        (json!({ "type": ["string"] }), true),
        (
            json!({ "type": ["string", "integer", "boolean"], "maxLength": 3 }),
            true,
        ),
        (json!({ "$ref": "#/definitions/Any" }), true),
        (json!({ "enum": ["a", 1] }), false),
        (json!({ "enum": [] }), false),
        (json!({ "enum": "a" }), false),
        (
            json!({ "type": ["integer", "boolean", "null"], "enum": [1] }),
            false,
        ),
        (json!({ "type": "integer", "enum": ["a"] }), false),
        (json!({ "type": 5 }), false),
        (json!({ "properties": {} }), false),
        (json!({ "additionalProperties": {} }), false),
        (json!({ "items": {} }), false),
        (json!({ "allOf": [{}] }), false),
        (json!({ "oneOf": [{}] }), false),
        (json!({ "anyOf": [{}] }), false),
    ];

    for (schema, keeps) in cases {
        let conversion = converted(json!({
            "swagger": "2.0",
            "paths": { "/p": { "post": {
                "consumes": ["application/json", "text/plain"],
                "parameters": [{ "name": "b", "in": "body", "schema": schema.clone() }],
                "responses": {}
            } } },
            "definitions": { "Any": {} }
        }));
        let content = &conversion.value["paths"]["/p"]["post"]["requestBody"]["content"];
        let expected = if keeps {
            content["application/json"]["schema"].clone()
        } else {
            json!({ "type": "string" })
        };

        assert_eq!(content["text/plain"]["schema"], expected, "{schema}");
        let retyped = conversion
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == "OASTS2322")
            .count();
        assert_eq!(retyped, usize::from(!keeps), "{schema}");
    }
}

#[test]
fn media_the_parser_reads_as_one_content_key_are_kept_once_at_their_first_entry() {
    let conversion = post(
        Some(json!([
            "application/json",
            "Application/JSON",
            "text/plain; charset=UTF-8",
            "text/plain;charset=utf-8",
            "not a media",
            "not a media",
            "text/plain"
        ])),
        json!([{ "name": "b", "in": "body", "schema": { "type": "string" } }]),
    );

    assert_eq!(
        request_body(&conversion),
        concat!(
            r#"{"content":{"application/json":{"schema":{"type":"string"}},"#,
            r#""text/plain; charset=UTF-8":{"schema":{"type":"string"}},"#,
            r#""not a media":{"schema":{"type":"string"}},"text/plain":{"schema":{"type":"string"}}}}"#
        )
    );
}

#[test]
fn a_reference_restored_as_written_stays_with_the_form_field_that_wrote_it() {
    let conversion = converted(json!({
        "swagger": "2.0",
        "definitions": { "N": { "type": "string", "x-nullable": true } },
        "paths": { "/p": { "post": { "parameters": [
            { "name": "f", "in": "formData", "type": "array", "items": { "$ref": "#/definitions/N/x-nullable" } },
            { "name": "f", "in": "formData", "type": "array", "items": { "type": "string" } }
        ], "responses": {} } } }
    }));

    assert_eq!(
        request_body(&conversion),
        concat!(
            r#"{"content":{"application/x-www-form-urlencoded":{"schema":{"type":"object","properties":{"#,
            r#""f":{"type":"array","items":{"type":"string"}}}},"encoding":{"f":{"style":"form","explode":false}}}}}"#
        )
    );
}

#[test]
fn references_into_form_fields_follow_them_to_the_first_property_that_keeps_their_keywords() {
    let conversion = converted(json!({
        "swagger": "2.0",
        "parameters": {
            "Tags": { "name": "tags", "in": "formData", "type": "array", "items": { "type": "string" }, "collectionFormat": "multi" }
        },
        "paths": {
            "/p": { "post": {
                "consumes": ["multipart/form-data", "application/x-www-form-urlencoded"],
                "parameters": [
                    { "name": "f", "in": "formData", "type": "array", "items": { "type": "integer" } },
                    { "$ref": "#/parameters/Tags" },
                    { "name": "s", "in": "formData", "type": "array", "items": { "type": "string" }, "collectionFormat": "ssv" },
                    {
                        "name": "n", "in": "formData", "type": "array",
                        "items": { "type": "array", "collectionFormat": "csv", "items": { "type": "string" } }
                    }
                ],
                "responses": {}
            } },
            "/q": { "post": { "parameters": [{ "$ref": "#/parameters/Tags" }], "responses": {} } }
        },
        "definitions": {
            "Field": { "$ref": "#/paths/~1p/post/parameters/0/items" },
            "Root": { "$ref": "#/parameters/Tags/items" },
            "Spaced": { "$ref": "#/paths/~1p/post/parameters/2/items" },
            "Nested": { "$ref": "#/paths/~1p/post/parameters/3/items" }
        }
    }));

    let urlencoded =
        "#/paths/~1p/post/requestBody/content/application~1x-www-form-urlencoded/schema/properties";
    let multipart = "#/paths/~1p/post/requestBody/content/multipart~1form-data/schema/properties";
    assert_eq!(
        text(&conversion.value["components"]["schemas"]),
        format!(
            concat!(
                r#"{{"Field":{{"$ref":"{urlencoded}/f/items"}},"Root":{{"$ref":"{multipart}/tags/items"}},"#,
                r#""Spaced":{{"$ref":"{urlencoded}/s/items"}},"#,
                r##""Nested":{{"$ref":"#/paths/~1p/post/parameters/3/items"}}}}"##
            ),
            urlencoded = urlencoded,
            multipart = multipart
        )
    );
}

#[test]
fn a_body_on_a_get_operation_is_converted_like_any_other() {
    let conversion = converted(json!({
        "swagger": "2.0",
        "paths": { "/p": { "get": {
            "parameters": [{ "name": "b", "in": "body", "description": "filter", "schema": { "type": "object" } }],
            "responses": {}
        } } }
    }));

    assert_eq!(
        text(&conversion.value["paths"]["/p"]["get"]),
        r#"{"requestBody":{"description":"filter","content":{"application/json":{"schema":{"type":"object"}}}},"responses":{}}"#
    );
    assert!(conversion.diagnostics.is_empty());
}
