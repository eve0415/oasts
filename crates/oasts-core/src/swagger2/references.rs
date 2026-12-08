//! `$ref`s in a Swagger 2.0 document: rewriting the same-document ones whose target moved, and finding the first one to another document.

use std::collections::BTreeSet;

use serde_json::{Map, Value};

use super::Converter;
use super::schema::{SchemaMember, schema_member};
use crate::loader::{
    evaluate_pointer, percent_decode, push_pointer_index, push_pointer_token,
    unescape_pointer_token_borrowed,
};

impl<'doc> Converter<'doc> {
    /// The 2.0 node a same-document `$ref` names, resolved as the loader resolves it; `None` for a reference to another document, to the whole document, to an anchor, or to nothing.
    pub(crate) fn local_target(&self, reference: &str) -> Option<&'doc Value> {
        local_node(self.root, reference).map(|(_, node)| node)
    }

    /// The node a same-document `$ref` names, as [`Converter::local_target`] resolves it, with its percent-decoded, still escaped pointer.
    pub(crate) fn local_reference(&self, reference: &str) -> Option<(String, &'doc Value)> {
        local_node(self.root, reference)
    }

    /// The rewritten form of a same-document `$ref` whose target moved, or `None` to keep it as written.
    ///
    /// A reference is rewritten only when its whole target exists in the 2.0 document, so an unresolvable one keeps the pointer the user wrote for the loader to report.
    /// The longest moved prefix in [`Converter::reference_prefixes`] is replaced, and the rest of the fragment keeps its bytes as written, escapes and percent-encoding included.
    pub(crate) fn rewrite_reference(&self, reference: &str) -> Option<String> {
        let tokens = reference.strip_prefix("#/")?;
        let mut decoded = String::with_capacity(tokens.len() + 1);
        let mut end = 1;
        let mut replaced = None;
        for token in tokens.split('/') {
            end += 1 + token.len();
            decoded.push('/');
            decoded.push_str(&percent_decode(token).ok()?);
            if let Some(prefix) = self.reference_prefixes.get(&decoded) {
                replaced = Some((prefix, end));
            }
        }
        let (prefix, end) = replaced?;
        self.local_target(reference)?;
        Some(format!("#{prefix}{}", &reference[end..]))
    }
}

/// A same-document reference's decoded pointer and the node it names in the 2.0 document.
fn local_node<'doc>(
    root: &'doc Map<String, Value>,
    reference: &str,
) -> Option<(String, &'doc Value)> {
    let pointer = percent_decode(reference.strip_prefix('#')?).ok()?;
    let tokens = pointer.strip_prefix('/')?;
    let (first, rest) = tokens
        .find('/')
        .map_or((tokens, ""), |end| (&tokens[..end], &tokens[end..]));
    let node = evaluate_pointer(
        root.get(unescape_pointer_token_borrowed(first).ok()?.as_ref())?,
        rest,
    )
    .ok()?;
    Some((pointer, node))
}

/// How the loader reads a node of the converted document, translated back onto the 2.0 node it is built from.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Position {
    Schema,
    SchemaMap,
    SchemaArray,
    NonSchema,
    NonSchemaMap,
}

/// The 2.0 pointer of the first `$ref` member whose value names another document, at a position where the loader follows the converted reference.
///
/// A string under an `x-` field, an example, a `default` or an `enum` is data, and a tuple `items` is replaced, so neither is a reference.
/// The loader walks a same-document target where the reference stands, so each target is scanned too, with the referring position, after the document itself: a reference found in document order wins over one found only through a target.
pub(super) fn first_cross_document_reference(root: &Map<String, Value>) -> Option<String> {
    let mut scan = Scan {
        root,
        targets: Vec::new(),
        seen: BTreeSet::new(),
    };
    let mut pointer = String::new();
    if scan.object(root, Position::NonSchema, &mut pointer) {
        return Some(pointer);
    }
    let mut next = 0;
    while let Some((target, node, position)) = scan.targets.get(next).cloned() {
        next += 1;
        let mut pointer = target;
        if scan.value(node, position, &mut pointer) {
            return Some(pointer);
        }
    }
    None
}

