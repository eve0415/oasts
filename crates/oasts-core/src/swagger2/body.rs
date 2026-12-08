//! Swagger 2.0 body and formData parameters (`2.0#parameterIn`) become an OpenAPI 3.0 Request Body (`3.0.4#request-body-object`), and the media rule shared with responses decides what each `consumes` or `produces` media carries.

use std::collections::BTreeSet;

use serde_json::{Map, Value};

use super::parameters::{
    BodyLocation, CollectionFormat, CollectionOwner, RequestBodyParameter, moves_into_schema,
    nests_collection_format, schema_keywords, without_collection_formats,
    written_collection_format,
};
use super::paths::MediaList;
use super::pointer_map::Mode;
use super::schema::{FileFormat, single_type};
use super::{
    CODE_SWAGGER_BODY_AND_FORM, CODE_SWAGGER_COLLECTION_FORMAT, CODE_SWAGGER_FORM_MEDIA,
    CODE_SWAGGER_SECOND_BODY, CODE_SWAGGER_TEXT_MEDIA, CODE_SWAGGER_XML_MEDIA, Converter,
};
use crate::diag::Severity;
use crate::loader::{append_pointer, append_pointer_index, push_pointer_token};
use crate::media::{canonical_content_key, is_json, is_xml, media_essence};
use crate::parse::CODE_SHAPE;

const JSON: &str = "application/json";
/// The keywords that make a schema without `type` describe something other than any value.
const STRUCTURE: [&str; 6] = [
    "properties",
    "additionalProperties",
    "items",
    "allOf",
    "oneOf",
    "anyOf",
];
const MULTIPART: &str = "multipart/form-data";
const URLENCODED: &str = "application/x-www-form-urlencoded";

/// Which side of an operation a media list describes: `consumes` for the request body, `produces` for responses.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Direction {
    Request,
    Response,
}

impl Direction {
    const fn noun(self) -> &'static str {
        match self {
            Self::Request => "request body",
            Self::Response => "response",
        }
    }

    const fn list_key(self) -> &'static str {
        match self {
            Self::Request => "consumes",
            Self::Response => "produces",
        }
    }
}

/// What one media of an effective list carries when the list shares one 2.0 schema (M7).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Placement {
    /// The shared schema as written.
    Shared,
    /// `{type: string}`: a text media beside a JSON-family or binary one, which cannot carry a structured schema.
    String,
    /// Left out of `content`: an XML media beside a non-XML one, since Oasts has no XML codec.
    Omitted,
}

/// One media of an effective `consumes` or `produces` list and what it carries.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct MediaPlacement<'doc> {
    /// The media string as written, which becomes the `content` key.
    pub(crate) media: &'doc str,
    /// The 2.0 pointer of the list entry; empty for the default media of an absent or empty list, which is never omitted or retyped.
    pub(crate) pointer: String,
    pub(crate) placement: Placement,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MediaClass {
    Xml,
    Text,
    /// JSON-family, form media in `consumes`, `text/event-stream`, and binary media such as `application/octet-stream` or `*/*`.
    Other,
}

/// The essence of a media as the parser reads a `content` key: trimmed and lowercased, or, for a key the parser cannot read, its text before any parameter, lowercased.
pub(crate) fn canonical_essence(media: &str) -> String {
    canonical_content_key(media).map_or_else(
        |()| media_essence(media).trim_start().to_ascii_lowercase(),
        |key| key.essence,
    )
}

/// Classifies a media by its canonical essence, as the parser reads `content` keys; a JSON-family media is never text, whatever its top-level type.
fn classify(media: &str, direction: Direction) -> MediaClass {
    let essence = canonical_essence(media);
    if is_xml(&essence) {
        MediaClass::Xml
    } else if is_json(&essence) {
        MediaClass::Other
    } else if (essence.starts_with("text/") && essence != "text/event-stream")
        || (direction == Direction::Response && essence == URLENCODED)
    {
        MediaClass::Text
    } else {
        MediaClass::Other
    }
}

/// The string entries of an effective list, each media once at its first index, with the 2.0 pointer of its entry.
///
/// Media are compared as the parser compares `content` keys, so `application/json` and `Application/JSON` are one media and the parser's duplicate-key error cannot fire on a valid list.
pub(crate) fn media_entries<'doc>(list: Option<&MediaList<'doc>>) -> Vec<(&'doc str, String)> {
    let mut seen = BTreeSet::new();
    let Some(list) = list else {
        return Vec::new();
    };
    list.media
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(index, entry)| {
            let media = entry.as_str()?;
            let key =
                canonical_content_key(media).map_or_else(|()| media.to_owned(), |key| key.full);
            seen.insert(key)
                .then(|| (media, append_pointer_index(&list.pointer, index)))
        })
        .collect()
}

