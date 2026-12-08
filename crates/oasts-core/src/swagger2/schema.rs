//! The Swagger 2.0 Schema Object dialect (`2.0#schema-object`), rewritten into OpenAPI 3.0 Schema Objects.

use serde_json::{Map, Value};

use super::pointer_map::Mode;
use super::{CODE_SWAGGER_TUPLE_ITEMS, CODE_SWAGGER_TYPE_LIST, Converter};
use crate::diag::Severity;
use crate::loader::{append_pointer, push_pointer_index, push_pointer_token};
use crate::parse::CODE_SHAPE;

/// What a schema's `type: file` becomes (`2.0#data-types`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FileFormat {
    /// `format: binary`: definitions, bodies, responses and `multipart/form-data` fields.
    Binary,
    /// `format: byte`: an `application/x-www-form-urlencoded` field, which cannot carry binary data, so the two form arms differ.
    Byte,
}

impl FileFormat {
    const fn format(self) -> &'static str {
        match self {
            Self::Binary => "binary",
            Self::Byte => "byte",
        }
    }
}

/// How the loader reads a member of a Schema Object (its `child_context`), so the converter rewrites exactly the references the loader would follow.
/// The one Swagger 2.0 difference is a list-valued `items`, a tuple the converter replaces, so nothing inside it is read.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SchemaMember {
    Schema,
    /// Every member of an object is a schema; an array holds none.
    SchemaMap,
    /// Every element of an array, or every member of an object, is a schema.
    SchemaArray,
    Tuple,
    /// Data or an annotation, never read for references.
    Data,
}

pub(super) fn schema_member(name: &str, value: &Value) -> SchemaMember {
    match name {
        "properties" | "patternProperties" | "dependentSchemas" | "$defs" | "definitions" => {
            SchemaMember::SchemaMap
        }
        "allOf" | "anyOf" | "oneOf" | "prefixItems" => SchemaMember::SchemaArray,
        "items" if value.is_array() => SchemaMember::Tuple,
        "items"
        | "contains"
        | "not"
        | "if"
        | "then"
        | "else"
        | "propertyNames"
        | "additionalProperties"
        | "unevaluatedProperties"
        | "unevaluatedItems"
        | "contentSchema" => match value {
            Value::Object(_) => SchemaMember::Schema,
            Value::Array(_) => SchemaMember::SchemaArray,
            _ => SchemaMember::Data,
        },
        _ => SchemaMember::Data,
    }
}

