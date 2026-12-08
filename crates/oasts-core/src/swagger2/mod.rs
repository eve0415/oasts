//! Converts a Swagger 2.0 document into an OpenAPI 3.0.4 tree before the loader walks it, so every later stage reads it under the 3.0 rules.
//!
//! The converter reads the original 2.0 tree and builds a new 3.0 tree beside it, recording in a [`PointerMap`] where every moved or synthesized node came from.
//! Its diagnostics carry 2.0 pointers into the user's document already.

mod body;
pub(crate) mod forward_map;
mod fragment;
pub(crate) mod graph_pass;
mod parameters;
mod paths;
pub(crate) mod pointer_map;
mod references;
mod responses;
mod schema;
mod security;
mod servers;

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde_json::{Map, Value};

use crate::diag::{Diagnostic, Severity};
use crate::loader::append_pointer;
use crate::parse::{CODE_VERSION, written_version};
use forward_map::ForwardMap;
use graph_pass::External;
use pointer_map::{Mode, PointerMap};
use schema::FileFormat;

/// A path item `$ref` from a Swagger 2.0 document to another document, whose request body, form fields and media depend on the document that holds it.
pub(crate) const CODE_SWAGGER_PATH_ITEM_REF: &str = "OASTS2341";
/// A `$ref` from a Swagger 2.0 document to another document where Swagger 2.0 allows no reference.
pub(crate) const CODE_SWAGGER_REFERENCE_POSITION: &str = "OASTS2343";
/// A `collectionFormat` OpenAPI 3.0 has no style for, which becomes a string the caller serializes.
pub(crate) const CODE_SWAGGER_COLLECTION_FORMAT: &str = "OASTS2311";
/// Body and formData parameters in one operation, which Swagger 2.0 forbids; the body is kept.
pub(crate) const CODE_SWAGGER_BODY_AND_FORM: &str = "OASTS2301";
/// A body parameter after the first, which Swagger 2.0 forbids; it is ignored.
pub(crate) const CODE_SWAGGER_SECOND_BODY: &str = "OASTS2302";
/// formData parameters whose effective `consumes` lists no form media.
pub(crate) const CODE_SWAGGER_FORM_MEDIA: &str = "OASTS2303";
/// An XML media beside other media of one shared schema, omitted because Oasts has no XML codec.
pub(crate) const CODE_SWAGGER_XML_MEDIA: &str = "OASTS2321";
/// A text media beside JSON-family or binary media of one structured shared schema, typed as a string.
pub(crate) const CODE_SWAGGER_TEXT_MEDIA: &str = "OASTS2322";
/// A schema `type` list other than one type and `"null"`.
pub(crate) const CODE_SWAGGER_TYPE_LIST: &str = "OASTS2331";
/// A schema whose `items` is a list of schemas.
pub(crate) const CODE_SWAGGER_TUPLE_ITEMS: &str = "OASTS2332";
/// A schema of a document of schemas that both a Swagger 2.0 document and an OpenAPI document read, holding a keyword the Swagger 2.0 dialect rewrites.
pub(crate) const CODE_SWAGGER_SHARED_FRAGMENT: &str = "OASTS2342";

/// The patch version carries no meaning (`3.0.4#versions`); 3.0.4 is the current 3.0 patch.
const CONVERTED_VERSION: &str = "3.0.4";

/// The reverse maps of every converted document in a graph, keyed by the document's source id.
pub(crate) type OriginPointers = BTreeMap<Box<str>, Arc<PointerMap>>;

/// Reads whether a root declares Swagger 2.0, returning its root object when it does.
///
/// Only a string or a number names a Swagger version (`2.0#swaggerObject`); any other `swagger` member, such as an object in a map of schemas with an entry of that name, declares nothing and the document is read as OpenAPI, as an `openapi` member of that kind is.
/// The test is one map lookup, so a document without `swagger` costs nothing.
pub(crate) fn detect<'doc>(
    value: &'doc Value,
    source_id: &str,
) -> Result<Option<&'doc Map<String, Value>>, Diagnostic> {
    let Value::Object(root) = value else {
        return Ok(None);
    };
    let Some(declared @ (Value::String(_) | Value::Number(_))) = root.get("swagger") else {
        return Ok(None);
    };
    let message = if root.contains_key("openapi") {
        "document declares both 'swagger' and 'openapi'; remove the one that does not name its version".to_owned()
    } else if declared.as_str() == Some("2.0") {
        return Ok(Some(root));
    } else {
        format!(
            "unsupported Swagger version {}; expected the string '2.0'",
            written_version(declared)
        )
    };
    Err(Diagnostic::input(CODE_VERSION, message)
        .with_source(source_id)
        .with_json_pointer("/swagger"))
}

