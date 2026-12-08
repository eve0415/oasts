//! Swagger 2.0 Responses, Response and Header Objects (`2.0#responses-object`, `2.0#response-object`, `2.0#header-object`) become their OpenAPI 3.0 forms (`3.0.4#response-object`): a response `schema` becomes one `content` entry per `produces` media, and a header's type keywords become its `schema`.

use std::collections::BTreeSet;

use serde_json::{Map, Value};

use super::body::{
    Direction, MediaPlacement, Placement, canonical_essence, first_shared, media_entries,
    place_shared_schema, push_content_schema,
};
use super::parameters::{
    CollectionFormat, CollectionOwner, is_method, moves_into_schema, nests_collection_format,
    reference_object, schema_keywords, written_collection_format,
};
use super::paths::MediaList;
use super::pointer_map::Mode;
use super::references::missing_target;
use super::schema::{FileFormat, single_type};
use super::{CODE_SWAGGER_COLLECTION_FORMAT, Converter};
use crate::diag::Severity;
use crate::loader::{append_pointer, push_pointer_token};
use crate::media::{is_json, is_xml};

const JSON: &str = "application/json";
/// The media of a file response whose `produces` names no media but JSON-family and XML ones (D5).
const OCTET_STREAM: &str = "application/octet-stream";

/// The response a reference chain ends at: the last reference, as written, the escaped 2.0 pointer it names, and the Response Object there.
type ResolvedResponse<'doc> = (&'doc str, String, &'doc Map<String, Value>);

/// Whether converting a response reports what the media rule omits or retypes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MediaWarnings {
    /// An operation's response, whose media the operation sends.
    Report,
    /// A root response component: the target of references from other documents, while each use in this document is inlined and reports there.
    Silent,
}

impl<'doc> Converter<'doc> {
    /// Registers the references into response schemas, which move under a `content` key, before anything is walked, since any schema may refer to them.
    ///
    /// A root response's schema moves into `components.responses` keyed by the root `produces` (M29), and an operation's response schema into that response's `content`.
    pub(crate) fn register_response_references(&mut self) {
        let root = self.root;
        let produces = root_produces(root);
        if let Some(Value::Object(responses)) = root.get("responses") {
            for (name, entry) in responses {
                if entry.get("$ref").is_none() {
                    self.register_header_references(
                        entry,
                        &append_pointer("/responses", name),
                        &append_pointer("/components/responses", name),
                    );
                }
                if let Some(schema) = direct_schema(entry)
                    && let Some(media) = first_shared(&self.response_media(
                        produces.as_ref(),
                        schema,
                        MediaWarnings::Silent,
                    ))
                {
                    let from = append_pointer(&append_pointer("/responses", name), "schema");
                    let mut to = append_pointer("/components/responses", name);
                    push_content_schema(&mut to, media);
                    self.register_reference(from, to);
                }
            }
        }
        let Some(Value::Object(paths)) = root.get("paths") else {
            return;
        };
        for (template, item) in paths {
            let Value::Object(item) = item else {
                continue;
            };
            if template.starts_with("x-") {
                continue;
            }
            let item_pointer = append_pointer("/paths", template);
            for (method, operation) in item {
                let (true, Value::Object(operation)) = (is_method(method), operation) else {
                    continue;
                };
                let Some(Value::Object(responses)) = operation.get("responses") else {
                    continue;
                };
                let pointer = append_pointer(&item_pointer, method);
                let produces = self.effective_media(operation, &pointer, "produces");
                let responses_pointer = append_pointer(&pointer, "responses");
                for (code, entry) in responses {
                    if code.starts_with("x-") || entry.get("$ref").is_some() {
                        continue;
                    }
                    let at = append_pointer(&responses_pointer, code);
                    self.register_header_references(entry, &at, &at);
                    if let Some(schema) = direct_schema(entry)
                        && let Some(media) = first_shared(&self.response_media(
                            produces.as_ref(),
                            schema,
                            MediaWarnings::Silent,
                        ))
                    {
                        let from = append_pointer(&at, "schema");
                        let mut to = at;
                        push_content_schema(&mut to, media);
                        self.register_reference(from, to);
                    }
                }
            }
        }
    }

