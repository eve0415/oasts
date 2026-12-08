use std::borrow::Cow;

use serde_json::{Value, json};

use super::ForwardMap;
use crate::swagger2::tests::converted;

fn map(rows: &[(&str, Option<&str>)]) -> ForwardMap {
    let mut map = ForwardMap::default();
    for (prefix, image) in rows {
        map.insert((*prefix).to_owned(), image.map(str::to_owned));
    }
    map
}

/// Every row of a converted document's forward map, in key order.
fn rows(document: Value) -> Vec<(String, Option<String>)> {
    converted(document).forward.entries.into_iter().collect()
}

fn expected(rows: &[(&str, Option<&str>)]) -> Vec<(String, Option<String>)> {
    rows.iter()
        .map(|(prefix, image)| ((*prefix).to_owned(), image.map(str::to_owned)))
        .collect()
}

#[test]
fn the_longest_matching_prefix_wins_and_carries_the_tail() {
    let map = map(&[
        ("/definitions", Some("/components/schemas")),
        (
            "/parameters/body/schema",
            Some("/components/requestBodies/body/content/application~1json/schema"),
        ),
        ("/parameters/body", Some("/components/requestBodies/body")),
    ]);

    assert_eq!(
        map.image("/definitions/Pet/properties/id"),
        Some(Cow::Borrowed("/components/schemas/Pet/properties/id"))
    );
    assert_eq!(
        map.image("/parameters/body/schema/items"),
        Some(Cow::Borrowed(
            "/components/requestBodies/body/content/application~1json/schema/items"
        ))
    );
    assert_eq!(
        map.image("/parameters/body"),
        Some(Cow::Borrowed("/components/requestBodies/body"))
    );
    assert!(matches!(
        map.image("/parameters/body"),
        Some(Cow::Borrowed(_))
    ));
}

#[test]
fn a_prefix_without_an_image_covers_everything_under_it() {
    let map = map(&[
        ("/paths/~1a/get/parameters", Some("/elsewhere")),
        ("/paths/~1a/get/parameters/1", None),
    ]);

    assert_eq!(map.image("/paths/~1a/get/parameters/1"), None);
    assert_eq!(map.image("/paths/~1a/get/parameters/1/schema"), None);
    assert_eq!(
        map.image("/paths/~1a/get/parameters/0"),
        Some(Cow::Borrowed("/elsewhere/0"))
    );
}

#[test]
fn a_pointer_no_entry_covers_maps_to_itself_on_whole_tokens() {
    let map = map(&[
        ("/definitions/a", Some("/components/schemas/a")),
        ("/definitions/a~1b", Some("/components/schemas/a~1b")),
    ]);

    assert_eq!(map.image("/info/title"), Some(Cow::Borrowed("/info/title")));
    assert_eq!(map.image(""), Some(Cow::Borrowed("")));
    assert_eq!(
        map.image("/definitions/ab"),
        Some(Cow::Borrowed("/definitions/ab"))
    );
    assert_eq!(
        map.image("/definitions/a~1b/type"),
        Some(Cow::Borrowed("/components/schemas/a~1b/type"))
    );
    assert_eq!(
        map.image("/definitions/a~0b"),
        Some(Cow::Borrowed("/definitions/a~0b"))
    );
}

#[test]
fn a_first_image_is_kept_and_an_insert_replaces_it() {
    let mut map = ForwardMap::default();
    map.insert_first("/a".to_owned(), "/first".to_owned());
    map.insert_first("/a".to_owned(), "/second".to_owned());
    assert_eq!(map.image("/a"), Some(Cow::Borrowed("/first")));
    assert!(map.contains("/a"));
    assert!(!map.contains("/a/b"));

    map.insert("/a".to_owned(), None);
    assert_eq!(map.image("/a"), None);
    map.insert_first("/a".to_owned(), "/third".to_owned());
    assert_eq!(map.image("/a"), None);
}