/// Rewrites the pointer of a diagnostic raised inside a converted document to the 2.0 node it names.
pub(crate) fn translate(diagnostic: &mut Diagnostic, reverse: &PointerMap) {
    let Some(pointer) = diagnostic.json_pointer.as_deref() else {
        return;
    };
    let translated = match reverse.origin(pointer) {
        Cow::Borrowed(origin) if origin == pointer => return,
        origin => origin.into_owned().into_boxed_str(),
    };
    diagnostic.json_pointer = Some(translated);
}

/// A converted document: the 3.0 tree, the converter's diagnostics at 2.0 pointers, the map from 3.0 pointers back to 2.0 ones, and the map from 2.0 pointers to 3.0 ones.
#[derive(Debug)]
pub(crate) struct Conversion {
    pub(crate) value: Value,
    pub(crate) diagnostics: Vec<Diagnostic>,
    /// For each diagnostic, the 2.0 pointers of the top-level constructs, such as `/definitions/X` or `/paths/<p>`, whose conversion raised it.
    pub(crate) anchors: Vec<Vec<String>>,
    pub(crate) reverse: PointerMap,
    pub(crate) forward: ForwardMap,
    /// Whether the document holds a `$ref` to another document that the conversion kept for the loader to follow.
    pub(crate) external: bool,
}

/// Converts the root object of a Swagger 2.0 document.
///
/// A `$ref` to another document where Swagger 2.0 allows none is reported, and the object holding it is removed before anything is converted, so the loader never follows it; one in a schema, a `parameters` list, a root parameter or a response is left as written for the loader to follow.
/// Every problem is a diagnostic in the returned [`Conversion`], and conversion goes on.
/// With `external`, a schema `$ref` to another document is followed into it where the conversion reads what a schema is, as a same-document one is.
pub(crate) fn convert<'doc>(
    root: &'doc Map<String, Value>,
    source_id: &'doc str,
    external: Option<External<'doc>>,
) -> Conversion {
    let references::Scanned {
        targets,
        refusals,
        external: holds_external,
    } = references::scan_references(root);
    let pruned;
    let (root, targets) = if refusals.is_empty() {
        (root, targets)
    } else {
        pruned = references::without_refused(root, &refusals);
        (&pruned, references::scan_references(&pruned).targets)
    };
    let mut converter = Converter::new(root, source_id, external);
    converter.report_refusals(&refusals);
    let mut value = converter.document();
    converter.convert_targets(&targets, &mut value);
    converter.revert_unresolved(&mut value);
    converter.complete_forward_map();
    // One 2.0 node converted at several 3.0 positions, such as a schema shared by several media or a path-level body pushed into several operations, reports the same problem once.
    let (diagnostics, anchors) = merged_repeats(converter.diagnostics, converter.anchors);
    Conversion {
        value,
        diagnostics,
        anchors,
        reverse: converter.reverse,
        forward: converter.forward,
        external: holds_external,
    }
}

/// Keeps the first of each diagnostic raised more than once, with the anchors of every repeat.
fn merged_repeats(
    diagnostics: Vec<Diagnostic>,
    anchors: Vec<Vec<String>>,
) -> (Vec<Diagnostic>, Vec<Vec<String>>) {
    let mut first = BTreeMap::new();
    let mut kept: Vec<(Diagnostic, Vec<String>)> = Vec::with_capacity(diagnostics.len());
    for (diagnostic, anchors) in diagnostics.into_iter().zip(anchors) {
        // The fields of `Diagnostic::identity`, owned, since the diagnostic moves on.
        let identity = (
            diagnostic.code,
            diagnostic.source_id.clone(),
            diagnostic.json_pointer.clone(),
            diagnostic.message.clone(),
        );
        if let Some(&index) = first.get(&identity) {
            let (_, merged): &mut (Diagnostic, Vec<String>) = &mut kept[index];
            for anchor in anchors {
                if !merged.contains(&anchor) {
                    merged.push(anchor);
                }
            }
        } else {
            first.insert(identity, kept.len());
            kept.push((diagnostic, anchors));
        }
    }
    kept.into_iter().unzip()
}

