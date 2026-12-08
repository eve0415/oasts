//! The Swagger 2.0 Paths Object, Path Items and Operations (`2.0#paths-object`, `2.0#path-item-object`, `2.0#operation-object`), whose templates and keys stay as written, so their 3.0 pointers equal their 2.0 ones.

use serde_json::{Map, Value};

use super::Converter;
use super::parameters::{RequestBodyParameter, is_method};
use super::pointer_map::Mode;
use super::references::names_converted_path_item;
use crate::diag::Severity;
use crate::loader::{append_pointer, push_pointer_token};
use crate::parse::CODE_SHAPE;

/// The parameters of one converted operation.
#[derive(Debug)]
pub(crate) struct OperationParameters<'doc> {
    /// The operation's own converted list, or `None` when it writes no `parameters`; path-level entries stay on the path item.
    pub(crate) parameters: Option<Value>,
    /// The body and formData parameters in merged order: the path item's that the operation does not redeclare by `(name, in)`, then the operation's own.
    pub(crate) request_body: Vec<RequestBodyParameter<'doc>>,
}

/// An effective `consumes` or `produces` list and its 2.0 pointer.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct MediaList<'doc> {
    pub(crate) media: &'doc Value,
    pub(crate) pointer: String,
}

impl<'doc> Converter<'doc> {
    /// Converts `paths`: templates are copied as written (M56), and `x-` members are copied (M57).
    pub(super) fn paths(&mut self, paths: &'doc Value) -> Value {
        let Value::Object(paths) = paths else {
            return paths.clone();
        };
        let mut converted = Map::with_capacity(paths.len());
        let mut pointer = String::from("/paths");
        for (template, item) in paths {
            let item = if template.starts_with("x-") {
                item.clone()
            } else {
                let length = pointer.len();
                push_pointer_token(&mut pointer, template);
                let item = self.within(pointer.clone(), |converter| {
                    converter.path_item(item, &pointer)
                });
                pointer.truncate(length);
                item
            };
            converted.insert(template.clone(), item);
        }
        Value::Object(converted)
    }

    /// Converts one Path Item: its own `parameters` stay on it (M54), and each operation is converted with the body and formData entries among them.
    fn path_item(&mut self, item: &'doc Value, pointer: &str) -> Value {
        let Value::Object(item) = item else {
            return item.clone();
        };
        let (mut parameters, request_body) = item
            .get("parameters")
            .map(|list| {
                let list = self.parameter_list(list, &append_pointer(pointer, "parameters"));
                (list.parameters, list.request_body)
            })
            .unwrap_or_default();
        let mut converted = Map::with_capacity(item.len());
        for (key, value) in item {
            match key.as_str() {
                "parameters" => {
                    if let Some(parameters) = parameters.take() {
                        converted.insert(key.clone(), parameters);
                    }
                }
                method if is_method(method) => {
                    let operation =
                        self.operation(value, &append_pointer(pointer, method), &request_body);
                    converted.insert(key.clone(), operation);
                }
                // OpenAPI 3.0 Path Item fields that 2.0 does not define (`2.0#path-item-object`), which the parser would read as an operation and as servers.
                "trace" | "servers" => {}
                // A reference to nothing could resolve against the converted tree to another node.
                "$ref"
                    if value
                        .as_str()
                        .is_some_and(|reference| self.report_missing_target(reference)) => {}
                // A path item elsewhere stays in its 2.0 shape, which every later stage would read as 3.0.
                "$ref"
                    if value
                        .as_str()
                        .and_then(|reference| names_converted_path_item(self.root, reference))
                        == Some(false) =>
                {
                    self.push_swagger_diagnostic(
                        CODE_SHAPE,
                        Severity::Error,
                        format!(
                            "path item $ref '{}' does not name a path item under 'paths', the only place a Swagger 2.0 path item is converted; the reference is dropped",
                            value.as_str().unwrap_or_default()
                        ),
                        &append_pointer(pointer, "$ref"),
                    );
                }
                // A same-document `$ref` (M53), `x-` keys (M57), and keys 2.0 does not define, for the parser to read as written.
                _ => {
                    converted.insert(key.clone(), value.clone());
                }
            }
        }
        Value::Object(converted)
    }