impl Converter<'_> {
    /// Converts the 2.0 Schema Object read at the 2.0 pointer `from` into the 3.0 schema written at `to`.
    ///
    /// The caller records the row from `to` to `from`; this records a row for every key it renames or synthesizes below `to`, and rewrites every same-document `$ref` the loader would follow.
    pub(crate) fn schema(
        &mut self,
        schema: &Value,
        from: &str,
        to: &str,
        file: FileFormat,
    ) -> Value {
        let (mut from, mut to) = (from.to_owned(), to.to_owned());
        self.walk_schema(schema, &mut from, &mut to, file)
    }

    pub(super) fn walk_schema(
        &mut self,
        schema: &Value,
        from: &mut String,
        to: &mut String,
        file: FileFormat,
    ) -> Value {
        let Value::Object(object) = schema else {
            return schema.clone();
        };
        if let Some((swagger, openapi)) = self.shared_rewrite(from, object) {
            return self.shared_schema(object, (swagger, openapi), from, to, file);
        }
        let reference = object.get("$ref").and_then(Value::as_str);
        if reference.is_some_and(|reference| self.report_missing_target(reference)) {
            return Value::Object(Map::new());
        }
        if let Some(reference) = reference
            && self.names_orphan_body_schema(reference)
        {
            // The 3.0 parameter list shifts once the body leaves it, so the pointer as written could name another parameter's schema; valid 2.0 can hold such a body, on a path item without operations or overridden by every operation, so this is a warning.
            self.push_swagger_diagnostic(
                CODE_SHAPE,
                Severity::Warning,
                format!(
                    "$ref '{reference}' names the schema of a body parameter that no operation keeps; it cannot be converted, so it accepts any value"
                ),
                &append_pointer(from, "$ref"),
            );
            return Value::Object(Map::new());
        }
        let declared_type = object.get("type").and_then(single_type);
        let mut converted = Map::with_capacity(object.len());
        for (key, value) in object {
            match key.as_str() {
                "$ref" => {
                    let reference = match value
                        .as_str()
                        .and_then(|reference| Some((reference, self.rewrite_reference(reference)?)))
                    {
                        Some((written, rewritten)) => {
                            self.rewritten.push((
                                to.clone(),
                                written.to_owned(),
                                rewritten.clone(),
                            ));
                            Value::String(rewritten)
                        }
                        None => value.clone(),
                    };
                    converted.insert(key.clone(), reference);
                }
                // A tool convention for 3.0's `nullable`: `true` sets it, beside a `$ref` too, and the key never survives.
                "x-nullable" => {
                    if value.as_bool() == Some(true) {
                        self.set_nullable(&mut converted, from, to, "x-nullable");
                    }
                }
                "type" => self.convert_type(&mut converted, value, from, to, file),
                // `type: file` writes the format that carries its meaning.
                "format" if declared_type == Some("file") => {}
                // Swagger 2.0 defines no `$id` (`2.0#schema-object`), and the loader would resolve every reference inside the schema against it.
                "$id" if !self.is_fragment() => {}
                // 2.0 names only the property (`2.0#schemaDiscriminator`); no `oneOf` is synthesized.
                "discriminator" if value.is_string() => {
                    let mut discriminator = Map::with_capacity(1);
                    discriminator.insert("propertyName".to_owned(), value.clone());
                    converted.insert(key.clone(), Value::Object(discriminator));
                    self.reverse.insert(
                        format!("{}/discriminator/propertyName", to.as_str()),
                        append_pointer(from, "discriminator"),
                        Mode::Ancestor,
                    );
                }
                _ => {
                    let member = self.walk_member(key, value, from, to, file);
                    converted.insert(key.clone(), member);
                }
            }
        }
        // The draft-04 default for a missing `items` is any value.
        if declared_type == Some("array") && !object.contains_key("items") {
            converted.insert("items".to_owned(), Value::Object(Map::new()));
            self.reverse
                .insert(append_pointer(to, "items"), from.clone(), Mode::Ancestor);
        }
        Value::Object(converted)
    }

    pub(super) fn walk_member(
        &mut self,
        name: &str,
        value: &Value,
        from: &mut String,
        to: &mut String,
        file: FileFormat,
    ) -> Value {
        let member = schema_member(name, value);
        match member {
            SchemaMember::Data => return value.clone(),
            SchemaMember::Tuple => {
                self.push_swagger_diagnostic(
                    CODE_SWAGGER_TUPLE_ITEMS,
                    Severity::Warning,
                    "array items given as a list of schemas, which OpenAPI 3.0 cannot express; items accept any value".to_owned(),
                    &append_pointer(from, name),
                );
                return Value::Object(Map::new());
            }
            SchemaMember::Schema | SchemaMember::SchemaMap | SchemaMember::SchemaArray => {}
        }
        self.descend(name, value, member, from, to, file)
    }

    /// Walks the member `name` of a schema, which holds a schema or a map or list of them as `member` says.
    pub(super) fn descend(
        &mut self,
        name: &str,
        value: &Value,
        member: SchemaMember,
        from: &mut String,
        to: &mut String,
        file: FileFormat,
    ) -> Value {
        let (from_length, to_length) = (from.len(), to.len());
        push_pointer_token(from, name);
        push_pointer_token(to, name);
        let converted = if member == SchemaMember::Schema {
            self.walk_schema(value, from, to, file)
        } else {
            self.walk_schemas(value, member, from, to, file)
        };
        from.truncate(from_length);
        to.truncate(to_length);
        converted
    }

    /// Walks every schema a map or array of schemas holds.
    fn walk_schemas(
        &mut self,
        value: &Value,
        member: SchemaMember,
        from: &mut String,
        to: &mut String,
        file: FileFormat,
    ) -> Value {
        match value {
            Value::Object(members) => {
                let mut converted = Map::with_capacity(members.len());
                for (name, schema) in members {
                    let (from_length, to_length) = (from.len(), to.len());
                    push_pointer_token(from, name);
                    push_pointer_token(to, name);
                    converted.insert(name.clone(), self.walk_schema(schema, from, to, file));
                    from.truncate(from_length);
                    to.truncate(to_length);
                }
                Value::Object(converted)
            }
            Value::Array(elements) if member == SchemaMember::SchemaArray => {
                let mut converted = Vec::with_capacity(elements.len());
                for (index, schema) in elements.iter().enumerate() {
                    let (from_length, to_length) = (from.len(), to.len());
                    push_pointer_index(from, index);
                    push_pointer_index(to, index);
                    converted.push(self.walk_schema(schema, from, to, file));
                    from.truncate(from_length);
                    to.truncate(to_length);
                }
                Value::Array(converted)
            }
            _ => value.clone(),
        }
    }

    /// Writes `type`: `file` becomes a string with the format of `file`, `[T]` becomes `T`, `[T, "null"]` becomes `T` with `nullable`, and any other list is dropped with a warning.
    fn convert_type(
        &mut self,
        converted: &mut Map<String, Value>,
        value: &Value,
        from: &str,
        to: &str,
        file: FileFormat,
    ) {
        let (declared, nullable) = match value {
            Value::String(declared) => (declared.as_str(), false),
            Value::Array(types) => {
                let Some(listed) = listed_type(types) else {
                    self.push_swagger_diagnostic(
                        CODE_SWAGGER_TYPE_LIST,
                        Severity::Warning,
                        format!(
                            "schema type lists {}, which OpenAPI 3.0 cannot express; the type is dropped",
                            written_list(types)
                        ),
                        &append_pointer(from, "type"),
                    );
                    return;
                };
                listed
            }
            _ => {
                converted.insert("type".to_owned(), value.clone());
                return;
            }
        };
        if declared == "file" {
            converted.insert("type".to_owned(), Value::String("string".to_owned()));
            converted.insert("format".to_owned(), Value::String(file.format().to_owned()));
            self.reverse.insert(
                append_pointer(to, "format"),
                append_pointer(from, "type"),
                Mode::Ancestor,
            );
        } else {
            converted.insert("type".to_owned(), Value::String(declared.to_owned()));
        }
        if nullable {
            self.set_nullable(converted, from, to, "type");
        }
    }

    /// Writes `nullable: true` once, recording the 2.0 key it came from; a second source changes nothing.
    fn set_nullable(
        &mut self,
        converted: &mut Map<String, Value>,
        from: &str,
        to: &str,
        source: &str,
    ) {
        if converted.contains_key("nullable") {
            return;
        }
        converted.insert("nullable".to_owned(), Value::Bool(true));
        self.reverse.insert(
            append_pointer(to, "nullable"),
            append_pointer(from, source),
            Mode::Ancestor,
        );
    }
}

