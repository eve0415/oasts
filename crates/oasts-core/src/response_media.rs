//! Response media classification shared by artifacts that read or write response bodies.

use crate::diag::{Diagnostic, DiagnosticSink, Severity};
use crate::ir::{MediaType, Operation, ResponseStatus, SchemaNode, Sequence, SourceRef, SseData};
use crate::media::{is_json, is_xml};

/// OpenAPI 3.2 array-modelled `multipart/form-data` response whose item schema names no part, which keeps its by-name decoding.
pub(crate) const CODE_ARRAY_FORM_DATA_RESPONSE_DECODED_BY_NAME: &str = "OASTS5207";

/// Who names the part of a caller-named slot of `multipart/form-data`: the caller of a request body, the server of a response.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FormDataNamer {
    Caller,
    Server,
}

impl FormDataNamer {
    fn noun(self) -> &'static str {
        match self {
            Self::Caller => "caller",
            Self::Server => "server",
        }
    }
}

/// The rule an item schema of array-modelled `multipart/form-data` must meet to name its part, as the diagnostics for an item that does not state it.
/// `rest` adds what only the items past `prefixItems` may be.
pub(crate) fn array_form_data_rule(namer: FormDataNamer, rest: bool) -> String {
    format!(
        "needs each item schema to name its part, as an object with exactly one property, which names the part, or as an object with no properties, an additionalProperties schema (not true) and maxProperties: 1, which lets the {} name it{}",
        namer.noun(),
        if rest {
            ", and the items past prefixItems may instead constrain nothing (items: {})"
        } else {
            ""
        }
    )
}

/// The rule the item schema of `multipart/form-data` streamed by `itemSchema` must meet to name each part.
pub(crate) fn stream_form_data_rule(namer: FormDataNamer) -> String {
    format!(
        "needs its item schema to name each part: an object with exactly one property names it, since the property name of each item populates its part's Content-Disposition name (OpenAPI 3.2 §4.14.5.3), and an item schema that constrains nothing ({{}}) or an object with no properties, an additionalProperties schema (not true) and maxProperties: 1 lets the {} name it",
        namer.noun()
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResponseMediaKind {
    /// A streaming branch, decoded at the runtime per item or per chunk rather than buffered.
    Streaming(StreamKind),
    Json,
    Xml,
    Multipart,
    /// An OpenAPI 3.2 multipart media type decoded by position (§4.14.5.2): its array schema orders the parts, `multipart/form-data` included when its array schema names every part (§4.14.5.3).
    MultipartPositional,
    MultipartUnnamed,
    Text,
    Binary,
}

impl ResponseMediaKind {
    pub(crate) fn is_streaming(self) -> bool {
        self.stream().is_some()
    }

    /// The streaming family, or `None` for a buffered decoder.
    pub(crate) fn stream(self) -> Option<StreamKind> {
        match self {
            Self::Streaming(kind) => Some(kind),
            Self::Json
            | Self::Xml
            | Self::Multipart
            | Self::MultipartPositional
            | Self::MultipartUnnamed
            | Self::Text
            | Self::Binary => None,
        }
    }
}

/// Which streaming family a media entry belongs to. Kept apart from `ResponseMediaKind` because a
/// request body needs the same question answered and never goes through the response classifier.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StreamKind {
    /// An OpenAPI 3.0/3.1 `text/event-stream`: framed events, each event's `data` field JSON-decoded against the declared schema, and as a request body the caller's own bytes.
    Sse,
    /// An OpenAPI 3.2 sequential media type, whose declared schema describes each item.
    Sequence(SequenceKind),
    /// A streaming-marked media type that is neither: opaque bytes, permanently schema-unchecked.
    Raw,
}

/// The framing of an OpenAPI 3.2 sequential media type, as the emitted code reads and writes it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SequenceKind {
    /// One JSON value per line.
    JsonLines,
    /// RFC 7464 JSON text sequences.
    JsonSeq,
    /// Server-sent events whose `data` is JSON-decoded: the schema describes the decoded `data`, and the event envelope is checked on its own.
    SseJson,
    /// Server-sent events whose `data` stays text: the schema describes the whole event object, and `typed` says whether one was declared at all.
    SseText { typed: bool },
    /// The parts of an OpenAPI 3.2 multipart body streamed by `itemSchema` (§4.14.3.1.1, §4.15.4.8): the schema describes each part.
    Multipart,
}

