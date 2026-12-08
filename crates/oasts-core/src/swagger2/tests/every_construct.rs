//! A Swagger 2.0 document using every construct the converter rewrites leaves no Swagger 2.0 key in the converted tree.

use serde_json::{Value, json};

use crate::loader::{append_pointer, append_pointer_index};
use crate::swagger2::tests::converted;

/// Keys only the Swagger 2.0 root has.
const ROOT_ONLY: [&str; 10] = [
    "swagger",
    "host",
    "basePath",
    "schemes",
    "consumes",
    "produces",
    "definitions",
    "parameters",
    "responses",
    "securityDefinitions",
];
/// Keys no converted object below the root may keep.
const NOWHERE: [&str; 6] = [
    "consumes",
    "produces",
    "schemes",
    "collectionFormat",
    "x-nullable",
    "x-example",
];

/// The pointers of every member named in `NOWHERE`, or `flow` in a security scheme, below `pointer`, skipping data (`example`, `examples`, `default`, `enum`, `x-` values).
fn leftovers(value: &Value, pointer: &str, found: &mut Vec<String>) {
    match value {
        Value::Object(object) => {
            for (key, child) in object {
                let at = append_pointer(pointer, key);
                let in_scheme = pointer.starts_with("/components/securitySchemes/")
                    && pointer.matches('/').count() == 3;
                if NOWHERE.contains(&key.as_str()) || (in_scheme && key == "flow") {
                    found.push(at.clone());
                }
                if !matches!(key.as_str(), "example" | "examples" | "default" | "enum")
                    && !key.starts_with("x-")
                {
                    leftovers(child, &at, found);
                }
            }
        }
        Value::Array(elements) => {
            for (index, child) in elements.iter().enumerate() {
                leftovers(child, &append_pointer_index(pointer, index), found);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

/// No root formData parameter: one stays in its 2.0 shape at `/components/parameters/<name>` as the target a reference from another document names (M28).
fn document() -> Value {
    json!({
        "swagger": "2.0",
        "info": { "title": "every construct", "version": "1" },
        "host": "api.example.com",
        "basePath": "/v1/",
        "schemes": ["https", "http"],
        "consumes": ["application/json", "application/xml"],
        "produces": ["application/json", "text/plain"],
        "paths": {
            "/pets": {
                "parameters": [
                    { "name": "trace", "in": "header", "type": "array", "items": { "type": "string" }, "collectionFormat": "csv" }
                ],
                "get": {
                    "schemes": ["https"],
                    "produces": ["application/json", "application/xml"],
                    "parameters": [
                        { "$ref": "#/parameters/limit" },
                        { "name": "tags", "in": "query", "type": "array", "items": { "type": "string", "x-nullable": true }, "collectionFormat": "multi" },
                        { "name": "ids", "in": "path", "required": true, "type": "array", "items": { "type": "integer" }, "collectionFormat": "pipes" },
                        { "name": "q", "in": "query", "type": "string", "x-example": "cat", "x-nullable": true }
                    ],
                    "responses": {
                        "200": {
                            "description": "pets",
                            "schema": { "type": "array", "items": { "$ref": "#/definitions/Pet" } },
                            "examples": { "application/json": [{ "x-nullable": true, "collectionFormat": "data" }] },
                            "headers": {
                                "X-Rate": { "type": "integer", "x-nullable": true, "x-example": 1 },
                                "X-Pages": { "type": "array", "items": { "type": "integer" }, "collectionFormat": "ssv" }
                            }
                        },
                        "404": { "$ref": "#/responses/NotFound" },
                        "default": { "$ref": "#/responses/Error" }
                    }
                },
                "post": {
                    "consumes": ["application/json"],
                    "parameters": [{ "$ref": "#/parameters/pet" }],
                    "responses": { "201": { "description": "made" } },
                    "security": [{ "oauth": ["write"] }]
                },
                "put": {
                    "consumes": ["application/x-www-form-urlencoded", "multipart/form-data"],
                    "parameters": [
                        { "name": "file", "in": "formData", "type": "file" },
                        { "name": "labels", "in": "formData", "type": "array", "items": { "type": "string" }, "collectionFormat": "ssv", "x-example": ["a"] }
                    ],
                    "responses": { "default": { "description": "file", "schema": { "type": "file" } } },
                    "security": []
                }
            }
        },
        "definitions": {
            "Pet": {
                "type": "object",
                "discriminator": "kind",
                "properties": {
                    "kind": { "type": "string" },
                    "name": { "type": ["string", "null"] },
                    "tag": { "type": "string", "x-nullable": true },
                    "photo": { "type": "file" },
                    "list": { "type": "array" }
                }
            }
        },
        "parameters": {
            "limit": { "name": "limit", "in": "query", "type": "integer", "x-example": 10 },
            "pet": { "name": "pet", "in": "body", "schema": { "$ref": "#/definitions/Pet" } }
        },
        "responses": {
            "NotFound": { "description": "missing" },
            "Error": { "description": "error", "schema": { "type": "object", "x-nullable": true } }
        },
        "securityDefinitions": {
            "basic": { "type": "basic" },
            "key": { "type": "apiKey", "name": "X-Key", "in": "header" },
            "oauth": {
                "type": "oauth2", "flow": "accessCode",
                "authorizationUrl": "https://example.com/authorize", "tokenUrl": "https://example.com/token",
                "scopes": { "write": "write pets", "x-hidden": true }
            }
        },
        "security": [{ "key": [] }]
    })
}

#[test]
fn no_swagger_2_0_key_survives_a_document_using_every_construct() {
    let conversion = converted(document());
    let Value::Object(root) = &conversion.value else {
        panic!("the converted document is an object");
    };

    let root_left = ROOT_ONLY
        .iter()
        .filter(|key| root.contains_key(**key))
        .collect::<Vec<_>>();
    assert_eq!(root_left, Vec::<&&str>::new());
    let mut found = Vec::new();
    leftovers(&conversion.value, "", &mut found);
    assert_eq!(found, Vec::<String>::new());
    assert_eq!(
        conversion.value["components"]["securitySchemes"]["oauth"]["flows"]["authorizationCode"]["scopes"],
        json!({ "write": "write pets" })
    );
}