#[test]
fn every_root_family_maps_to_the_component_it_becomes() {
    assert_eq!(
        rows(json!({
            "swagger": "2.0",
            "definitions": { "Pet": { "type": "object" }, "a/b~c": { "type": "string" } },
            "parameters": {
                "limit": { "name": "limit", "in": "query", "type": "integer", "maximum": 50, "x-k": 1 },
                "upload": { "name": "upload", "in": "formData", "type": "file" },
                "pet": { "name": "pet", "in": "body", "schema": { "$ref": "#/definitions/Pet" } },
                "k~ey": { "name": "k", "in": "header", "type": "string" }
            },
            "responses": {
                "Plain": { "description": "d", "headers": { "X-Rate": { "type": "integer" } } },
                "WithSchema": { "description": "d", "schema": { "type": "string" } }
            },
            "securityDefinitions": {
                "key": { "type": "apiKey", "name": "k", "in": "header" },
                "basic": { "type": "basic" }
            }
        })),
        expected(&[
            ("/definitions", Some("/components/schemas")),
            ("/parameters/k~0ey", Some("/components/parameters/k~0ey")),
            (
                "/parameters/k~0ey/in",
                Some("/components/parameters/k~0ey/in")
            ),
            (
                "/parameters/k~0ey/name",
                Some("/components/parameters/k~0ey/name")
            ),
            (
                "/parameters/k~0ey/type",
                Some("/components/parameters/k~0ey/schema/type")
            ),
            ("/parameters/limit", Some("/components/parameters/limit")),
            (
                "/parameters/limit/in",
                Some("/components/parameters/limit/in")
            ),
            (
                "/parameters/limit/maximum",
                Some("/components/parameters/limit/schema/maximum")
            ),
            (
                "/parameters/limit/name",
                Some("/components/parameters/limit/name")
            ),
            (
                "/parameters/limit/type",
                Some("/components/parameters/limit/schema/type")
            ),
            (
                "/parameters/limit/x-k",
                Some("/components/parameters/limit/x-k")
            ),
            ("/parameters/pet", Some("/components/requestBodies/pet")),
            (
                "/parameters/pet/schema",
                Some("/components/requestBodies/pet/content/application~1json/schema")
            ),
            ("/parameters/upload", Some("/components/parameters/upload")),
            ("/responses/Plain", Some("/components/responses/Plain")),
            (
                "/responses/Plain/headers/X-Rate/type",
                Some("/components/responses/Plain/headers/X-Rate/schema/type")
            ),
            (
                "/responses/WithSchema",
                Some("/components/responses/WithSchema")
            ),
            (
                "/responses/WithSchema/schema",
                Some("/components/responses/WithSchema/content/application~1json/schema")
            ),
            (
                "/securityDefinitions/basic",
                Some("/components/securitySchemes/basic")
            ),
            (
                "/securityDefinitions/key",
                Some("/components/securitySchemes/key")
            ),
        ])
    );
}

#[test]
fn root_families_that_are_not_maps_and_root_entries_the_converter_drops_have_no_image() {
    assert_eq!(
        rows(json!({
            "swagger": "2.0",
            "definitions": [{ "type": "string" }],
            "parameters": {
                "file": { "name": "f", "in": "query", "type": "file" },
                "cookie": { "name": "c", "in": "cookie", "type": "string" },
                "missing": { "$ref": "#/parameters/nothing" }
            },
            "responses": { "Missing": { "$ref": "#/responses/nothing" } },
            "securityDefinitions": ["not a map"]
        })),
        expected(&[
            ("/parameters/cookie", None),
            ("/parameters/file", None),
            ("/parameters/missing", None),
            ("/responses/Missing", None),
        ])
    );
}