/// What a converter reads.
#[derive(Clone, Copy, Debug)]
enum Dialect<'doc> {
    /// A Swagger 2.0 document, converted whole into an OpenAPI 3.0 tree.
    Document,
    /// The schemas of a document of schemas, rewritten where they stand; `shared` as [`Converter::fragment`] takes it.
    Fragment {
        shared: &'doc BTreeMap<String, (String, String)>,
    },
}

/// The state one conversion builds while it reads the 2.0 tree.
pub(crate) struct Converter<'doc> {
    /// The Swagger 2.0 root object, read and never changed.
    pub(crate) root: &'doc Map<String, Value>,
    source_id: &'doc str,
    /// Rows from 3.0 pointer prefixes to the 2.0 nodes they came from.
    pub(crate) reverse: PointerMap,
    diagnostics: Vec<Diagnostic>,
    /// The anchors of each diagnostic, in the same order.
    anchors: Vec<Vec<String>>,
    /// The 2.0 pointer of the top-level construct being converted, which anchors every diagnostic raised meanwhile.
    construct: Option<String>,
    /// Where `$ref`s to other documents lead, when the graph is loaded.
    pub(crate) external: Option<External<'doc>>,
    /// Same-document reference targets that moved, as escaped 2.0 pointer prefixes to the escaped 3.0 prefixes that replace them.
    pub(crate) reference_prefixes: BTreeMap<String, String>,
    /// The escaped 2.0 pointers of body parameter schemas that no operation keeps, so nothing in the 3.0 tree stands for them.
    pub(crate) orphan_body_schemas: BTreeSet<String>,
    /// Every `$ref` the dialect walk rewrote: the escaped 3.0 pointer of its schema, the reference as written, and as rewritten.
    rewritten: Vec<(String, String, String)>,
    /// Rows from 2.0 pointer prefixes to where the 3.0 tree holds the same nodes.
    pub(crate) forward: ForwardMap,
    /// What the tree being converted is.
    dialect: Dialect<'doc>,
    /// The 2.0 pointers of the body and formData elements of `parameters` lists, which have no image unless an operation keeps them.
    request_body_elements: Vec<String>,
    /// Root parameters written as a `$ref` to a body or formData parameter, which the converter writes no component for, with the 2.0 pointer their chain ends at.
    root_parameter_aliases: Vec<(String, String)>,
}

impl<'doc> Converter<'doc> {
    fn new(
        root: &'doc Map<String, Value>,
        source_id: &'doc str,
        external: Option<External<'doc>>,
    ) -> Self {
        let mut converter = Self {
            root,
            source_id,
            reverse: PointerMap::default(),
            diagnostics: Vec::new(),
            anchors: Vec::new(),
            construct: None,
            external,
            reference_prefixes: BTreeMap::from([(
                "/definitions".to_owned(),
                "/components/schemas".to_owned(),
            )]),
            orphan_body_schemas: BTreeSet::new(),
            rewritten: Vec::new(),
            forward: ForwardMap::default(),
            dialect: Dialect::Document,
            request_body_elements: Vec::new(),
            root_parameter_aliases: Vec::new(),
        };
        converter.register_parameter_references();
        converter.register_request_body_references();
        converter.register_response_references();
        converter
    }

    /// A converter for the schemas of a document of schemas a Swagger 2.0 document reads, rewritten where they stand.
    ///
    /// Such a document has no Swagger 2.0 root, so `root` is empty and nothing reads it: no reference is rewritten, since each names a node of that document where it stands, and none is reported as missing, since the loader resolved each one already.
    /// A schema `$id` is kept, since the loader registered it when it admitted the document.
    /// `shared` holds the pointers of the schemas an OpenAPI document reads too, each with the Swagger 2.0 document and the OpenAPI document that reach it.
    pub(crate) fn fragment(
        root: &'doc Map<String, Value>,
        source_id: &'doc str,
        shared: &'doc BTreeMap<String, (String, String)>,
    ) -> Self {
        Self {
            root,
            source_id,
            reverse: PointerMap::default(),
            diagnostics: Vec::new(),
            anchors: Vec::new(),
            construct: None,
            external: None,
            reference_prefixes: BTreeMap::new(),
            orphan_body_schemas: BTreeSet::new(),
            rewritten: Vec::new(),
            forward: ForwardMap::default(),
            dialect: Dialect::Fragment { shared },
            request_body_elements: Vec::new(),
            root_parameter_aliases: Vec::new(),
        }
    }