struct Scan<'doc> {
    root: &'doc Map<String, Value>,
    /// Same-document targets to scan, each with its pointer and the position its reference stands in.
    targets: Vec<(String, &'doc Value, Position)>,
    /// Target pointers already queued per position, so a reference cycle ends.
    seen: BTreeSet<(String, Position)>,
}

impl<'doc> Scan<'doc> {
    fn value(&mut self, value: &Value, position: Position, pointer: &mut String) -> bool {
        match value {
            Value::Object(object) => self.object(object, position, pointer),
            Value::Array(elements) => {
                let element = match position {
                    Position::Schema | Position::SchemaArray => Position::Schema,
                    Position::NonSchema | Position::NonSchemaMap => Position::NonSchema,
                    Position::SchemaMap => return false,
                };
                for (index, child) in elements.iter().enumerate() {
                    let length = pointer.len();
                    push_pointer_index(pointer, index);
                    if self.value(child, element, pointer) {
                        return true;
                    }
                    pointer.truncate(length);
                }
                false
            }
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => false,
        }
    }

    fn object(
        &mut self,
        object: &Map<String, Value>,
        position: Position,
        pointer: &mut String,
    ) -> bool {
        // A schema map never holds a reference for the loader, but a root `definitions` written as `{$ref: …}` is a split document, which this refusal names better than a schema called `$ref`.
        let reads_references = match position {
            Position::SchemaMap => pointer == "/definitions",
            Position::SchemaArray => false,
            Position::Schema | Position::NonSchema | Position::NonSchemaMap => true,
        };
        if reads_references && let Some(Value::String(reference)) = object.get("$ref") {
            if !reference.starts_with('#') {
                push_pointer_token(pointer, "$ref");
                return true;
            }
            if position != Position::SchemaMap
                && let Some((target, node)) = local_node(self.root, reference)
                && self.seen.insert((target.clone(), position))
            {
                self.targets.push((target, node, position));
            }
        }
        for (name, child) in object {
            if reads_references && matches!(name.as_str(), "$ref" | "$id") {
                continue;
            }
            let Some(child_position) = member_position(position, pointer, name, child) else {
                continue;
            };
            let length = pointer.len();
            push_pointer_token(pointer, name);
            if self.value(child, child_position, pointer) {
                return true;
            }
            pointer.truncate(length);
        }
        false
    }
}

fn member_position(
    position: Position,
    pointer: &str,
    name: &str,
    child: &Value,
) -> Option<Position> {
    match position {
        Position::SchemaMap | Position::SchemaArray => Some(Position::Schema),
        Position::NonSchemaMap => Some(Position::NonSchema),
        Position::Schema => match schema_member(name, child) {
            SchemaMember::Schema => Some(Position::Schema),
            SchemaMember::SchemaMap => Some(Position::SchemaMap),
            SchemaMember::SchemaArray => Some(Position::SchemaArray),
            SchemaMember::Tuple | SchemaMember::Data => None,
        },
        Position::NonSchema => non_schema_member(pointer, name, child),
    }
}