impl SequenceKind {
    /// The runtime's framing literal for a JSON sequence, or `None` for server-sent events.
    pub(crate) fn json_framing(self) -> Option<&'static str> {
        match self {
            Self::JsonLines => Some("json-lines"),
            Self::JsonSeq => Some("json-seq"),
            Self::SseJson | Self::SseText { .. } | Self::Multipart => None,
        }
    }
}

impl StreamKind {
    /// Whether each streamed unit is a value the declared schema describes, checked and converted one at a time; only a raw stream carries none.
    pub(crate) fn checks_items(self) -> bool {
        match self {
            Self::Sse | Self::Sequence(_) => true,
            Self::Raw => false,
        }
    }

    /// Whether each item is produced by `JSON.parse`, which cannot preserve an integer beyond the safe range.
    pub(crate) fn parses_json(self) -> bool {
        match self {
            Self::Sse
            | Self::Sequence(
                SequenceKind::JsonLines | SequenceKind::JsonSeq | SequenceKind::SseJson,
            ) => true,
            Self::Sequence(SequenceKind::SseText { .. } | SequenceKind::Multipart) | Self::Raw => {
                false
            }
        }
    }

    /// Whether this stream's rendered type names `SseEvent` in the given direction. An OpenAPI 3.0/3.1 request stream is bytes, and a declared text-data event renders its own schema instead.
    pub(crate) fn names_sse_event(self, request: bool) -> bool {
        match self {
            Self::Sse => !request,
            Self::Sequence(SequenceKind::SseJson | SequenceKind::SseText { typed: false }) => true,
            Self::Sequence(
                SequenceKind::JsonLines
                | SequenceKind::JsonSeq
                | SequenceKind::SseText { typed: true }
                | SequenceKind::Multipart,
            )
            | Self::Raw => false,
        }
    }

    /// The word a per-item pipeline and its codec pair are named with: an event for server-sent events, a part for a multipart stream, an item for a JSON sequence.
    pub(crate) fn item_noun(self) -> &'static str {
        match self {
            Self::Sse | Self::Sequence(SequenceKind::SseJson | SequenceKind::SseText { .. }) => {
                "Event"
            }
            Self::Sequence(SequenceKind::Multipart) => "Part",
            Self::Sequence(SequenceKind::JsonLines | SequenceKind::JsonSeq) | Self::Raw => "Item",
        }
    }
}

/// Whether this entry's declared schema describes a whole JSON value the client will hold — the
/// question every schema-consuming emitter is really asking when it tests for JSON.
///
/// A streaming-marked JSON media is the case that separates the two: it is `+json` by essence, but
/// its payload is a byte stream, so a validator built from its schema would be handed a
/// `ReadableStream` and a transform would be asked to convert one. Both are wrong, and both look
/// right to a bare essence test.
pub(crate) fn media_carries_json_value(media: &MediaType) -> bool {
    is_json(&media.essence) && media_stream_kind(media).is_none()
}

/// Whether this entry declares a schema a validator can be built from.
/// Two shapes qualify: a JSON value the client holds whole, and a stream of items, whose schema describes each event's decoded `data` or each sequence item and so is checked once per item rather than once per body.
/// A multipart stream qualifies only where its parts are checked at all (`multipart_item_checked`), and a raw stream has no schema position at all, which is what the unchecked-data policy reports.
pub(crate) fn media_has_validatable_schema(
    media: &MediaType,
    checks: &impl MultipartItemChecks,
) -> bool {
    media_carries_json_value(media)
        || match media_stream_kind(media) {
            Some(StreamKind::Sequence(SequenceKind::Multipart)) => {
                checks.multipart_item_checked(media)
            }
            stream => stream.is_some_and(StreamKind::checks_items),
        }
}