    /// Records a diagnostic at a 2.0 pointer into the user's document; repeats are removed once the conversion ends.
    pub(crate) fn push_swagger_diagnostic(
        &mut self,
        code: &'static str,
        severity: Severity,
        message: String,
        pointer: &str,
    ) {
        let mut diagnostic = Diagnostic::input(code, message)
            .with_source(self.source_id)
            .with_json_pointer(pointer);
        diagnostic.severity = severity;
        self.diagnostics.push(diagnostic);
        self.anchors.push(vec![
            self.construct.clone().unwrap_or_else(|| pointer.to_owned()),
        ]);
    }

    /// Runs `convert` with `construct` as the anchor of every diagnostic it raises.
    pub(crate) fn within<T>(
        &mut self,
        construct: String,
        convert: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let outer = self.construct.replace(construct);
        let converted = convert(self);
        self.construct = outer;
        converted
    }

    /// Builds the 3.0 root, keeping the 2.0 key order: a key the converter synthesizes takes the position of the first 2.0 key it is built from.
    fn document(&mut self) -> Value {
        let root = self.root;
        let mut document = Map::with_capacity(root.len());
        let mut components: Option<(usize, Map<String, Value>)> = None;
        let mut servers = false;
        for (key, value) in root {
            match key.as_str() {
                "swagger" => {
                    document.insert(
                        "openapi".to_owned(),
                        Value::String(CONVERTED_VERSION.to_owned()),
                    );
                    self.reverse.insert(
                        "/openapi".to_owned(),
                        "/swagger".to_owned(),
                        Mode::Ancestor,
                    );
                }
                "definitions" => {
                    if value.is_object() {
                        self.forward.insert(
                            "/definitions".to_owned(),
                            Some("/components/schemas".to_owned()),
                        );
                    }
                    let position = document.len();
                    let (_, section) = components.get_or_insert_with(|| (position, Map::new()));
                    section.insert("schemas".to_owned(), self.definitions(value));
                    self.reverse.insert(
                        "/components/schemas".to_owned(),
                        "/definitions".to_owned(),
                        Mode::Prefix,
                    );
                }
                "parameters" => {
                    let position = document.len();
                    if let Some(parameters) = self.root_parameters(value) {
                        let (_, section) = components.get_or_insert_with(|| (position, Map::new()));
                        section.insert("parameters".to_owned(), parameters);
                        self.reverse.insert(
                            "/components/parameters".to_owned(),
                            "/parameters".to_owned(),
                            Mode::Prefix,
                        );
                    }
                    if let Some(bodies) = self.root_request_bodies(value) {
                        let (_, section) = components.get_or_insert_with(|| (position, Map::new()));
                        section.insert("requestBodies".to_owned(), bodies);
                        self.reverse.insert(
                            "/components/requestBodies".to_owned(),
                            "/parameters".to_owned(),
                            Mode::Prefix,
                        );
                    }
                }
                "responses" => {
                    let position = document.len();
                    let responses = self.root_responses(value);
                    let (_, section) = components.get_or_insert_with(|| (position, Map::new()));
                    section.insert("responses".to_owned(), responses);
                    self.reverse.insert(
                        "/components/responses".to_owned(),
                        "/responses".to_owned(),
                        Mode::Prefix,
                    );
                }
                "securityDefinitions" => {
                    let position = document.len();
                    let schemes = self.security_definitions(value);
                    let (_, section) = components.get_or_insert_with(|| (position, Map::new()));
                    section.insert("securitySchemes".to_owned(), schemes);
                    self.reverse.insert(
                        "/components/securitySchemes".to_owned(),
                        "/securityDefinitions".to_owned(),
                        Mode::Prefix,
                    );
                }
                // One `servers` list stands where the first of the three did.
                "host" | "basePath" | "schemes" => {
                    if !servers {
                        servers = true;
                        document.insert("servers".to_owned(), self.root_servers());
                        self.reverse.insert(
                            "/servers".to_owned(),
                            append_pointer("", key),
                            Mode::Ancestor,
                        );
                    }
                }
                // Read by each operation that has a request body or a response schema (M5); not 3.0 fields.
                "consumes" | "produces" => {}
                "paths" => {
                    let paths = self.paths(value);
                    document.insert(key.clone(), paths);
                }
                // Not Swagger 2.0 fields (`2.0#swagger-object` allows only its fixed fields and `x-` extensions), and the converter writes its own.
                "components" | "servers" => {}
                _ => {
                    document.insert(key.clone(), value.clone());
                }
            }
        }
        if let Some((position, section)) = components {
            document.shift_insert(position, "components".to_owned(), Value::Object(section));
            // Built from several 2.0 sections, so its nearest real 2.0 ancestor is the document.
            self.reverse
                .insert("/components".to_owned(), String::new(), Mode::Ancestor);
        }
        Value::Object(document)
    }