#[test]
fn a_root_alias_names_its_own_component_or_the_image_of_its_chain_end() {
    assert_eq!(
        rows(json!({
            "swagger": "2.0",
            "parameters": {
                "ToBody": { "$ref": "#/parameters/Body" },
                "ToForm": { "$ref": "#/parameters/Form" },
                "ToQuery": { "$ref": "#/parameters/Query" },
                "ToElement": { "$ref": "#/paths/~1a/post/parameters/1" },
                "ToExtension": { "$ref": "#/x-shared/body" },
                "ToAlias": { "$ref": "#/parameters/ToBody" },
                "Body": { "name": "b", "in": "body", "schema": {} },
                "Form": { "name": "f", "in": "formData", "type": "string" },
                "Query": { "name": "q", "in": "query", "type": "string" }
            },
            "responses": {
                "ToPlain": { "$ref": "#/responses/Plain" },
                "Plain": { "description": "d" }
            },
            "x-shared": { "body": { "name": "x", "in": "body", "schema": {} } },
            "paths": { "/a": { "post": { "parameters": [
                { "name": "f", "in": "formData", "type": "string" },
                { "name": "b", "in": "body", "schema": {} }
            ] } } }
        })),
        expected(&[
            ("/parameters/Body", Some("/components/requestBodies/Body")),
            (
                "/parameters/Body/schema",
                Some("/components/requestBodies/Body/content/application~1json/schema")
            ),
            ("/parameters/Form", Some("/components/parameters/Form")),
            ("/parameters/Query", Some("/components/parameters/Query")),
            (
                "/parameters/Query/in",
                Some("/components/parameters/Query/in")
            ),
            (
                "/parameters/Query/name",
                Some("/components/parameters/Query/name")
            ),
            (
                "/parameters/Query/type",
                Some("/components/parameters/Query/schema/type")
            ),
            (
                "/parameters/ToAlias",
                Some("/components/requestBodies/Body")
            ),
            ("/parameters/ToBody", Some("/components/requestBodies/Body")),
            ("/parameters/ToElement", Some("/paths/~1a/post/requestBody")),
            ("/parameters/ToExtension", Some("/x-shared/body")),
            ("/parameters/ToForm", Some("/components/parameters/Form")),
            (
                "/parameters/ToQuery",
                Some("/components/parameters/ToQuery")
            ),
            ("/paths/~1a/post/parameters/0", None),
            (
                "/paths/~1a/post/parameters/1",
                Some("/paths/~1a/post/requestBody")
            ),
            (
                "/paths/~1a/post/parameters/1/schema",
                Some("/paths/~1a/post/requestBody/content/application~1json/schema")
            ),
            ("/responses/Plain", Some("/components/responses/Plain")),
            ("/responses/ToPlain", Some("/components/responses/ToPlain")),
        ])
    );
}

#[test]
fn every_list_element_maps_to_its_3_0_index_or_request_body_or_nothing() {
    assert_eq!(
        rows(json!({
            "swagger": "2.0",
            "parameters": { "Q": { "name": "q", "in": "query", "type": "string" } },
            "paths": {
                "/pets/{id}": {
                    "parameters": [
                        { "name": "upload", "in": "formData", "type": "file" },
                        { "name": "id", "in": "path", "required": true, "type": "string" }
                    ],
                    "get": { "parameters": [
                        { "name": "b", "in": "body", "schema": {} },
                        { "name": "c", "in": "cookie", "type": "string" },
                        { "name": "f", "in": "query", "type": "file" },
                        { "$ref": "#/parameters/nothing" },
                        { "name": "b2", "in": "body", "schema": {} },
                        { "name": "x", "in": "formData", "type": "string" },
                        { "$ref": "#/parameters/Q" },
                        { "name": "limit", "in": "query", "type": "integer" }
                    ] },
                    "post": { "consumes": ["multipart/form-data", "application/x-www-form-urlencoded"], "parameters": [
                        { "name": "tags", "in": "formData", "type": "array", "items": { "type": "string" }, "collectionFormat": "csv" }
                    ] },
                    "put": {}
                },
                "/bare": { "parameters": [{ "name": "b", "in": "body", "schema": {} }] }
            }
        })),
        expected(&[
            ("/parameters/Q", Some("/components/parameters/Q")),
            ("/parameters/Q/in", Some("/components/parameters/Q/in")),
            ("/parameters/Q/name", Some("/components/parameters/Q/name")),
            (
                "/parameters/Q/type",
                Some("/components/parameters/Q/schema/type")
            ),
            ("/paths/~1bare/parameters/0", None),
            (
                "/paths/~1pets~1{id}/get/parameters/0",
                Some("/paths/~1pets~1{id}/get/requestBody")
            ),
            (
                "/paths/~1pets~1{id}/get/parameters/0/schema",
                Some("/paths/~1pets~1{id}/get/requestBody/content/application~1json/schema")
            ),
            ("/paths/~1pets~1{id}/get/parameters/1", None),
            ("/paths/~1pets~1{id}/get/parameters/2", None),
            ("/paths/~1pets~1{id}/get/parameters/3", None),
            ("/paths/~1pets~1{id}/get/parameters/4", None),
            ("/paths/~1pets~1{id}/get/parameters/5", None),
            (
                "/paths/~1pets~1{id}/get/parameters/6",
                Some("/paths/~1pets~1{id}/get/parameters/0")
            ),
            (
                "/paths/~1pets~1{id}/get/parameters/7",
                Some("/paths/~1pets~1{id}/get/parameters/1")
            ),
            (
                "/paths/~1pets~1{id}/get/parameters/7/in",
                Some("/paths/~1pets~1{id}/get/parameters/1/in")
            ),
            (
                "/paths/~1pets~1{id}/get/parameters/7/name",
                Some("/paths/~1pets~1{id}/get/parameters/1/name")
            ),
            (
                "/paths/~1pets~1{id}/get/parameters/7/type",
                Some("/paths/~1pets~1{id}/get/parameters/1/schema/type")
            ),
            (
                "/paths/~1pets~1{id}/parameters/0",
                Some(
                    "/paths/~1pets~1{id}/post/requestBody/content/multipart~1form-data/schema/properties/upload"
                )
            ),
            (
                "/paths/~1pets~1{id}/parameters/0/type",
                Some(
                    "/paths/~1pets~1{id}/post/requestBody/content/multipart~1form-data/schema/properties/upload/type"
                )
            ),
            (
                "/paths/~1pets~1{id}/parameters/1",
                Some("/paths/~1pets~1{id}/parameters/0")
            ),
            (
                "/paths/~1pets~1{id}/parameters/1/in",
                Some("/paths/~1pets~1{id}/parameters/0/in")
            ),
            (
                "/paths/~1pets~1{id}/parameters/1/name",
                Some("/paths/~1pets~1{id}/parameters/0/name")
            ),
            (
                "/paths/~1pets~1{id}/parameters/1/required",
                Some("/paths/~1pets~1{id}/parameters/0/required")
            ),
            (
                "/paths/~1pets~1{id}/parameters/1/type",
                Some("/paths/~1pets~1{id}/parameters/0/schema/type")
            ),
            (
                "/paths/~1pets~1{id}/post/parameters/0",
                Some(
                    "/paths/~1pets~1{id}/post/requestBody/content/application~1x-www-form-urlencoded/schema/properties/tags"
                )
            ),
            (
                "/paths/~1pets~1{id}/post/parameters/0/items",
                Some(
                    "/paths/~1pets~1{id}/post/requestBody/content/application~1x-www-form-urlencoded/schema/properties/tags/items"
                )
            ),
            (
                "/paths/~1pets~1{id}/post/parameters/0/type",
                Some(
                    "/paths/~1pets~1{id}/post/requestBody/content/application~1x-www-form-urlencoded/schema/properties/tags/type"
                )
            ),
        ])
    );
}