/// The one type a `type` value declares: a string, the member of a one-element list, or the non-null member of a `[T, "null"]` pair in either order.
pub(super) fn single_type(value: &Value) -> Option<&str> {
    match value {
        Value::String(declared) => Some(declared),
        Value::Array(types) => listed_type(types).map(|(declared, _)| declared),
        _ => None,
    }
}

/// The one type a `type` list declares and whether it adds null: `[T]` is `T` (draft-04 reads a one-element list as its member), and `[T, "null"]` in either order is a nullable `T`.
fn listed_type(types: &[Value]) -> Option<(&str, bool)> {
    match types {
        [Value::String(declared)] if declared != "null" => Some((declared, false)),
        [Value::String(first), Value::String(second)] => match (first.as_str(), second.as_str()) {
            ("null", declared) | (declared, "null") if declared != "null" => Some((declared, true)),
            _ => None,
        },
        _ => None,
    }
}

/// A list as the user wrote it, each member quoted as `unsupported_version` quotes a written value: `['object', 'null', 'array']`.
fn written_list(types: &[Value]) -> String {
    let members = types
        .iter()
        .map(|member| {
            member
                .as_str()
                .map_or_else(|| member.to_string(), |text| format!("'{text}'"))
        })
        .collect::<Vec<_>>();
    format!("[{}]", members.join(", "))
}