    /// Registers the references into the type keywords of a response's headers, read at the 2.0 pointer `from` and written at `to`, which move into each header's `schema` (M32), or under `content/text~1plain/schema` for a header read as a string.
    fn register_header_references(&mut self, response: &Value, from: &str, to: &str) {
        let Some(Value::Object(headers)) = response.get("headers") else {
            return;
        };
        for (name, header) in headers {
            let Value::Object(header) = header else {
                continue;
            };
            let header_from = append_pointer(&append_pointer(from, "headers"), name);
            let mut schema_to = append_pointer(&append_pointer(to, "headers"), name);
            if header_read_as_string(header) {
                push_pointer_token(&mut schema_to, "content");
                push_pointer_token(&mut schema_to, "text/plain");
            }
            push_pointer_token(&mut schema_to, "schema");
            for key in schema_keywords(header) {
                self.register_reference(
                    append_pointer(&header_from, key),
                    append_pointer(&schema_to, key),
                );
            }
        }
    }

    /// Converts the root `responses` map into `components.responses` (M29), keyed by the root `produces`.
    pub(crate) fn root_responses(&mut self, responses: &'doc Value) -> Value {
        let Value::Object(responses) = responses else {
            // Not a map of responses: left for the parser to report.
            return responses.clone();
        };
        let produces = root_produces(self.root);
        let mut converted = Map::with_capacity(responses.len());
        for (name, entry) in responses {
            if direct_schema(entry).is_some() {
                // Read by no operation when every use of the root responses is inlined with its own media.
                self.check_media_list(produces.as_ref(), Direction::Response);
            }
            let from = append_pointer("/responses", name);
            let to = append_pointer("/components/responses", name);
            if let Some(response) =
                self.response_entry(entry, &from, &to, produces.as_ref(), MediaWarnings::Silent)
            {
                converted.insert(name.clone(), response);
            }
        }
        Value::Object(converted)
    }

    /// Converts an operation's `responses` map, read and written at `pointer/responses`, with the operation's effective `produces` (M5); `x-` members are copied (M57).
    pub(crate) fn responses(
        &mut self,
        operation: &'doc Map<String, Value>,
        pointer: &str,
        responses: &'doc Value,
    ) -> Value {
        let Value::Object(responses) = responses else {
            return responses.clone();
        };
        let produces = self.effective_media(operation, pointer, "produces");
        let mut at = append_pointer(pointer, "responses");
        let mut converted = Map::with_capacity(responses.len());
        for (code, entry) in responses {
            let response = if code.starts_with("x-") {
                Some(entry.clone())
            } else {
                let length = at.len();
                push_pointer_token(&mut at, code);
                let response =
                    self.response_entry(entry, &at, &at, produces.as_ref(), MediaWarnings::Report);
                at.truncate(length);
                response
            };
            if let Some(response) = response {
                converted.insert(code.clone(), response);
            }
        }
        Value::Object(converted)
    }

    /// Converts one entry of a responses map, read at the 2.0 pointer `from` and written at `to`: a Response Object, or a reference to one; `None` drops the entry.
    ///
    /// A reference to a response with a `schema` is inlined with the media of the referring site (M29), since its `content` depends on them, and maps back to the response it names; any other reference is kept, `#/responses/X` naming its component.
    /// A chain through a reference to nothing names no response, and the reference, left in place, could resolve against the converted tree to another node, so it is reported and the entry dropped.
    fn response_entry(
        &mut self,
        entry: &'doc Value,
        from: &str,
        to: &str,
        produces: Option<&MediaList<'doc>>,
        warnings: MediaWarnings,
    ) -> Option<Value> {
        let Value::Object(object) = entry else {
            return Some(entry.clone());
        };
        let Some(Value::String(reference)) = object.get("$ref") else {
            return Some(self.response(object, from, to, produces, warnings));
        };
        // A 2.0 reference has no field beside `$ref`, so nothing else is kept.
        Some(match self.resolve_response(reference) {
            Ok((_, target, response)) if response.contains_key("schema") => {
                self.reverse
                    .insert(to.to_owned(), target.clone(), Mode::Prefix);
                self.response(response, &target, to, produces, warnings)
            }
            // A chain through other nodes is shortened to its last reference, which the converted tree still resolves.
            Ok((last, _, _)) => reference_object(
                self.response_reference(last)
                    .unwrap_or_else(|| last.to_owned()),
            ),
            Err(Some(missing)) => {
                self.report_missing_target(missing);
                return None;
            }
            Err(None) => reference_object(
                self.response_reference(reference)
                    .unwrap_or_else(|| reference.clone()),
            ),
        })
    }