    /// Reports each refused `$ref` to another document at the `$ref` member, as written.
    fn report_refusals(&mut self, refusals: &[references::Refusal<'_>]) {
        for refusal in refusals {
            let pointer = append_pointer(&refusal.holder, "$ref");
            match refusal.kind {
                references::RefusalKind::PathItem => self.push_swagger_diagnostic(
                    CODE_SWAGGER_PATH_ITEM_REF,
                    Severity::Error,
                    "path item reference from a Swagger 2.0 document to another document cannot be converted, because its body, form and media types depend on the referencing document's consumes and produces; move the path item into this document".to_owned(),
                    &pointer,
                ),
                references::RefusalKind::Position => self.push_swagger_diagnostic(
                    CODE_SWAGGER_REFERENCE_POSITION,
                    Severity::Error,
                    format!(
                        "$ref '{}' to another document stands where Swagger 2.0 allows no reference, since only a schema, a parameter, a response or a path item may be one; the object holding it is ignored",
                        refusal.reference
                    ),
                    &pointer,
                ),
            }
        }
    }

    /// Gives every `parameters` list element and root parameter the converter wrote no image for an entry once the whole tree is converted.
    ///
    /// A body or formData element no operation keeps has no image, and a root parameter that is a `$ref` to a body or formData parameter names the image of the parameter its chain ends at.
    fn complete_forward_map(&mut self) {
        for element in std::mem::take(&mut self.request_body_elements) {
            if !self.forward.contains(&element) {
                self.forward.insert(element, None);
            }
        }
        for (alias, end) in std::mem::take(&mut self.root_parameter_aliases) {
            let image = self.forward.image(&end).map(Cow::into_owned);
            self.forward.insert(alias, image);
        }
    }

    /// Converts `definitions` into `components.schemas`, keeping every name as written.
    fn definitions(&mut self, definitions: &Value) -> Value {
        let Value::Object(definitions) = definitions else {
            // Not a map of schemas: left for the parser to report at the converted position.
            return definitions.clone();
        };
        let mut schemas = Map::with_capacity(definitions.len());
        let mut from = String::from("/definitions");
        let mut to = String::from("/components/schemas");
        for (name, schema) in definitions {
            let (from_length, to_length) = (from.len(), to.len());
            crate::loader::push_pointer_token(&mut from, name);
            crate::loader::push_pointer_token(&mut to, name);
            let converted = self.within(from.clone(), |converter| {
                converter.walk_schema(schema, &mut from, &mut to, FileFormat::Binary)
            });
            schemas.insert(name.clone(), converted);
            from.truncate(from_length);
            to.truncate(to_length);
        }
        Value::Object(schemas)
    }
}

#[cfg(test)]
mod tests {
    mod equivalence;
    mod every_construct;
    mod fixtures;
    mod fragment;
    mod graph_pass;
    mod loading;
    mod petstore;
    mod pipeline;

    use serde_json::{Value, json};

    use super::{Conversion, convert};
    use crate::diag::Severity;

    const SOURCE: &str = "workspace/openapi.yaml";

    pub(super) fn converted(document: Value) -> Conversion {
        let root = document.as_object().expect("a test document is an object");
        convert(root, SOURCE, None)
    }

    #[test]
    fn swagger_becomes_openapi_3_0_4_at_its_position() {
        let conversion = converted(json!({
            "x-first": true,
            "swagger": "2.0",
            "info": { "title": "Pets", "version": "1" }
        }));

        assert_eq!(
            serde_json::to_string(&conversion.value).expect("serializes"),
            r#"{"x-first":true,"openapi":"3.0.4","info":{"title":"Pets","version":"1"}}"#
        );
        assert_eq!(conversion.reverse.origin("/openapi"), "/swagger");
        assert!(conversion.diagnostics.is_empty());
    }