#[cfg(test)]
mod tests {
    use serde_json::{Map, Value, json};

    use super::FileFormat;
    use crate::diag::Severity;
    use crate::swagger2::Converter;
    use crate::swagger2::tests::converted;

    /// Converts a document holding `definitions` and returns the converted schemas, compared by their serialized text so key order counts.
    fn schemas(definitions: Value) -> (String, crate::swagger2::Conversion) {
        let conversion = converted(json!({ "swagger": "2.0", "definitions": definitions }));
        let text =
            serde_json::to_string(&conversion.value["components"]["schemas"]).expect("serializes");
        (text, conversion)
    }

    fn warnings(
        conversion: &crate::swagger2::Conversion,
    ) -> Vec<(&str, Severity, &str, &str, &str)> {
        conversion
            .diagnostics
            .iter()
            .map(|diagnostic| {
                (
                    diagnostic.code,
                    diagnostic.severity,
                    diagnostic.message.as_str(),
                    diagnostic.source_id.as_deref().unwrap_or_default(),
                    diagnostic.json_pointer.as_deref().unwrap_or_default(),
                )
            })
            .collect()
    }

    #[test]
    fn a_reference_to_nothing_in_the_2_0_document_is_reported_and_accepts_any_value() {
        let (text, conversion) = schemas(json!({
            "A": { "$ref": "#/components/schemas/B", "x-nullable": true },
            "B": { "properties": { "p": { "$ref": "#/definitions/Nope" }, "q": { "$ref": "#/definitions/B" } } }
        }));

        assert_eq!(
            text,
            r##"{"A":{},"B":{"properties":{"p":{},"q":{"$ref":"#/components/schemas/B"}}}}"##
        );
        assert_eq!(
            warnings(&conversion),
            vec![
                (
                    "OASTS2005",
                    Severity::Error,
                    "JSON Pointer '/components/schemas/B' does not resolve",
                    "workspace/openapi.yaml",
                    "/components/schemas/B"
                ),
                (
                    "OASTS2005",
                    Severity::Error,
                    "JSON Pointer '/definitions/Nope' does not resolve",
                    "workspace/openapi.yaml",
                    "/definitions/Nope"
                ),
            ]
        );
    }

    #[test]
    fn x_nullable_true_becomes_nullable_at_its_position() {
        let (text, conversion) = schemas(json!({
            "S": { "type": "string", "x-nullable": true, "maxLength": 3 }
        }));

        assert_eq!(
            text,
            r#"{"S":{"type":"string","nullable":true,"maxLength":3}}"#
        );
        assert_eq!(
            conversion.reverse.origin("/components/schemas/S/nullable"),
            "/definitions/S/x-nullable"
        );
        assert!(conversion.diagnostics.is_empty());
    }

    #[test]
    fn an_id_is_dropped_wherever_a_schema_is_converted() {
        let (text, conversion) = schemas(json!({
            "A": { "$id": "sub/other.yaml", "properties": { "b": { "$id": "b.yaml", "$ref": "#/definitions/B" } } },
            "B": { "type": "string" }
        }));

        assert_eq!(
            text,
            r##"{"A":{"properties":{"b":{"$ref":"#/components/schemas/B"}}},"B":{"type":"string"}}"##
        );
        assert!(conversion.diagnostics.is_empty());
    }