/// The M7 media rule, without diagnostics: an XML media beside a non-XML one is omitted, a text media beside a JSON-family or binary one becomes a string unless the shared schema already is one, and everything else carries the shared schema; an absent or empty list gives `default`.
pub(crate) fn place_shared_schema<'doc>(
    list: Option<&MediaList<'doc>>,
    direction: Direction,
    default: &'static str,
    string_projecting: bool,
) -> Vec<MediaPlacement<'doc>> {
    let entries = media_entries(list);
    if entries.is_empty() {
        return vec![MediaPlacement {
            media: default,
            pointer: String::new(),
            placement: Placement::Shared,
        }];
    }
    let classes = entries
        .iter()
        .map(|(media, _)| classify(media, direction))
        .collect::<Vec<_>>();
    let beside_non_xml =
        classes.contains(&MediaClass::Text) || classes.contains(&MediaClass::Other);
    let beside_other = classes.contains(&MediaClass::Other);
    entries
        .into_iter()
        .zip(classes)
        .map(|((media, pointer), class)| {
            let placement = match class {
                MediaClass::Xml if beside_non_xml => Placement::Omitted,
                MediaClass::Text if beside_other && !string_projecting => Placement::String,
                MediaClass::Xml | MediaClass::Text | MediaClass::Other => Placement::Shared,
            };
            MediaPlacement {
                media,
                pointer,
                placement,
            }
        })
        .collect()
}

/// The first `content` key that keeps the shared schema, which a deeper reference into that schema names.
pub(crate) fn first_shared<'doc>(placements: &[MediaPlacement<'doc>]) -> Option<&'doc str> {
    placements
        .iter()
        .find(|placement| placement.placement == Placement::Shared)
        .map(|placement| placement.media)
}

/// How one form field is sent in one form media.
enum FieldSerialization {
    Plain,
    /// An urlencoded array field's Encoding Object (M16).
    Encoding(&'static str, bool),
    /// A string the caller serializes (M16 `tsv`, M17, M18).
    Caller,
}

/// The form media of a form request body.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FormMedia {
    Multipart,
    Urlencoded,
}

fn form_media(media: &str) -> Option<FormMedia> {
    match canonical_essence(media).as_str() {
        MULTIPART => Some(FormMedia::Multipart),
        URLENCODED => Some(FormMedia::Urlencoded),
        _ => None,
    }
}