/// Answers `multipart_item_checked` for one OpenAPI 3.2 multipart stream, so the client, validators, Zod and types artifacts agree on which streams check their parts.
pub(crate) trait MultipartItemChecks {
    /// Whether each part of an OpenAPI 3.2 multipart stream (`itemSchema`) is checked against the item schema: only when every media type the part may carry is JSON or `text/*`, its Encoding Object's `contentType` or else the default one of its value (§4.15.1.1), since a part carried as bytes decodes to a `Uint8Array` the item schema does not describe.
    fn multipart_item_checked(&self, media: &MediaType) -> bool;
}

/// An OpenAPI 3.2 sequential media type is decided by the framing the parser derived from its essence.
/// Before 3.2, `text/event-stream` is SSE whether or not it carries the mark, and the mark makes anything else an opaque byte stream.
/// Refusal is not this function's job — the callers that can refuse a media class do so before asking.
pub(crate) fn media_stream_kind(media: &MediaType) -> Option<StreamKind> {
    match &media.sequence {
        Some(Sequence::JsonLines) => Some(StreamKind::Sequence(SequenceKind::JsonLines)),
        Some(Sequence::JsonSeq) => Some(StreamKind::Sequence(SequenceKind::JsonSeq)),
        Some(Sequence::EventStream(SseData::Json { .. })) => {
            Some(StreamKind::Sequence(SequenceKind::SseJson))
        }
        Some(Sequence::EventStream(SseData::Text)) => {
            Some(StreamKind::Sequence(SequenceKind::SseText {
                typed: media.schema_present,
            }))
        }
        Some(Sequence::Multipart) => Some(StreamKind::Sequence(SequenceKind::Multipart)),
        None => legacy_stream_kind(&media.essence, media.streaming_marked),
    }
}

fn legacy_stream_kind(essence: &str, streaming_marked: bool) -> Option<StreamKind> {
    if essence == "text/event-stream" {
        Some(StreamKind::Sse)
    } else if streaming_marked {
        Some(StreamKind::Raw)
    } else {
        None
    }
}