/// A member of a 2.0 object that is not a schema, read as the loader reads what it becomes.
fn non_schema_member(pointer: &str, name: &str, child: &Value) -> Option<Position> {
    if name.starts_with("x-") {
        return None;
    }
    match name {
        // Data: response `examples` are keyed by media, and a parameter's or header's `default` and `enum` move into its 3.0 `schema`.
        "example" | "examples" | "value" | "default" | "enum" => None,
        "schema" => Some(Position::Schema),
        "definitions" if pointer.is_empty() => Some(Position::SchemaMap),
        // An Items Object becomes the `items` of a 3.0 schema.
        "items" => child.is_object().then_some(Position::Schema),
        "paths" | "responses" | "parameters" | "headers" | "securityDefinitions"
            if child.is_object() =>
        {
            Some(Position::NonSchemaMap)
        }
        _ => Some(Position::NonSchema),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Map, Value, json};

    use super::first_cross_document_reference;
    use crate::swagger2::Converter;

    fn root(document: Value) -> Map<String, Value> {
        document
            .as_object()
            .cloned()
            .expect("a test document is an object")
    }

    fn petstore() -> Map<String, Value> {
        root(json!({
            "swagger": "2.0",
            "parameters": { "limit": { "name": "limit", "in": "query", "type": "integer" } },
            "definitions": {
                "Pet": { "properties": { "name": { "type": "string" }, "x y": { "type": "string" }, "~k": {} } },
                "a/b~c": { "properties": { "x y": { "type": "string" } } }
            },
            "tags": [{ "name": "pets" }]
        }))
    }

    #[test]
    fn a_definitions_reference_is_rewritten_with_its_tail_kept_as_written() {
        let root = petstore();
        let converter = Converter::new(&root, "workspace/openapi.yaml");

        for (reference, rewritten) in [
            ("#/definitions/Pet", "#/components/schemas/Pet"),
            (
                "#/definitions/Pet/properties/name",
                "#/components/schemas/Pet/properties/name",
            ),
            (
                "#/definitions/Pet/properties/~0k",
                "#/components/schemas/Pet/properties/~0k",
            ),
            (
                "#/definitions/Pet/properties/x%20y",
                "#/components/schemas/Pet/properties/x%20y",
            ),
            (
                "#/definitions/a~1b~0c/properties/x%20y",
                "#/components/schemas/a~1b~0c/properties/x%20y",
            ),
            ("#/definitions/P%65t", "#/components/schemas/P%65t"),
            ("#/defin%69tions/Pet", "#/components/schemas/Pet"),
        ] {
            assert_eq!(
                converter.rewrite_reference(reference).as_deref(),
                Some(rewritten),
                "{reference}"
            );
        }
    }

    #[test]
    fn a_reference_whose_target_is_missing_is_kept_as_written() {
        let root = petstore();
        let converter = Converter::new(&root, "workspace/openapi.yaml");

        for reference in [
            "#/definitions/Missing",
            "#/definitions/Pet/properties/missing",
            "#/definitions/Pet/properties/name/type/deeper",
            "#/definitions/%zz",
        ] {
            assert_eq!(converter.rewrite_reference(reference), None, "{reference}");
        }
    }

    #[test]
    fn a_reference_outside_every_moved_prefix_is_kept_as_written() {
        let root = petstore();
        let converter = Converter::new(&root, "workspace/openapi.yaml");

        for reference in [
            "#/parameters/limit",
            "#/tags/0",
            "#/definitionsX/Pet",
            "#",
            "#Pet",
            "other.yaml#/definitions/Pet",
        ] {
            assert_eq!(converter.rewrite_reference(reference), None, "{reference}");
        }
    }

    #[test]
    fn the_longest_registered_prefix_is_rewritten() {
        let root = root(json!({
            "parameters": { "body": { "in": "body", "name": "body", "schema": { "properties": { "a": {} } } } }
        }));
        let mut converter = Converter::new(&root, "workspace/openapi.yaml");
        converter.reference_prefixes.insert(
            "/parameters".to_owned(),
            "/components/parameters".to_owned(),
        );
        converter.reference_prefixes.insert(
            "/parameters/body/schema".to_owned(),
            "/components/requestBodies/body/content/application~1json/schema".to_owned(),
        );

        assert_eq!(
            converter
                .rewrite_reference("#/parameters/body/schema/properties/a")
                .as_deref(),
            Some("#/components/requestBodies/body/content/application~1json/schema/properties/a")
        );
        assert_eq!(
            converter
                .rewrite_reference("#/parameters/body/in")
                .as_deref(),
            Some("#/components/parameters/body/in")
        );
    }

    #[test]
    fn a_local_target_is_the_node_the_loader_would_resolve() {
        let root = petstore();
        let converter = Converter::new(&root, "workspace/openapi.yaml");

        assert_eq!(
            converter.local_target("#/tags/0"),
            Some(&json!({ "name": "pets" }))
        );
        assert_eq!(
            converter.local_target("#/definitions/P%65t/properties/name"),
            Some(&json!({ "type": "string" }))
        );
        assert_eq!(converter.local_target("#/swagger"), Some(&json!("2.0")));
        for reference in [
            "#/nothing",
            "#/tags/01",
            "#",
            "#Pet",
            "other.yaml#/tags/0",
            "#/~2",
        ] {
            assert_eq!(converter.local_target(reference), None, "{reference}");
        }
    }

    #[test]
    fn every_position_the_loader_reads_a_reference_from_is_scanned() {
        let cases = [
            (json!({ "$ref": "root.yaml" }), "/$ref"),
            (json!({ "paths": { "$ref": "paths.yaml" } }), "/paths/$ref"),
            (
                json!({ "definitions": { "$ref": "definitions.yaml" } }),
                "/definitions/$ref",
            ),
            (json!({ "info": { "$ref": "info.yaml" } }), "/info/$ref"),
            (
                json!({ "tags": [{ "name": "a" }, { "$ref": "tag.yaml" }] }),
                "/tags/1/$ref",
            ),
            (
                json!({ "paths": { "/a": { "$ref": "paths.yaml#/a" } } }),
                "/paths/~1a/$ref",
            ),
            (
                json!({ "paths": { "x-shared": { "$ref": "paths.yaml#/a" } } }),
                "/paths/x-shared/$ref",
            ),
            (
                json!({ "paths": { "/a": { "get": { "responses": { "default": { "$ref": "r.yaml#/err" } } } } } }),
                "/paths/~1a/get/responses/default/$ref",
            ),
            (
                json!({ "paths": { "/a": { "get": { "responses": { "200": { "description": "d", "schema": { "not": { "$ref": "s.yaml" } } } } } } } }),
                "/paths/~1a/get/responses/200/schema/not/$ref",
            ),
            (
                json!({ "paths": { "/a": { "get": { "responses": { "200": { "description": "d", "headers": { "X-Rate": { "type": "array", "items": { "$ref": "h.yaml" } } } } } } } } }),
                "/paths/~1a/get/responses/200/headers/X-Rate/items/$ref",
            ),
            (
                json!({ "parameters": { "body": { "in": "body", "name": "b", "schema": { "$ref": "b.yaml" } } } }),
                "/parameters/body/schema/$ref",
            ),
            (
                json!({ "securityDefinitions": { "example": { "$ref": "auth.yaml" } } }),
                "/securityDefinitions/example/$ref",
            ),
            (
                json!({ "definitions": { "x-a": { "$ref": "s.yaml" } } }),
                "/definitions/x-a/$ref",
            ),
            (
                json!({ "definitions": { "A": { "patternProperties": { "^a": { "$ref": "s.yaml" } } } } }),
                "/definitions/A/patternProperties/^a/$ref",
            ),
            (
                json!({ "definitions": { "A": { "allOf": [{}, { "$ref": "s.yaml" }] } } }),
                "/definitions/A/allOf/1/$ref",
            ),
            (
                json!({ "definitions": { "A": { "allOf": { "b": { "$ref": "s.yaml" } } } } }),
                "/definitions/A/allOf/b/$ref",
            ),
            (
                json!({ "definitions": { "A": { "not": [{ "$ref": "s.yaml" }] } } }),
                "/definitions/A/not/0/$ref",
            ),
            (
                json!({ "definitions": { "A": { "$ref": "#/definitions/B", "properties": { "b": { "$ref": "s.yaml" } } } } }),
                "/definitions/A/properties/b/$ref",
            ),
        ];

        for (document, pointer) in cases {
            let root = root(document);
            assert_eq!(
                first_cross_document_reference(&root).as_deref(),
                Some(pointer),
                "{pointer}"
            );
        }
    }

    #[test]
    fn the_first_reference_in_document_order_is_the_one_reported() {
        let root = root(json!({
            "definitions": { "A": { "properties": { "z": { "$ref": "late.yaml" }, "a": { "$ref": "early.yaml" } } } },
            "paths": { "/a": { "$ref": "later.yaml" } }
        }));

        assert_eq!(
            first_cross_document_reference(&root).as_deref(),
            Some("/definitions/A/properties/z/$ref")
        );
    }

    #[test]
    fn a_same_document_target_is_scanned_where_its_reference_stands() {
        let cases = [
            (
                json!({
                    "definitions": { "A": { "$ref": "#/x-shared/B" } },
                    "x-shared": { "B": { "properties": { "d": { "$ref": "other.yaml#/D" } } } }
                }),
                "/x-shared/B/properties/d/$ref",
            ),
            (
                json!({
                    "paths": { "/a": { "$ref": "#/x-paths/a" } },
                    "x-paths": { "a": { "get": { "parameters": [{ "$ref": "parameters.yaml#/q" }] } } }
                }),
                "/x-paths/a/get/parameters/0/$ref",
            ),
            (
                json!({
                    "definitions": { "A": { "$ref": "#/x-s%20b/c~1d" } },
                    "x-s b": { "c/d": { "$ref": "encoded.yaml" } }
                }),
                "/x-s b/c~1d/$ref",
            ),
        ];

        for (document, pointer) in cases {
            let root = root(document);
            assert_eq!(
                first_cross_document_reference(&root).as_deref(),
                Some(pointer),
                "{pointer}"
            );
        }
    }

    #[test]
    fn a_reference_in_document_order_wins_over_one_found_through_a_target() {
        let root = root(json!({
            "definitions": { "A": { "$ref": "#/x-first" } },
            "x-first": { "$ref": "through-a-target.yaml" },
            "paths": { "/a": { "$ref": "in-document-order.yaml" } }
        }));

        assert_eq!(
            first_cross_document_reference(&root).as_deref(),
            Some("/paths/~1a/$ref")
        );
    }

    #[test]
    fn strings_where_the_loader_reads_no_reference_are_data() {
        let reference = json!({ "$ref": "other.yaml#/definitions/A" });
        let cases = [
            json!({ "x-shared": reference.clone() }),
            json!({ "info": { "x-logo": reference.clone() } }),
            json!({ "info": { "definitions": { "x-a": reference.clone() } } }),
            json!({ "paths": { "/a": { "get": {
                "parameters": [{ "in": "query", "name": "q", "type": "array", "default": reference.clone(), "enum": [reference.clone()], "items": [reference.clone()] }],
                "responses": { "200": { "description": "d", "examples": { "application/json": reference.clone() }, "x-ref": reference.clone() } }
            } } } }),
            json!({ "definitions": { "A": {
                "items": [reference.clone()],
                "example": reference.clone(),
                "default": reference.clone(),
                "enum": [reference.clone()],
                "xml": reference.clone(),
                "x-data": reference.clone(),
                "properties": [reference.clone()]
            } } }),
            json!({ "definitions": { "A": { "value": reference.clone(), "$id": "other.yaml", "$ref": 5 } } }),
            json!({ "definitions": { "A": { "definitions": { "$ref": "nested.yaml" } } } }),
            json!({ "definitions": { "A": { "$ref": "#/definitions/B" }, "B": { "$ref": "#/definitions/A" } } }),
            json!({ "definitions": { "A": { "$ref": "#/x-data" } }, "x-data": { "example": reference.clone() } }),
            json!({ "definitions": { "A": { "$ref": "#/missing" }, "B": { "allOf": [{ "$ref": "#/definitions/A" }] } } }),
            json!({ "paths": { "/a": { "get": { "responses": { "200": { "description": "d", "schema": { "$ref": "#/definitions/A" } } } } } } }),
        ];

        for document in cases {
            let root = root(document);
            assert_eq!(first_cross_document_reference(&root), None, "{root:?}");
        }
    }
}