    #[test]
    fn x_nullable_false_or_not_a_boolean_is_removed() {
        let (text, conversion) = schemas(json!({
            "False": { "x-nullable": false, "type": "string" },
            "Text": { "type": "integer", "x-nullable": "true" }
        }));

        assert_eq!(
            text,
            r#"{"False":{"type":"string"},"Text":{"type":"integer"}}"#
        );
        assert_eq!(
            conversion
                .reverse
                .origin("/components/schemas/False/nullable"),
            "/definitions/False/nullable"
        );
    }

    #[test]
    fn x_nullable_beside_a_ref_sets_nullable_beside_it() {
        let (text, conversion) = schemas(json!({
            "Holder": { "$ref": "#/definitions/Target", "x-nullable": true },
            "Target": { "type": "string" }
        }));

        assert_eq!(
            text,
            r##"{"Holder":{"$ref":"#/components/schemas/Target","nullable":true},"Target":{"type":"string"}}"##
        );
        assert_eq!(
            conversion
                .reverse
                .origin("/components/schemas/Holder/nullable"),
            "/definitions/Holder/x-nullable"
        );
    }

    #[test]
    fn a_string_discriminator_names_the_property_and_nothing_else_changes() {
        let (text, conversion) = schemas(json!({
            "Pet": {
                "type": "object",
                "discriminator": "petType",
                "required": ["petType"],
                "properties": { "petType": { "type": "string" } }
            },
            "Cat": { "allOf": [{ "$ref": "#/definitions/Pet" }, { "type": "object" }] }
        }));

        assert_eq!(
            text,
            concat!(
                r#"{"Pet":{"type":"object","discriminator":{"propertyName":"petType"},"required":["petType"],"#,
                r#""properties":{"petType":{"type":"string"}}},"#,
                r##""Cat":{"allOf":[{"$ref":"#/components/schemas/Pet"},{"type":"object"}]}}"##
            )
        );
        assert_eq!(
            conversion
                .reverse
                .origin("/components/schemas/Pet/discriminator/propertyName"),
            "/definitions/Pet/discriminator"
        );
    }

    #[test]
    fn a_discriminator_object_is_copied() {
        let (text, _) = schemas(json!({
            "Pet": { "discriminator": { "propertyName": "kind" }, "oneOf": [{ "type": "object" }] }
        }));

        assert_eq!(
            text,
            r#"{"Pet":{"discriminator":{"propertyName":"kind"},"oneOf":[{"type":"object"}]}}"#
        );
    }

    #[test]
    fn a_type_and_null_pair_becomes_a_nullable_type_in_either_order() {
        let (text, conversion) = schemas(json!({
            "TypeFirst": { "type": ["string", "null"], "minLength": 1 },
            "NullFirst": { "type": ["null", "integer"], "minimum": 1 }
        }));

        assert_eq!(
            text,
            concat!(
                r#"{"TypeFirst":{"type":"string","nullable":true,"minLength":1},"#,
                r#""NullFirst":{"type":"integer","nullable":true,"minimum":1}}"#
            )
        );
        assert_eq!(
            conversion
                .reverse
                .origin("/components/schemas/NullFirst/nullable"),
            "/definitions/NullFirst/type"
        );
        assert!(conversion.diagnostics.is_empty());
    }

    #[test]
    fn a_one_element_type_list_becomes_its_type() {
        let (text, conversion) = schemas(json!({
            "Text": { "type": ["string"], "maxLength": 3 },
            "Upload": { "type": ["file"] },
            "List": { "type": ["array"] }
        }));

        assert_eq!(
            text,
            concat!(
                r#"{"Text":{"type":"string","maxLength":3},"#,
                r#""Upload":{"type":"string","format":"binary"},"#,
                r#""List":{"type":"array","items":{}}}"#
            )
        );
        assert_eq!(
            conversion.reverse.origin("/components/schemas/Text/type"),
            "/definitions/Text/type"
        );
        assert!(conversion.diagnostics.is_empty());
    }