/// The envelope an OpenAPI 3.2 JSON-data event is checked against before its `data` is decoded, or `None` for every other media.
pub(crate) fn sse_envelope(media: &MediaType) -> Option<&SchemaNode> {
    match &media.sequence {
        Some(Sequence::EventStream(SseData::Json { envelope })) => Some(envelope),
        Some(
            Sequence::JsonLines
            | Sequence::JsonSeq
            | Sequence::EventStream(SseData::Text)
            | Sequence::Multipart,
        )
        | None => None,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ResponseSchemaProjection {
    StringWithOptionalNull,
    IncludesString,
    ExcludesString,
    Unsupported,
}

/// How an OpenAPI 3.2 multipart response's schema lays its parts out, as decoding by position reads it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MultipartLayout {
    /// Decoding by position does not apply: an earlier OpenAPI version, a media type range, or a stream of parts (`itemSchema`).
    NotPositional,
    /// The parts are decoded by position.
    Positional,
    /// An OpenAPI 3.2 media type whose schema decoding by position cannot read: for `multipart/form-data` anything but an array schema, and for any other multipart media type a schema that is neither an array schema nor unconstrained.
    NotArray,
    /// Array-modelled `multipart/form-data` whose item `index` (the first position of the rest, for the items after `prefixItems`, which `rest` marks) is neither an object with exactly one property nor a caller-named slot.
    UnnamedFormDataItem { index: usize, rest: bool },
}

pub(crate) trait ResponseMediaProjector {
    fn response_schema_projection(&self, schema: &SchemaNode) -> ResponseSchemaProjection;
    /// The layout of a multipart response media type, decided by the same slot rules a request body encoded by position takes.
    fn multipart_layout(&self, media: &MediaType) -> MultipartLayout;
    /// Whether an OpenAPI 3.2 `multipart/form-data` stream's item schema names no part: it is neither an object with exactly one property nor a caller-named item, as a slot of array-modelled form data must be (§4.14.5.3).
    fn multipart_stream_names_no_part(&self, media: &MediaType) -> bool;
}

/// `text/event-stream` is a streaming branch whether or not it carries the mark, and its schema
/// describes each event's decoded `data` rather than the whole body — so it is decided before the
/// buffered classification runs and never reaches the `text/*` string-projection rule.
///
/// The mark itself only reaches a media type the buffered classifier does not already refuse. An
/// XML type needing structural mapping, or a `multipart/*` type with no part naming, keeps its own
/// diagnostic instead: a vendor extension must not be able to launder a refused media class into
/// an opaque byte stream that generates cleanly.
pub(crate) fn classify_response_media(
    media: &MediaType,
    projector: &impl ResponseMediaProjector,
) -> ResponseMediaKind {
    let stream = media_stream_kind(media);
    if let Some(kind @ (StreamKind::Sse | StreamKind::Sequence(_))) = stream {
        return ResponseMediaKind::Streaming(kind);
    }
    let buffered = classify_buffered_media(media, projector);
    if let Some(kind @ StreamKind::Raw) = stream
        && !matches!(
            buffered,
            ResponseMediaKind::Xml | ResponseMediaKind::MultipartUnnamed
        )
    {
        return ResponseMediaKind::Streaming(kind);
    }
    buffered
}

fn classify_buffered_media(
    media: &MediaType,
    projector: &impl ResponseMediaProjector,
) -> ResponseMediaKind {
    if is_json(&media.essence) {
        ResponseMediaKind::Json
    } else if xml_requires_structural_mapping(media, projector) {
        ResponseMediaKind::Xml
    } else if is_xml(&media.essence) {
        ResponseMediaKind::Binary
    } else if media.essence.starts_with("multipart/") {
        if projector.multipart_layout(media) == MultipartLayout::Positional {
            ResponseMediaKind::MultipartPositional
        } else if media.essence == "multipart/form-data" {
            ResponseMediaKind::Multipart
        } else {
            ResponseMediaKind::MultipartUnnamed
        }
    } else if media.essence == "application/x-www-form-urlencoded"
        || media.essence.starts_with("text/")
    {
        ResponseMediaKind::Text
    } else {
        ResponseMediaKind::Binary
    }
}

/// The bodyless cases generation can know: Fetch sets a final response's body to null for a `HEAD`
/// and for an exact 204/205/304 whatever the description declares, so such a branch delivers
/// `undefined` and no decoder — streaming or otherwise — ever runs on it.
pub(crate) fn statically_bodyless(method: &str, status: &ResponseStatus) -> bool {
    method.eq_ignore_ascii_case("head")
        || matches!(
            status,
            ResponseStatus::Exact(value) if matches!(value.as_str(), "204" | "205" | "304")
        )
}

pub(crate) fn diagnose_operation_response_media(
    operation: &Operation,
    projector: &impl ResponseMediaProjector,
    sink: &mut DiagnosticSink,
) {
    for response in &operation.responses {
        let static_bodyless = statically_bodyless(&operation.method, &response.status);
        for media in &response.media_types {
            if static_bodyless {
                sink.push(source_diagnostic(
                    "OASTS5204",
                    format!(
                        "response key '{}' is statically bodyless but declares media '{}'",
                        response_status_name(&response.status),
                        media.essence
                    ),
                    &media.source,
                    Severity::Warning,
                ));
                continue;
            }
            if let Some(diagnostic) = response_media_diagnostic(media, projector) {
                sink.push(diagnostic);
            }
        }
    }
}

fn response_media_diagnostic(
    media: &MediaType,
    projector: &impl ResponseMediaProjector,
) -> Option<Diagnostic> {
    let projection = projector.response_schema_projection(&media.schema);
    let kind = classify_response_media(media, projector);
    if kind == ResponseMediaKind::Streaming(StreamKind::Sequence(SequenceKind::Multipart))
        && projector.multipart_stream_names_no_part(media)
    {
        return Some(source_diagnostic(
            "OASTS5202",
            format!(
                "OpenAPI 3.2 multipart/form-data streamed by itemSchema {}; the itemSchema of response media '{}' is none of these, so no part of the stream can be decoded",
                stream_form_data_rule(FormDataNamer::Server),
                media.essence
            ),
            &media.source,
            Severity::Error,
        ));
    }
    if kind == ResponseMediaKind::Multipart
        && let MultipartLayout::UnnamedFormDataItem { index, rest } =
            projector.multipart_layout(media)
    {
        let rule = array_form_data_rule(FormDataNamer::Server, rest);
        let subject = if rest {
            format!("the item schema of the items from item {index} on")
        } else {
            format!("item {index}")
        };
        let verdict = if rest { "none of these" } else { "neither" };
        return Some(source_diagnostic(
            CODE_ARRAY_FORM_DATA_RESPONSE_DECODED_BY_NAME,
            format!(
                "OpenAPI 3.2 array-modelled multipart/form-data {rule}; {subject} of response media '{}' is {verdict}, so the response is decoded by part name into an object instead",
                media.essence
            ),
            &media.source,
            Severity::Warning,
        ));
    }
    let (code, message) = match kind {
        ResponseMediaKind::Xml => (
            "OASTS5201",
            format!(
                "response media '{}' is XML, which Oasts does not support",
                media.essence
            ),
        ),
        ResponseMediaKind::MultipartUnnamed
            if projector.multipart_layout(media) == MultipartLayout::NotArray =>
        {
            (
                "OASTS5202",
                format!(
                    "in OpenAPI 3.2 a multipart response other than multipart/form-data is decoded by position when its schema is an array schema or unconstrained; response media '{}' declares a schema that is neither",
                    media.essence
                ),
            )
        }
        ResponseMediaKind::MultipartUnnamed => (
            "OASTS5202",
            format!(
                "multipart response media '{}' has no part-to-property mapping; only multipart/form-data names its parts (RFC 7578 section 4.2 Content-Disposition), so nothing decides which declared property a part belongs to",
                media.essence
            ),
        ),
        ResponseMediaKind::Text
            if media.schema_present && projection == ResponseSchemaProjection::ExcludesString =>
        {
            (
                "OASTS5203",
                format!(
                    "text response media '{}' requires a schema whose primitive projection contains string",
                    media.essence
                ),
            )
        }
        // A streaming branch decodes at the runtime, per item or per chunk, so there is nothing
        // here to refuse: SSE carries its schema to each event, and a raw stream carries none at
        // all, which the unchecked-data policy is what reports.
        ResponseMediaKind::Streaming(_)
        | ResponseMediaKind::Json
        | ResponseMediaKind::Multipart
        | ResponseMediaKind::MultipartPositional
        | ResponseMediaKind::Text
        | ResponseMediaKind::Binary => return None,
    };
    Some(source_diagnostic(
        code,
        message,
        &media.source,
        Severity::Error,
    ))
}

/// The unchecked-data policy's source-dependent half. A raw streaming success branch carries bytes
/// and no schema position at all, so it stays unchecked however `validation.response` is set —
/// unlike the config-only half, which is decided before any document is read. SSE is excluded on
/// purpose: its events are checked one at a time when validation is on.
pub(crate) fn diagnose_unchecked_raw_streams(
    operation: &Operation,
    projector: &impl ResponseMediaProjector,
    reject: bool,
    sink: &mut DiagnosticSink,
) {
    for response in &operation.responses {
        // A statically bodyless branch delivers `undefined` and never creates a handle, so there is
        // no unchecked stream data for this policy to be about — the contradictory declaration is
        // already reported, once, by the bodyless diagnostic.
        if !response_can_succeed(&response.status)
            || statically_bodyless(&operation.method, &response.status)
        {
            continue;
        }
        for media in &response.media_types {
            if classify_response_media(media, projector)
                != ResponseMediaKind::Streaming(StreamKind::Raw)
            {
                continue;
            }
            let (code, severity) = if reject {
                ("OASTS5205", Severity::Error)
            } else {
                ("OASTS5206", Severity::Warning)
            };
            sink.push(source_diagnostic(
                code,
                format!(
                    "response key '{}' streams '{}' as raw bytes, which carries no schema and is never validated",
                    response_status_name(&response.status),
                    media.essence
                ),
                &media.source,
                severity,
            ));
        }
    }
}

/// Whether a declared key can ever be selected on a 2xx status. A range or `default` key can, and
/// so can any exact 2xx; every other exact key is an error branch and its payload is never the
/// successful data the policy is about.
fn response_can_succeed(status: &ResponseStatus) -> bool {
    match status {
        ResponseStatus::Default => true,
        ResponseStatus::Range(value) => value.starts_with('2'),
        ResponseStatus::Exact(value) => value.starts_with('2'),
    }
}

pub(crate) fn xml_requires_structural_mapping(
    media: &MediaType,
    projector: &impl ResponseMediaProjector,
) -> bool {
    is_xml(&media.essence)
        && media.schema_present
        && matches!(
            projector.response_schema_projection(&media.schema),
            ResponseSchemaProjection::IncludesString | ResponseSchemaProjection::ExcludesString
        )
}

pub(crate) fn response_status_name(status: &ResponseStatus) -> &str {
    match status {
        ResponseStatus::Exact(value) | ResponseStatus::Range(value) => value,
        ResponseStatus::Default => "default",
    }
}

fn source_diagnostic(
    code: &'static str,
    message: impl Into<String>,
    source: &SourceRef,
    severity: Severity,
) -> Diagnostic {
    let mut diagnostic = Diagnostic::input(code, message)
        .with_source(&source.source_id)
        .with_json_pointer(&source.json_pointer);
    diagnostic.severity = severity;
    if let (Some(line), Some(col)) = (source.line, source.col) {
        diagnostic = diagnostic.with_location(line, col);
    }
    diagnostic
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_diagnostics_preserve_source_locations() {
        let source = SourceRef {
            source_id: "workspace/openapi.yaml".to_owned(),
            json_pointer: "/paths/~1items/get/responses/200".to_owned(),
            line: Some(7),
            col: Some(9),
        };
        let diagnostic = source_diagnostic(
            "OASTS5201",
            "unsupported response",
            &source,
            Severity::Error,
        );
        assert_eq!((diagnostic.line, diagnostic.col), (Some(7), Some(9)));

        // A source with only half a position carries none, rather than a made-up column.
        let unpositioned = SourceRef {
            col: None,
            ..source
        };
        let diagnostic = source_diagnostic(
            "OASTS5201",
            "unsupported response",
            &unpositioned,
            Severity::Error,
        );
        assert_eq!((diagnostic.line, diagnostic.col), (None, None));
        assert_eq!(
            diagnostic.json_pointer.as_deref(),
            Some("/paths/~1items/get/responses/200")
        );
    }

    #[test]
    fn event_stream_is_sse_by_essence_and_the_mark_makes_anything_else_raw() {
        // `text/event-stream` is SSE either way: the media type itself decides the family, so a
        // document that also writes the mark cannot demote its events to opaque bytes.
        assert_eq!(
            legacy_stream_kind("text/event-stream", false),
            Some(StreamKind::Sse)
        );
        assert_eq!(
            legacy_stream_kind("text/event-stream", true),
            Some(StreamKind::Sse)
        );
        // Every other media type needs the mark, and the mark only ever buys the raw family.
        assert_eq!(
            legacy_stream_kind("application/octet-stream", true),
            Some(StreamKind::Raw)
        );
        assert_eq!(legacy_stream_kind("application/octet-stream", false), None);
    }

    fn media(essence: &str, sequence: Option<Sequence>, schema_present: bool) -> MediaType {
        MediaType {
            essence: essence.to_owned(),
            full: essence.to_owned(),
            range_kind: crate::media::MediaRangeKind::Concrete,
            raw_name: essence.to_owned(),
            schema: SchemaNode::Any {
                meta: crate::ir::SchemaMeta::default(),
            },
            schema_present,
            examples: Vec::new(),
            encodings: Vec::new(),
            prefix_encodings: Vec::new(),
            item_encoding: None,
            streaming_marked: false,
            sequence,
            oas_version: crate::ir::OasVersion::V3_2,
            source: SourceRef::new("openapi.json", "/media"),
        }
    }

    #[test]
    fn a_sequential_media_is_classified_by_its_framing_and_anything_else_by_its_essence() {
        let envelope = SseData::Json {
            envelope: Box::new(SchemaNode::Any {
                meta: crate::ir::SchemaMeta::default(),
            }),
        };
        let cases = [
            (
                media("application/jsonl", Some(Sequence::JsonLines), true),
                Some(StreamKind::Sequence(SequenceKind::JsonLines)),
            ),
            (
                media("application/json-seq", Some(Sequence::JsonSeq), true),
                Some(StreamKind::Sequence(SequenceKind::JsonSeq)),
            ),
            (
                media(
                    "text/event-stream",
                    Some(Sequence::EventStream(envelope)),
                    true,
                ),
                Some(StreamKind::Sequence(SequenceKind::SseJson)),
            ),
            (
                media(
                    "text/event-stream",
                    Some(Sequence::EventStream(SseData::Text)),
                    true,
                ),
                Some(StreamKind::Sequence(SequenceKind::SseText { typed: true })),
            ),
            (
                media(
                    "text/event-stream",
                    Some(Sequence::EventStream(SseData::Text)),
                    false,
                ),
                Some(StreamKind::Sequence(SequenceKind::SseText { typed: false })),
            ),
            (
                media("multipart/mixed", Some(Sequence::Multipart), true),
                Some(StreamKind::Sequence(SequenceKind::Multipart)),
            ),
            // With no framing, as before OpenAPI 3.2, the essence decides exactly as it always did.
            (
                media("text/event-stream", None, true),
                Some(StreamKind::Sse),
            ),
            (media("application/jsonl", None, true), None),
        ];
        for (entry, expected) in cases {
            assert_eq!(media_stream_kind(&entry), expected, "{}", entry.essence);
        }
    }

    #[test]
    fn each_stream_family_answers_how_its_items_are_read_and_named() {
        let kinds = [
            StreamKind::Sse,
            StreamKind::Sequence(SequenceKind::JsonLines),
            StreamKind::Sequence(SequenceKind::JsonSeq),
            StreamKind::Sequence(SequenceKind::SseJson),
            StreamKind::Sequence(SequenceKind::SseText { typed: true }),
            StreamKind::Sequence(SequenceKind::SseText { typed: false }),
            StreamKind::Sequence(SequenceKind::Multipart),
            StreamKind::Raw,
        ];
        // (checks items, parses JSON, names SseEvent as a response, as a request body, noun)
        let expected = [
            (true, true, true, false, "Event"),
            (true, true, false, false, "Item"),
            (true, true, false, false, "Item"),
            (true, true, true, true, "Event"),
            (true, false, false, false, "Event"),
            (true, false, true, true, "Event"),
            (true, false, false, false, "Part"),
            (false, false, false, false, "Item"),
        ];
        for (kind, expected) in kinds.into_iter().zip(expected) {
            assert_eq!(
                (
                    kind.checks_items(),
                    kind.parses_json(),
                    kind.names_sse_event(false),
                    kind.names_sse_event(true),
                    kind.item_noun(),
                ),
                expected,
                "{kind:?}"
            );
        }
        assert_eq!(SequenceKind::JsonLines.json_framing(), Some("json-lines"));
        assert_eq!(SequenceKind::JsonSeq.json_framing(), Some("json-seq"));
        assert_eq!(SequenceKind::SseJson.json_framing(), None);
        assert_eq!(SequenceKind::Multipart.json_framing(), None);
    }

    #[test]
    fn only_a_json_data_event_stream_carries_an_envelope() {
        let schema = SchemaNode::Never {
            meta: crate::ir::SchemaMeta::default(),
        };
        let json = media(
            "text/event-stream",
            Some(Sequence::EventStream(SseData::Json {
                envelope: Box::new(schema.clone()),
            })),
            true,
        );
        assert_eq!(sse_envelope(&json), Some(&schema));
        let text = media(
            "text/event-stream",
            Some(Sequence::EventStream(SseData::Text)),
            true,
        );
        assert_eq!(sse_envelope(&text), None);
        assert_eq!(
            sse_envelope(&media("application/jsonl", Some(Sequence::JsonLines), true)),
            None
        );
    }
}
