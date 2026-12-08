use serde_json::{Value, json};

use crate::swagger2::Conversion;
use crate::swagger2::tests::converted;

fn text(value: &Value) -> String {
    serde_json::to_string(value).expect("serializes")
}

fn schemes(definitions: Value) -> Conversion {
    converted(json!({ "swagger": "2.0", "securityDefinitions": definitions }))
}

fn scheme(conversion: &Conversion, name: &str) -> String {
    text(&conversion.value["components"]["securitySchemes"][name])
}

#[test]
fn security_definitions_become_security_schemes_where_components_open() {
    let conversion = converted(json!({
        "swagger": "2.0",
        "info": { "title": "t", "version": "1" },
        "securityDefinitions": { "key": { "type": "apiKey", "name": "X-Key", "in": "header" } },
        "paths": {},
        "definitions": { "A": { "type": "string" } }
    }));

    assert_eq!(
        text(&conversion.value),
        concat!(
            r#"{"openapi":"3.0.4","info":{"title":"t","version":"1"},"components":{"#,
            r#""securitySchemes":{"key":{"type":"apiKey","name":"X-Key","in":"header"}},"#,
            r#""schemas":{"A":{"type":"string"}}},"paths":{}}"#
        )
    );
    assert_eq!(
        conversion
            .reverse
            .origin("/components/securitySchemes/key/name"),
        "/securityDefinitions/key/name"
    );
}

#[test]
fn basic_becomes_http_basic_with_scheme_after_type() {
    let conversion = schemes(json!({ "login": {
        "description": "user and password",
        "type": "basic",
        "scheme": "bearer",
        "x-realm": "pets"
    } }));

    assert_eq!(
        scheme(&conversion, "login"),
        r#"{"description":"user and password","type":"http","scheme":"basic","x-realm":"pets"}"#
    );
    assert_eq!(
        conversion
            .reverse
            .origin("/components/securitySchemes/login/scheme"),
        "/securityDefinitions/login/type"
    );
    assert_eq!(
        conversion
            .reverse
            .origin("/components/securitySchemes/login/type"),
        "/securityDefinitions/login/type"
    );
}

#[test]
fn api_key_and_unknown_schemes_are_copied_as_written() {
    let conversion = schemes(json!({
        "key": { "type": "apiKey", "name": "api_key", "in": "query", "description": "a key", "x-note": 1 },
        "odd": { "type": "mutualTLS", "flow": "implicit" },
        "bare": "not a scheme"
    }));

    assert_eq!(
        text(&conversion.value["components"]["securitySchemes"]),
        concat!(
            r#"{"key":{"type":"apiKey","name":"api_key","in":"query","description":"a key","x-note":1},"#,
            r#""odd":{"type":"mutualTLS","flow":"implicit"},"bare":"not a scheme"}"#
        )
    );
}

#[test]
fn every_oauth2_flow_moves_under_flows_with_its_3_0_name() {
    let conversion = schemes(json!({
        "implicit": {
            "type": "oauth2", "flow": "implicit",
            "authorizationUrl": "https://example.com/authorize",
            "scopes": { "read:pets": "read your pets" }
        },
        "password": {
            "type": "oauth2", "tokenUrl": "https://example.com/token", "flow": "password",
            "scopes": { "write:pets": "modify pets" }
        },
        "application": {
            "description": "machines", "type": "oauth2", "flow": "application",
            "tokenUrl": "https://example.com/token", "scopes": {}, "x-owner": "ops"
        },
        "accessCode": {
            "type": "oauth2", "flow": "accessCode",
            "authorizationUrl": "https://example.com/authorize",
            "tokenUrl": "https://example.com/token",
            "scopes": { "admin": "everything" }
        }
    }));

    assert_eq!(
        scheme(&conversion, "implicit"),
        r#"{"type":"oauth2","flows":{"implicit":{"authorizationUrl":"https://example.com/authorize","scopes":{"read:pets":"read your pets"}}}}"#
    );
    assert_eq!(
        scheme(&conversion, "password"),
        r#"{"type":"oauth2","flows":{"password":{"tokenUrl":"https://example.com/token","scopes":{"write:pets":"modify pets"}}}}"#
    );
    assert_eq!(
        scheme(&conversion, "application"),
        r#"{"description":"machines","type":"oauth2","flows":{"clientCredentials":{"tokenUrl":"https://example.com/token","scopes":{}}},"x-owner":"ops"}"#
    );
    assert_eq!(
        scheme(&conversion, "accessCode"),
        concat!(
            r#"{"type":"oauth2","flows":{"authorizationCode":{"authorizationUrl":"https://example.com/authorize","#,
            r#""tokenUrl":"https://example.com/token","scopes":{"admin":"everything"}}}}"#
        )
    );
    let origin = |pointer: &str| conversion.reverse.origin(pointer).into_owned();
    assert_eq!(
        origin("/components/securitySchemes/accessCode/flows/authorizationCode/tokenUrl"),
        "/securityDefinitions/accessCode/tokenUrl"
    );
    assert_eq!(
        origin("/components/securitySchemes/implicit/flows/implicit/scopes/read:pets"),
        "/securityDefinitions/implicit/scopes/read:pets"
    );
    assert_eq!(
        origin("/components/securitySchemes/application/flows/clientCredentials"),
        "/securityDefinitions/application"
    );
    assert_eq!(
        origin("/components/securitySchemes/password/flows"),
        "/securityDefinitions/password/flow"
    );
}