/// The form media a form body is sent as (M11): those an effective `consumes` lists, or, when it lists none, `multipart/form-data` if a field is a file and `application/x-www-form-urlencoded` otherwise, with whether that default was taken.
fn form_media_list<'doc>(
    entries: &[(&'doc str, String)],
    fields: &[&RequestBodyParameter<'_>],
) -> (Vec<(&'doc str, FormMedia)>, bool) {
    let media = entries
        .iter()
        .filter_map(|(media, _)| form_media(media).map(|form| (*media, form)))
        .collect::<Vec<_>>();
    if !media.is_empty() {
        return (media, false);
    }
    let file = fields
        .iter()
        .any(|field| field.parameter.get("type").and_then(Value::as_str) == Some("file"));
    let default = if file {
        (MULTIPART, FormMedia::Multipart)
    } else {
        (URLENCODED, FormMedia::Urlencoded)
    };
    (vec![default], true)
}

/// Whether a form field is a string the caller serializes in one form media (M16-M18), decided without reporting anything, as the conversion decides it: an invalid `collectionFormat` reads as `csv`.
fn read_as_string(field: &Map<String, Value>, form: FormMedia) -> bool {
    if field.get("type").and_then(Value::as_str) != Some("array") {
        return false;
    }
    let format = written_collection_format(field, CollectionOwner::FormData)
        .unwrap_or(CollectionFormat::Csv);
    let expressible = match form {
        FormMedia::Multipart => format == CollectionFormat::Multi,
        FormMedia::Urlencoded => format.query_style().is_some(),
    };
    !expressible || nests_collection_format(field)
}

/// A formData parameter's `collectionFormat`, read and checked once whatever the number of form media.
struct FormField<'body, 'doc> {
    parameter: &'body RequestBodyParameter<'doc>,
    name: &'doc str,
    /// `None` for a field that is not an array, whose `collectionFormat` means nothing (M20).
    format: Option<CollectionFormat>,
    nested: bool,
}

impl<'doc> Converter<'doc> {
    /// Registers the references into body parameter schemas, which move under a `content` key, before anything is walked, since any schema may refer to them.
    ///
    /// A root body parameter's schema moves into `components.requestBodies` (M27), and an operation's body parameter's into the operation's `requestBody`; a path-level body parameter used by several operations names the first of them in document order.
    pub(crate) fn register_request_body_references(&mut self) {
        let root = self.root;
        let consumes = root.get("consumes").map(|media| MediaList {
            media,
            pointer: "/consumes".to_owned(),
        });
        if let Some(Value::Object(parameters)) = root.get("parameters") {
            for (name, entry) in parameters {
                if is_direct_body(entry)
                    && let Some(schema) = entry.get("schema")
                    && let Some(media) = first_shared(&place_shared_schema(
                        consumes.as_ref(),
                        Direction::Request,
                        JSON,
                        self.string_projecting(schema),
                    ))
                {
                    let from = append_pointer(&append_pointer("/parameters", name), "schema");
                    let mut to = append_pointer("/components/requestBodies", name);
                    push_content_schema(&mut to, media);
                    self.register_reference(from, to);
                }
            }
        }
        let Some(Value::Object(paths)) = root.get("paths") else {
            return;
        };
        let mut candidates = Vec::new();
        for (template, item) in paths {
            let Value::Object(item) = item else {
                continue;
            };
            if template.starts_with("x-") {
                continue;
            }
            let item_pointer = append_pointer("/paths", template);
            let path_request_body = item
                .get("parameters")
                .map(|list| {
                    self.request_body_entries(list, &append_pointer(&item_pointer, "parameters"))
                })
                .unwrap_or_default();
            candidates.extend(body_schemas(&path_request_body));
            for (method, operation) in item {
                let Value::Object(operation) = operation else {
                    continue;
                };
                if !super::parameters::is_method(method) {
                    continue;
                }
                let pointer = append_pointer(&item_pointer, method);
                let list = operation.get("parameters");
                let own = list
                    .map(|list| {
                        self.request_body_entries(list, &append_pointer(&pointer, "parameters"))
                    })
                    .unwrap_or_default();
                candidates.extend(body_schemas(&own));
                let merged = self.merged_request_body(&path_request_body, list, own);
                let Some(body) = merged
                    .iter()
                    .find(|parameter| parameter.location == BodyLocation::Body)
                else {
                    self.register_form_references(operation, &pointer, &merged);
                    continue;
                };
                // A body reached through a `$ref` to a root parameter is covered by the root family; one reached through a `$ref` to any other body is converted into this operation, under the pointer it is written at.
                if body.origin.starts_with("/parameters/") {
                    continue;
                }
                let consumes = self.effective_media(operation, &pointer, "consumes");
                if let Some(schema) = body.parameter.get("schema")
                    && let Some(media) = first_shared(&place_shared_schema(
                        consumes.as_ref(),
                        Direction::Request,
                        JSON,
                        self.string_projecting(schema),
                    ))
                {
                    let mut to = append_pointer(&pointer, "requestBody");
                    push_content_schema(&mut to, media);
                    self.register_reference(append_pointer(&body.origin, "schema"), to);
                }
            }
        }
        // A path-level body every operation redeclares, one on a path item without operations, and a second body (M8) have no image.
        for schema in candidates {
            if !self.reference_prefixes.contains_key(&schema) {
                self.orphan_body_schemas.insert(schema);
            }
        }
    }

    /// Registers the references into the type keywords of an operation's form fields, which move into a property of the form schema (M10): the first form media whose property keeps them, in the first operation in document order that sends the field.
    fn register_form_references(
        &mut self,
        operation: &'doc Map<String, Value>,
        pointer: &str,
        parameters: &[RequestBodyParameter<'doc>],
    ) {
        let fields = parameters
            .iter()
            .filter(|parameter| parameter.location == BodyLocation::FormData)
            .collect::<Vec<_>>();
        if fields.is_empty() {
            return;
        }
        let consumes = self.effective_media(operation, pointer, "consumes");
        let (media, _) = form_media_list(&media_entries(consumes.as_ref()), &fields);
        for field in fields {
            let Some((name, _)) = media
                .iter()
                .find(|(_, form)| !read_as_string(field.parameter, *form))
            else {
                continue;
            };
            let mut property = append_pointer(pointer, "requestBody");
            push_content_schema(&mut property, name);
            push_pointer_token(&mut property, "properties");
            push_pointer_token(&mut property, parameter_name(field.parameter));
            for key in schema_keywords(field.parameter) {
                self.register_reference(
                    append_pointer(&field.origin, key),
                    append_pointer(&property, key),
                );
            }
        }
    }

    /// Whether a same-document `$ref` names a node inside the schema of a body parameter that no operation keeps.
    pub(crate) fn names_orphan_body_schema(&self, reference: &str) -> bool {
        if self.orphan_body_schemas.is_empty() {
            return false;
        }
        let Some((pointer, _)) = self.local_reference(reference) else {
            return false;
        };
        pointer
            .match_indices('/')
            .map(|(end, _)| &pointer[..end])
            .chain([pointer.as_str()])
            .any(|prefix| self.orphan_body_schemas.contains(prefix))
    }

    /// Records that references under the escaped 2.0 prefix `from` move to the escaped 3.0 prefix `to`, keeping the first image registered.
    pub(super) fn register_reference(&mut self, from: String, to: String) {
        // A reference from another document is resolved to a pointer, already percent-decoded.
        self.forward.insert_first(from.clone(), to.clone());
        // The 3.0 prefix is written into a URI fragment, which the loader percent-decodes.
        self.reference_prefixes
            .entry(from)
            .or_insert_with(|| to.replace('%', "%25"));
    }

    /// Whether a schema reads as a string once converted, as the 3.0 client requires of a `text/*` media: after following same-document `$ref`s, its `type` is `string` or `file`, or it has no `type` and either an `enum` of strings only or none of the keywords that describe a structure.
    pub(crate) fn string_projecting(&self, schema: &'doc Value) -> bool {
        let Some(schema) = self.resolved_schema(schema) else {
            return false;
        };
        match schema
            .get("type")
            .map(|declared| (declared, single_type(declared)))
        {
            Some((_, Some(declared))) => matches!(declared, "string" | "file"),
            // A `type` list other than one type, alone or with null, is dropped (M43), so the schema then has none.
            None | Some((Value::Array(_), None)) => match schema.get("enum") {
                Some(Value::Array(members)) => {
                    !members.is_empty() && members.iter().all(Value::is_string)
                }
                Some(_) => false,
                None => STRUCTURE
                    .iter()
                    .all(|keyword| schema.get(keyword).is_none()),
            },
            Some(_) => false,
        }
    }

    /// The schema a same-document `$ref` chain starting at `schema` ends at, or `None` for a reference to nothing or a reference cycle.
    pub(crate) fn resolved_schema(&self, schema: &'doc Value) -> Option<&'doc Value> {
        let mut schema = schema;
        let mut seen = BTreeSet::new();
        while let Some(Value::String(reference)) = schema.get("$ref") {
            let (pointer, target) = self.local_reference(reference)?;
            if !seen.insert(pointer) {
                return None;
            }
            schema = target;
        }
        Some(schema)
    }

    /// Reports an effective list that is not a list of strings, or each entry that is not a string; the parser never reads `consumes` or `produces`, so nothing else would.
    pub(crate) fn check_media_list(
        &mut self,
        list: Option<&MediaList<'doc>>,
        direction: Direction,
    ) {
        let Some(list) = list else {
            return;
        };
        let key = direction.list_key();
        let Value::Array(entries) = list.media else {
            self.push_swagger_diagnostic(
                CODE_SHAPE,
                Severity::Error,
                format!("'{key}' must be a list of media type strings; the value is ignored"),
                &list.pointer,
            );
            return;
        };
        for (index, entry) in entries.iter().enumerate() {
            if !entry.is_string() {
                self.push_swagger_diagnostic(
                    CODE_SHAPE,
                    Severity::Error,
                    format!("'{key}' must be a list of media type strings; the entry is ignored"),
                    &append_pointer_index(&list.pointer, index),
                );
            }
        }
    }

    /// Applies the M7 media rule to an effective list for one shared schema, reporting each omitted XML media (OASTS2321) and each retyped text media (OASTS2322) at its entry; repeats of one report collapse into one.
    ///
    /// Without a schema nothing is retyped, since there is no structure to lose.
    pub(crate) fn shared_schema_media(
        &mut self,
        list: Option<&MediaList<'doc>>,
        direction: Direction,
        default: &'static str,
        schema: Option<&'doc Value>,
    ) -> Vec<MediaPlacement<'doc>> {
        self.check_media_list(list, direction);
        let string_projecting = schema.is_none_or(|schema| self.string_projecting(schema));
        let placements = place_shared_schema(list, direction, default, string_projecting);
        self.report_placements(&placements, direction);
        placements
    }

    /// Reports each omitted XML media (OASTS2321) and each retyped text media (OASTS2322) at its entry.
    pub(crate) fn report_placements(
        &mut self,
        placements: &[MediaPlacement<'doc>],
        direction: Direction,
    ) {
        for placement in placements {
            let (code, message) = match placement.placement {
                Placement::Shared => continue,
                Placement::Omitted => (
                    CODE_SWAGGER_XML_MEDIA,
                    format!(
                        "Swagger 2.0 {} media '{}' is XML, which Oasts does not support; it is omitted and the operation keeps its other media",
                        direction.noun(),
                        placement.media
                    ),
                ),
                Placement::String => (
                    CODE_SWAGGER_TEXT_MEDIA,
                    format!(
                        "Swagger 2.0 {} media '{}' cannot carry the shared schema; it is typed as a string",
                        direction.noun(),
                        placement.media
                    ),
                ),
            };
            self.push_swagger_diagnostic(code, Severity::Warning, message, &placement.pointer);
        }
    }

    /// Builds a `content` map at the 3.0 pointer `content_to` holding one Media Type Object per placed media, each carrying the 2.0 schema read at `schema_from` as its placement says.
    pub(crate) fn shared_content(
        &mut self,
        placements: &[MediaPlacement<'doc>],
        schema: Option<&'doc Value>,
        schema_from: &str,
        content_to: &str,
    ) -> Value {
        let mut content = Map::with_capacity(placements.len());
        for placement in placements {
            let mut media = Map::with_capacity(1);
            let mut to = append_pointer(content_to, placement.media);
            push_pointer_token(&mut to, "schema");
            match (placement.placement, schema) {
                (Placement::Omitted, _) => continue,
                (Placement::String, _) => {
                    media.insert("schema".to_owned(), string_schema());
                    self.reverse
                        .insert(to, schema_from.to_owned(), Mode::Ancestor);
                }
                (Placement::Shared, Some(schema)) => {
                    let converted = self.schema(schema, schema_from, &to, FileFormat::Binary);
                    media.insert("schema".to_owned(), converted);
                    self.reverse
                        .insert(to, schema_from.to_owned(), Mode::Prefix);
                }
                (Placement::Shared, None) => {}
            }
            content.insert(placement.media.to_owned(), Value::Object(media));
        }
        Value::Object(content)
    }

    /// Converts the root body parameters into `components.requestBodies`, keyed by the root `consumes` (M27), or `None` when there are none.
    ///
    /// The components are the target a reference from another document resolves to; this document's own uses are inlined, so no media warning is reported here.
    pub(crate) fn root_request_bodies(&mut self, parameters: &'doc Value) -> Option<Value> {
        let Value::Object(parameters) = parameters else {
            return None;
        };
        let root = self.root;
        let consumes = root.get("consumes").map(|media| MediaList {
            media,
            pointer: "/consumes".to_owned(),
        });
        let mut bodies = Map::new();
        for (name, entry) in parameters {
            let Value::Object(parameter) = entry else {
                continue;
            };
            if !is_direct_body(entry) {
                continue;
            }
            let origin = append_pointer("/parameters", name);
            let converted = self.within(origin.clone(), |converter| {
                // Read by no operation when every use of the root bodies is inlined with its own media.
                converter.check_media_list(consumes.as_ref(), Direction::Request);
                let schema = parameter.get("schema");
                let placements = place_shared_schema(
                    consumes.as_ref(),
                    Direction::Request,
                    JSON,
                    schema.is_none_or(|schema| converter.string_projecting(schema)),
                );
                let to = append_pointer("/components/requestBodies", name);
                let body = RequestBodyParameter {
                    location: BodyLocation::Body,
                    parameter,
                    pointer: origin.clone(),
                    origin,
                };
                converter.body_request_body(&body, &placements, &to)
            });
            bodies.insert(name.clone(), converted);
        }
        (!bodies.is_empty()).then_some(Value::Object(bodies))
    }

    /// The Request Body of one operation, from its body and formData parameters in merged order (M6, M8-M12), or `None` when it has neither.
    pub(crate) fn request_body(
        &mut self,
        operation: &'doc Map<String, Value>,
        pointer: &str,
        parameters: &[RequestBodyParameter<'doc>],
    ) -> Option<Value> {
        let mut bodies = parameters
            .iter()
            .filter(|parameter| parameter.location == BodyLocation::Body);
        let body = bodies.next();
        for extra in bodies {
            let name = parameter_name(extra.parameter);
            self.push_swagger_diagnostic(
                CODE_SWAGGER_SECOND_BODY,
                Severity::Error,
                format!(
                    "operation declares a second body parameter '{name}'; Swagger 2.0 allows one, so it is ignored"
                ),
                &extra.pointer,
            );
        }
        let fields = parameters
            .iter()
            .filter(|parameter| parameter.location == BodyLocation::FormData)
            .collect::<Vec<_>>();
        let consumes = self.effective_media(operation, pointer, "consumes");
        let to = append_pointer(pointer, "requestBody");
        if let Some(body) = body {
            if let Some(first) = fields.first() {
                self.push_swagger_diagnostic(
                    CODE_SWAGGER_BODY_AND_FORM,
                    Severity::Error,
                    "body and form parameters cannot exist together for the same operation; the formData parameters are ignored".to_owned(),
                    &first.pointer,
                );
            }
            let placements = self.shared_schema_media(
                consumes.as_ref(),
                Direction::Request,
                JSON,
                body.parameter.get("schema"),
            );
            // A path-level body names the request body of the first operation that keeps it.
            self.forward.insert_first(body.pointer.clone(), to.clone());
            return Some(self.body_request_body(body, &placements, &to));
        }
        if fields.is_empty() {
            return None;
        }
        Some(self.form_request_body(&fields, consumes.as_ref(), pointer, &to))
    }

    /// Converts a body parameter into the Request Body written at `to` (M6): `description`, `required` and `x-` keys are kept in order, `content` stands where `schema` did, and `name` and `in` are dropped.
    fn body_request_body(
        &mut self,
        body: &RequestBodyParameter<'doc>,
        placements: &[MediaPlacement<'doc>],
        to: &str,
    ) -> Value {
        self.reverse
            .insert(to.to_owned(), body.pointer.clone(), Mode::Ancestor);
        let schema = body.parameter.get("schema");
        let schema_from = append_pointer(&body.origin, "schema");
        let content_to = append_pointer(to, "content");
        let mut converted = Map::with_capacity(body.parameter.len());
        for (key, value) in body.parameter {
            match key.as_str() {
                "description" | "required" => {
                    converted.insert(key.clone(), value.clone());
                }
                "schema" => {
                    let content =
                        self.shared_content(placements, schema, &schema_from, &content_to);
                    converted.insert("content".to_owned(), content);
                }
                key if key.starts_with("x-") => {
                    converted.insert(key.to_owned(), value.clone());
                }
                // `name` and `in` have no Request Body field, and nothing else is a Swagger 2.0 body parameter field.
                _ => {}
            }
        }
        if schema.is_none() {
            // A body parameter must have a schema (`2.0#parameterSchema`); without one each media takes any value.
            self.push_swagger_diagnostic(
                CODE_SHAPE,
                Severity::Error,
                format!(
                    "body parameter '{}' has no 'schema'; Swagger 2.0 requires one, so the body accepts any value",
                    parameter_name(body.parameter)
                ),
                &body.origin,
            );
            let content = self.shared_content(placements, None, &schema_from, &content_to);
            converted.insert("content".to_owned(), content);
        }
        Value::Object(converted)
    }

    /// Converts formData parameters into one form Request Body written at `to` (M10-M12, M16, M17).
    fn form_request_body(
        &mut self,
        parameters: &[&RequestBodyParameter<'doc>],
        consumes: Option<&MediaList<'doc>>,
        operation_pointer: &str,
        to: &str,
    ) -> Value {
        self.reverse
            .insert(to.to_owned(), operation_pointer.to_owned(), Mode::Ancestor);
        self.check_media_list(consumes, Direction::Request);
        let entries = media_entries(consumes);
        let (media, defaulted) = form_media_list(&entries, parameters);
        if let (true, false, Some(list), Some((default, _))) =
            (defaulted, entries.is_empty(), consumes, media.first())
        {
            self.push_swagger_diagnostic(
                CODE_SWAGGER_FORM_MEDIA,
                Severity::Warning,
                format!(
                    "formData parameters need 'consumes' to list multipart/form-data or application/x-www-form-urlencoded; the body is sent as {default}"
                ),
                &list.pointer,
            );
        }
        let fields = parameters
            .iter()
            .map(|parameter| self.form_field(parameter))
            .collect::<Vec<_>>();
        let content_to = append_pointer(to, "content");
        for field in &fields {
            // The first form media whose property keeps the field's keywords, as its references move there, else the first form media; the list always names one.
            let (name, _) = media
                .iter()
                .find(|(_, form)| !read_as_string(field.parameter.parameter, *form))
                .unwrap_or(&media[0]);
            let mut property = append_pointer(&content_to, name);
            push_pointer_token(&mut property, "schema");
            push_pointer_token(&mut property, "properties");
            push_pointer_token(&mut property, field.name);
            self.forward
                .insert_first(field.parameter.pointer.clone(), property);
        }
        let mut content = Map::with_capacity(media.len());
        for (name, form) in media {
            let mut media_to = append_pointer(&content_to, name);
            let media_object = self.form_media_object(&fields, name, form, &mut media_to);
            content.insert(name.to_owned(), media_object);
        }
        let mut converted = Map::with_capacity(2);
        converted.insert("content".to_owned(), Value::Object(content));
        if fields
            .iter()
            .any(|field| is_required(field.parameter.parameter))
        {
            converted.insert("required".to_owned(), Value::Bool(true));
        }
        Value::Object(converted)
    }

    /// Reads a formData parameter's name and checks its `collectionFormat` once (M19, M18).
    fn form_field<'body>(
        &mut self,
        parameter: &'body RequestBodyParameter<'doc>,
    ) -> FormField<'body, 'doc> {
        let object = parameter.parameter;
        let array = object.get("type").and_then(Value::as_str) == Some("array");
        let name = parameter_name(object);
        let (format, nested) = if array {
            let format =
                self.collection_format(object, &parameter.origin, CollectionOwner::FormData);
            let nested = self
                .nested_collection_format(object, &parameter.origin)
                .map(|(pointer, _)| pointer);
            if let Some(pointer) = &nested {
                self.push_swagger_diagnostic(
                    CODE_SWAGGER_COLLECTION_FORMAT,
                    Severity::Warning,
                    format!(
                        "parameter '{name}' nests a collectionFormat inside items, which OpenAPI 3.0 cannot express; it becomes a string the caller serializes"
                    ),
                    pointer,
                );
            }
            (Some(format), nested.is_some())
        } else {
            self.check_unused_collection_formats(
                object,
                &parameter.origin,
                CollectionOwner::FormData,
            );
            (None, false)
        };
        FormField {
            parameter,
            name,
            format,
            nested,
        }
    }

    /// The Media Type Object of one form media at the 3.0 pointer `to`: a `type: object` schema with one property per field, and an `encoding` entry per urlencoded array field.
    fn form_media_object(
        &mut self,
        fields: &[FormField<'_, 'doc>],
        media: &str,
        form: FormMedia,
        to: &mut String,
    ) -> Value {
        let file = match form {
            FormMedia::Multipart => FileFormat::Binary,
            FormMedia::Urlencoded => FileFormat::Byte,
        };
        let length = to.len();
        push_pointer_token(to, "schema");
        let schema_to = to.clone();
        to.truncate(length);
        let mut properties = Map::with_capacity(fields.len());
        let mut required = Vec::new();
        let mut encoding = Map::new();
        for field in fields {
            let origin = &field.parameter.origin;
            let mut property_to = append_pointer(&schema_to, "properties");
            push_pointer_token(&mut property_to, field.name);
            let serialization = self.field_serialization(field, media, form);
            let property = match serialization {
                FieldSerialization::Caller => {
                    self.caller_serialized(field.parameter.parameter, origin, &property_to)
                }
                FieldSerialization::Plain | FieldSerialization::Encoding(..) => {
                    self.field_schema(field.parameter.parameter, origin, &property_to, file)
                }
            };
            self.reverse
                .insert(property_to, origin.clone(), Mode::Prefix);
            if let FieldSerialization::Encoding(style, explode) = serialization {
                let mut entry = Map::with_capacity(2);
                entry.insert("style".to_owned(), Value::String(style.to_owned()));
                entry.insert("explode".to_owned(), Value::Bool(explode));
                encoding.insert(field.name.to_owned(), Value::Object(entry));
                let mut encoding_to = append_pointer(to, "encoding");
                push_pointer_token(&mut encoding_to, field.name);
                let encoding_from = if field.parameter.parameter.contains_key("collectionFormat") {
                    append_pointer(origin, "collectionFormat")
                } else {
                    origin.clone()
                };
                self.reverse
                    .insert(encoding_to, encoding_from, Mode::Ancestor);
            }
            properties.insert(field.name.to_owned(), property);
            if is_required(field.parameter.parameter) {
                if required.is_empty() {
                    self.reverse.insert(
                        append_pointer(&schema_to, "required"),
                        append_pointer(origin, "required"),
                        Mode::Ancestor,
                    );
                }
                required.push(Value::String(field.name.to_owned()));
            }
        }
        let mut schema = Map::with_capacity(3);
        schema.insert("type".to_owned(), Value::String("object".to_owned()));
        schema.insert("properties".to_owned(), Value::Object(properties));
        if !required.is_empty() {
            schema.insert("required".to_owned(), Value::Array(required));
        }
        let mut media_object = Map::with_capacity(2);
        media_object.insert("schema".to_owned(), Value::Object(schema));
        if !encoding.is_empty() {
            media_object.insert("encoding".to_owned(), Value::Object(encoding));
        }
        Value::Object(media_object)
    }

    /// How a form field is sent in one form media, reporting a `collectionFormat` that media cannot express (OASTS2311).
    fn field_serialization(
        &mut self,
        field: &FormField<'_, 'doc>,
        media: &str,
        form: FormMedia,
    ) -> FieldSerialization {
        let Some(format) = field.format else {
            return FieldSerialization::Plain;
        };
        let serialization = match (form, format) {
            (FormMedia::Multipart, CollectionFormat::Multi) => Some(FieldSerialization::Plain),
            (FormMedia::Multipart, _) => None,
            (FormMedia::Urlencoded, format) => format
                .query_style()
                .map(|(style, explode)| FieldSerialization::Encoding(style, explode)),
        };
        let Some(serialization) = serialization else {
            // `csv` is the default of a field that writes no `collectionFormat`, which then has no node of its own.
            let origin = &field.parameter.origin;
            let at = if field.parameter.parameter.contains_key("collectionFormat") {
                append_pointer(origin, "collectionFormat")
            } else {
                origin.clone()
            };
            self.push_swagger_diagnostic(
                CODE_SWAGGER_COLLECTION_FORMAT,
                Severity::Warning,
                format!(
                    "form field '{}' uses collectionFormat '{}', which OpenAPI 3.0 cannot express in {media}; it becomes a string the caller serializes",
                    field.name,
                    format.name()
                ),
                &at,
            );
            return FieldSerialization::Caller;
        };
        if field.nested {
            FieldSerialization::Caller
        } else {
            serialization
        }
    }

    /// The property schema of a form field read at `from` (M10): its type keywords (M22), `description`, `x-example` as `example` (M39) and other `x-` keys, in their 2.0 order.
    fn field_schema(
        &mut self,
        parameter: &Map<String, Value>,
        from: &str,
        to: &str,
        file: FileFormat,
    ) -> Value {
        let mut source = Map::with_capacity(parameter.len());
        for (key, value) in parameter {
            match key.as_str() {
                "items" => {
                    source.insert(key.clone(), without_collection_formats(value));
                }
                "x-example" => {
                    source.insert("example".to_owned(), value.clone());
                    self.reverse.insert(
                        append_pointer(to, "example"),
                        append_pointer(from, "x-example"),
                        Mode::Ancestor,
                    );
                }
                key if moves_into_schema(key) || key == "description" || key.starts_with("x-") => {
                    source.insert(key.to_owned(), value.clone());
                }
                _ => {}
            }
        }
        self.schema(&Value::Object(source), from, to, file)
    }

    /// The property of a form field read at `from` that the caller serializes, written at `to`: `type: string` where `type` stood, `x-nullable: true` as `nullable` (M38), and `description` and the `x-` keys that do not describe the array form.
    fn caller_serialized(&mut self, parameter: &Map<String, Value>, from: &str, to: &str) -> Value {
        let mut property = Map::with_capacity(parameter.len());
        for (key, value) in parameter {
            match key.as_str() {
                "type" => {
                    property.insert(key.clone(), Value::String("string".to_owned()));
                }
                "x-nullable" => {
                    if value.as_bool() == Some(true) {
                        property.insert("nullable".to_owned(), Value::Bool(true));
                        self.reverse.insert(
                            append_pointer(to, "nullable"),
                            append_pointer(from, "x-nullable"),
                            Mode::Ancestor,
                        );
                    }
                }
                "x-example" => {}
                key if key == "description" || key.starts_with("x-") => {
                    property.insert(key.to_owned(), value.clone());
                }
                _ => {}
            }
        }
        Value::Object(property)
    }
}

fn string_schema() -> Value {
    let mut schema = Map::with_capacity(1);
    schema.insert("type".to_owned(), Value::String("string".to_owned()));
    Value::Object(schema)
}

/// The 2.0 pointers of the schemas of the body parameters written in place in a list.
fn body_schemas<'list>(
    parameters: &'list [RequestBodyParameter<'_>],
) -> impl Iterator<Item = String> + 'list {
    parameters
        .iter()
        .filter(|parameter| {
            parameter.location == BodyLocation::Body
                && parameter.origin == parameter.pointer
                && parameter.parameter.contains_key("schema")
        })
        .map(|parameter| append_pointer(&parameter.pointer, "schema"))
}

/// Whether a root parameter is written as a body parameter itself, not through a `$ref`.
fn is_direct_body(entry: &Value) -> bool {
    entry.get("in").and_then(Value::as_str) == Some("body") && entry.get("$ref").is_none()
}

pub(super) fn push_content_schema(pointer: &mut String, media: &str) {
    push_pointer_token(pointer, "content");
    push_pointer_token(pointer, media);
    push_pointer_token(pointer, "schema");
}

fn parameter_name(parameter: &Map<String, Value>) -> &str {
    parameter
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn is_required(parameter: &Map<String, Value>) -> bool {
    parameter.get("required").and_then(Value::as_bool) == Some(true)
}

#[cfg(test)]
mod tests;