#[test]
fn a_path_level_body_maps_to_the_first_operation_that_keeps_it_and_to_nothing_when_every_one_redeclares_it()
 {
    assert_eq!(
        rows(json!({
            "swagger": "2.0",
            "paths": {
                "/kept": {
                    "parameters": [{ "name": "b", "in": "body", "schema": {} }],
                    "get": { "parameters": [{ "name": "b", "in": "body", "schema": { "type": "string" } }] },
                    "post": {},
                    "put": {}
                },
                "/redeclared": {
                    "parameters": [{ "name": "b", "in": "body", "schema": {} }],
                    "post": { "parameters": [{ "name": "b", "in": "body", "schema": { "type": "string" } }] }
                },
                "/strings": {
                    "parameters": [{ "name": "ids", "in": "formData", "type": "array", "items": { "type": "string" }, "collectionFormat": "ssv" }],
                    "post": { "consumes": ["multipart/form-data"] }
                }
            }
        })),
        expected(&[
            (
                "/paths/~1kept/get/parameters/0",
                Some("/paths/~1kept/get/requestBody")
            ),
            (
                "/paths/~1kept/get/parameters/0/schema",
                Some("/paths/~1kept/get/requestBody/content/application~1json/schema")
            ),
            (
                "/paths/~1kept/parameters/0",
                Some("/paths/~1kept/post/requestBody")
            ),
            (
                "/paths/~1kept/parameters/0/schema",
                Some("/paths/~1kept/post/requestBody/content/application~1json/schema")
            ),
            ("/paths/~1redeclared/parameters/0", None),
            (
                "/paths/~1redeclared/post/parameters/0",
                Some("/paths/~1redeclared/post/requestBody")
            ),
            (
                "/paths/~1redeclared/post/parameters/0/schema",
                Some("/paths/~1redeclared/post/requestBody/content/application~1json/schema")
            ),
            (
                "/paths/~1strings/parameters/0",
                Some(
                    "/paths/~1strings/post/requestBody/content/multipart~1form-data/schema/properties/ids"
                )
            ),
        ])
    );
}