    /// The response a same-document reference names past every further `$ref`, with the last reference and the escaped 2.0 pointer it names.
    ///
    /// It fails with the reference, as written, whose target the 2.0 document lacks, or with `None` for a value that is not an object, a reference cycle, or a reference that is not a JSON Pointer into this document.
    fn resolve_response(
        &self,
        reference: &'doc str,
    ) -> Result<ResolvedResponse<'doc>, Option<&'doc str>> {
        let mut seen = BTreeSet::new();
        let mut last = reference;
        let (mut pointer, mut node) = self.response_hop(reference)?;
        while seen.insert(pointer.clone()) {
            let Some(Value::String(next)) = node.get("$ref") else {
                return node
                    .as_object()
                    .map(|response| (last, pointer, response))
                    .ok_or(None);
            };
            last = next;
            (pointer, node) = self.response_hop(next)?;
        }
        Err(None)
    }

    /// One hop of a response chain, as [`Converter::resolve_response`] fails it.
    fn response_hop(
        &self,
        reference: &'doc str,
    ) -> Result<(String, &'doc Value), Option<&'doc str>> {
        self.local_reference(reference).ok_or_else(|| {
            missing_target(self.root, reference)
                .is_some()
                .then_some(reference)
        })
    }

    /// `#/responses/X` rewritten to the component it became, or `None` for any other reference, whose target keeps its pointer.
    fn response_reference(&self, reference: &str) -> Option<String> {
        let (target, _) = self.local_reference(reference)?;
        let name = target.strip_prefix("/responses/")?;
        if name.contains('/') {
            return None;
        }
        // The fragment keeps its bytes as written, escapes and percent-encoding included.
        reference
            .strip_prefix('#')
            .map(|fragment| format!("#/components{fragment}"))
    }

    /// Converts a Response Object read at the 2.0 pointer `from` into the one written at `to` (M30-M33): `content` stands where `schema` did, each header takes a schema, `examples` move into `content`, and `description` and `x-` keys are copied in order.
    fn response(
        &mut self,
        response: &'doc Map<String, Value>,
        from: &str,
        to: &str,
        produces: Option<&MediaList<'doc>>,
        warnings: MediaWarnings,
    ) -> Value {
        let mut converted = Map::with_capacity(response.len());
        for (key, value) in response {
            match key.as_str() {
                "schema" => {
                    let content =
                        self.response_content(response, value, from, to, produces, warnings);
                    converted.insert("content".to_owned(), content);
                }
                "headers" => {
                    let headers = self.headers(
                        value,
                        &append_pointer(from, "headers"),
                        &append_pointer(to, "headers"),
                    );
                    converted.insert(key.clone(), headers);
                }
                // Examples move beside the schema they illustrate, and without one they describe nothing (M33).
                // `content` is not a Swagger 2.0 field, and the converter writes its own.
                "examples" | "content" => {}
                _ => {
                    converted.insert(key.clone(), value.clone());
                }
            }
        }
        Value::Object(converted)
    }

    /// The `content` of a response with a schema: one Media Type Object per placed media, each with the example `examples` gives for that media (M33).
    fn response_content(
        &mut self,
        response: &'doc Map<String, Value>,
        schema: &'doc Value,
        from: &str,
        to: &str,
        produces: Option<&MediaList<'doc>>,
        warnings: MediaWarnings,
    ) -> Value {
        let placements = self.response_media(produces, schema, warnings);
        let content_to = append_pointer(to, "content");
        self.reverse
            .insert(content_to.clone(), from.to_owned(), Mode::Ancestor);
        let mut content = self.shared_content(
            &placements,
            Some(schema),
            &append_pointer(from, "schema"),
            &content_to,
        );
        if let (Value::Object(content), Some(Value::Object(examples))) =
            (&mut content, response.get("examples"))
        {
            let examples_from = append_pointer(from, "examples");
            for (media, object) in content.iter_mut() {
                if let (Some(example), Value::Object(object)) = (examples.get(media), object) {
                    object.insert("example".to_owned(), example.clone());
                    let mut example_to = append_pointer(&content_to, media);
                    push_pointer_token(&mut example_to, "example");
                    self.reverse.insert(
                        example_to,
                        append_pointer(&examples_from, media),
                        Mode::Prefix,
                    );
                }
            }
        }
        content
    }

    /// The media a response schema is written under (M30, M31, M7): one entry per effective `produces` media by the media rule, `application/json` when there are none, and a file response under its binary media.
    fn response_media(
        &mut self,
        produces: Option<&MediaList<'doc>>,
        schema: &'doc Value,
        warnings: MediaWarnings,
    ) -> Vec<MediaPlacement<'doc>> {
        if self.is_file_schema(schema) {
            return self.file_media(produces, warnings);
        }
        match warnings {
            MediaWarnings::Report => {
                self.shared_schema_media(produces, Direction::Response, JSON, Some(schema))
            }
            MediaWarnings::Silent => place_shared_schema(
                produces,
                Direction::Response,
                JSON,
                self.string_projecting(schema),
            ),
        }
    }