    #[test]
    fn info_is_copied_verbatim() {
        let info = json!({
            "version": "1.0.0",
            "title": "Swagger Petstore",
            "description": "A sample API",
            "termsOfService": "Use it kindly, not commercially",
            "contact": { "name": "API team", "email": "team@example.com", "url": "https://example.com" },
            "license": { "name": "MIT", "url": "https://opensource.org/licenses/MIT", "x-spdx": "MIT" },
            "x-logo": { "url": "logo.png" }
        });

        let conversion = converted(json!({ "swagger": "2.0", "info": info.clone() }));

        assert_eq!(
            serde_json::to_string(&conversion.value["info"]).expect("serializes"),
            serde_json::to_string(&info).expect("serializes")
        );
        assert_eq!(
            conversion.reverse.origin("/info/license/x-spdx"),
            "/info/license/x-spdx"
        );
    }

    #[test]
    fn external_docs_are_copied_wherever_swagger_2_0_allows_them() {
        let docs = json!({ "description": "More", "url": "https://example.com/docs", "x-k": 1 });
        let conversion = converted(json!({
            "swagger": "2.0",
            "externalDocs": docs.clone(),
            "tags": [{ "name": "pets", "externalDocs": docs.clone() }],
            "paths": { "/p": { "get": { "externalDocs": docs.clone(), "responses": {} } } },
            "definitions": { "A": { "type": "string", "externalDocs": docs.clone() } }
        }));

        let docs = serde_json::to_string(&docs).expect("serializes");
        assert_eq!(
            serde_json::to_string(&conversion.value).expect("serializes"),
            format!(
                concat!(
                    r#"{{"openapi":"3.0.4","externalDocs":{docs},"tags":[{{"name":"pets","externalDocs":{docs}}}],"#,
                    r#""paths":{{"/p":{{"get":{{"externalDocs":{docs},"responses":{{}}}}}}}},"#,
                    r#""components":{{"schemas":{{"A":{{"type":"string","externalDocs":{docs}}}}}}}}}"#
                ),
                docs = docs
            )
        );
        assert_eq!(
            conversion.reverse.origin("/externalDocs/url"),
            "/externalDocs/url"
        );
        assert!(conversion.diagnostics.is_empty());
    }

    #[test]
    fn definitions_become_components_schemas_at_their_position_with_names_kept() {
        let conversion = converted(json!({
            "swagger": "2.0",
            "info": { "title": "t", "version": "1" },
            "paths": {},
            "definitions": {
                "Foo[Bar]": { "type": "object", "properties": { "id": { "type": "integer" } } },
                "Response«List«Pet»»": { "type": "string" },
                "a/b~c": { "type": "boolean" }
            },
            "x-after": 1
        }));

        assert_eq!(
            serde_json::to_string(&conversion.value).expect("serializes"),
            concat!(
                r#"{"openapi":"3.0.4","info":{"title":"t","version":"1"},"paths":{},"components":{"schemas":{"#,
                r#""Foo[Bar]":{"type":"object","properties":{"id":{"type":"integer"}}},"#,
                r#""Response«List«Pet»»":{"type":"string"},"a/b~c":{"type":"boolean"}}},"x-after":1}"#
            )
        );
        assert_eq!(
            conversion
                .reverse
                .origin("/components/schemas/Foo[Bar]/properties/id"),
            "/definitions/Foo[Bar]/properties/id"
        );
        assert_eq!(
            conversion.reverse.origin("/components/schemas/a~1b~0c"),
            "/definitions/a~1b~0c"
        );
        assert_eq!(
            conversion.reverse.origin("/components/schemas"),
            "/definitions"
        );
        assert_eq!(conversion.reverse.origin("/components"), "");
        assert_eq!(conversion.reverse.origin("/components/securitySchemes"), "");
    }

    #[test]
    fn a_stray_components_member_is_replaced_by_the_converted_one() {
        let conversion = converted(json!({
            "swagger": "2.0",
            "components": { "schemas": { "Stray": {} } },
            "definitions": { "A": { "type": "string" } }
        }));

        assert_eq!(
            serde_json::to_string(&conversion.value).expect("serializes"),
            r#"{"openapi":"3.0.4","components":{"schemas":{"A":{"type":"string"}}}}"#
        );
    }

    #[test]
    fn definitions_that_are_not_a_map_are_copied_for_the_parser_to_report() {
        let conversion =
            converted(json!({ "swagger": "2.0", "definitions": [{ "x-nullable": true }] }));

        assert_eq!(
            conversion.value,
            json!({ "openapi": "3.0.4", "components": { "schemas": [{ "x-nullable": true }] } })
        );
    }