    #[test]
    fn any_other_type_list_is_dropped_with_a_warning() {
        let (text, conversion) = schemas(json!({
            "OnlyNull": { "type": ["null"], "description": "n" },
            "Three": { "type": ["object", "null", "array"] },
            "NullPair": { "type": ["null", "null"] },
            "Number": { "type": ["string", 1] }
        }));

        assert_eq!(
            text,
            r#"{"OnlyNull":{"description":"n"},"Three":{},"NullPair":{},"Number":{}}"#
        );
        assert_eq!(
            warnings(&conversion),
            [
                (
                    "OASTS2331",
                    Severity::Warning,
                    "schema type lists ['null'], which OpenAPI 3.0 cannot express; the type is dropped",
                    "workspace/openapi.yaml",
                    "/definitions/OnlyNull/type"
                ),
                (
                    "OASTS2331",
                    Severity::Warning,
                    "schema type lists ['object', 'null', 'array'], which OpenAPI 3.0 cannot express; the type is dropped",
                    "workspace/openapi.yaml",
                    "/definitions/Three/type"
                ),
                (
                    "OASTS2331",
                    Severity::Warning,
                    "schema type lists ['null', 'null'], which OpenAPI 3.0 cannot express; the type is dropped",
                    "workspace/openapi.yaml",
                    "/definitions/NullPair/type"
                ),
                (
                    "OASTS2331",
                    Severity::Warning,
                    "schema type lists ['string', 1], which OpenAPI 3.0 cannot express; the type is dropped",
                    "workspace/openapi.yaml",
                    "/definitions/Number/type"
                ),
            ]
        );
    }