    /// Whether a response schema, past every same-document `$ref`, is `type: file`; only a response schema's root may be one (`2.0#responseSchema`).
    fn is_file_schema(&self, schema: &'doc Value) -> bool {
        self.resolved_schema(schema)
            .and_then(|schema| schema.get("type"))
            .and_then(single_type)
            == Some("file")
    }

    /// The media of a file response (M31): every effective `produces` media that is neither JSON-family nor XML, since a client decodes JSON and Oasts has no XML codec, or `application/octet-stream` alone when none is left.
    ///
    /// An XML media is reported as omitted only beside a media that keeps the file; otherwise the file takes a media the list does not name, and the XML is simply not used.
    fn file_media(
        &mut self,
        produces: Option<&MediaList<'doc>>,
        warnings: MediaWarnings,
    ) -> Vec<MediaPlacement<'doc>> {
        if warnings == MediaWarnings::Report {
            self.check_media_list(produces, Direction::Response);
        }
        let mut placements = Vec::new();
        let mut binary = false;
        for (media, pointer) in media_entries(produces) {
            let essence = canonical_essence(media);
            let placement = if is_xml(&essence) {
                Placement::Omitted
            } else if is_json(&essence) {
                continue;
            } else {
                binary = true;
                Placement::Shared
            };
            placements.push(MediaPlacement {
                media,
                pointer,
                placement,
            });
        }
        if !binary {
            return vec![MediaPlacement {
                media: OCTET_STREAM,
                pointer: String::new(),
                placement: Placement::Shared,
            }];
        }
        if warnings == MediaWarnings::Report {
            self.report_placements(&placements, Direction::Response);
        }
        placements
    }

    /// Converts a Headers Object read at `from` and written at `to`; every member is a header, since 2.0 defines no extensions here.
    fn headers(&mut self, headers: &'doc Value, from: &str, to: &str) -> Value {
        let Value::Object(headers) = headers else {
            return headers.clone();
        };
        let mut converted = Map::with_capacity(headers.len());
        for (name, header) in headers {
            let header = self.header(
                name,
                header,
                &append_pointer(from, name),
                &append_pointer(to, name),
            );
            converted.insert(name.clone(), header);
        }
        Value::Object(converted)
    }

    /// Converts a Header Object read at `from` into the one written at `to` (M32): the type keywords move into `schema` at the position of `type`, or of the first moved keyword when `type` is missing, and `description`, `x-` keys and `x-example` as `example` stay in order.
    ///
    /// An array whose `collectionFormat` is not `csv` becomes a `text/plain` string, since `simple` is the only header style.
    fn header(&mut self, name: &str, header: &'doc Value, from: &str, to: &str) -> Value {
        let Value::Object(header) = header else {
            return header.clone();
        };
        let caller_serialized = if header.get("type").and_then(Value::as_str) == Some("array") {
            self.header_serialized_by_caller(name, header, from)
        } else {
            self.check_unused_collection_formats(header, from, CollectionOwner::ResponseHeader);
            false
        };
        let schema_to = if caller_serialized {
            let content = append_pointer(to, "content");
            self.reverse
                .insert(content.clone(), from.to_owned(), Mode::Ancestor);
            let mut schema = append_pointer(&content, "text/plain");
            push_pointer_token(&mut schema, "schema");
            schema
        } else {
            append_pointer(to, "schema")
        };
        self.reverse
            .insert(schema_to.clone(), from.to_owned(), Mode::Prefix);
        let schema = self.parameter_schema(header, from, &schema_to, FileFormat::Binary);
        let mut schema = Some(if caller_serialized {
            let mut media = Map::with_capacity(1);
            media.insert("schema".to_owned(), schema);
            let mut content = Map::with_capacity(1);
            content.insert("text/plain".to_owned(), Value::Object(media));
            ("content", Value::Object(content))
        } else {
            ("schema", schema)
        });
        let anchor = if header.contains_key("type") {
            Some("type")
        } else {
            header
                .keys()
                .map(String::as_str)
                .find(|key| moves_into_schema(key))
        };
        let mut converted = Map::with_capacity(header.len());
        for (key, value) in header {
            match key.as_str() {
                key if Some(key) == anchor => {
                    converted.extend(
                        schema
                            .take()
                            .map(|(name, schema)| (name.to_owned(), schema)),
                    );
                }
                key if moves_into_schema(key) => {}
                "x-example" => {
                    converted.insert("example".to_owned(), value.clone());
                    self.reverse.insert(
                        append_pointer(to, "example"),
                        append_pointer(from, "x-example"),
                        Mode::Ancestor,
                    );
                }
                // `csv` is the `simple` style every 3.0 header has; the rest are not Swagger 2.0 Header fields, and a 2.0 header is never required.
                "collectionFormat" | "required" | "schema" | "content" | "style" | "explode"
                | "example" => {}
                _ => {
                    converted.insert(key.clone(), value.clone());
                }
            }
        }
        Value::Object(converted)
    }

    /// Whether an array header is a string the client reads as is: its `collectionFormat`, or one nested in its items, is not `csv` (OASTS2311); an invalid value is reported and read as `csv` (M19).
    fn header_serialized_by_caller(
        &mut self,
        name: &str,
        header: &Map<String, Value>,
        from: &str,
    ) -> bool {
        let format = self.collection_format(header, from, CollectionOwner::ResponseHeader);
        let nested = self.nested_collection_format(header, from);
        let own = format != CollectionFormat::Csv;
        if own {
            self.push_swagger_diagnostic(
                CODE_SWAGGER_COLLECTION_FORMAT,
                Severity::Warning,
                format!(
                    "response header '{name}' uses collectionFormat '{}', which OpenAPI 3.0 cannot express; it is read as a string",
                    format.name()
                ),
                &append_pointer(from, "collectionFormat"),
            );
        }
        if let Some((pointer, _)) = &nested {
            self.push_swagger_diagnostic(
                CODE_SWAGGER_COLLECTION_FORMAT,
                Severity::Warning,
                format!(
                    "response header '{name}' nests a collectionFormat inside items, which OpenAPI 3.0 cannot express; it is read as a string"
                ),
                pointer,
            );
        }
        own || nested.is_some()
    }
}

/// Whether an array header is read as a string, decided without reporting anything, as [`Converter::header_serialized_by_caller`] decides it: its own `collectionFormat`, an invalid one read as `csv`, or one nested in its items, is not `csv`.
fn header_read_as_string(header: &Map<String, Value>) -> bool {
    header.get("type").and_then(Value::as_str) == Some("array")
        && (written_collection_format(header, CollectionOwner::ResponseHeader)
            .is_some_and(|format| format != CollectionFormat::Csv)
            || nests_collection_format(header))
}

/// The root `produces`, which root response components are keyed by.
fn root_produces(root: &Map<String, Value>) -> Option<MediaList<'_>> {
    root.get("produces").map(|media| MediaList {
        media,
        pointer: "/produces".to_owned(),
    })
}

/// The schema of a response written in place, not through a `$ref`.
fn direct_schema(entry: &Value) -> Option<&Value> {
    if entry.get("$ref").is_some() {
        return None;
    }
    entry.get("schema")
}

#[cfg(test)]
mod tests;