    #[test]
    fn a_reference_to_another_document_where_swagger_2_0_allows_one_is_kept_as_written() {
        let conversion = converted(json!({
            "swagger": "2.0",
            "parameters": {
                "limit": { "$ref": "params.yaml#/limit" },
                "body": { "name": "b", "in": "body", "schema": { "$ref": "common.yaml#/definitions/Body" } }
            },
            "responses": { "Error": { "$ref": "responses.yaml#/Error" } },
            "paths": { "/a": {
                "parameters": [{ "$ref": "params.yaml#/trace" }],
                "get": {
                    "parameters": [{ "$ref": "params.yaml#/limit" }, { "name": "q", "in": "query", "type": "string" }],
                    "responses": {
                        "200": { "description": "ok", "schema": { "$ref": "https://example.com/schemas.json#/A" } },
                        "default": { "$ref": "responses.yaml#/Error" }
                    }
                }
            } },
            "definitions": {
                "A": { "$ref": "common.yaml#/definitions/A" },
                "B": { "items": { "$ref": "https://example.com/schemas.json#/A" } }
            }
        }));

        assert_eq!(
            serde_json::to_string(&conversion.value).expect("serializes"),
            concat!(
                r#"{"openapi":"3.0.4","components":{"parameters":{"limit":{"$ref":"params.yaml#/limit"}},"#,
                r#""requestBodies":{"body":{"content":{"application/json":{"schema":{"$ref":"common.yaml#/definitions/Body"}}}}},"#,
                r#""responses":{"Error":{"$ref":"responses.yaml#/Error"}},"#,
                r#""schemas":{"A":{"$ref":"common.yaml#/definitions/A"},"B":{"items":{"$ref":"https://example.com/schemas.json#/A"}}}},"#,
                r#""paths":{"/a":{"parameters":[{"$ref":"params.yaml#/trace"}],"get":{"#,
                r#""parameters":[{"$ref":"params.yaml#/limit"},{"name":"q","in":"query","schema":{"type":"string"}}],"#,
                r#""responses":{"200":{"description":"ok","content":{"application/json":{"schema":{"$ref":"https://example.com/schemas.json#/A"}}}},"#,
                r#""default":{"$ref":"responses.yaml#/Error"}}}}}}"#
            )
        );
        assert_eq!(conversion.diagnostics, []);
    }

    #[test]
    fn a_reference_to_another_document_where_swagger_2_0_allows_none_is_refused_and_its_object_ignored()
     {
        let conversion = converted(json!({
            "swagger": "2.0",
            "definitions": { "$ref": "definitions.yaml" },
            "securityDefinitions": { "key": { "$ref": "auth.yaml#/key" } },
            "paths": { "/a": { "get": {
                "responses": { "200": { "description": "ok", "headers": { "X-Rate": { "$ref": "headers.yaml#/rate" } } } }
            } } }
        }));

        assert_eq!(
            serde_json::to_string(&conversion.value).expect("serializes"),
            concat!(
                r#"{"openapi":"3.0.4","components":{"securitySchemes":{}},"#,
                r#""paths":{"/a":{"get":{"responses":{"200":{"description":"ok","headers":{}}}}}}}"#
            )
        );
        let refused = |reference: &str, pointer: &str| {
            (
                "OASTS2343",
                Severity::Error,
                format!(
                    "$ref '{reference}' to another document stands where Swagger 2.0 allows no reference, since only a schema, a parameter, a response or a path item may be one; the object holding it is ignored"
                ),
                Some(SOURCE),
                Some(pointer.to_owned()),
            )
        };
        assert_eq!(
            conversion
                .diagnostics
                .iter()
                .map(|diagnostic| (
                    diagnostic.code,
                    diagnostic.severity,
                    diagnostic.message.clone(),
                    diagnostic.source_id.as_deref(),
                    diagnostic.json_pointer.as_deref().map(str::to_owned),
                ))
                .collect::<Vec<_>>(),
            [
                refused("definitions.yaml", "/definitions/$ref"),
                refused("auth.yaml#/key", "/securityDefinitions/key/$ref"),
                refused(
                    "headers.yaml#/rate",
                    "/paths/~1a/get/responses/200/headers/X-Rate/$ref"
                ),
            ]
        );
    }
}
