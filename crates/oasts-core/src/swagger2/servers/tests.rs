use serde_json::{Map, Value, json};

use crate::swagger2::Conversion;
use crate::swagger2::tests::converted;

fn text(value: &Value) -> String {
    serde_json::to_string(value).expect("serializes")
}

/// Converts a root holding `fields` between `info` and `paths`.
fn root(fields: Value) -> Conversion {
    let mut document = Map::new();
    document.insert("swagger".to_owned(), json!("2.0"));
    document.insert("info".to_owned(), json!({ "title": "t", "version": "1" }));
    document.extend(fields.as_object().expect("fields are an object").clone());
    document.insert("paths".to_owned(), json!({}));
    converted(Value::Object(document))
}

fn servers(fields: Value) -> String {
    text(&root(fields).value["servers"])
}

#[test]
fn host_base_path_and_schemes_give_one_server_per_scheme_in_order() {
    assert_eq!(
        servers(
            json!({ "host": "api.example.com:8443", "basePath": "/v1", "schemes": ["https", "http", "wss", "ws"] })
        ),
        concat!(
            r#"[{"url":"https://api.example.com:8443/v1"},{"url":"http://api.example.com:8443/v1"},"#,
            r#"{"url":"wss://api.example.com:8443/v1"},{"url":"ws://api.example.com:8443/v1"}]"#
        )
    );
}

#[test]
fn every_combination_of_host_base_path_and_schemes_has_its_servers() {
    let cases = [
        (
            json!({ "host": "h", "basePath": "/v1" }),
            r#"[{"url":"//h/v1"}]"#,
        ),
        (
            json!({ "host": "h", "schemes": ["https"] }),
            r#"[{"url":"https://h"}]"#,
        ),
        (json!({ "host": "h" }), r#"[{"url":"//h"}]"#),
        (json!({ "host": "h", "schemes": [] }), r#"[{"url":"//h"}]"#),
        (
            json!({ "host": "h", "schemes": [1, "http"] }),
            r#"[{"url":"http://h"}]"#,
        ),
        (
            json!({ "basePath": "/v1", "schemes": ["https"] }),
            r#"[{"url":"/v1"}]"#,
        ),
        (json!({ "basePath": "/v1" }), r#"[{"url":"/v1"}]"#),
        (json!({ "schemes": ["https"] }), r#"[{"url":"/"}]"#),
        (json!({ "host": 1, "basePath": 2 }), r#"[{"url":"/"}]"#),
    ];

    for (fields, expected) in cases {
        assert_eq!(servers(fields.clone()), expected, "{fields}");
    }
}

#[test]
fn a_base_path_loses_one_trailing_slash_and_alone_reads_as_empty() {
    assert_eq!(
        servers(json!({ "host": "h", "basePath": "/" })),
        r#"[{"url":"//h"}]"#
    );
    assert_eq!(servers(json!({ "basePath": "/" })), r#"[{"url":"/"}]"#);
    assert_eq!(
        servers(json!({ "host": "h", "basePath": "/v1/", "schemes": ["http"] })),
        r#"[{"url":"http://h/v1"}]"#
    );
    assert_eq!(
        servers(json!({ "host": "h", "basePath": "/v1//" })),
        r#"[{"url":"//h/v1/"}]"#
    );
}

#[test]
fn servers_stand_where_the_first_of_the_three_did_and_map_back_to_it() {
    let conversion = root(json!({
        "x-before": 1,
        "basePath": "/v1",
        "tags": [],
        "host": "h",
        "schemes": ["https"],
        "servers": [{ "url": "https://ignored" }]
    }));

    assert_eq!(
        text(&conversion.value),
        concat!(
            r#"{"openapi":"3.0.4","info":{"title":"t","version":"1"},"x-before":1,"#,
            r#""servers":[{"url":"https://h/v1"}],"tags":[],"paths":{}}"#
        )
    );
    assert_eq!(conversion.reverse.origin("/servers"), "/basePath");
    assert_eq!(conversion.reverse.origin("/servers/0/url"), "/basePath");
    assert_eq!(
        root(json!({ "schemes": ["http"] }))
            .reverse
            .origin("/servers"),
        "/schemes"
    );
    assert_eq!(
        root(json!({ "host": "h" })).reverse.origin("/servers"),
        "/host"
    );
}

#[test]
fn a_document_without_host_base_path_or_schemes_writes_no_servers() {
    let conversion = root(json!({ "servers": [{ "url": "https://ignored" }] }));

    assert_eq!(
        text(&conversion.value),
        r#"{"openapi":"3.0.4","info":{"title":"t","version":"1"},"paths":{}}"#
    );
}

/// Converts a document whose `GET /p` declares `schemes`, beside the given root fields.
fn operation(fields: Value, schemes: Value) -> Conversion {
    let mut document = fields.as_object().expect("fields are an object").clone();
    document.insert("swagger".to_owned(), json!("2.0"));
    document.insert(
        "paths".to_owned(),
        json!({ "/p": { "get": {
            "summary": "s",
            "schemes": schemes,
            "servers": [{ "url": "https://ignored" }],
            "responses": {}
        } } }),
    );
    converted(Value::Object(document))
}

#[test]
fn operation_schemes_that_differ_from_the_roots_give_operation_servers_where_they_stood() {
    let conversion = operation(
        json!({ "host": "h", "basePath": "/v1", "schemes": ["http", "https"] }),
        json!(["https"]),
    );

    assert_eq!(
        text(&conversion.value["paths"]["/p"]["get"]),
        r#"{"summary":"s","servers":[{"url":"https://h/v1"}],"responses":{}}"#
    );
    assert_eq!(
        conversion.reverse.origin("/paths/~1p/get/servers/0/url"),
        "/paths/~1p/get/schemes"
    );
    assert_eq!(
        text(
            &operation(json!({ "host": "h", "schemes": ["https"] }), json!([])).value["paths"]["/p"]
                ["get"]
        ),
        r#"{"summary":"s","servers":[{"url":"//h"}],"responses":{}}"#
    );
    assert_eq!(
        text(&operation(json!({ "host": "h" }), json!(["wss"])).value["paths"]["/p"]["get"]),
        r#"{"summary":"s","servers":[{"url":"wss://h"}],"responses":{}}"#
    );
}

#[test]
fn operation_schemes_equal_to_the_roots_or_without_a_root_host_write_nothing() {
    let equal = operation(
        json!({ "host": "h", "schemes": ["https", "http"] }),
        json!(["https", "http"]),
    );
    let absent_root = operation(json!({ "host": "h" }), json!([]));
    let no_host = operation(
        json!({ "basePath": "/v1", "schemes": ["http"] }),
        json!(["https"]),
    );

    for conversion in [equal, absent_root, no_host] {
        assert_eq!(
            text(&conversion.value["paths"]["/p"]["get"]),
            r#"{"summary":"s","responses":{}}"#
        );
    }
}