    #[test]
    fn a_type_that_is_neither_a_string_nor_a_list_is_copied() {
        let (text, conversion) = schemas(json!({ "S": { "type": 5 } }));

        assert_eq!(text, r#"{"S":{"type":5}}"#);
        assert!(conversion.diagnostics.is_empty());
    }

    #[test]
    fn x_nullable_and_a_null_pair_write_one_nullable() {
        let (text, conversion) = schemas(json!({
            "Both": { "x-nullable": true, "type": ["string", "null"] },
            "FalseFlag": { "type": ["string", "null"], "x-nullable": false }
        }));

        assert_eq!(
            text,
            r#"{"Both":{"nullable":true,"type":"string"},"FalseFlag":{"type":"string","nullable":true}}"#
        );
        assert_eq!(
            conversion
                .reverse
                .origin("/components/schemas/Both/nullable"),
            "/definitions/Both/x-nullable"
        );
        assert_eq!(
            conversion
                .reverse
                .origin("/components/schemas/FalseFlag/nullable"),
            "/definitions/FalseFlag/type"
        );
    }

    #[test]
    fn an_array_without_items_gets_any_items_after_its_other_keys() {
        let (text, conversion) = schemas(json!({
            "List": { "type": "array", "maxItems": 2 },
            "NullableList": { "type": ["array", "null"] },
            "Typed": { "type": "array", "items": { "type": "string" } }
        }));

        assert_eq!(
            text,
            concat!(
                r#"{"List":{"type":"array","maxItems":2,"items":{}},"#,
                r#""NullableList":{"type":"array","nullable":true,"items":{}},"#,
                r#""Typed":{"type":"array","items":{"type":"string"}}}"#
            )
        );
        assert_eq!(
            conversion.reverse.origin("/components/schemas/List/items"),
            "/definitions/List"
        );
        assert_eq!(
            conversion
                .reverse
                .origin("/components/schemas/List/items/type"),
            "/definitions/List"
        );
        assert_eq!(
            conversion
                .reverse
                .origin("/components/schemas/Typed/items/type"),
            "/definitions/Typed/items/type"
        );
    }

    #[test]
    fn tuple_items_become_any_items_with_a_warning() {
        let (text, conversion) = schemas(json!({
            "Pair": {
                "type": "array",
                "items": [{ "type": "string" }, { "$ref": "#/definitions/Missing" }],
                "minItems": 2
            }
        }));

        assert_eq!(text, r#"{"Pair":{"type":"array","items":{},"minItems":2}}"#);
        assert_eq!(
            warnings(&conversion),
            [(
                "OASTS2332",
                Severity::Warning,
                "array items given as a list of schemas, which OpenAPI 3.0 cannot express; items accept any value",
                "workspace/openapi.yaml",
                "/definitions/Pair/items"
            )]
        );
    }

    #[test]
    fn type_file_becomes_a_binary_string() {
        let (text, conversion) = schemas(json!({
            "Upload": { "type": "file", "description": "d" },
            "Formatted": { "format": "byte", "type": "file" },
            "NullableUpload": { "type": ["file", "null"] }
        }));

        assert_eq!(
            text,
            concat!(
                r#"{"Upload":{"type":"string","format":"binary","description":"d"},"#,
                r#""Formatted":{"type":"string","format":"binary"},"#,
                r#""NullableUpload":{"type":"string","format":"binary","nullable":true}}"#
            )
        );
        assert_eq!(
            conversion
                .reverse
                .origin("/components/schemas/Upload/format"),
            "/definitions/Upload/type"
        );
    }

    #[test]
    fn the_walk_records_rows_under_the_pointers_it_is_given_and_writes_the_format_asked_for() {
        let root = Map::new();
        let mut converter = Converter::new(&root, "workspace/openapi.yaml", None);
        let to = "/paths/~1upload/post/requestBody/content/application~1x-www-form-urlencoded/schema/properties/file";

        let schema = converter.schema(
            &json!({ "type": "file", "x-nullable": true }),
            "/paths/~1upload/post/parameters/0",
            to,
            FileFormat::Byte,
        );

        assert_eq!(
            serde_json::to_string(&schema).expect("serializes"),
            r#"{"type":"string","format":"byte","nullable":true}"#
        );
        assert_eq!(
            converter.reverse.origin(&format!("{to}/format")),
            "/paths/~1upload/post/parameters/0/type"
        );
        assert_eq!(
            converter.reverse.origin(&format!("{to}/nullable")),
            "/paths/~1upload/post/parameters/0/x-nullable"
        );
    }

    #[test]
    fn the_rest_of_the_schema_subset_is_copied() {
        let schema = json!({
            "title": "Pet",
            "description": "A pet",
            "type": "object",
            "format": "custom",
            "default": { "name": "Rex" },
            "multipleOf": 2,
            "maximum": 10,
            "exclusiveMaximum": true,
            "minimum": 1,
            "exclusiveMinimum": false,
            "maxLength": 9,
            "minLength": 1,
            "pattern": "^[a-z]+$",
            "maxItems": 3,
            "minItems": 1,
            "uniqueItems": true,
            "maxProperties": 4,
            "minProperties": 1,
            "required": ["name"],
            "enum": [{ "name": "Rex" }],
            "readOnly": true,
            "xml": { "name": "pet", "namespace": "https://example.com/pet", "prefix": "p", "attribute": false, "wrapped": true },
            "externalDocs": { "url": "https://example.com/docs" },
            "example": { "name": "Rex" },
            "x-internal": { "owner": "team" }
        });
        let reference =
            json!({ "$ref": "#/definitions/Pet", "description": "kept", "readOnly": true });

        let (text, conversion) = schemas(json!({ "Pet": schema.clone(), "Alias": reference }));

        assert_eq!(
            text,
            format!(
                r##"{{"Pet":{},"Alias":{{"$ref":"#/components/schemas/Pet","description":"kept","readOnly":true}}}}"##,
                serde_json::to_string(&schema).expect("serializes")
            )
        );
        assert!(conversion.diagnostics.is_empty());
    }

    #[test]
    fn nested_schemas_are_converted_wherever_the_loader_reads_a_schema() {
        let (text, conversion) = schemas(json!({
            "S": {
                "properties": {
                    "type": { "type": "file" },
                    "x-nullable": { "type": "string", "x-nullable": true }
                },
                "additionalProperties": { "type": ["integer", "null"] },
                "items": { "discriminator": "kind" },
                "allOf": [{ "type": "array" }],
                "oneOf": [{ "x-nullable": true }],
                "anyOf": [{ "$ref": "#/definitions/T" }],
                "not": { "type": "file" },
                "patternProperties": { "^a": { "x-nullable": true } }
            },
            "T": {}
        }));

        assert_eq!(
            text,
            concat!(
                r#"{"S":{"properties":{"type":{"type":"string","format":"binary"},"x-nullable":{"type":"string","nullable":true}},"#,
                r#""additionalProperties":{"type":"integer","nullable":true},"items":{"discriminator":{"propertyName":"kind"}},"#,
                r#""allOf":[{"type":"array","items":{}}],"oneOf":[{"nullable":true}],"#,
                r##""anyOf":[{"$ref":"#/components/schemas/T"}],"not":{"type":"string","format":"binary"},"##,
                r#""patternProperties":{"^a":{"nullable":true}}},"T":{}}"#
            )
        );
        for (converted, origin) in [
            (
                "/components/schemas/S/properties/type/format",
                "/definitions/S/properties/type/type",
            ),
            (
                "/components/schemas/S/properties/x-nullable/nullable",
                "/definitions/S/properties/x-nullable/x-nullable",
            ),
            (
                "/components/schemas/S/additionalProperties/nullable",
                "/definitions/S/additionalProperties/type",
            ),
            (
                "/components/schemas/S/items/discriminator/propertyName",
                "/definitions/S/items/discriminator",
            ),
            (
                "/components/schemas/S/allOf/0/items",
                "/definitions/S/allOf/0",
            ),
            (
                "/components/schemas/S/oneOf/0/nullable",
                "/definitions/S/oneOf/0/x-nullable",
            ),
            (
                "/components/schemas/S/patternProperties/^a/nullable",
                "/definitions/S/patternProperties/^a/x-nullable",
            ),
        ] {
            assert_eq!(conversion.reverse.origin(converted), origin, "{converted}");
        }
    }

    #[test]
    fn data_and_annotations_are_never_rewritten() {
        let data = json!({ "$ref": "#/definitions/T", "x-nullable": true, "type": "file", "discriminator": "k" });
        let schema = json!({
            "x-schema": data.clone(),
            "example": data.clone(),
            "default": data.clone(),
            "enum": [data.clone()],
            "xml": data.clone(),
            "externalDocs": data.clone(),
            "description": "#/definitions/T"
        });

        let (text, conversion) = schemas(json!({ "S": schema.clone(), "T": {} }));

        assert_eq!(
            text,
            format!(
                r#"{{"S":{},"T":{{}}}}"#,
                serde_json::to_string(&schema).expect("serializes")
            )
        );
        assert!(conversion.diagnostics.is_empty());
    }

    #[test]
    fn malformed_schema_containers_are_read_as_the_loader_reads_them() {
        let (text, _) = schemas(json!({
            "S": {
                "properties": [{ "x-nullable": true }],
                "allOf": { "a": { "x-nullable": true } },
                "anyOf": "not a list",
                "not": true
            },
            "Anything": true
        }));

        assert_eq!(
            text,
            r#"{"S":{"properties":[{"x-nullable":true}],"allOf":{"a":{"nullable":true}},"anyOf":"not a list","not":true},"Anything":true}"#
        );
    }
}