    /// Converts one Operation, copying its fields in order (M50-M52, M57).
    fn operation(
        &mut self,
        operation: &'doc Value,
        pointer: &str,
        path_request_body: &[RequestBodyParameter<'doc>],
    ) -> Value {
        let Value::Object(operation) = operation else {
            return operation.clone();
        };
        let OperationParameters {
            mut parameters,
            request_body,
        } = self.operation_parameters(operation, pointer, path_request_body);
        let mut request_body = self.request_body(operation, pointer, &request_body);
        let mut converted = Map::with_capacity(operation.len() + 1);
        for (key, value) in operation {
            match key.as_str() {
                // `requestBody` follows `parameters`, which it is built from; it stands where they did when none stay.
                "parameters" => {
                    if let Some(parameters) = parameters.take() {
                        converted.insert(key.clone(), parameters);
                    }
                    if let Some(request_body) = request_body.take() {
                        converted.insert("requestBody".to_owned(), request_body);
                    }
                }
                "responses" => {
                    let responses = self.responses(operation, pointer, value);
                    converted.insert(key.clone(), responses);
                }
                "schemes" => {
                    if let Some(servers) = self.operation_servers(operation) {
                        converted.insert("servers".to_owned(), servers);
                        self.reverse.insert(
                            append_pointer(pointer, "servers"),
                            append_pointer(pointer, "schemes"),
                            Mode::Ancestor,
                        );
                    }
                }
                // Not 3.0 Operation fields: the media lists become request body and response `content` keys.
                // A written `requestBody`, `servers` or `callbacks` is not a 2.0 field either: the converter writes its own request body and servers, and 2.0 has no callbacks.
                "consumes" | "produces" | "requestBody" | "servers" | "callbacks" => {}
                _ => {
                    converted.insert(key.clone(), value.clone());
                }
            }
        }
        // A body pushed down from the path item has no source key in the operation, so it goes last.
        if let Some(request_body) = request_body {
            converted.insert("requestBody".to_owned(), request_body);
        }
        Value::Object(converted)
    }

    /// Converts an operation's own `parameters` and merges the body and formData entries of its path item into them.
    pub(crate) fn operation_parameters(
        &mut self,
        operation: &'doc Map<String, Value>,
        pointer: &str,
        path_request_body: &[RequestBodyParameter<'doc>],
    ) -> OperationParameters<'doc> {
        let list = operation.get("parameters");
        let (parameters, own_request_body) = list
            .map(|list| {
                let list = self.parameter_list(list, &append_pointer(pointer, "parameters"));
                (list.parameters, list.request_body)
            })
            .unwrap_or_default();
        OperationParameters {
            parameters,
            request_body: self.merged_request_body(path_request_body, list, own_request_body),
        }
    }

    /// The effective `consumes` or `produces` of an operation (M5): its own list when it declares one, an empty one included, else the root's.
    pub(crate) fn effective_media(
        &self,
        operation: &'doc Map<String, Value>,
        pointer: &str,
        key: &str,
    ) -> Option<MediaList<'doc>> {
        if let Some(media) = operation.get(key) {
            return Some(MediaList {
                media,
                pointer: append_pointer(pointer, key),
            });
        }
        self.root.get(key).map(|media| MediaList {
            media,
            pointer: append_pointer("", key),
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Map, Value, json};

    use super::MediaList;
    use crate::diag::Severity;
    use crate::swagger2::Converter;
    use crate::swagger2::tests::converted;

    const SOURCE: &str = "workspace/openapi.yaml";

    fn text(value: &Value) -> String {
        serde_json::to_string(value).expect("serializes")
    }

    fn object(value: &Value) -> &Map<String, Value> {
        value.as_object().expect("a test value is an object")
    }

    #[test]
    fn templates_and_extensions_are_copied_as_written() {
        let conversion = converted(json!({
            "swagger": "2.0",
            "paths": {
                "x-group": { "get": { "parameters": [{ "name": "q", "in": "query", "type": "string" }] } },
                "/pets/{petId}": {},
                "/files/{name}.{ext}": "not a path item",
                "/a b": { "x-owner": "team", "$ref": "#/paths/~1pets~1%7BpetId%7D", "summary": "s" }
            }
        }));

        assert_eq!(
            text(&conversion.value["paths"]),
            concat!(
                r#"{"x-group":{"get":{"parameters":[{"name":"q","in":"query","type":"string"}]}},"#,
                r#""/pets/{petId}":{},"/files/{name}.{ext}":"not a path item","#,
                r##""/a b":{"x-owner":"team","$ref":"#/paths/~1pets~1%7BpetId%7D","summary":"s"}}"##
            )
        );
        assert!(conversion.diagnostics.is_empty());
    }

    #[test]
    fn fields_only_openapi_3_0_defines_are_dropped_from_path_items_and_operations() {
        let conversion = converted(json!({
            "swagger": "2.0",
            "paths": { "/pets": {
                "trace": { "responses": { "200": { "description": "ok" } } },
                "servers": [{ "url": "https://path.example.com" }],
                "get": {
                    "operationId": "listPets",
                    "requestBody": { "content": {} },
                    "servers": [{ "url": "https://operation.example.com" }],
                    "callbacks": { "onEvent": {} },
                    "responses": { "200": { "description": "ok" } }
                },
                "x-trace": true
            } }
        }));

        assert_eq!(
            text(&conversion.value["paths"]["/pets"]),
            r#"{"get":{"operationId":"listPets","responses":{"200":{"description":"ok"}}},"x-trace":true}"#
        );
        assert!(conversion.diagnostics.is_empty());
    }

    #[test]
    fn a_path_item_reference_to_anything_but_a_path_item_under_paths_is_refused_or_reported_and_dropped()
     {
        let conversion = converted(json!({
            "swagger": "2.0",
            "x-paths": { "shared": { "get": { "responses": { "200": { "description": "ok" } } } } },
            "paths": {
                "/a": { "summary": "s", "$ref": "#/x-paths/shared" },
                "/b": { "$ref": "#/paths/~1c" },
                "/c": { "get": { "responses": { "200": { "description": "ok" } } } },
                "/d": { "$ref": "#/paths/x-group" },
                "/e": { "$ref": "#/x-missing" },
                "/f": { "$ref": "#/paths/~1c/get" },
                "/g": { "$ref": "#/paths/~1c/get/responses" },
                "x-group": {}
            }
        }));

        assert_eq!(
            text(&conversion.value["paths"]),
            concat!(
                r#"{"/a":{"summary":"s"},"#,
                r##""/b":{"$ref":"#/paths/~1c"},"/c":{"get":{"responses":{"200":{"description":"ok"}}}},"##,
                r##""/d":{},"/e":{},"/f":{},"/g":{},"x-group":{}}"##
            )
        );
        let refused = |reference: &str, pointer: &str| {
            (
                "OASTS2102".to_owned(),
                Severity::Error,
                format!(
                    "path item $ref '{reference}' does not name a path item under 'paths', the only place a Swagger 2.0 path item is converted; the reference is dropped"
                ),
                Some(SOURCE.to_owned()),
                Some(pointer.to_owned()),
            )
        };
        assert_eq!(
            conversion
                .diagnostics
                .iter()
                .map(|diagnostic| (
                    diagnostic.code.to_owned(),
                    diagnostic.severity,
                    diagnostic.message.clone(),
                    diagnostic.source_id.as_deref().map(str::to_owned),
                    diagnostic.json_pointer.as_deref().map(str::to_owned),
                ))
                .collect::<Vec<_>>(),
            vec![
                refused("#/x-paths/shared", "/paths/~1a/$ref"),
                refused("#/paths/x-group", "/paths/~1d/$ref"),
                (
                    "OASTS2005".to_owned(),
                    Severity::Error,
                    "JSON Pointer '/x-missing' does not resolve".to_owned(),
                    Some(SOURCE.to_owned()),
                    Some("/x-missing".to_owned()),
                ),
                refused("#/paths/~1c/get", "/paths/~1f/$ref"),
                refused("#/paths/~1c/get/responses", "/paths/~1g/$ref"),
            ]
        );
    }

    #[test]
    fn paths_that_are_not_a_map_are_copied_for_the_parser_to_report() {
        let conversion = converted(json!({ "swagger": "2.0", "paths": ["/a"] }));

        assert_eq!(
            text(&conversion.value),
            r#"{"openapi":"3.0.4","paths":["/a"]}"#
        );
    }

    #[test]
    fn operation_fields_are_copied_in_order_and_media_lists_and_schemes_are_left_out() {
        let conversion = converted(json!({
            "swagger": "2.0",
            "paths": { "/pets": {
                "get": {
                    "tags": ["pets", "read"],
                    "summary": "List pets",
                    "consumes": ["application/json"],
                    "description": "Returns every pet",
                    "externalDocs": { "url": "https://example.com/pets", "description": "more" },
                    "operationId": "find pet by-id «v2»",
                    "produces": ["application/json"],
                    "schemes": ["https"],
                    "deprecated": true,
                    "security": [{ "key": [] }],
                    "responses": { "200": { "description": "ok" } },
                    "x-rate-limit": 10
                },
                "put": "not an operation",
                "options": {}, "head": {}, "patch": {}, "delete": {}, "post": {}
            } }
        }));

        assert_eq!(
            text(&conversion.value["paths"]["/pets"]),
            concat!(
                r#"{"get":{"tags":["pets","read"],"summary":"List pets","description":"Returns every pet","#,
                r#""externalDocs":{"url":"https://example.com/pets","description":"more"},"#,
                r#""operationId":"find pet by-id «v2»","deprecated":true,"security":[{"key":[]}],"#,
                r#""responses":{"200":{"description":"ok"}},"x-rate-limit":10},"#,
                r#""put":"not an operation","options":{},"head":{},"patch":{},"delete":{},"post":{}}"#
            )
        );
    }

    #[test]
    fn every_2_0_method_converts_its_parameters() {
        let parameter = json!([{ "name": "q", "in": "query", "type": "string" }]);
        let methods = ["get", "put", "post", "delete", "options", "head", "patch"];
        let item = methods
            .iter()
            .map(|method| {
                (
                    (*method).to_owned(),
                    json!({ "parameters": parameter.clone() }),
                )
            })
            .collect::<Map<_, _>>();
        let conversion = converted(json!({ "swagger": "2.0", "paths": { "/p": item } }));

        for method in methods {
            assert_eq!(
                text(&conversion.value["paths"]["/p"][method]),
                r#"{"parameters":[{"name":"q","in":"query","schema":{"type":"string"}}]}"#,
                "{method}"
            );
        }
    }

    #[test]
    fn a_path_item_reference_to_another_document_is_refused_and_the_path_item_dropped() {
        let conversion = converted(json!({
            "swagger": "2.0",
            "paths": {
                "/a": { "$ref": "shared.yaml#/paths/~1a", "get": { "responses": { "200": { "description": "ok" } } } },
                "/b": { "$ref": "openapi.yaml#/paths/~1c" },
                "/c": { "get": { "responses": { "200": { "description": "ok" } } } },
                "/d": { "$ref": "#/paths/~1a" }
            }
        }));

        assert_eq!(
            text(&conversion.value["paths"]),
            r#"{"/c":{"get":{"responses":{"200":{"description":"ok"}}}},"/d":{}}"#
        );
        let refused = |pointer: &str| {
            (
                "OASTS2341".to_owned(),
                Severity::Error,
                "path item reference from a Swagger 2.0 document to another document cannot be converted, because its body, form and media types depend on the referencing document's consumes and produces; move the path item into this document".to_owned(),
                Some(SOURCE.to_owned()),
                Some(pointer.to_owned()),
            )
        };
        assert_eq!(
            conversion
                .diagnostics
                .iter()
                .map(|diagnostic| (
                    diagnostic.code.to_owned(),
                    diagnostic.severity,
                    diagnostic.message.clone(),
                    diagnostic.source_id.as_deref().map(str::to_owned),
                    diagnostic.json_pointer.as_deref().map(str::to_owned),
                ))
                .collect::<Vec<_>>(),
            vec![
                refused("/paths/~1a/$ref"),
                // A path item naming its own document by file name is refused alike.
                refused("/paths/~1b/$ref"),
                // A reference to the dropped path item names nothing.
                (
                    "OASTS2005".to_owned(),
                    Severity::Error,
                    "JSON Pointer '/paths/~1a' does not resolve".to_owned(),
                    Some(SOURCE.to_owned()),
                    Some("/paths/~1a".to_owned()),
                ),
            ]
        );
    }

    #[test]
    fn the_effective_media_list_is_the_operations_own_even_empty_else_the_roots() {
        let document = json!({
            "swagger": "2.0",
            "paths": { "/p": {
                "get": { "consumes": [] },
                "post": { "parameters": [], "consumes": ["text/plain"] },
                "put": {}
            } },
            "consumes": ["application/json"]
        });
        let bare = json!({ "swagger": "2.0" });
        let root = object(&document);
        let converter = Converter::new(root, SOURCE, None);
        let effective = |method: &str| {
            converter.effective_media(
                object(&root["paths"]["/p"][method]),
                &format!("/paths/~1p/{method}"),
                "consumes",
            )
        };
        let list = |media: &'static str, pointer: &str| {
            Some(MediaList {
                media: match media {
                    "root" => &root["consumes"],
                    method => &root["paths"]["/p"][method]["consumes"],
                },
                pointer: pointer.to_owned(),
            })
        };

        assert_eq!(effective("get"), list("get", "/paths/~1p/get/consumes"));
        assert_eq!(effective("post"), list("post", "/paths/~1p/post/consumes"));
        assert_eq!(effective("put"), list("root", "/consumes"));
        assert_eq!(effective("get").map(|list| list.media), Some(&json!([])));
        let bare_root = object(&bare);
        assert_eq!(
            Converter::new(bare_root, SOURCE, None).effective_media(
                object(&root["paths"]["/p"]["put"]),
                "/paths/~1p/put",
                "produces"
            ),
            None
        );
    }
}