#[test]
fn missing_scopes_become_empty_and_extensions_inside_scopes_are_stripped() {
    let conversion = schemes(json!({
        "missing": { "type": "oauth2", "flow": "implicit", "authorizationUrl": "https://example.com/a" },
        "extended": {
            "type": "oauth2", "flow": "password", "tokenUrl": "https://example.com/t",
            "scopes": { "x-internal": "hidden", "read": "read", "x-order": 1, "write": "write" }
        },
        "listed": { "type": "oauth2", "flow": "password", "scopes": ["read"] }
    }));

    assert_eq!(
        scheme(&conversion, "missing"),
        r#"{"type":"oauth2","flows":{"implicit":{"authorizationUrl":"https://example.com/a","scopes":{}}}}"#
    );
    assert_eq!(
        scheme(&conversion, "extended"),
        r#"{"type":"oauth2","flows":{"password":{"tokenUrl":"https://example.com/t","scopes":{"read":"read","write":"write"}}}}"#
    );
    assert_eq!(
        scheme(&conversion, "listed"),
        r#"{"type":"oauth2","flows":{"password":{"scopes":["read"]}}}"#
    );
}

#[test]
fn an_unknown_flow_is_kept_for_the_parser_and_a_missing_one_writes_no_flows() {
    let conversion = schemes(json!({
        "unknown": { "type": "oauth2", "flow": "device", "tokenUrl": "https://example.com/t", "flows": {} },
        "missing": { "type": "oauth2", "authorizationUrl": "https://example.com/a", "scopes": {}, "description": "d" },
        "numeric": { "type": "oauth2", "flow": 1 }
    }));

    assert_eq!(
        text(&conversion.value["components"]["securitySchemes"]),
        concat!(
            r#"{"unknown":{"type":"oauth2","flows":{"device":{"tokenUrl":"https://example.com/t","scopes":{}}}},"#,
            r#""missing":{"type":"oauth2","description":"d"},"numeric":{"type":"oauth2"}}"#
        )
    );
}

#[test]
fn security_definitions_that_are_not_a_map_are_copied_for_the_parser_to_report() {
    let conversion = schemes(json!(["key"]));

    assert_eq!(
        text(&conversion.value),
        r#"{"openapi":"3.0.4","components":{"securitySchemes":["key"]}}"#
    );
}

#[test]
fn root_and_operation_security_are_copied_with_empty_requirements() {
    let conversion = converted(json!({
        "swagger": "2.0",
        "security": [{ "key": [] }, {}],
        "paths": { "/p": {
            "get": { "security": [], "responses": {} },
            "put": { "security": [{ "oauth": ["read", "write"] }, {}], "responses": {} }
        } }
    }));

    assert_eq!(
        text(&conversion.value),
        concat!(
            r#"{"openapi":"3.0.4","security":[{"key":[]},{}],"paths":{"/p":{"#,
            r#""get":{"security":[],"responses":{}},"#,
            r#""put":{"security":[{"oauth":["read","write"]},{}],"responses":{}}}}}"#
        )
    );
}
