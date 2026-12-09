//! MSW handler artifact.
//!
//! Handlers mock the server side, so this emitter imports the types artifact and its own local kernel — never the client transport, the result model, or a validation engine.
//! The one exception is `client/transform/`, under the bigint integer representation: that representation requires the client artifact (`OASTS0131`), so the client's component codecs and its leaf transform kernel are always present, and a handler converts its int64 values through codecs of its own in `msw/transform/` that compose them.
//! Those codecs run the handler's way, decoding and reviving a request and encoding a response, which is the opposite of the client's operation codecs.
//! This emitter must not call [`EmissionModel::reserve_names`]: the types artifact has already been emitted by the time this runs, so renaming a component here would leave the two artifacts naming the same schema differently.
//! Identifier clashes go through the same file-local import aliasing the client uses instead.
//!
//! Positions reaching a date/time or Temporal transform stay refused (`OASTS6203`/`OASTS6204`), since no handler codec decodes or encodes their wire grammars.
//! So does a request value whose decoder would dispatch a union through a converting object branch, and a request or response value whose codec converts a tuple with prefix and rest items of different types, neither of which the pair codecs type yet.
//!
//! Every refusal here is scoped to one operation and carries warning severity, because `pipeline`
//! discards every generated file the moment any error is raised: an error would let one operation
//! this artifact cannot mock take down the handlers for all the others. The operation still gets
//! no handler and the reason is still named — what changes is that the rest of the document
//! survives. A missing handler is visible at the import site, so nothing here is silent.

use foldhash::{HashSet, HashSetExt};
use std::collections::{BTreeMap, BTreeSet};

use super::client::{
    PartSender, collect_positional_part_import, field_payload, parenthesize_slot,
    part_codec_schema, render_positional_part_input, repeated_item_type, schema_array_items,
    write_part_headers, write_positional_part,
};
use super::model::TextEventInt64;
use super::paths::{TRANSFORM_SUBDIR, relative_import};
use super::transform::{
    HandlerCodec, HandlerCodecDirection, emit_handler_codecs, untyped_handler_conversion,
};
use super::{
    Emission, EmissionModel, Emitter as TypesEmitter, EmitterFactory, GeneratedFile,
    NULL_EXCLUDING_GENERIC, OBJECT_EXCLUDING_GENERIC, ParameterGroup, Registrar, SequenceSide,
    TypeAxis, TypePosition, assign_import_aliases, emit_in_parallel, import_clause,
    import_extension, merge_emission, parameter_group_name, render_property_key, render_ts_string,
    render_ts_value, runtime_assets::rewrite_relative_ts_imports, uppercase_first,
    warning_diagnostic, write_source_metadata,
};
use crate::client_model::{
    BodyPlan, FieldFraming, FieldSerializationPlan, FormFieldPlan, FormPropertiesError, HelperId,
    NestedPartsPlan, ParameterPlan, PartDecodedType, PartNaming, PartPosition, PartValueType,
    PayloadKind, PositionalPartPlan, PositionalPartsPlan, PrimitiveDomainProjector,
    QuerystringMediaClass, body_plan_for_media, build_body_plan, classify_querystring_media,
    collect_form_properties, dead_stream_part, dead_stream_slot, encodes_by_position, form_fields,
    handler_stream_part, parameter_plan, reachable_api_key_names,
};
use crate::composition::{finite_values, json_equal};
use crate::diag::Diagnostic;
use crate::ir::{
    AdditionalProperties, MethodKind, OasVersion, Operation, Param, ParamLocation, ParamStyle,
    PrimitiveType, ResponseStatus, SchemaNode, Segment, SegmentPart, ServerEntry, SourceRef,
};
use crate::loader::HEX_DIGITS;
use crate::response_media::{
    ResponseMediaKind, SequenceKind, StreamKind, classify_response_media,
    diagnose_operation_response_media, media_stream_kind, statically_bodyless,
};
use crate::semantic::AllocatedOperationName;
use crate::transform::TransformKind;
use rayon::prelude::*;

const MSW_RUNTIME_TS: &str = include_str!("../../runtime/msw-runtime.ts");
const MSW_PROJECT_TS: &str = include_str!("../../runtime/msw-project.ts");

/// An operation uses a method Fetch forbids sending (`TRACE`, `CONNECT` or `TRACK`), so the artifact emits no handler for it.
const CODE_UNMATCHABLE_METHOD: &str = "OASTS6202";

/// An operation's method differs from another of its path item only by case as a request sends it (`LOCK` and `lock`, or the fixed `patch`, sent as `PATCH`, and a `patch` key), and MSW matches methods case-insensitively, so the artifact emits a handler for none of them.
const CODE_CASE_VARIANT_METHOD: &str = "OASTS6208";

/// A parameter's declared wire form cannot be inverted into its generated TypeScript type.
const CODE_PARAMETER_PROJECTION: &str = "OASTS6203";

/// A body cannot be projected between its wire form and generated TypeScript type.
const CODE_BODY_PROJECTION: &str = "OASTS6204";

/// A parameter serialization loses boundaries before the handler can project its value.
const CODE_NONINVERTIBLE_PARAMETER: &str = "OASTS6205";
/// A streaming body has no buffered value to project, in either direction, so this artifact
/// emits no handler for the operation at all.
const CODE_STREAMING_OPERATION: &str = "OASTS6206";

/// A form body whose schema declares no properties. The handler is still emitted; it just has no
/// body fields to project.
const CODE_UNCONSTRAINED_FORM_BODY: &str = "OASTS6207";

/// One response content type is written two different ways across an operation's statuses, and a handler frames each content type one way, so the artifact emits no handler for the operation.
const CODE_CONFLICTING_RESPONSE_FRAMING: &str = "OASTS6209";

/// An OpenAPI 3.2 multipart response streamed by an `itemSchema` that admits no part, or only null, which the handler never sends as a part, so its handler can return no part and a multipart body carries at least one (RFC 2046 §5.1.1). The handler is still emitted.
const CODE_EMPTY_RESPONSE_STREAM: &str = "OASTS6210";

/// A response requires a header the handler never writes, so a client validating responses refuses every response the handler returns under it. The handler is still emitted.
const CODE_UNWRITABLE_REQUIRED_HEADER: &str = "OASTS6211";

const MAX_PARAMETER_SHAPE_DEPTH: usize = 10;

/// How many shape nodes one parameter's projection descriptor may contain.
///
/// The depth limit alone does not bound the descriptor. A `$ref` target is inlined at every
/// position that names it, and the cycle guard is a path-scoped stack — it is popped on the way
/// out, so a schema shared between siblings is re-expanded once per sibling rather than reused.
/// Depth therefore bounds the *height* of the tree while its breadth multiplies freely: a document
/// of a few kilobytes whose refs branch eight ways at each of ten levels expands to billions of
/// nodes, and the compiler dies long before it reaches the depth limit. Measured before this
/// existed: 2.5 kB in, 51 MB of emitted handler out, growing eightfold per level.
///
/// The budget is per parameter and counts every node the descriptor emits, so it bounds the
/// product rather than either factor.
const MAX_PARAMETER_SHAPE_NODES: usize = 20_000;

/// The binding a handler module gives MSW's `HttpHandler` type (see [`HANDLER_MODULE_IMPORTS`]).
const HTTP_HANDLER_BINDING: &str = "HttpHandlerType";
/// The binding a handler module gives MSW's `HttpResponse` type (see [`HANDLER_MODULE_IMPORTS`]).
const HTTP_RESPONSE_BINDING: &str = "HttpResponseType";
/// The binding a handler module gives the runtime's `methodHandler` (see [`HANDLER_MODULE_IMPORTS`]).
const METHOD_HANDLER_BINDING: &str = "matchMethod";
/// The binding a handler module gives the runtime's `pathTemplateHandler` (see [`HANDLER_MODULE_IMPORTS`]).
const PATH_TEMPLATE_HANDLER_BINDING: &str = "matchPathTemplate";
/// The import specifier binding `methodHandler` as [`METHOD_HANDLER_BINDING`], spelled out so emitting it allocates nothing.
const METHOD_HANDLER_IMPORT: &str = "methodHandler as matchMethod";
/// The import specifier binding `pathTemplateHandler` as [`PATH_TEMPLATE_HANDLER_BINDING`], spelled out so emitting it allocates nothing.
const PATH_TEMPLATE_HANDLER_IMPORT: &str = "pathTemplateHandler as matchPathTemplate";

/// The binding a handler module gives the client transform kernel's `losslessInt64Reviver`, which a JSON value an int64 reaches is parsed a second time with; no operation or component name starts with `$`, so none can take it.
const LOSSLESS_REVIVER_BINDING: &str = "$losslessInt64Reviver";

/// Every name a handler module imports from `msw`, `../runtime` or `../project`, as the module binds it.
///
/// The module declares `<name>Handler`, `<Name>Response`, `<Name>ResolverInput` and `<Name>ResponseBody` for its operation, whose name can be any identifier once an override supplies it, so an imported binding of one of those shapes could be taken by an operation (`operationId: method` declares `methodHandler`).
/// The four imports whose own names have such a shape are bound under the aliases above instead, and a test checks every binding here against the shapes.
/// The same list is reserved against component imports, which are aliased away from it.
const HANDLER_MODULE_IMPORTS: [&str; 17] = [
    "AsyncResponseResolverReturnType",
    HTTP_HANDLER_BINDING,
    HTTP_RESPONSE_BINDING,
    "NoPayloadGuard",
    "PathTemplate",
    "Projected",
    "ProjectionContext",
    "RequestBodyDescriptor",
    "SendableBody",
    "StrictRequest",
    "http",
    METHOD_HANDLER_BINDING,
    PATH_TEMPLATE_HANDLER_BINDING,
    "projectParameter",
    "projectQuerystring",
    "projectRequestBody",
    "respondWith",
];

/// The state one parameter's shape rendering carries: the reference path being walked, for cycle
/// detection, and the node budget above.
struct ProjectionLimits {
    visiting: BTreeSet<(String, String)>,
    remaining_nodes: usize,
}

impl ProjectionLimits {
    fn new() -> Self {
        Self {
            visiting: BTreeSet::new(),
            remaining_nodes: MAX_PARAMETER_SHAPE_NODES,
        }
    }

    /// Charges one node, failing when the descriptor has outgrown what is reasonable to emit.
    fn charge(&mut self) -> Result<(), String> {
        self.remaining_nodes = self.remaining_nodes.checked_sub(1).ok_or_else(|| {
            format!(
                "the parameter schema expands to more than {MAX_PARAMETER_SHAPE_NODES} projection nodes"
            )
        })?;
        Ok(())
    }
}

struct ProjectedParameter {
    index: usize,
    plan: ParameterPlan,
    shape: String,
    /// Whether the parameter is JSON content an int64 reaches, which the kernel parses a second time with the lossless reviver.
    lossless: bool,
}

struct ProjectedBody {
    plan: BodyPlan,
    required: bool,
    descriptor: String,
    /// The codecs the descriptor names, in descriptor order.
    codecs: Vec<PlannedCodec>,
}

struct ProjectedQuerystring {
    required: bool,
    descriptor: String,
    /// Whether the descriptor names the lossless reviver, for a JSON querystring an int64 reaches.
    lossless: bool,
}

/// One handler-direction codec of an operation, as its codec module renders it once the plan it was found in is gone.
struct PlannedCodec {
    name: String,
    schema: SchemaNode,
    source: SourceRef,
}

/// One JSON request value a handler decodes through a codec of its own, because an int64 reaches it under the bigint integer representation.
struct RequestCodec<'plan> {
    slot: RequestCodecSlot<'plan>,
    /// `{Stem}Body{k}`, `{Stem}BodyItem{k}` or `{Stem}BodyPart{k}`: the codec module exports `decode{name}` and `revive{name}`.
    name: String,
    /// The schema of the value the kernel parses: one part's, an item of a field repeated by name included.
    schema: SchemaNode,
    source: SourceRef,
}

#[derive(Clone, Copy)]
enum RequestCodecSlot<'plan> {
    /// A JSON body, or each item of a JSON Lines or JSON text sequence body.
    Media(&'plan BodyPlan),
    /// A part the kernel can decode as JSON, at any depth of nesting.
    Part(&'plan FormFieldPlan),
}

impl RequestCodec<'_> {
    fn planned(self) -> PlannedCodec {
        PlannedCodec {
            name: self.name,
            schema: self.schema,
            source: self.source,
        }
    }
}

/// The request codecs a body's descriptor names, in plan order with content-type arms in place; `k` counts from 0 per noun, so the names are deterministic.
fn request_codecs<'plan>(
    model: &EmissionModel<'_>,
    plan: &'plan BodyPlan,
    stem: &str,
) -> Vec<RequestCodec<'plan>> {
    let mut planner = RequestCodecPlanner {
        model,
        stem,
        codecs: Vec::new(),
        bodies: 0,
        items: 0,
        parts: 0,
    };
    planner.body(plan);
    planner.codecs
}

struct RequestCodecPlanner<'model, 'input, 'plan, 'stem> {
    model: &'model EmissionModel<'input>,
    stem: &'stem str,
    codecs: Vec<RequestCodec<'plan>>,
    bodies: usize,
    items: usize,
    parts: usize,
}

impl<'plan> RequestCodecPlanner<'_, '_, 'plan, '_> {
    fn reaches_int64(&self, schema: &SchemaNode) -> bool {
        self.model
            .transform_facts()
            .reaches_kind(schema, TransformKind::IntegerBigInt)
    }

    fn body(&mut self, plan: &'plan BodyPlan) {
        match plan {
            BodyPlan::Json {
                schema: Some(schema),
                source,
                ..
            } => {
                if self.reaches_int64(schema) {
                    self.codecs.push(RequestCodec {
                        slot: RequestCodecSlot::Media(plan),
                        name: format!("{}Body{}", self.stem, self.bodies),
                        schema: schema.clone(),
                        source: source.clone(),
                    });
                    self.bodies += 1;
                }
            }
            BodyPlan::Sequence { items, source, .. } => {
                if self.reaches_int64(&items.schema) {
                    self.codecs.push(RequestCodec {
                        slot: RequestCodecSlot::Media(plan),
                        name: format!("{}BodyItem{}", self.stem, self.items),
                        schema: items.schema.clone(),
                        source: source.clone(),
                    });
                    self.items += 1;
                }
            }
            BodyPlan::Multipart { fields, .. } | BodyPlan::FormUrlencoded { fields, .. } => {
                for field in fields {
                    self.part(field);
                }
            }
            BodyPlan::PositionalMultipart { parts, .. } => self.positional(parts),
            BodyPlan::MultipartSequence { part, .. } => self.part(&part.value),
            BodyPlan::ContentTypeDiscriminated { arms, .. } => {
                for arm in arms {
                    self.body(&arm.plan);
                }
            }
            BodyPlan::Json { schema: None, .. }
            | BodyPlan::TopLevelText { .. }
            | BodyPlan::TopLevelBinary { .. }
            | BodyPlan::TopLevelStream { .. } => {}
        }
    }

    fn positional(&mut self, parts: &'plan PositionalPartsPlan) {
        for part in parts.prefix.iter().chain(&parts.rest) {
            self.part(&part.value);
        }
    }

    /// A part's own parts where it nests a multipart body, and otherwise the value of a part or a urlencoded field where the kernel can decode it as JSON; a text payload reads its int64 by its scalar kind instead.
    fn part(&mut self, field: &'plan FormFieldPlan) {
        match &field.nested {
            Some(NestedPartsPlan::Positional(parts)) => return self.positional(parts),
            Some(NestedPartsPlan::Named(fields)) => {
                for field in fields {
                    self.part(field);
                }
                return;
            }
            None => {}
        }
        let schema = part_codec_schema(self.model, field);
        if part_reads_json(field) && self.reaches_int64(schema) {
            self.codecs.push(RequestCodec {
                slot: RequestCodecSlot::Part(field),
                name: format!("{}BodyPart{}", self.stem, self.parts),
                schema: schema.clone(),
                source: field.source.clone(),
            });
            self.parts += 1;
        }
    }
}

/// Whether the kernel decodes some body of a part as JSON, by the payloads its descriptor names (`write_part_content_descriptor`).
fn part_reads_json(field: &FormFieldPlan) -> bool {
    match &field.serialization {
        FieldSerializationPlan::ByValue { .. } => true,
        FieldSerializationPlan::Content {
            media,
            json_aliases,
            ..
        } => media.payloads.contains(&PayloadKind::Json) || !json_aliases.is_empty(),
        FieldSerializationPlan::Style { .. } => multipart_field_payload(field) == PayloadKind::Json,
    }
}

/// One JSON response value a handler encodes through a codec of its own before the kernel writes it, because an int64 reaches it under the bigint integer representation.
struct ResponseCodec {
    /// The declared response key the resolver names as `match`.
    match_key: String,
    content_type: String,
    codec: PlannedCodec,
}

/// The response codecs of an operation: a JSON body, each item of a JSON Lines or JSON text sequence, each event's JSON data, and each part of a multipart stream the kernel writes as JSON, where an int64 reaches it; `k` counts from 0 per noun in declaration order.
/// A text event's `data` is a string and its `id` is written by `String`, so a text event stream has none.
fn response_codecs(
    model: &EmissionModel<'_>,
    operation: &Operation,
    projector: &PrimitiveDomainProjector<'_>,
    stem: &str,
) -> Vec<ResponseCodec> {
    let mut codecs = Vec::new();
    if !model.transform_facts().enabled() {
        return codecs;
    }
    let mut counts = BTreeMap::<&str, usize>::new();
    for response in &operation.responses {
        for media in &response.media_types {
            let (noun, schema) = match response_payload_kind(media, projector) {
                "json" => ("Response", media.schema.clone()),
                "json-lines" | "json-seq" => ("ResponseItem", media.schema.clone()),
                "sse-json" => ("ResponseEvent", media.schema.clone()),
                "multipart-stream" => match handler_stream_part_of(media, projector) {
                    Ok(Some(part)) if part_writes_json(&part.value) => {
                        ("ResponsePart", part.value.schema)
                    }
                    _ => continue,
                },
                _ => continue,
            };
            if !model
                .transform_facts()
                .reaches_kind(&schema, TransformKind::IntegerBigInt)
            {
                continue;
            }
            let count = counts.entry(noun).or_default();
            codecs.push(ResponseCodec {
                match_key: response_status_key(&response.status).to_owned(),
                content_type: media.full.clone(),
                codec: PlannedCodec {
                    name: format!("{stem}{noun}{count}"),
                    schema,
                    source: media.source.clone(),
                },
            });
            *count += 1;
        }
    }
    codecs
}

/// The `responseEncoders` a handler hands `respondWith`, by declared response key and then content type, on one line.
fn render_response_encoders(codecs: &[ResponseCodec]) -> String {
    let mut by_key = BTreeMap::<&str, Vec<&ResponseCodec>>::new();
    for codec in codecs {
        by_key
            .entry(codec.match_key.as_str())
            .or_default()
            .push(codec);
    }
    let entries = by_key
        .into_iter()
        .map(|(key, codecs)| {
            let media = codecs
                .into_iter()
                .map(|codec| {
                    format!(
                        "[{}]: encode{}",
                        render_ts_string(&codec.content_type),
                        codec.codec.name
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!("[{}]: {{ {media} }}", render_ts_string(key))
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!("{{ {entries} }}")
}

/// One declared response header a resolver supplies and the kernel writes (`ResponseHeaderDescriptor` in the runtime).
struct HandlerResponseHeader<'op> {
    name: &'op str,
    required: bool,
    value: HeaderValue<'op>,
    /// `encode{name}` converts a JSON header's int64 before `JSON.stringify` writes it.
    codec: Option<String>,
}

/// What a resolver supplies for a response header, decided by the way the client reads it back.
enum HeaderValue<'op> {
    /// Raw text, written as given: an opaque `content` header, and a schema-style header whose schema may admit an object or an array, whose text no scalar or list reading covers.
    Text,
    /// A scalar the client reads by its text grammar (`headerText`), written by `String`; typed without `null` where its schema admits it.
    Scalar(&'op SchemaNode, TypeAxis, Nullable),
    /// A list the client splits on commas, each item written by `String`; each item typed without `null` where the items schema admits it.
    List(&'op SchemaNode, TypeAxis, Nullable),
    /// A JSON-family `content` header, written by `JSON.stringify`.
    Json(&'op SchemaNode),
}

/// Whether a header's scalar or list item schema admits `null`, which no header text is, so its type drops it.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Nullable {
    Admitted,
    Excluded,
}

impl HeaderValue<'_> {
    fn kind(&self) -> &'static str {
        match self {
            Self::Text | Self::Scalar(..) => "text",
            Self::List(..) => "list",
            Self::Json(_) => "json",
        }
    }

    /// The schema the type renders from and the axis it renders on, which is also what the module imports for it.
    fn rendered(&self) -> Option<(&SchemaNode, TypeAxis)> {
        match self {
            Self::Text => None,
            Self::Scalar(schema, axis, _) | Self::List(schema, axis, _) => Some((schema, *axis)),
            Self::Json(schema) => Some((schema, TypeAxis::Application)),
        }
    }

    /// Whether the type names `NonNullable`: a nullable scalar, and a list, whose item type indexes a referenced array through it (`repeated_item_type`).
    fn names_non_nullable(&self) -> bool {
        matches!(
            self,
            Self::Scalar(_, _, Nullable::Admitted) | Self::List(..)
        )
    }
}

/// Why the kernel never writes a declared response header, or `None` where it does.
fn unwritten_header_reason(
    name: &str,
    header: &crate::ir::ResponseHeader,
    projector: &PrimitiveDomainProjector<'_>,
) -> Option<&'static str> {
    if name.is_empty() || !name.bytes().all(crate::media::is_tchar) {
        Some("its name is not an HTTP field name token (RFC 9110 §5.6.2)")
    } else if ["content-encoding", "content-length", "transfer-encoding"]
        .iter()
        .any(|framing| name.eq_ignore_ascii_case(framing))
    {
        Some("it frames the response body, which the kernel and Fetch write themselves")
    } else if header.content_media_type.is_none() && !projector.admits_non_null(&header.schema) {
        Some("its schema admits no value but null, which no header text reads as")
    } else {
        None
    }
}

/// The response headers a resolver supplies, index-aligned with the operation's responses, and the codecs their JSON values go through; empty without allocating when no response declares a header.
/// A required header left out gets `OASTS6211`, because the client still requires it.
/// Left out are a name that is not an HTTP field name token (RFC 9110 §5.6.2), which `Headers` refuses, Content-Encoding, Content-Length and Transfer-Encoding, whose framing the kernel owns, and a schema-style header whose schema admits no value but `null`; a JSON `content` header's `null` is the JSON text the client parses back.
fn response_headers<'op>(
    model: &EmissionModel<'_>,
    operation: &'op Operation,
    projector: &PrimitiveDomainProjector<'_>,
    stem: &str,
) -> (
    Vec<Vec<HandlerResponseHeader<'op>>>,
    Vec<PlannedCodec>,
    Vec<Diagnostic>,
) {
    let mut codecs = Vec::new();
    let mut diagnostics = Vec::new();
    if operation
        .responses
        .iter()
        .all(|response| response.headers.is_empty())
    {
        return (Vec::new(), codecs, diagnostics);
    }
    let facts = model.transform_facts();
    let bigint = |schema: &SchemaNode| facts.reaches_kind(schema, TransformKind::IntegerBigInt);
    let planned = operation
        .responses
        .iter()
        .map(|response| {
            response
                .headers
                .iter()
                .filter(|(name, header)| {
                    let Some(reason) = unwritten_header_reason(name, header, projector) else {
                        return true;
                    };
                    if header.required {
                        diagnostics.push(warning_diagnostic(
                            CODE_UNWRITABLE_REQUIRED_HEADER,
                            format!(
                                "response '{}' requires header '{name}', which the handler never writes because {reason}, so a client validating responses refuses every response the handler returns under it; the handler is still emitted",
                                response_status_key(&response.status)
                            ),
                            &header.source,
                        ));
                    }
                    false
                })
                .map(|(name, header)| {
                    let schema = &header.schema;
                    let mut codec = None;
                    let value = if crate::client_model::response_header_is_opaque_string(header) {
                        HeaderValue::Text
                    } else if header.content_media_type.is_some() {
                        if facts.enabled() && bigint(schema) {
                            let name = format!("{stem}ResponseHeader{}", codecs.len());
                            codecs.push(PlannedCodec {
                                name: name.clone(),
                                schema: schema.clone(),
                                source: header.source.clone(),
                            });
                            codec = Some(name);
                        }
                        HeaderValue::Json(schema)
                    } else {
                        // A part header's rule: `String` writes a bigint's digits, but a date/time transform's object would not be its wire text.
                        let axis = if super::client::reaches_non_integer_transform(model, schema) {
                            TypeAxis::Wire
                        } else {
                            TypeAxis::Application
                        };
                        let items = projector
                            .header_text(schema, &bigint)
                            .is_some_and(|text| text.items.is_some())
                            .then(|| projector.header_list_items(schema))
                            .flatten();
                        let nullable = |schema| {
                            if projector.admits_null(schema) {
                                Nullable::Admitted
                            } else {
                                Nullable::Excluded
                            }
                        };
                        match items {
                            Some(items) if !projector.may_admit_collection(items) => {
                                HeaderValue::List(schema, axis, nullable(items))
                            }
                            None if !projector.may_admit_collection(schema) => {
                                HeaderValue::Scalar(schema, axis, nullable(schema))
                            }
                            _ => HeaderValue::Text,
                        }
                    };
                    HandlerResponseHeader {
                        name,
                        required: header.required,
                        value,
                        codec,
                    }
                })
                .collect()
        })
        .collect();
    (planned, codecs, diagnostics)
}

/// The `; headers: { … }` member a response's arms carry, required when some header is, or nothing when the response has no header to supply.
fn render_response_headers_member(
    renderer: &TypesEmitter<'_, '_>,
    headers: &[HandlerResponseHeader<'_>],
) -> String {
    if headers.is_empty() {
        return String::new();
    }
    let members = headers
        .iter()
        .map(|header| {
            let rendered = |schema: &SchemaNode, axis| {
                renderer.render_type(schema, TypePosition::Response, axis, 4)
            };
            let without_null = |rendered: String, nullable| match nullable {
                Nullable::Admitted => format!("{NULL_EXCLUDING_GENERIC}<{rendered}>"),
                Nullable::Excluded => rendered,
            };
            let value = match &header.value {
                HeaderValue::Text => "string".to_owned(),
                HeaderValue::Scalar(schema, axis, nullable) => {
                    without_null(rendered(schema, *axis), *nullable)
                }
                HeaderValue::List(schema, axis, nullable) => {
                    let item = repeated_item_type(schema, |schema| rendered(schema, *axis));
                    // `NonNullable<…>` is one type already; only a bare union or intersection needs parentheses before `[]`.
                    let item = match nullable {
                        Nullable::Admitted => without_null(item, *nullable),
                        Nullable::Excluded => parenthesize_slot(item),
                    };
                    format!("readonly {item}[]")
                }
                HeaderValue::Json(schema) => rendered(schema, TypeAxis::Application),
            };
            format!(
                "{}{}: {value}",
                render_property_key(header.name),
                if header.required { "" } else { "?" }
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    let optional = if headers.iter().any(|header| header.required) {
        ""
    } else {
        "?"
    };
    format!("; headers{optional}: {{ {members} }}")
}

/// The `responseHeaders` a handler hands `respondWith`, by declared response key, for the responses that have a header to write, on one line.
fn render_response_header_descriptors(
    operation: &Operation,
    headers: &[Vec<HandlerResponseHeader<'_>>],
) -> String {
    let entries = operation
        .responses
        .iter()
        .zip(headers)
        .filter(|(_, headers)| !headers.is_empty())
        .map(|(response, headers)| {
            let descriptors = headers
                .iter()
                .map(|header| {
                    let encode = header
                        .codec
                        .as_ref()
                        .map_or_else(String::new, |codec| format!(", encode: encode{codec}"));
                    format!(
                        "{{ name: {}, required: {}, kind: {}{encode} }}",
                        render_ts_string(header.name),
                        header.required,
                        render_ts_string(header.value.kind())
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "[{}]: [{descriptors}]",
                render_ts_string(response_status_key(&response.status))
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!("{{ {entries} }}")
}

/// A descriptor's `json` member, naming the codec that converts the value the kernel parses, where one does.
fn write_json_decoder(output: &mut String, codec: Option<&RequestCodec<'_>>) {
    if let Some(codec) = codec {
        output.push_str(", json: { lossless: ");
        output.push_str(LOSSLESS_REVIVER_BINDING);
        output.push_str(", revive: revive");
        output.push_str(&codec.name);
        output.push_str(", decode: decode");
        output.push_str(&codec.name);
        output.push_str(" }");
    }
}

fn media_codec<'a, 'plan>(
    codecs: &'a [RequestCodec<'plan>],
    plan: &BodyPlan,
) -> Option<&'a RequestCodec<'plan>> {
    codecs
        .iter()
        .find(|codec| matches!(codec.slot, RequestCodecSlot::Media(planned) if std::ptr::eq(planned, plan)))
}

fn part_codec<'a, 'plan>(
    codecs: &'a [RequestCodec<'plan>],
    field: &FormFieldPlan,
) -> Option<&'a RequestCodec<'plan>> {
    codecs
        .iter()
        .find(|codec| matches!(codec.slot, RequestCodecSlot::Part(planned) if std::ptr::eq(planned, field)))
}

/// Characters RFC 3986 leaves unreserved, which stay raw in a pattern.
const UNRESERVED_PUNCTUATION: [char; 4] = ['-', '.', '_', '~'];

/// ASCII characters the WHATWG URL parser percent-encodes in a path, plus `\`, which it would otherwise turn into a separator.
/// Everything outside printable ASCII is encoded as well.
const PATH_PERCENT_ENCODED: [char; 10] = ['"', '#', '<', '>', '?', '\\', '^', '`', '{', '}'];

/// Renders one operation's path template as an MSW path pattern.
///
/// Every parameter becomes an unnamed wildcard (`*`).
/// The pattern only has to admit every request the template does, including the empty value an exploded collection serializes to.
/// A wildcard also matches across a `/`, so the generated handler checks each request against the exact template as part of matching, through the runtime's `pathTemplateHandler`.
/// A plain `:id` would stop at a `/` but never matches an empty value, and msw strips everything from a `?` that does not end a segment as a query string, so `:id?.json/comments` registers as `:id`.
/// MSW's own `params` is never handed to the resolver, so nothing needs the names.
///
/// Literal characters, each rule measured against msw 3.0.8 with a wildcard on either side:
/// - a character the URL parser percent-encodes is written in that uppercase `%XX` form, the only spelling that still matches after a non-empty wildcard;
/// - other ASCII punctuation is backslash-escaped, because the matcher gives some of it meaning (`*` is the wildcard, `:` starts a parameter, a raw `[` before a wildcard never matches);
/// - letters, digits and the unreserved marks stay raw.
fn path_pattern(path_template: &[Segment]) -> String {
    let mut pattern = String::new();
    for segment in path_template {
        pattern.push('/');
        for part in &segment.parts {
            match part {
                SegmentPart::Literal(literal) => {
                    for character in literal.chars() {
                        if !character.is_ascii_graphic()
                            || PATH_PERCENT_ENCODED.contains(&character)
                        {
                            let mut utf8 = [0u8; 4];
                            for byte in character.encode_utf8(&mut utf8).bytes() {
                                pattern.push('%');
                                pattern.push(char::from(HEX_DIGITS[usize::from(byte >> 4)]));
                                pattern.push(char::from(HEX_DIGITS[usize::from(byte & 0x0f)]));
                            }
                        } else if character.is_ascii_punctuation()
                            && !UNRESERVED_PUNCTUATION.contains(&character)
                        {
                            pattern.push('\\');
                            pattern.push(character);
                        } else {
                            pattern.push(character);
                        }
                    }
                }
                SegmentPart::Param(_) => pattern.push('*'),
            }
        }
    }
    // The root path stays empty: the pattern is then the base URL itself, which matches the request with and without a trailing slash, while a pattern ending in a slash does not match a request without one.
    pattern
}

pub(crate) fn emit_msw_from_model(
    model: &EmissionModel<'_>,
    registrar: &mut Registrar<'_>,
) -> Vec<GeneratedFile> {
    // Built once for the whole artifact and threaded down. The projection is a whole-graph
    // analysis whose only input is the immutable IR, so every construction yields the same value —
    // constructing it per operation ran it thousands of times per compile for one answer.
    // Validators and zod already hoist it exactly this way.
    let analyzed = model.analyzed;
    let projector = PrimitiveDomainProjector::new(&analyzed.ir, model.config.types.integer);
    if !model.config.artifacts.client.enabled {
        for operation in &analyzed.ir.operations {
            if !crate::fetch_method::is_forbidden(&operation.method) {
                diagnose_operation_response_media(operation, &projector, registrar.sink);
            }
        }
        if registrar.sink.has_errors() {
            return Vec::new();
        }
    }
    // One factory for the artifact. Its per-emitter tables index every enum member (and, when the
    // document declares links, every operation name) — building them per operation as this emitter
    // used to made that cost quadratic in the operation count. `worker()` still hands each item its
    // own empty alias and diagnostic cells, so a worker is exactly the emitter this used to build.
    let factory = TypesEmitter::new(model).into_factory();
    let mut files = embedded_assets(model, registrar);
    // One handler module per operation, each reading only the frozen model, the factory and the
    // projector. Nothing an operation emits is visible to the next one, so the loop divides; the
    // merge below replays each emission in input order, which is the sequence the sequential
    // branch produced.
    let handler = |allocated: &AllocatedOperationName| {
        let file_base = model.operation_files[allocated.operation_index].as_deref()?;
        let operation = &analyzed.ir.operations[allocated.operation_index];
        let mut emission = Emission::default();
        emit_operation(
            model,
            &factory,
            &mut emission,
            operation,
            &allocated.name,
            file_base,
            &projector,
        );
        Some(emission)
    };
    let operation_names = &analyzed.operation_names;
    let emissions = if emit_in_parallel(operation_names.len()) {
        operation_names
            .par_iter()
            .filter_map(handler)
            .collect::<Vec<_>>()
    } else {
        operation_names
            .iter()
            .filter_map(handler)
            .collect::<Vec<_>>()
    };
    for emission in emissions {
        merge_emission(&mut files, registrar, emission);
    }
    files.push(emit_paths(model, &factory, registrar, &projector));
    files
}

fn emit_paths(
    model: &EmissionModel<'_>,
    factory: &EmitterFactory<'_, '_>,
    registrar: &mut Registrar<'_>,
    projector: &PrimitiveDomainProjector<'_>,
) -> GeneratedFile {
    let operations = model.analyzed.ir.operations.clone();
    let source = operations
        .first()
        .map(|operation| operation.source.clone())
        .or_else(|| {
            model
                .analyzed
                .ir
                .schemas
                .first()
                .map(|schema| schema.source.clone())
        })
        .unwrap_or_default();
    let mut component_imports = BTreeMap::<String, BTreeSet<String>>::new();
    let mut decodes_without_null = false;
    let mut names_bytes = false;
    {
        let renderer = factory.worker();
        for operation in &operations {
            for parameter in operation.parameters.iter().filter(|parameter| {
                matches!(
                    parameter.location,
                    ParamLocation::Path | ParamLocation::Query
                )
            }) {
                renderer.collect_operation_imports(
                    &parameter.schema,
                    TypePosition::Request,
                    TypeAxis::Application,
                    &mut component_imports,
                );
            }
            if let Some(body) = &operation.request_body {
                for media in &body.media_types {
                    let plan = body_plan_for_media(media, projector);
                    collect_request_body_imports(&renderer, &plan, &mut component_imports);
                    decodes_without_null |= body_decodes_without_null(&plan);
                    names_bytes |= body_decodes_bytes(&plan);
                }
            }
            names_bytes |= responses_send_bytes(operation, projector);
            for response in &operation.responses {
                for media in &response.media_types {
                    collect_response_body_imports(
                        &renderer,
                        media,
                        projector,
                        &mut component_imports,
                    );
                }
            }
        }
    }

    let declared = BTreeSet::from(["paths".to_owned()]);
    let mut reserved = BTreeSet::new();
    if names_bytes {
        reserved.insert("Uint8Array");
    }
    let names_sse_event = operations
        .iter()
        .any(|operation| responses_name_sse_event(operation, projector));
    if names_sse_event {
        reserved.insert(SSE_EVENT_BINDING);
    }
    for operation in &operations {
        reserved.extend(handler_stream_globals(operation, projector));
    }
    if decodes_without_null {
        reserved.insert(NULL_EXCLUDING_GENERIC);
    }
    reserved.extend(super::representation_globals(&model.config.types));
    let (aliases, diagnostics) =
        assign_import_aliases(&declared, &reserved, &component_imports, &source);
    registrar.sink.extend(diagnostics);

    let extension = import_extension(model);
    let relative_path = format!("{}/paths.ts", model.dirs.msw);
    let mut output = model.header();
    let has_component_imports = !component_imports.is_empty() || names_sse_event;
    write_component_imports(
        &mut output,
        component_imports,
        &aliases,
        &extension,
        &relative_path,
        model.dirs.types,
    );
    if names_sse_event {
        write_sse_event_import(&mut output, &extension, &relative_path, model.dirs.types);
    }
    if has_component_imports {
        output.push('\n');
    }
    output.push_str("export type paths = {\n");

    let mut paths = Vec::<(String, Vec<&Operation>)>::new();
    for operation in &operations {
        let path = raw_path_template(&operation.path_template);
        if let Some((_, methods)) = paths.iter_mut().find(|(key, _)| key == &path) {
            methods.push(operation);
        } else {
            paths.push((path, vec![operation]));
        }
    }

    let renderer = factory.worker();
    renderer.set_import_aliases(aliases);
    for (path, methods) in paths {
        output.push_str("  ");
        output.push_str(&render_ts_string(&path));
        output.push_str(": {\n");
        for operation in methods {
            write_paths_operation(&mut output, &renderer, model, operation, projector);
        }
        output.push_str("  };\n");
    }
    output.push_str("};\n");

    registrar.register_path(&relative_path, &source);
    GeneratedFile {
        relative_path,
        content: output,
    }
}

fn write_paths_operation(
    output: &mut String,
    renderer: &TypesEmitter<'_, '_>,
    model: &EmissionModel<'_>,
    operation: &Operation,
    projector: &PrimitiveDomainProjector<'_>,
) {
    output.push_str("    ");
    output.push_str(&render_property_key(&operation.method_map_key()));
    output.push_str(": {\n      parameters: {");
    let mut wrote_parameter_group = false;
    for (location, name) in [
        (ParamLocation::Path, "path"),
        (ParamLocation::Query, "query"),
    ] {
        let parameters = operation
            .parameters
            .iter()
            .filter(|parameter| parameter.location == location)
            .collect::<Vec<_>>();
        if parameters.is_empty() {
            continue;
        }
        if !wrote_parameter_group {
            output.push('\n');
        }
        output.push_str("        ");
        output.push_str(name);
        output.push_str(": ");
        output.push_str(&renderer.render_parameter_group(&parameters, TypeAxis::Application, 8));
        output.push_str(";\n");
        wrote_parameter_group = true;
    }
    if wrote_parameter_group {
        output.push_str("      ");
    }
    output.push_str("};\n");

    if let Some(body) = &operation.request_body {
        output.push_str("      requestBody");
        if !body.required {
            output.push('?');
        }
        output.push_str(": {\n        content: {\n");
        for media in &body.media_types {
            let plan = body_plan_for_media(media, projector);
            output.push_str("          ");
            output.push_str(&render_ts_string(&media.full));
            output.push_str(": ");
            output.push_str(&render_request_body_type(renderer, model, &plan, 10));
            output.push_str(";\n");
        }
        output.push_str("        };\n      };\n");
    }

    output.push_str("      responses: {\n");
    for response in &operation.responses {
        output.push_str("        ");
        output.push_str(&render_ts_string(response_status_key(&response.status)));
        output.push_str(": {\n          content: ");
        if response.media_types.is_empty() {
            output.push_str("never;\n");
        } else {
            output.push_str("{\n");
            for media in &response.media_types {
                output.push_str("            ");
                output.push_str(&render_ts_string(&media.full));
                output.push_str(": ");
                output.push_str(&response_body_type(renderer, media, projector));
                output.push_str(";\n");
            }
            output.push_str("          };\n");
        }
        output.push_str("        };\n");
    }
    output.push_str("      };\n    };\n");
}

fn raw_path_template(template: &[Segment]) -> String {
    if template.is_empty() {
        return "/".to_owned();
    }
    let mut path = String::new();
    for segment in template {
        path.push('/');
        for part in &segment.parts {
            match part {
                SegmentPart::Literal(value) => path.push_str(value),
                SegmentPart::Param(value) => {
                    path.push('{');
                    path.push_str(value);
                    path.push('}');
                }
            }
        }
    }
    path
}

fn response_status_key(status: &ResponseStatus) -> &str {
    match status {
        ResponseStatus::Exact(value) | ResponseStatus::Range(value) => value,
        ResponseStatus::Default => "default",
    }
}

fn emit_operation(
    model: &EmissionModel<'_>,
    factory: &EmitterFactory<'_, '_>,
    emission: &mut Emission,
    operation: &Operation,
    allocated_name: &str,
    file_base: &str,
    projector: &PrimitiveDomainProjector<'_>,
) {
    let method = match msw_method(operation) {
        Ok(method) => method,
        Err(UnmockableMethod::FetchForbidden) => {
            emission.diagnostics.push(warning_diagnostic(
                CODE_UNMATCHABLE_METHOD,
                format!(
                    "HTTP method '{}' gets no MSW handler: Fetch forbids sending it, so no fetch request can reach one",
                    operation.wire_method()
                ),
                &operation.source,
            ));
            return;
        }
        Err(UnmockableMethod::CaseVariant(group)) => {
            emission.diagnostics.push(warning_diagnostic(
                CODE_CASE_VARIANT_METHOD,
                format!(
                    "HTTP method '{}' gets no MSW handler: its methods {} differ only by case, and MSW matches methods case-insensitively, so no handler could tell them apart",
                    operation.wire_method(),
                    group
                        .iter()
                        .map(|spelling| format!("'{spelling}'"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                &operation.source,
            ));
            return;
        }
    };
    let pattern = path_pattern(&operation.path_template);
    let stem = uppercase_first(allocated_name);
    let projected_parameters = match plan_projected_parameters(model, operation, projector) {
        Ok(parameters) => parameters,
        Err(diagnostics) => {
            emission.diagnostics.extend(diagnostics);
            return;
        }
    };
    let projected_querystring = match plan_projected_querystring(model, operation, projector) {
        Ok(querystring) => querystring,
        Err(diagnostics) => {
            emission.diagnostics.extend(diagnostics);
            return;
        }
    };
    let projected_body = match plan_projected_body(model, emission, operation, projector, &stem) {
        Ok(body) => body,
        Err(diagnostics) => {
            emission.diagnostics.extend(diagnostics);
            return;
        }
    };
    if let Some(body) = &projected_body {
        let renderer = factory.worker();
        let untyped = body
            .codecs
            .iter()
            .filter_map(|codec| {
                untyped_handler_conversion(&renderer, &codec.schema, HandlerCodecDirection::Decode)
                    .map(|untyped| body_projection_diagnostic(&codec.source, untyped.reason()))
            })
            .collect::<Vec<_>>();
        if !untyped.is_empty() {
            emission.diagnostics.extend(untyped);
            return;
        }
    }
    let response_transform_diagnostics =
        response_transform_diagnostics(model, operation, projector);
    if !response_transform_diagnostics.is_empty() {
        emission.diagnostics.extend(response_transform_diagnostics);
        return;
    }
    if let Some(diagnostic) = response_framing_conflict(model, operation, projector) {
        emission.diagnostics.push(diagnostic);
        return;
    }
    emission
        .diagnostics
        .extend(empty_response_stream_diagnostics(operation, projector));
    let response_codecs = response_codecs(model, operation, projector, &stem);
    if !response_codecs.is_empty() {
        let renderer = factory.worker();
        let untyped = response_codecs
            .iter()
            .filter_map(|codec| {
                untyped_handler_conversion(
                    &renderer,
                    &codec.codec.schema,
                    HandlerCodecDirection::Encode,
                )
                .map(|untyped| {
                    response_body_projection_diagnostic(&codec.codec.source, untyped.reason())
                })
            })
            .collect::<Vec<_>>();
        if !untyped.is_empty() {
            emission.diagnostics.extend(untyped);
            return;
        }
    }
    let (response_headers, header_codecs, header_diagnostics) =
        response_headers(model, operation, projector, &stem);
    if !header_codecs.is_empty() {
        let renderer = factory.worker();
        let untyped = header_codecs
            .iter()
            .filter_map(|codec| {
                untyped_handler_conversion(&renderer, &codec.schema, HandlerCodecDirection::Encode)
                    .map(|untyped| {
                        warning_diagnostic(
                            CODE_BODY_PROJECTION,
                            format!(
                                "response header cannot be encoded from its declared type, so no handler is emitted: {}",
                                untyped.reason()
                            ),
                            &codec.source,
                        )
                    })
            })
            .collect::<Vec<_>>();
        if !untyped.is_empty() {
            emission.diagnostics.extend(untyped);
            return;
        }
    }
    emission.diagnostics.extend(header_diagnostics);
    let has_response_headers = response_headers.iter().any(|headers| !headers.is_empty());
    let request_codecs = projected_body
        .as_ref()
        .map_or(&[][..], |body| body.codecs.as_slice());
    let has_codecs =
        !request_codecs.is_empty() || !response_codecs.is_empty() || !header_codecs.is_empty();
    // A JSON value an int64 reaches is parsed a second time with the reviver: a body, item or part through its codec, and a JSON-content parameter or JSON querystring through its shape.
    let uses_lossless_reviver = !request_codecs.is_empty()
        || projected_parameters
            .iter()
            .any(|projected| projected.lossless)
        || projected_querystring
            .as_ref()
            .is_some_and(|querystring| querystring.lossless);

    let response_name = format!("{stem}Response");
    let resolver_input_name = format!("{stem}ResolverInput");
    let handler_name = format!("{allocated_name}Handler");
    let mut component_imports = BTreeMap::<String, BTreeSet<String>>::new();
    let (response_type, aliases, alias_diagnostics, response_body_name, response_body_union) = {
        let renderer = factory.worker();
        for response in &operation.responses {
            for media in &response.media_types {
                collect_response_body_imports(&renderer, media, projector, &mut component_imports);
            }
        }
        for (schema, axis) in response_headers
            .iter()
            .flatten()
            .filter_map(|header| header.value.rendered())
        {
            renderer.collect_operation_imports(
                schema,
                TypePosition::Response,
                axis,
                &mut component_imports,
            );
        }
        for schema in operation.parameter_schemas() {
            renderer.collect_operation_imports(
                schema,
                TypePosition::Request,
                TypeAxis::Application,
                &mut component_imports,
            );
        }
        if let Some(body) = &projected_body {
            collect_request_body_imports(&renderer, &body.plan, &mut component_imports);
        }
        let declared = BTreeSet::from([
            response_name.clone(),
            resolver_input_name.clone(),
            handler_name.clone(),
        ]);
        let mut reserved = BTreeSet::from(HANDLER_MODULE_IMPORTS);
        reserved.extend(["Record", "requestBody"]);
        if !response_codecs.is_empty() {
            reserved.extend(["ResponseEncoders", "responseEncoders"]);
        }
        if has_response_headers {
            reserved.insert("responseHeaders");
        }
        if response_headers
            .iter()
            .flatten()
            .any(|header| header.value.names_non_nullable())
        {
            reserved.insert(NULL_EXCLUDING_GENERIC);
        }
        if responses_name_sse_event(operation, projector) {
            reserved.insert(SSE_EVENT_BINDING);
        }
        reserved.extend(handler_stream_globals(operation, projector));
        if projected_body
            .as_ref()
            .is_some_and(|body| body_decodes_without_null(&body.plan))
        {
            reserved.insert(NULL_EXCLUDING_GENERIC);
        }
        reserved.extend(super::representation_globals(&model.config.types));
        reserved.extend(super::querystring_globals(model, operation));
        if projected_body
            .as_ref()
            .is_some_and(|body| body_decodes_bytes(&body.plan))
            || responses_send_bytes(operation, projector)
        {
            reserved.insert("Uint8Array");
        }
        let (aliases, diagnostics) =
            assign_import_aliases(&declared, &reserved, &component_imports, &operation.source);
        renderer.set_import_aliases(aliases.clone());

        // This private marker usually takes the compact name shown below. If a component import or
        // one of its aliases already binds that name, only the private marker moves; public names
        // and component exports remain stable.
        let mut response_body_name = format!("{stem}ResponseBody");
        while declared.contains(&response_body_name)
            || component_imports
                .values()
                .flatten()
                .any(|name| aliases.get(name).map_or(name, |alias| alias) == &response_body_name)
        {
            response_body_name.push_str("Value");
        }
        (
            render_response_type(
                &renderer,
                operation,
                &response_name,
                projector,
                &response_headers,
            ),
            aliases,
            diagnostics,
            response_body_name,
            response_body_union(&renderer, operation, projector),
        )
    };
    emission.diagnostics.extend(alias_diagnostics);
    let has_projected_parameters = !projected_parameters.is_empty();
    // MSW's pattern is looser than the template wherever a parameter appears (see `path_pattern`), so those handlers match through the runtime's template-checking handler instead of `http`.
    let has_path_parameters = operation
        .path_template
        .iter()
        .flat_map(|segment| &segment.parts)
        .any(|part| matches!(part, SegmentPart::Param(_)));
    let has_projected_cookies = projected_parameters
        .iter()
        .any(|projected| operation.parameters[projected.index].location == ParamLocation::Cookie);
    let has_response_body = response_body_union.is_some();
    let parameter_groups = {
        let renderer = factory.worker();
        renderer.set_import_aliases(aliases.clone());
        render_parameter_groups(&renderer, operation)
    };

    let extension = import_extension(model);
    let relative_path = format!("{}/handlers/{file_base}.ts", model.dirs.msw);
    let mut output = model.header();
    let uses_http_factory = !has_path_parameters && method.factory.is_some();
    let uses_method_handler = !has_path_parameters && method.factory.is_none();
    if uses_http_factory {
        output.push_str("import { http } from \"msw\";\n");
    }
    output.push_str("import type { AsyncResponseResolverReturnType, HttpHandler as ");
    output.push_str(HTTP_HANDLER_BINDING);
    output.push_str(", HttpResponse as ");
    output.push_str(HTTP_RESPONSE_BINDING);
    output.push_str(", StrictRequest } from \"msw\";\n\n");
    output.push_str(if response_codecs.is_empty() {
        "import { respondWith, type NoPayloadGuard } from "
    } else {
        "import { respondWith, type NoPayloadGuard, type ResponseEncoders } from "
    });
    output.push_str(&render_ts_string(&format!("../runtime{extension}")));
    output.push_str(";\n");
    let has_projected_body = projected_body.is_some();
    let project_imports: Vec<&str> = [
        (uses_method_handler, METHOD_HANDLER_IMPORT),
        (has_path_parameters, PATH_TEMPLATE_HANDLER_IMPORT),
        (has_projected_parameters, "projectParameter"),
        (projected_querystring.is_some(), "projectQuerystring"),
        (has_projected_body, "projectRequestBody"),
        (has_projected_parameters, "type Projected"),
        (has_path_parameters, "type PathTemplate"),
        (has_projected_parameters, "type ProjectionContext"),
        (has_projected_body, "type RequestBodyDescriptor"),
        (has_response_body, "type SendableBody"),
    ]
    .into_iter()
    .filter_map(|(imported, name)| imported.then_some(name))
    .collect();
    if !project_imports.is_empty() {
        output.push_str("import { ");
        output.push_str(&project_imports.join(", "));
        output.push_str(" } from ");
        output.push_str(&render_ts_string(&format!("../project{extension}")));
        output.push_str(";\n");
    }
    write_component_imports(
        &mut output,
        component_imports,
        &aliases,
        &extension,
        &relative_path,
        model.dirs.types,
    );
    if responses_name_sse_event(operation, projector) {
        write_sse_event_import(&mut output, &extension, &relative_path, model.dirs.types);
    }
    if has_codecs {
        let mut codec_names = BTreeSet::new();
        for codec in request_codecs {
            codec_names.insert(format!("decode{}", codec.name));
            codec_names.insert(format!("revive{}", codec.name));
        }
        for codec in &response_codecs {
            codec_names.insert(format!("encode{}", codec.codec.name));
        }
        for codec in &header_codecs {
            codec_names.insert(format!("encode{}", codec.name));
        }
        output.push_str("import { ");
        output.push_str(&codec_names.into_iter().collect::<Vec<_>>().join(", "));
        output.push_str(" } from ");
        output.push_str(&render_ts_string(&relative_import(
            &relative_path,
            &[model.dirs.msw, TRANSFORM_SUBDIR, file_base],
            &extension,
        )));
        output.push_str(";\n");
    }
    if uses_lossless_reviver {
        output.push_str("import { losslessInt64Reviver as ");
        output.push_str(LOSSLESS_REVIVER_BINDING);
        output.push_str(" } from ");
        output.push_str(&render_ts_string(&relative_import(
            &relative_path,
            &[model.dirs.client, TRANSFORM_SUBDIR, "runtime"],
            &extension,
        )));
        output.push_str(";\n");
    }
    output.push('\n');

    write_source_metadata(&mut output, &operation.source, 0);
    output.push_str(&response_type);
    output.push_str("\ntype ");
    output.push_str(&response_body_name);
    output.push_str(" = ");
    if let Some(response_body_union) = &response_body_union {
        output.push_str("SendableBody<");
        output.push_str(response_body_union);
        output.push('>');
    } else {
        output.push_str("null");
    }
    output.push_str(";\n\n");

    output.push_str("export type ");
    output.push_str(&resolver_input_name);
    output.push_str(" = {\n");
    output.push_str("  request: StrictRequest<never>;\n");
    for (name, group) in parameter_groups {
        // Wrapped rather than rendered differently: the group type comes from the shared renderer,
        // and projection stores `undefined` for a parameter the request omitted. Under
        // exactOptionalPropertyTypes an optional member and a present-and-undefined one are
        // different types, so the wrapper widens exactly the optional members and leaves the
        // required ones alone.
        output.push_str("  ");
        output.push_str(name);
        output.push_str(": Projected<");
        output.push_str(&group);
        output.push_str(">;\n");
    }
    // Typed like the body rather than wrapped like a group: it is one value, and projection never stores `undefined` inside it.
    if let (Some(projected), Some(querystring)) = (&projected_querystring, &operation.querystring) {
        let renderer = factory.worker();
        renderer.set_import_aliases(aliases.clone());
        output.push_str("  ");
        output.push_str(parameter_group_name(ParameterGroup::Querystring));
        output.push_str(": ");
        output.push_str(&renderer.render_querystring_value(querystring, TypeAxis::Application, 2));
        if !projected.required {
            output.push_str(" | undefined");
        }
        output.push_str(";\n");
    }
    if let Some(body) = &projected_body {
        let renderer = factory.worker();
        renderer.set_import_aliases(aliases.clone());
        output.push_str("  body: ");
        output.push_str(&render_request_body_type(&renderer, model, &body.plan, 2));
        if !body.required {
            output.push_str(" | undefined");
        }
        output.push_str(";\n");
    }
    if has_projected_cookies {
        output.push_str("  rawCookies: Record<string, string>;\n");
    } else {
        output.push_str("  cookies: Record<string, string>;\n");
    }
    output.push_str("  respond: <T extends ");
    output.push_str(&response_name);
    output.push_str(">(\n    response: T & NoPayloadGuard<T, ");
    output.push_str(&no_payload_match_union(operation));
    output.push_str(">,\n  ) => ");
    output.push_str(HTTP_RESPONSE_BINDING);
    output.push('<');
    output.push_str(&response_body_name);
    output.push_str(">;\n};\n\n");

    let default_base_url = default_base_url(operation, &model.analyzed.ir.root_servers);
    output.push_str("export function ");
    output.push_str(&handler_name);
    output.push_str("(\n  resolver: (input: ");
    output.push_str(&resolver_input_name);
    output.push_str(") => AsyncResponseResolverReturnType<");
    output.push_str(&response_body_name);
    output.push_str(">,\n  options");
    if default_base_url.is_some() {
        output.push('?');
    }
    output.push_str(": { baseUrl");
    if default_base_url.is_some() {
        output.push('?');
    }
    output.push_str(": string },\n): ");
    output.push_str(HTTP_HANDLER_BINDING);
    output.push_str(" {\n  const resolvedBaseUrl = options");
    if let Some(default_base_url) = default_base_url {
        output.push_str("?.baseUrl ?? ");
        output.push_str(&render_ts_string(&default_base_url));
    } else {
        output.push_str(".baseUrl");
    }
    output.push_str(";\n  const responsePayloads = ");
    output.push_str(&response_payload_map(model, operation, projector));
    output.push_str(" as const;\n");
    if has_response_headers {
        output.push_str("  const responseHeaders = ");
        output.push_str(&render_response_header_descriptors(
            operation,
            &response_headers,
        ));
        output.push_str(" as const;\n");
    }
    if !response_codecs.is_empty() {
        output.push_str("  const responseEncoders: ResponseEncoders = ");
        output.push_str(&render_response_encoders(&response_codecs));
        output.push_str(";\n");
    }
    output.push_str("  const pathPattern = ");
    output.push_str(&render_ts_string(&pattern));
    output.push_str(";\n");
    if has_path_parameters {
        output.push_str("  const pathTemplate: PathTemplate = ");
        output.push_str(&render_path_template(&operation.path_template));
        output.push_str(";\n");
    }
    if let Some(body) = &projected_body {
        output.push_str("  const requestBody: RequestBodyDescriptor & { readonly required: ");
        output.push_str(if body.required { "true" } else { "false" });
        output.push_str(" } = ");
        output.push_str(&body.descriptor);
        output.push_str(";\n");
    }
    if has_path_parameters {
        output.push_str("  return ");
        output.push_str(PATH_TEMPLATE_HANDLER_BINDING);
        output.push_str("<Record<string, string>, never, ");
        output.push_str(&response_body_name);
        output.push_str(">(");
        output.push_str(&method.literal);
        output.push_str(", resolvedBaseUrl, pathPattern, pathTemplate, ");
    } else if let Some(factory) = method.factory {
        output.push_str("  return http.");
        output.push_str(factory);
        output.push_str("<never, never, ");
        output.push_str(&response_body_name);
        output.push_str(">(`${resolvedBaseUrl}${pathPattern}`, ");
    } else {
        output.push_str("  return ");
        output.push_str(METHOD_HANDLER_BINDING);
        output.push_str("<never, never, ");
        output.push_str(&response_body_name);
        output.push_str(">(");
        output.push_str(&method.literal);
        output.push_str(", `${resolvedBaseUrl}${pathPattern}`, ");
    }
    if projected_body.is_some() {
        output.push_str("async ");
    }
    output.push_str(if has_projected_parameters && has_path_parameters {
        "({ request, params, cookies: rawCookies }) => {\n"
    } else {
        "({ request, cookies: rawCookies }) => {\n"
    });
    if has_projected_parameters {
        output.push_str("    const projectionContext: ProjectionContext = {\n      request,\n");
        if has_path_parameters {
            output.push_str("      pathParameters: params,\n");
        }
        output.push_str("      cookies: rawCookies,\n    };\n");
    }
    if let Some(body) = &projected_body {
        let renderer = factory.worker();
        renderer.set_import_aliases(aliases.clone());
        output.push_str("    const body = await projectRequestBody<");
        output.push_str(&render_request_body_type(&renderer, model, &body.plan, 4));
        output.push_str(">(request, requestBody);\n");
    }
    output.push_str("    return resolver({\n      request,\n");
    write_projected_groups(&mut output, model, operation, &projected_parameters);
    if let Some(projected) = &projected_querystring {
        output.push_str("      ");
        output.push_str(parameter_group_name(ParameterGroup::Querystring));
        output.push_str(": projectQuerystring(request, ");
        output.push_str(&projected.descriptor);
        output.push_str("),\n");
    }
    if projected_body.is_some() {
        output.push_str("      body,\n");
    }
    output.push_str(if has_projected_cookies {
        "      rawCookies,\n"
    } else {
        "      cookies: rawCookies,\n"
    });
    output.push_str("      respond: (response) => {\n        const ownsContentType = Object.hasOwn(response, \"contentType\");\n        const ownsBody = Object.hasOwn(response, \"body\");\n        const contentType =\n          ownsContentType &&\n          \"contentType\" in response &&\n          typeof response.contentType === \"string\"\n            ? response.contentType\n            : null;\n        const body =\n          contentType === null && (ownsContentType || ownsBody)\n            ? response\n            : ownsBody && \"body\" in response\n              ? response.body\n              : null;\n");
    if has_response_headers {
        output.push_str("        const headers =\n          Object.hasOwn(response, \"headers\") && \"headers\" in response ? response.headers : undefined;\n");
    }
    output.push_str(
        "        return respondWith(response.status, contentType, body, responsePayloads",
    );
    if !response_codecs.is_empty() {
        output.push_str(", responseEncoders, response.match");
    } else if has_response_headers {
        output.push_str(", undefined, response.match");
    }
    if has_response_headers {
        output.push_str(", responseHeaders, headers");
    }
    output.push_str(");\n      },\n    });\n  });\n}\n");

    emission.register_path(&relative_path, &operation.source);
    emission.files.push(GeneratedFile {
        relative_path,
        content: output,
    });
    if has_codecs {
        let codecs = request_codecs
            .iter()
            .map(|codec| (codec, HandlerCodecDirection::Decode))
            .chain(
                response_codecs
                    .iter()
                    .map(|codec| (&codec.codec, HandlerCodecDirection::Encode)),
            )
            .chain(
                header_codecs
                    .iter()
                    .map(|codec| (codec, HandlerCodecDirection::Encode)),
            )
            .map(|(codec, direction)| HandlerCodec {
                name: codec.name.clone(),
                schema: &codec.schema,
                source: &codec.source,
                direction,
            })
            .collect::<Vec<_>>();
        let codec_path = format!("{}/{TRANSFORM_SUBDIR}/{file_base}.ts", model.dirs.msw);
        let (file, diagnostics) =
            emit_handler_codecs(&factory.worker(), &codecs, &codec_path, &operation.source);
        emission.diagnostics.extend(diagnostics);
        emission.register_path(&file.relative_path, &operation.source);
        emission.files.push(file);
    }
}

/// Takes the emission because the unconstrained-body warning is the one diagnostic here that does
/// not stop the handler being emitted, so it cannot travel in the `Err` channel.
fn plan_projected_body(
    model: &EmissionModel<'_>,
    emission: &mut Emission,
    operation: &Operation,
    projector: &PrimitiveDomainProjector<'_>,
    stem: &str,
) -> Result<Option<ProjectedBody>, Vec<Diagnostic>> {
    let Some(body) = &operation.request_body else {
        return Ok(None);
    };
    let Some(plan) = build_body_plan(&body.media_types, projector) else {
        return Err(vec![body_projection_diagnostic(
            &body.source,
            "the request body declares no usable media type",
        )]);
    };
    let mut diagnostics = Vec::new();
    for media in &body.media_types {
        // Array-modelled form data names its parts by position, not by properties, and a form-data stream names each part by its item schema.
        if matches!(
            media.essence.as_str(),
            "application/x-www-form-urlencoded" | "multipart/form-data"
        ) && media.sequence.is_none()
            && !encodes_by_position(media, projector)
            && let Err(error) = collect_form_properties(&media.schema, projector)
        {
            let reason = match error {
                // Valid OpenAPI that simply declares nothing, so the handler is still emitted —
                // with an empty projection. Said here rather than left to the client's OASTS5113,
                // because that one only runs when the client artifact is enabled and `types + msw`
                // is a configuration the documentation puts in front of people.
                FormPropertiesError::Unconstrained => {
                    emission.diagnostics.push(warning_diagnostic(
                        CODE_UNCONSTRAINED_FORM_BODY,
                        format!(
                            "request media '{}' declares no schema properties, so its handler projects no body fields",
                            media.essence
                        ),
                        &media.source,
                    ));
                    continue;
                }
                FormPropertiesError::NotObject => format!(
                    "request media '{}' requires an object schema to correlate encoded fields with declared properties",
                    media.essence
                ),
            };
            diagnostics.push(body_projection_diagnostic(&media.source, &reason));
        }
    }
    inspect_body_projection(model, &plan, &mut diagnostics);
    if !diagnostics.is_empty() {
        return Err(diagnostics);
    }
    let codecs = request_codecs(model, &plan, stem);
    let descriptor =
        match render_request_body_descriptor(model, &plan, body.required, &body.source, &codecs) {
            Ok(descriptor) => descriptor,
            Err((source, reason)) => {
                return Err(vec![body_projection_diagnostic(&source, &reason)]);
            }
        };
    let codecs = codecs.into_iter().map(RequestCodec::planned).collect();
    Ok(Some(ProjectedBody {
        plan,
        required: body.required,
        descriptor,
        codecs,
    }))
}

/// The descriptor `projectQuerystring` reads an OpenAPI 3.2 querystring with, as an object literal inside the resolver call.
/// A form names the query API keys the client appends after the querystring, so that the handler does not read them as undeclared fields.
fn plan_projected_querystring(
    model: &EmissionModel<'_>,
    operation: &Operation,
    projector: &PrimitiveDomainProjector<'_>,
) -> Result<Option<ProjectedQuerystring>, Vec<Diagnostic>> {
    let Some(querystring) = &operation.querystring else {
        return Ok(None);
    };
    let refuse = |source: &SourceRef, reason: &str| {
        warning_diagnostic(
            CODE_PARAMETER_PROJECTION,
            format!(
                "querystring parameter '{}' cannot be projected into its declared type, so no handler is emitted: {reason}",
                querystring.name
            ),
            source,
        )
    };
    let media = &querystring.media;
    let mut descriptor = String::from("{\n        kind: ");
    let kind = classify_querystring_media(media, projector);
    // A JSON querystring is parsed whole, so an int64 in it reads its exact token as a JSON-content parameter's does; a form reads each int64 field by its shape.
    let lossless = kind == QuerystringMediaClass::Json
        && model
            .transform_facts()
            .reaches_kind(&media.schema, TransformKind::IntegerBigInt);
    match kind {
        QuerystringMediaClass::CallerSerialized => {
            return Err(vec![refuse(
                &querystring.source,
                &format!(
                    "content media type '{}' is caller-serialized and defines no typed inverse",
                    media.full
                ),
            )]);
        }
        QuerystringMediaClass::FormUrlencoded => descriptor.push_str("\"urlencoded\""),
        QuerystringMediaClass::Json => descriptor.push_str("\"json\""),
        QuerystringMediaClass::Text => descriptor.push_str("\"text\""),
    }
    descriptor.push_str(",\n        required: ");
    descriptor.push_str(if querystring.required {
        "true"
    } else {
        "false"
    });
    descriptor.push_str(",\n        sourcePointer: ");
    write_source_pointer_literal(&mut descriptor, &querystring.source);
    descriptor.push_str(",\n        applicationPath: [");
    descriptor.push_str(&render_ts_string(parameter_group_name(
        ParameterGroup::Querystring,
    )));
    descriptor.push_str("],\n");
    if kind == QuerystringMediaClass::FormUrlencoded {
        let reason = match collect_form_properties(&media.schema, projector) {
            Ok(_) => None,
            Err(FormPropertiesError::Unconstrained) => Some("declares no schema properties"),
            Err(FormPropertiesError::NotObject) => Some(
                "requires an object schema to correlate encoded fields with declared properties",
            ),
        };
        if let Some(reason) = reason {
            return Err(vec![refuse(
                &media.source,
                &format!("querystring media '{}' {reason}", media.essence),
            )]);
        }
        let fields = form_fields(media, FieldFraming::Urlencoded, projector);
        let mut diagnostics = Vec::new();
        inspect_urlencoded_fields(model, &fields, &mut diagnostics, refuse);
        for field in &fields {
            // A JSON field decodes to a value nothing checks, so it has no projected type to assign to the declared one.
            if matches!(
                &field.serialization,
                FieldSerializationPlan::Content { media, .. }
                    if media.payloads.first() == Some(&PayloadKind::Json)
            ) {
                diagnostics.push(refuse(
                    &field.source,
                    &format!(
                        "form field '{}' is JSON content, which this artifact decodes without checking it against its type",
                        field.name
                    ),
                ));
            }
        }
        if !diagnostics.is_empty() {
            return Err(diagnostics);
        }
        descriptor.push_str("        fields: [\n");
        write_urlencoded_field_list(&mut descriptor, model, &fields, "          ", &[])
            .map_err(|(source, reason)| vec![refuse(&source, &reason)])?;
        descriptor.push_str("        ],\n        credentialNames: [");
        descriptor.push_str(&render_name_list(operation_api_key_names(
            model,
            operation,
            ParamLocation::Query,
        )));
        descriptor.push_str("],\n");
    } else {
        // The client appends a query API key after the whole JSON or text query string, and that text can hold the same `&` and `=` the appended pair adds, so nothing marks where the querystring ends.
        if let Some(key) = operation_api_key_names(model, operation, ParamLocation::Query)
            .into_iter()
            .next()
        {
            return Err(vec![warning_diagnostic(
                CODE_NONINVERTIBLE_PARAMETER,
                format!(
                    "querystring parameter '{}' is not invertible, so no handler is emitted: the client appends query API key '{key}' to its {} query string, and nothing marks where that value ends",
                    querystring.name,
                    if kind == QuerystringMediaClass::Json {
                        "JSON"
                    } else {
                        "text"
                    }
                ),
                &querystring.source,
            )]);
        }
        if let Some(transform) = unsupported_transform(model, &media.schema) {
            return Err(vec![refuse(
                &querystring.source,
                &format!(
                    "the application type applies {transform} transform this artifact does not reproduce: a handler converts only int64 values, through codecs of its own"
                ),
            )]);
        }
        let shape = render_projection_shape(
            model,
            &media.schema,
            kind == QuerystringMediaClass::Json,
            false,
            0,
            &mut ProjectionLimits::new(),
        )
        .map_err(|reason| vec![refuse(&querystring.source, &reason)])?;
        descriptor.push_str("        shape: ");
        descriptor.push_str(&shape);
        descriptor.push_str(",\n");
        if lossless {
            descriptor.push_str("        lossless: ");
            descriptor.push_str(LOSSLESS_REVIVER_BINDING);
            descriptor.push_str(",\n");
        }
    }
    descriptor.push_str("      }");
    Ok(Some(ProjectedQuerystring {
        required: querystring.required,
        descriptor,
        lossless,
    }))
}

/// The wire names of the API keys the operation's effective security reaches in `location`.
fn operation_api_key_names<'ir>(
    model: &EmissionModel<'ir>,
    operation: &Operation,
    location: ParamLocation,
) -> BTreeSet<&'ir str> {
    let ir = &model.analyzed.ir;
    reachable_api_key_names(
        operation.security.as_ref().unwrap_or(&ir.root_security),
        ir,
        location,
    )
}

/// Names as a comma-separated list of TypeScript string literals.
fn render_name_list<'name>(names: impl IntoIterator<Item = &'name str>) -> String {
    names
        .into_iter()
        .map(render_ts_string)
        .collect::<Vec<_>>()
        .join(", ")
}

fn inspect_body_projection(
    model: &EmissionModel<'_>,
    plan: &BodyPlan,
    diagnostics: &mut Vec<Diagnostic>,
) {
    match plan {
        BodyPlan::TopLevelStream { media, source, .. } => {
            diagnostics.push(streaming_operation_diagnostic(source, media));
        }
        // A JSON sequence is decoded item by item, so like a JSON body it converts an int64 through the handler codec and refuses a date/time transform.
        BodyPlan::Sequence { items, source, .. } => {
            if let Some(transform) = unsupported_transform(model, &items.schema) {
                diagnostics.push(body_projection_diagnostic(
                    source,
                    &format!(
                        "each item's application type applies {transform} transform this artifact does not reproduce: a handler converts only int64 values, through codecs of its own"
                    ),
                ));
            }
        }
        BodyPlan::Json {
            schema: Some(schema),
            source,
            ..
        } => {
            if let Some(transform) = unsupported_transform(model, schema) {
                diagnostics.push(body_projection_diagnostic(
                    source,
                    &format!(
                        "the application type applies {transform} transform this artifact does not reproduce: a handler converts only int64 values, through codecs of its own"
                    ),
                ));
            }
        }
        BodyPlan::FormUrlencoded { fields, .. } => {
            inspect_urlencoded_fields(model, fields, diagnostics, body_projection_diagnostic);
        }
        BodyPlan::Multipart { fields, .. } => {
            for field in fields {
                if let Some(transform) = part_transform(model, field) {
                    diagnostics.push(body_projection_diagnostic(
                        &field.source,
                        &format!(
                            "multipart field '{}' applies {transform} transform this artifact does not reproduce: a handler converts only int64 values, through codecs of its own",
                            field.name
                        ),
                    ));
                }
            }
        }
        BodyPlan::PositionalMultipart { parts, .. } => {
            for (index, part) in parts.prefix.iter().chain(&parts.rest).enumerate() {
                if let Some(transform) = part_transform(model, &part.value) {
                    let slot = if index < parts.prefix.len() {
                        format!("multipart part {index}")
                    } else {
                        "every multipart part past the prefix".to_owned()
                    };
                    diagnostics.push(body_projection_diagnostic(
                        &part.value.source,
                        &format!(
                            "{slot} applies {transform} transform this artifact does not reproduce: a handler converts only int64 values, through codecs of its own"
                        ),
                    ));
                }
            }
        }
        BodyPlan::MultipartSequence { part, .. } => {
            if let Some(transform) = part_transform(model, &part.value) {
                diagnostics.push(body_projection_diagnostic(
                    &part.value.source,
                    &format!(
                        "every multipart part of the stream applies {transform} transform this artifact does not reproduce: a handler converts only int64 values, through codecs of its own"
                    ),
                ));
            }
        }
        BodyPlan::ContentTypeDiscriminated { arms, .. } => {
            for arm in arms {
                inspect_body_projection(model, &arm.plan, diagnostics);
            }
        }
        BodyPlan::Json { schema: None, .. }
        | BodyPlan::TopLevelText { .. }
        | BodyPlan::TopLevelBinary { .. } => {}
    }
}

/// The transform a multipart part's decoded value would need, looking through a nested part into the parts it nests. A binary part arrives as its bytes, which no transform applies to.
fn part_transform(model: &EmissionModel<'_>, field: &FormFieldPlan) -> Option<&'static str> {
    match &field.nested {
        Some(NestedPartsPlan::Positional(parts)) => parts
            .prefix
            .iter()
            .chain(&parts.rest)
            .find_map(|part| part_transform(model, &part.value)),
        Some(NestedPartsPlan::Named(fields)) => {
            fields.iter().find_map(|field| part_transform(model, field))
        }
        None if multipart_field_payload(field) == PayloadKind::Binary => None,
        None => unsupported_transform(model, &field.schema),
    }
}

/// The form fields a handler cannot decode, for a urlencoded request body and a urlencoded querystring alike, each of which words the refusal for itself.
fn inspect_urlencoded_fields(
    model: &EmissionModel<'_>,
    fields: &[FormFieldPlan],
    diagnostics: &mut Vec<Diagnostic>,
    refuse: impl Fn(&SourceRef, &str) -> Diagnostic,
) {
    for field in fields {
        if let Some(transform) = unsupported_transform(model, &field.schema) {
            diagnostics.push(refuse(
                &field.source,
                &format!(
                    "form field '{}' applies {transform} transform this artifact does not reproduce: a handler converts only int64 values, through codecs of its own",
                    field.name
                ),
            ));
        }
        match &field.serialization {
            FieldSerializationPlan::Style {
                style,
                allow_reserved,
                ..
            } => {
                if *allow_reserved {
                    diagnostics.push(refuse(
                        &field.source,
                        &format!(
                            "form field '{}' permits reserved delimiters, so its wire value is not invertible",
                            field.name
                        ),
                    ));
                }
                if !matches!(
                    style,
                    ParamStyle::Form
                        | ParamStyle::SpaceDelimited
                        | ParamStyle::PipeDelimited
                        | ParamStyle::DeepObject
                ) {
                    diagnostics.push(refuse(
                        &field.source,
                        &format!(
                            "form field '{}' uses a serialization style that has no form-body inverse",
                            field.name
                        ),
                    ));
                }
            }
            FieldSerializationPlan::Content { .. } | FieldSerializationPlan::ByValue { .. } => {
                let media = field
                    .serialization
                    .content_media()
                    .expect("a urlencoded field is text, so it is never sent by its value");
                if field.wrapper.wrapped {
                    diagnostics.push(refuse(
                        &field.source,
                        &format!(
                            "form field '{}' selects among media types that are not represented on the wire",
                            field.name
                        ),
                    ));
                }
                if media.payloads.first() == Some(&PayloadKind::Binary) {
                    diagnostics.push(refuse(
                        &field.source,
                        &format!(
                            "form field '{}' has a binary payload that form-urlencoded cannot carry",
                            field.name
                        ),
                    ));
                }
            }
        }
    }
}

/// The transform a request position reaches that a handler does not reproduce: a date/time one, whose wire grammar no handler codec decodes. An int64 alone is decoded by the handler's own codecs or by its projection shape.
fn unsupported_transform(model: &EmissionModel<'_>, schema: &SchemaNode) -> Option<&'static str> {
    super::client::reaches_non_integer_transform(model, schema).then_some("a date/time")
}

fn response_transform_diagnostics(
    model: &EmissionModel<'_>,
    operation: &Operation,
    projector: &PrimitiveDomainProjector<'_>,
) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    for response in &operation.responses {
        for media in &response.media_types {
            // A multipart stream's parts are written by their own payload kinds, and a part the kernel cannot frame refuses the operation.
            match handler_stream_part_of(media, projector) {
                Err(reason) => {
                    diagnostics.push(response_body_projection_diagnostic(
                        &media.source,
                        &format!(
                            "response '{}' media '{}' is streamed by its itemSchema, but {reason}",
                            response_status_key(&response.status),
                            media.full
                        ),
                    ));
                    continue;
                }
                Ok(Some(stream_part)) => {
                    // A text part is written with `String`, which keeps a bigint's digits but writes a `Date` or a Temporal value in a form its item schema does not describe.
                    if part_writes_text(&stream_part.value)
                        && super::client::reaches_non_integer_transform(
                            model,
                            &stream_part.value.schema,
                        )
                    {
                        diagnostics.push(response_body_projection_diagnostic(
                            &media.source,
                            &format!(
                                "response '{}' media '{}' applies a date/time transform this artifact does not reproduce: the kernel writes each text part from its value as a string",
                                response_status_key(&response.status),
                                media.full
                            ),
                        ));
                        continue;
                    }
                }
                Ok(None) => {}
            }
            // A value written with `JSON.stringify` converts its int64 through the handler's codec (`response_codecs`), but a text event writes its `data` and `event` as strings and its `retry` as a safe integer number, which no bigint is; its `id` is written with `String`, which keeps a bigint's digits.
            if response_payload_kind(media, projector) == "sse-text"
                && model.text_event_int64(&media.schema) == Some(TextEventInt64::FramedField)
            {
                diagnostics.push(response_body_projection_diagnostic(
                    &media.source,
                    &format!(
                        "response '{}' media '{}' applies an int64 transform to an event's data, event or retry field, which the kernel writes as a string or a safe integer number rather than a bigint",
                        response_status_key(&response.status),
                        media.full
                    ),
                ));
            }
        }
    }
    diagnostics
}

/// The part an MSW handler frames each item of an OpenAPI 3.2 multipart stream response as: `Ok(None)` for a media type that is no such stream, and the reason the kernel cannot frame it when it cannot.
fn handler_stream_part_of(
    media: &crate::ir::MediaType,
    projector: &PrimitiveDomainProjector<'_>,
) -> Result<Option<PositionalPartPlan>, &'static str> {
    if !matches!(
        classify_response_media(media, projector),
        ResponseMediaKind::Streaming(StreamKind::Sequence(SequenceKind::Multipart))
    ) {
        return Ok(None);
    }
    let part =
        handler_stream_part(media, projector).ok_or("its item names no part of the form data")?;
    if part.value.nested.is_some() {
        return Err(
            "each part carries a multipart body of its own, which a handler does not frame",
        );
    }
    Ok(Some(part))
}

/// Whether the kernel writes some value of a part as text: under a text media it admits, or as the text a styled primitive of form data is.
fn part_writes_text(field: &FormFieldPlan) -> bool {
    field_payload(field) == "text"
        || matches!(field.serialization, FieldSerializationPlan::ByValue { .. })
        || field
            .serialization
            .content_media()
            .is_some_and(|media| media.payloads.contains(&PayloadKind::Text))
}

/// Whether the kernel writes some value of a part with `JSON.stringify`: under a JSON media it admits, or as the JSON a styled part of form data is.
fn part_writes_json(field: &FormFieldPlan) -> bool {
    field_payload(field) == "json"
        || matches!(field.serialization, FieldSerializationPlan::ByValue { .. })
        || field
            .serialization
            .content_media()
            .is_some_and(|media| media.payloads.contains(&PayloadKind::Json))
}

/// The operation streams, so this artifact emits nothing for it. Warning severity is the whole
/// point: `pipeline` discards every generated file when any error is raised, so an error here would
/// make one streaming operation refuse the entire document's handlers.
fn streaming_operation_diagnostic(source: &SourceRef, media: &str) -> Diagnostic {
    warning_diagnostic(
        CODE_STREAMING_OPERATION,
        format!(
            "operation streams media '{media}', which has no buffered value a handler could project, so no handler is emitted"
        ),
        source,
    )
}

fn body_projection_diagnostic(source: &SourceRef, reason: &str) -> Diagnostic {
    warning_diagnostic(
        CODE_BODY_PROJECTION,
        format!(
            "request body cannot be projected into its declared type, so no handler is emitted: {reason}"
        ),
        source,
    )
}

fn response_body_projection_diagnostic(source: &SourceRef, reason: &str) -> Diagnostic {
    warning_diagnostic(
        CODE_BODY_PROJECTION,
        format!(
            "response body cannot be encoded from its declared type, so no handler is emitted: {reason}"
        ),
        source,
    )
}

fn render_request_body_descriptor(
    model: &EmissionModel<'_>,
    plan: &BodyPlan,
    required: bool,
    source: &SourceRef,
    codecs: &[RequestCodec<'_>],
) -> Result<String, (SourceRef, String)> {
    let mut output = String::from("{ required: ");
    output.push_str(if required { "true" } else { "false" });
    output.push_str(", discriminated: ");
    output.push_str(
        if matches!(plan, BodyPlan::ContentTypeDiscriminated { .. }) {
            "true"
        } else {
            "false"
        },
    );
    output.push_str(", sourcePointer: ");
    write_source_pointer_literal(&mut output, source);
    output.push_str(", media: [\n");
    match plan {
        BodyPlan::ContentTypeDiscriminated { arms, .. } => {
            for arm in arms {
                output.push_str("    ");
                write_request_body_media_descriptor(&mut output, model, &arm.plan, codecs)?;
                output.push_str(",\n");
            }
        }
        BodyPlan::Json { .. }
        | BodyPlan::TopLevelText { .. }
        | BodyPlan::TopLevelBinary { .. }
        | BodyPlan::TopLevelStream { .. }
        | BodyPlan::Sequence { .. }
        | BodyPlan::FormUrlencoded { .. }
        | BodyPlan::Multipart { .. }
        | BodyPlan::PositionalMultipart { .. }
        | BodyPlan::MultipartSequence { .. } => {
            output.push_str("    ");
            write_request_body_media_descriptor(&mut output, model, plan, codecs)?;
            output.push_str(",\n");
        }
    }
    output.push_str("  ] }");
    Ok(output)
}

fn write_request_body_media_descriptor(
    output: &mut String,
    model: &EmissionModel<'_>,
    plan: &BodyPlan,
    codecs: &[RequestCodec<'_>],
) -> Result<(), (SourceRef, String)> {
    let (media, kind, source) = match plan {
        BodyPlan::Json { media, source, .. } => (media, "json", source),
        BodyPlan::TopLevelText { media, source, .. } => (media, "text", source),
        BodyPlan::TopLevelBinary { media, source, .. } => (media, "binary", source),
        BodyPlan::MultipartSequence { media, source, .. } => (media, "multipart-stream", source),
        BodyPlan::PositionalMultipart { media, source, .. } => {
            (media, "multipart-positional", source)
        }
        BodyPlan::FormUrlencoded { media, source, .. } => (media, "urlencoded", source),
        BodyPlan::Multipart { media, source, .. } => (media, "multipart", source),
        BodyPlan::Sequence {
            media,
            items,
            source,
        } => (media, items.kind.json_framing().unwrap_or_default(), source),
        BodyPlan::TopLevelStream { source, .. } => {
            // Unreachable from any document: `inspect_body_projection` recurses into
            // content-discriminated arms and refuses a stream — nested or top-level — before the
            // descriptor is rendered at all. The arm stays because the match must be exhaustive,
            // and because a refusal is the right answer if some future path does reach it.
            return Err((
                source.clone(),
                "a streaming request body has no buffered value a handler could project".to_owned(),
            ));
        }
        BodyPlan::ContentTypeDiscriminated { .. } => {
            return Err((
                SourceRef::default(),
                "a nested content-type discriminator has no wire representation".to_owned(),
            ));
        }
    };
    output.push_str("{ media: ");
    output.push_str(&render_ts_string(media));
    output.push_str(", kind: ");
    output.push_str(&render_ts_string(kind));
    output.push_str(", sourcePointer: ");
    write_source_pointer_literal(output, source);
    if let BodyPlan::FormUrlencoded { fields, .. } = plan {
        output.push_str(", fields: [\n");
        write_urlencoded_field_list(output, model, fields, "      ", codecs)?;
        output.push_str("    ]");
    } else if let BodyPlan::Multipart { fields, .. } = plan {
        output.push_str(", fields: [\n");
        for field in fields {
            output.push_str("      ");
            write_multipart_field_descriptor(output, model, field, codecs)?;
            output.push_str(",\n");
        }
        output.push_str("    ]");
    } else if let BodyPlan::PositionalMultipart { parts, .. } = plan {
        output.push_str(", parts: ");
        write_positional_parts_descriptor(output, model, parts, codecs)?;
    } else if let BodyPlan::MultipartSequence { part, limit, .. } = plan {
        output.push_str(", part: ");
        write_positional_part_members(output, model, part, codecs)?;
        // A streamed part's declared headers reach the handler, which requires them as the client does.
        write_part_headers(output, &part.headers);
        output.push_str(" }, limit: ");
        output.push_str(&limit.to_string());
    }
    write_json_decoder(output, media_codec(codecs, plan));
    output.push_str(" }");
    Ok(())
}

/// The `parts` of a body ordered by position, on one line: `rest` is `null` exactly when the tuple is `closed`.
fn write_positional_parts_descriptor(
    output: &mut String,
    model: &EmissionModel<'_>,
    parts: &PositionalPartsPlan,
    codecs: &[RequestCodec<'_>],
) -> Result<(), (SourceRef, String)> {
    output.push_str("{ prefix: [");
    for (index, part) in parts.prefix.iter().enumerate() {
        if index > 0 {
            output.push_str(", ");
        }
        write_positional_part_descriptor(output, model, part, codecs)?;
    }
    output.push_str("], rest: ");
    match &parts.rest {
        Some(rest) => {
            write_positional_part_descriptor(output, model, rest, codecs)?;
            output.push_str(", closed: false");
        }
        None => output.push_str("null, closed: true"),
    }
    output.push_str(", required: ");
    output.push_str(&parts.required.to_string());
    output.push_str(" }");
    Ok(())
}

/// One part of a body ordered by position: how it is named and how its value decodes. Its declared headers are not checked, so they are not described.
fn write_positional_part_descriptor(
    output: &mut String,
    model: &EmissionModel<'_>,
    part: &PositionalPartPlan,
    codecs: &[RequestCodec<'_>],
) -> Result<(), (SourceRef, String)> {
    write_positional_part_members(output, model, part, codecs)?;
    output.push_str(" }");
    Ok(())
}

/// A positional part descriptor up to its closing brace: its naming, its content, its filename flag and its nested parts.
fn write_positional_part_members(
    output: &mut String,
    model: &EmissionModel<'_>,
    part: &PositionalPartPlan,
    codecs: &[RequestCodec<'_>],
) -> Result<(), (SourceRef, String)> {
    output.push_str("{ naming: ");
    match &part.naming {
        PartNaming::Unnamed => output.push_str("{ kind: \"unnamed\" }"),
        PartNaming::Named(name) => {
            output.push_str("{ kind: \"named\", name: ");
            output.push_str(&render_ts_string(name));
            output.push_str(" }");
        }
        PartNaming::Caller => output.push_str("{ kind: \"caller\" }"),
    }
    write_part_content_descriptor(output, &part.value, codecs)?;
    if part.value.wrapper.filename {
        output.push_str(", filename: true");
    }
    write_nested_parts_descriptor(output, model, &part.value, codecs)
}

/// A nested part's `nested` member: the positional parts or the fields its own body decodes by.
fn write_nested_parts_descriptor(
    output: &mut String,
    model: &EmissionModel<'_>,
    field: &FormFieldPlan,
    codecs: &[RequestCodec<'_>],
) -> Result<(), (SourceRef, String)> {
    match &field.nested {
        None => {}
        Some(NestedPartsPlan::Positional(parts)) => {
            output.push_str(", nested: ");
            write_positional_parts_descriptor(output, model, parts, codecs)?;
        }
        Some(NestedPartsPlan::Named(fields)) => {
            output.push_str(", nested: [");
            for (index, nested) in fields.iter().enumerate() {
                if index > 0 {
                    output.push_str(", ");
                }
                write_multipart_field_descriptor(output, model, nested, codecs)?;
            }
            output.push(']');
        }
    }
    Ok(())
}

/// One indented line per field, the list a urlencoded request body and a urlencoded querystring descriptor both carry; a querystring refuses a JSON field, so it has no codecs.
fn write_urlencoded_field_list(
    output: &mut String,
    model: &EmissionModel<'_>,
    fields: &[FormFieldPlan],
    indent: &str,
    codecs: &[RequestCodec<'_>],
) -> Result<(), (SourceRef, String)> {
    for field in fields {
        output.push_str(indent);
        write_urlencoded_field_descriptor(output, model, field, codecs)?;
        output.push_str(",\n");
    }
    Ok(())
}

fn write_urlencoded_field_descriptor(
    output: &mut String,
    model: &EmissionModel<'_>,
    field: &FormFieldPlan,
    codecs: &[RequestCodec<'_>],
) -> Result<(), (SourceRef, String)> {
    output.push_str("{ name: ");
    output.push_str(&render_ts_string(&field.name));
    output.push_str(", required: ");
    output.push_str(if field.required { "true" } else { "false" });
    output.push_str(", sourcePointer: ");
    write_source_pointer_literal(output, &field.source);
    match &field.serialization {
        FieldSerializationPlan::Style { style, explode, .. } => {
            let helper = match style {
                ParamStyle::Form if *explode => "query-form-explode",
                ParamStyle::Form => "query-form",
                ParamStyle::SpaceDelimited => "query-space-delimited",
                ParamStyle::PipeDelimited => "query-pipe-delimited",
                ParamStyle::DeepObject => "query-deep-object-extended",
                ParamStyle::Simple
                | ParamStyle::Label
                | ParamStyle::Matrix
                | ParamStyle::Cookie => {
                    return Err((
                        field.source.clone(),
                        format!(
                            "form field '{}' uses a serialization style that has no form-body inverse",
                            field.name
                        ),
                    ));
                }
            };
            output.push_str(", decoder: \"style\", helper: ");
            output.push_str(&render_ts_string(helper));
            output.push_str(", shape: ");
            output.push_str(&render_body_field_shape(model, field, false)?);
        }
        FieldSerializationPlan::Content { .. } | FieldSerializationPlan::ByValue { .. } => {
            match field
                .serialization
                .content_media()
                .expect("a urlencoded field is text, so it is never sent by its value")
                .payloads
                .first()
            {
                Some(PayloadKind::Json) => {
                    output.push_str(", decoder: \"json\"");
                    write_json_decoder(output, part_codec(codecs, field));
                }
                Some(PayloadKind::Text) => {
                    output.push_str(", decoder: \"text\", shape: ");
                    output.push_str(&render_body_field_shape(model, field, false)?);
                }
                Some(PayloadKind::Binary) | None => {
                    return Err((
                        field.source.clone(),
                        format!(
                            "form field '{}' has no form-urlencoded payload decoder",
                            field.name
                        ),
                    ));
                }
            }
        }
    }
    output.push_str(" }");
    Ok(())
}

fn render_body_field_shape(
    model: &EmissionModel<'_>,
    field: &FormFieldPlan,
    content_json: bool,
) -> Result<String, (SourceRef, String)> {
    render_projection_shape(
        model,
        &field.schema,
        content_json,
        false,
        0,
        &mut ProjectionLimits::new(),
    )
    .map_err(|reason| {
        (
            field.source.clone(),
            format!(
                "form field '{}' cannot be decoded from its serialized value: {reason}",
                field.name
            ),
        )
    })
}

fn write_multipart_field_descriptor(
    output: &mut String,
    model: &EmissionModel<'_>,
    field: &FormFieldPlan,
    codecs: &[RequestCodec<'_>],
) -> Result<(), (SourceRef, String)> {
    output.push_str("{ name: ");
    output.push_str(&render_ts_string(&field.name));
    output.push_str(", required: ");
    output.push_str(if field.required { "true" } else { "false" });
    output.push_str(", sourcePointer: ");
    write_source_pointer_literal(output, &field.source);
    output.push_str(", repeated: ");
    output.push_str(if field_repeats(model, field) {
        "true"
    } else {
        "false"
    });
    write_part_content_descriptor(output, field, codecs)?;
    output.push_str(", filename: ");
    output.push_str(if field.wrapper.filename {
        "true"
    } else {
        "false"
    });
    write_nested_parts_descriptor(output, model, field, codecs)?;
    output.push_str(" }");
    Ok(())
}

/// A part's `payload` and `contentType` members, then `payloads` where the sender selects the media; a nested part's payload is `"multipart"`.
fn write_part_content_descriptor(
    output: &mut String,
    field: &FormFieldPlan,
    codecs: &[RequestCodec<'_>],
) -> Result<(), (SourceRef, String)> {
    output.push_str(", payload: ");
    output.push_str(&render_ts_string(part_payload_name(field)));
    write_part_scalar(output, field);
    write_json_decoder(output, part_codec(codecs, field));
    output.push_str(", contentType: ");
    match &field.serialization {
        FieldSerializationPlan::Style { .. } => output.push_str("{ kind: \"none\" }"),
        // A sender following the document may label a part with a `text/*` media type it declares although its value has no text form, so that media decodes its JSON too.
        FieldSerializationPlan::Content {
            media,
            json_aliases,
            ..
        } if field.wrapper.wrapped || !json_aliases.is_empty() => {
            output.push_str("{ kind: \"selected\", admitted: [");
            output.push_str(
                &media
                    .values
                    .iter()
                    .chain(json_aliases)
                    .map(|value| render_ts_string(value))
                    .collect::<Vec<_>>()
                    .join(", "),
            );
            output.push_str("] }, payloads: [");
            output.push_str(
                &media
                    .payloads
                    .iter()
                    .copied()
                    .chain(json_aliases.iter().map(|_| PayloadKind::Json))
                    .map(|payload| render_ts_string(payload.as_str()))
                    .collect::<Vec<_>>()
                    .join(", "),
            );
            output.push(']');
        }
        FieldSerializationPlan::ByValue { media, .. } => {
            super::client::write_by_value_content_type(output, media);
        }
        FieldSerializationPlan::Content { media, .. } => {
            let Some(value) = media.values.first() else {
                return Err((
                    field.source.clone(),
                    format!(
                        "multipart field '{}' has no declared part media type",
                        field.name
                    ),
                ));
            };
            output.push_str("{ kind: \"fixed\", value: ");
            output.push_str(&render_ts_string(value));
            output.push_str(" }");
        }
    }
    Ok(())
}

/// A part descriptor's `scalar` member, written only for a part whose text carries a scalar (`ScalarPartKind`), with the string literals it keeps as strings; the kernel converts that text back to the value it decodes to, or refuses every text of a `never` part.
fn write_part_scalar(output: &mut String, field: &FormFieldPlan) {
    crate::emit::push_part_scalar(output, field.scalar, &field.scalar_literals);
}

fn write_source_pointer_literal(output: &mut String, source: &SourceRef) {
    output.push_str("{ logicalSourceId: ");
    output.push_str(&render_ts_string(&source.source_id));
    output.push_str(", jsonPointer: ");
    output.push_str(&render_ts_string(source.display_pointer()));
    output.push_str(" }");
}

/// The `payload` a part descriptor names: a nested part decodes by its own parts, any other by its payload kind.
fn part_payload_name(field: &FormFieldPlan) -> &'static str {
    if field.nested.is_some() {
        "multipart"
    } else {
        multipart_field_payload(field).as_str()
    }
}

/// The payload kind of a part that is not nested.
fn multipart_field_payload(field: &FormFieldPlan) -> PayloadKind {
    match &field.serialization {
        FieldSerializationPlan::Content { media, .. } => media
            .payloads
            .first()
            .copied()
            .unwrap_or(PayloadKind::Binary),
        // Its value picks the payload, and a value with a text form takes text.
        FieldSerializationPlan::ByValue { .. } => PayloadKind::Text,
        FieldSerializationPlan::Style { .. } => match &field.schema {
            SchemaNode::Primitive {
                ty: PrimitiveType::String,
                format: Some(format),
                ..
            } if format == "binary" => PayloadKind::Binary,
            SchemaNode::Object { .. } | SchemaNode::Tuple { .. } => PayloadKind::Json,
            SchemaNode::Ref { .. }
            | SchemaNode::Primitive { .. }
            | SchemaNode::Finite { .. }
            | SchemaNode::Array { .. }
            | SchemaNode::AllOf { .. }
            | SchemaNode::OneOf { .. }
            | SchemaNode::AnyOf { .. }
            | SchemaNode::Any { .. }
            | SchemaNode::Never { .. }
            | SchemaNode::Unknown { .. } => PayloadKind::Text,
        },
    }
}

/// Whether a multipart field is sent as one part per array element: by name an array value repeats (OAS 3.2 §4.14.5.1), while a positional part carries its whole value.
fn field_repeats(model: &EmissionModel<'_>, field: &FormFieldPlan) -> bool {
    field.position == PartPosition::ByName
        && schema_is_array(model, &field.schema, &mut BTreeSet::new())
}

fn schema_is_array(
    model: &EmissionModel<'_>,
    schema: &SchemaNode,
    visited: &mut BTreeSet<(String, String)>,
) -> bool {
    match schema {
        SchemaNode::Array { .. } => true,
        SchemaNode::Ref { target, .. } => {
            let key = (target.source_id.clone(), target.json_pointer.clone());
            if !visited.insert(key) {
                return false;
            }
            model
                .schema_target(&target.source_id, &target.json_pointer)
                .and_then(|target| model.analyzed.ir.schemas.get(target.index))
                .is_some_and(|target| schema_is_array(model, &target.schema, visited))
        }
        SchemaNode::Primitive { .. }
        | SchemaNode::Finite { .. }
        | SchemaNode::Object { .. }
        | SchemaNode::Tuple { .. }
        | SchemaNode::AllOf { .. }
        | SchemaNode::OneOf { .. }
        | SchemaNode::AnyOf { .. }
        | SchemaNode::Any { .. }
        | SchemaNode::Never { .. }
        | SchemaNode::Unknown { .. } => false,
    }
}

fn render_request_body_type(
    renderer: &TypesEmitter<'_, '_>,
    model: &EmissionModel<'_>,
    plan: &BodyPlan,
    indent: usize,
) -> String {
    match plan {
        BodyPlan::Json { schema, .. } => schema.as_ref().map_or_else(
            || "unknown".to_owned(),
            |schema| {
                renderer.render_type(schema, TypePosition::Request, TypeAxis::Application, indent)
            },
        ),
        BodyPlan::TopLevelText { .. } => "string".to_owned(),
        BodyPlan::TopLevelBinary { .. } => "Uint8Array".to_owned(),
        // The kernel decodes the parts lazily as the resolver iterates them.
        BodyPlan::MultipartSequence { part, .. } => format!(
            "AsyncIterable<{}>",
            render_stream_request_part_type(renderer, model, part, indent)
        ),
        BodyPlan::PositionalMultipart { parts, .. } => {
            render_positional_handler_type(renderer, model, parts, indent)
        }
        // Unreachable: a streaming operation is refused before any type is rendered for it. The
        // arm exists so adding a body kind is a compile error here rather than a silent `unknown`.
        BodyPlan::TopLevelStream { .. } => "never".to_owned(),
        // The kernel decodes the items lazily as the resolver iterates them.
        BodyPlan::Sequence { items, .. } => format!(
            "AsyncIterable<{}>",
            renderer.render_type(
                &items.schema,
                TypePosition::Request,
                TypeAxis::Application,
                indent
            )
        ),
        BodyPlan::FormUrlencoded { fields, .. } => {
            render_projected_form_type(renderer, model, fields, false, indent)
        }
        BodyPlan::Multipart { fields, .. } => {
            render_projected_form_type(renderer, model, fields, true, indent)
        }
        BodyPlan::ContentTypeDiscriminated { arms, all_concrete } => arms
            .iter()
            .map(|arm| {
                let discriminant = if *all_concrete {
                    render_ts_string(&arm.media)
                } else {
                    "string".to_owned()
                };
                format!(
                    "{{ contentType: {discriminant}; body: {} }}",
                    render_request_body_type(renderer, model, &arm.plan, indent)
                )
            })
            .collect::<Vec<_>>()
            .join(" | "),
    }
}

fn render_projected_form_type(
    renderer: &TypesEmitter<'_, '_>,
    model: &EmissionModel<'_>,
    fields: &[FormFieldPlan],
    multipart: bool,
    indent: usize,
) -> String {
    let mut output = String::from("{\n");
    for field in fields {
        output.push_str(&" ".repeat(indent + 2));
        output.push_str(&render_property_key(&field.name));
        if !field.required {
            output.push('?');
        }
        output.push_str(": ");
        if multipart
            && (field.nested.is_some()
                || multipart_field_payload(field) == PayloadKind::Binary
                || mixed_part_payloads(field).is_some())
        {
            let value = render_part_value_type(renderer, model, field, indent + 2);
            if field_repeats(model, field) {
                output.push_str(&parenthesize_slot(value));
                output.push_str("[]");
            } else {
                output.push_str(&value);
            }
        } else if multipart {
            output.push_str(&render_decoded_part_type(
                renderer,
                model,
                field,
                indent + 2,
            ));
        } else {
            output.push_str(&renderer.render_type(
                &field.schema,
                TypePosition::Request,
                TypeAxis::Application,
                indent + 2,
            ));
        }
        output.push_str(";\n");
    }
    output.push_str(&" ".repeat(indent));
    output.push('}');
    output
}

/// The value a multipart part decoded by its schema takes: the schema's type, or for a text part, which never decodes to `null`, that type without it (`PartDecodedType::WithoutNull`), dropped from each item of a part repeated by name.
fn render_decoded_part_type(
    renderer: &TypesEmitter<'_, '_>,
    model: &EmissionModel<'_>,
    field: &FormFieldPlan,
    indent: usize,
) -> String {
    let render = |schema: &SchemaNode| {
        renderer.render_type(schema, TypePosition::Request, TypeAxis::Application, indent)
    };
    match field.decoded {
        PartDecodedType::Schema => render(&field.schema),
        PartDecodedType::WithoutNull if field_repeats(model, field) => {
            format!(
                "{NULL_EXCLUDING_GENERIC}<{}>[]",
                repeated_item_type(&field.schema, render)
            )
        }
        PartDecodedType::WithoutNull => {
            format!("{NULL_EXCLUDING_GENERIC}<{}>", render(&field.schema))
        }
    }
}

/// Whether some multipart part of a request body decodes to its schema's type without `null` (`PartDecodedType::WithoutNull`), so a module rendering the body names the global `NonNullable`, which a component import of that name must not shadow.
fn body_decodes_without_null(plan: &BodyPlan) -> bool {
    fn field_decodes_without_null(field: &FormFieldPlan) -> bool {
        field.decoded == PartDecodedType::WithoutNull
            || match &field.nested {
                Some(NestedPartsPlan::Positional(parts)) => parts_decode_without_null(parts),
                Some(NestedPartsPlan::Named(fields)) => {
                    fields.iter().any(field_decodes_without_null)
                }
                None => false,
            }
    }
    fn parts_decode_without_null(parts: &PositionalPartsPlan) -> bool {
        parts
            .prefix
            .iter()
            .chain(&parts.rest)
            .any(|part| field_decodes_without_null(&part.value))
    }
    match plan {
        BodyPlan::PositionalMultipart { parts, .. } => parts_decode_without_null(parts),
        BodyPlan::MultipartSequence { part, .. } => field_decodes_without_null(&part.value),
        BodyPlan::Multipart { fields, .. } => fields.iter().any(field_decodes_without_null),
        BodyPlan::ContentTypeDiscriminated { arms, .. } => {
            arms.iter().any(|arm| body_decodes_without_null(&arm.plan))
        }
        BodyPlan::Json { .. }
        | BodyPlan::TopLevelText { .. }
        | BodyPlan::TopLevelBinary { .. }
        | BodyPlan::TopLevelStream { .. }
        | BodyPlan::Sequence { .. }
        | BodyPlan::FormUrlencoded { .. } => false,
    }
}

/// The value one multipart part decodes to: `Uint8Array` for a binary part, the tuple or object a nested part's own parts make up, and otherwise its schema's type.
fn render_part_value_type(
    renderer: &TypesEmitter<'_, '_>,
    model: &EmissionModel<'_>,
    field: &FormFieldPlan,
    indent: usize,
) -> String {
    match &field.nested {
        Some(NestedPartsPlan::Positional(parts)) => {
            render_positional_handler_type(renderer, model, parts, indent)
        }
        Some(NestedPartsPlan::Named(fields)) => {
            render_projected_form_type(renderer, model, fields, true, indent)
        }
        None => match mixed_part_payloads(field) {
            // A part whose media mix text and bytes arrives as a string, as bytes, or as the value a JSON media carries, by the media it was sent under, one item of it for a part repeated by name.
            Some(payloads) => {
                let schema = if field_repeats(model, field) {
                    schema_array_items(model, &field.schema, &mut HashSet::new())
                        .unwrap_or(&field.schema)
                } else {
                    &field.schema
                };
                let mut members: Vec<String> = Vec::new();
                for payload in payloads {
                    let member = match payload {
                        PayloadKind::Text => "string".to_owned(),
                        PayloadKind::Binary => "Uint8Array".to_owned(),
                        PayloadKind::Json => renderer.render_type(
                            schema,
                            TypePosition::Request,
                            TypeAxis::Application,
                            indent,
                        ),
                    };
                    if !members.contains(&member) {
                        members.push(member);
                    }
                }
                members.join(" | ")
            }
            None if multipart_field_payload(field) == PayloadKind::Binary => {
                "Uint8Array".to_owned()
            }
            None => render_decoded_part_type(renderer, model, field, indent),
        },
    }
}

/// The payload kind of each media a part admits, when they mix text and bytes (`FieldFraming::PerMedia`), and `None` for any other part.
fn mixed_part_payloads(field: &FormFieldPlan) -> Option<&[PayloadKind]> {
    if field.is_binary_upload() || !field.admits_upload() {
        return None;
    }
    field
        .serialization
        .content_media()
        .map(|media| media.payloads.as_slice())
}

/// The array a body ordered by position decodes to: its prefix slots, those past the required count optional, then its rest slot repeated. A part of array-modelled form data is the one-member object its name keys (OAS 3.2 §4.14.5.3).
fn render_positional_handler_type(
    renderer: &TypesEmitter<'_, '_>,
    model: &EmissionModel<'_>,
    parts: &PositionalPartsPlan,
    indent: usize,
) -> String {
    let slot = |part: &PositionalPartPlan| {
        render_named_part_type(
            &part.naming,
            render_part_value_type(renderer, model, &part.value, indent),
        )
    };
    let mut slots = parts
        .prefix
        .iter()
        .map(|part| {
            let rendered = slot(part);
            if part.value.required {
                rendered
            } else {
                format!("{}?", parenthesize_slot(rendered))
            }
        })
        .collect::<Vec<_>>();
    if let Some(rest) = &parts.rest {
        slots.push(format!("...{}[]", parenthesize_slot(slot(rest))));
    }
    format!("[{}]", slots.join(", "))
}

/// A decoded part's value under its naming: the value itself for an unnamed part, and the one-member object its name keys for a part of array-modelled form data (OAS 3.2 §4.14.5.3).
fn render_named_part_type(naming: &PartNaming, value: String) -> String {
    match naming {
        PartNaming::Unnamed => value,
        PartNaming::Named(name) => format!("{{ {}: {value} }}", render_property_key(name)),
        PartNaming::Caller => format!("{{ [name: string]: {value} }}"),
    }
}

/// One item a handler reads from a streamed multipart request body: a part decoded as a part ordered by position is, and for an unnamed part that declares headers a `{ body, headers }` wrapper carrying each header's received text, the required ones always present.
fn render_stream_request_part_type(
    renderer: &TypesEmitter<'_, '_>,
    model: &EmissionModel<'_>,
    part: &PositionalPartPlan,
    indent: usize,
) -> String {
    let value = render_named_part_type(
        &part.naming,
        render_part_value_type(renderer, model, &part.value, indent),
    );
    // A part of form data declares no header a handler reads (`PositionalPartPlan::headers`).
    if part.headers.is_empty() {
        return value;
    }
    let headers = part
        .headers
        .iter()
        .map(|header| {
            format!(
                "{}{}: string",
                render_property_key(&header.name),
                if header.required { "" } else { "?" }
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    format!("{{ body: {value}; headers: {{ {headers} }} }}")
}

fn collect_request_body_imports(
    renderer: &TypesEmitter<'_, '_>,
    plan: &BodyPlan,
    imports: &mut BTreeMap<String, BTreeSet<String>>,
) {
    match plan {
        BodyPlan::Json {
            schema: Some(schema),
            ..
        } => renderer.collect_operation_imports(
            schema,
            TypePosition::Request,
            TypeAxis::Application,
            imports,
        ),
        BodyPlan::Sequence { items, .. } => renderer.collect_operation_imports(
            &items.schema,
            TypePosition::Request,
            TypeAxis::Application,
            imports,
        ),
        BodyPlan::FormUrlencoded { fields, .. } => {
            for field in fields {
                renderer.collect_operation_imports(
                    &field.schema,
                    TypePosition::Request,
                    TypeAxis::Application,
                    imports,
                );
            }
        }
        BodyPlan::Multipart { fields, .. } => {
            for field in fields {
                collect_part_imports(renderer, field, imports);
            }
        }
        BodyPlan::PositionalMultipart { parts, .. } => {
            for part in parts.prefix.iter().chain(&parts.rest) {
                collect_part_imports(renderer, &part.value, imports);
            }
        }
        BodyPlan::MultipartSequence { part, .. } => {
            collect_part_imports(renderer, &part.value, imports);
        }
        BodyPlan::ContentTypeDiscriminated { arms, .. } => {
            for arm in arms {
                collect_request_body_imports(renderer, &arm.plan, imports);
            }
        }
        BodyPlan::Json { schema: None, .. }
        | BodyPlan::TopLevelText { .. }
        | BodyPlan::TopLevelBinary { .. }
        | BodyPlan::TopLevelStream { .. } => {}
    }
}

/// The components a multipart part's value type names, through the parts a nested part nests.
fn collect_part_imports(
    renderer: &TypesEmitter<'_, '_>,
    field: &FormFieldPlan,
    imports: &mut BTreeMap<String, BTreeSet<String>>,
) {
    match &field.nested {
        Some(NestedPartsPlan::Positional(parts)) => {
            for part in parts.prefix.iter().chain(&parts.rest) {
                collect_part_imports(renderer, &part.value, imports);
            }
        }
        Some(NestedPartsPlan::Named(fields)) => {
            for field in fields {
                collect_part_imports(renderer, field, imports);
            }
        }
        // A part whose media mix text and bytes names its schema only through a JSON media.
        None if mixed_part_payloads(field).map_or(
            multipart_field_payload(field) == PayloadKind::Binary,
            |payloads| !payloads.contains(&PayloadKind::Json),
        ) => {}
        None => renderer.collect_operation_imports(
            &field.schema,
            TypePosition::Request,
            TypeAxis::Application,
            imports,
        ),
    }
}

fn plan_projected_parameters(
    model: &EmissionModel<'_>,
    operation: &Operation,
    projector: &PrimitiveDomainProjector<'_>,
) -> Result<Vec<ProjectedParameter>, Vec<Diagnostic>> {
    let mut projected = Vec::new();
    let mut diagnostics = Vec::new();
    for (index, parameter) in operation.parameters.iter().enumerate() {
        let plan = parameter_plan(
            parameter,
            projector,
            model.config.compat.deep_object_encoding,
            model.analyzed.ir.version,
        );
        let style = parameter_style_name(plan.resolved.style);
        let reason = if plan.caller_serialized {
            Some(format!(
                "content media type '{}' is caller-serialized and defines no typed inverse",
                parameter.content_media_type.as_deref().unwrap_or("unknown")
            ))
        } else if let Some(transform) = unsupported_transform(model, &parameter.schema) {
            Some(format!(
                "the application type applies {transform} transform this artifact does not reproduce: a handler converts only int64 values, through codecs of its own"
            ))
        } else if plan.resolved.style == ParamStyle::Label
            && plan.resolved.explode
            && projector.admits_collection(&parameter.schema)
        {
            diagnostics.push(noninvertible_parameter_diagnostic(
                parameter,
                style,
                "explode=true uses '.' both inside values and between collection members",
            ));
            continue;
        } else if plan.resolved.allow_reserved
            && (parameter.location == ParamLocation::Query
                || (plan.resolved.style == ParamStyle::Matrix && plan.resolved.explode)
                || (parameter.location == ParamLocation::Path
                    && shares_path_segment(operation, &parameter.name))
                || projector.admits_collection(&parameter.schema))
        {
            // A raw reserved character can end a query pair, an exploded matrix entry or a collection member, or read as the literal between two parameters of one path segment, but every other path or cookie value is read whole, so a scalar there decodes exactly.
            diagnostics.push(noninvertible_parameter_diagnostic(
                parameter,
                style,
                "allowReserved=true permits reserved delimiters inside the wire value",
            ));
            continue;
        } else if plan.resolved.helper == HelperId::CookieStyle
            && collect_form_properties(&parameter.schema, projector)
                .is_ok_and(|properties| properties.into_iter().next().is_none())
        {
            Some(
                "an exploded object reads only the cookies its declared properties name, and this schema declares none"
                    .to_owned(),
            )
        } else {
            None
        };
        if let Some(reason) = reason {
            diagnostics.push(parameter_projection_diagnostic(parameter, style, &reason));
            continue;
        }
        let mut limits = ProjectionLimits::new();
        match render_projection_shape(
            model,
            &parameter.schema,
            plan.resolved.helper.is_content_json(),
            false,
            0,
            &mut limits,
        ) {
            Ok(shape) => {
                let lossless = plan.resolved.helper.is_content_json()
                    && model
                        .transform_facts()
                        .reaches_kind(&parameter.schema, TransformKind::IntegerBigInt);
                projected.push(ProjectedParameter {
                    index,
                    plan,
                    shape,
                    lossless,
                });
            }
            Err(reason) => {
                diagnostics.push(parameter_projection_diagnostic(parameter, style, &reason));
            }
        }
    }
    if diagnostics.is_empty() {
        Ok(projected)
    } else {
        Err(diagnostics)
    }
}

/// Whether the path parameter `name` shares its template segment with another parameter, so the matcher has to find the boundary between their values.
fn shares_path_segment(operation: &Operation, name: &str) -> bool {
    operation.path_template.iter().any(|segment| {
        let mut parameters = segment.parts.iter().filter_map(|part| match part {
            SegmentPart::Param(parameter) => Some(parameter.as_str()),
            SegmentPart::Literal(_) => None,
        });
        parameters.clone().any(|parameter| parameter == name) && parameters.nth(1).is_some()
    })
}

fn noninvertible_parameter_diagnostic(parameter: &Param, style: &str, reason: &str) -> Diagnostic {
    warning_diagnostic(
        CODE_NONINVERTIBLE_PARAMETER,
        format!(
            "parameter '{}' with {style} serialization is not invertible, so no handler is emitted: {reason}",
            parameter.name
        ),
        &parameter.source,
    )
}

fn parameter_projection_diagnostic(parameter: &Param, style: &str, reason: &str) -> Diagnostic {
    warning_diagnostic(
        CODE_PARAMETER_PROJECTION,
        format!(
            "parameter '{}' with {style} serialization cannot be projected into its declared type, so no handler is emitted: {reason}",
            parameter.name
        ),
        &parameter.source,
    )
}

fn parameter_style_name(style: ParamStyle) -> &'static str {
    match style {
        ParamStyle::Form => "form",
        ParamStyle::Simple => "simple",
        ParamStyle::Label => "label",
        ParamStyle::Matrix => "matrix",
        ParamStyle::SpaceDelimited => "spaceDelimited",
        ParamStyle::PipeDelimited => "pipeDelimited",
        ParamStyle::DeepObject => "deepObject",
        ParamStyle::Cookie => "cookie",
    }
}

fn render_projection_shape(
    model: &EmissionModel<'_>,
    schema: &SchemaNode,
    content_json: bool,
    nested_style_value: bool,
    depth: usize,
    limits: &mut ProjectionLimits,
) -> Result<String, String> {
    let depth = depth + usize::from(schema.is_nullable());
    if depth > MAX_PARAMETER_SHAPE_DEPTH {
        return Err("the parameter schema exceeds the supported projection depth".to_owned());
    }
    limits.charge()?;
    let rendered = match schema {
        SchemaNode::Ref { target, meta } => {
            let key = (target.source_id.clone(), target.json_pointer.clone());
            if !limits.visiting.insert(key.clone()) {
                return Err("the parameter schema is recursive".to_owned());
            }
            let Some(target) = model.schema_target(&target.source_id, &target.json_pointer) else {
                return Err("the parameter schema reference has no generated target".to_owned());
            };
            let resolved = &model.analyzed.ir.schemas[target.index].schema;
            let result = render_projection_shape(
                model,
                resolved,
                content_json,
                nested_style_value,
                depth,
                limits,
            );
            limits.visiting.remove(&key);
            nullable_shape(result?, meta.nullable)
        }
        // An int64 under the bigint representation decodes to the bigint its digits spell, and an int64 `enum` or `const`, which that representation leaves a number, keeps its `integer` shape.
        SchemaNode::Primitive { .. }
            if model.transform_facts().site(schema) == Some(TransformKind::IntegerBigInt) =>
        {
            nullable_shape("{ kind: \"int64\" }".to_owned(), schema.is_nullable())
        }
        SchemaNode::Primitive {
            ty,
            enum_values,
            const_value,
            ..
        } => {
            let values = finite_values(enum_values.as_deref(), const_value.as_ref());
            render_scalar_shape(*ty, values.as_deref(), schema.is_nullable())?
        }
        SchemaNode::Finite {
            enum_values,
            const_value,
            ..
        } => finite_values(enum_values.as_deref(), const_value.as_ref()).map_or_else(
            || {
                if content_json {
                    Ok(nullable_shape(
                        "{ kind: \"unknown\" }".to_owned(),
                        schema.is_nullable(),
                    ))
                } else {
                    Err("an unconstrained schema has no unique scalar coercion".to_owned())
                }
            },
            |values| {
                Ok(nullable_shape(
                    render_literal_shape(&values),
                    schema.is_nullable(),
                ))
            },
        )?,
        SchemaNode::Object {
            properties,
            additional_properties,
            meta,
            ..
        } => {
            if nested_style_value && !content_json {
                return Err(
                    "a nested object is not representable by this parameter style".to_owned(),
                );
            }
            if !meta.validation_applicators().pattern_properties.is_empty() {
                return Err(
                    "patternProperties cannot be represented by a finite projection descriptor"
                        .to_owned(),
                );
            }
            let mut rendered = String::from("{ kind: \"object\", properties: {");
            for (name, property, property_meta) in properties
                .iter()
                .filter(|(_, _, meta)| super::property_in_position(meta, TypePosition::Request))
            {
                rendered.push('[');
                rendered.push_str(&render_ts_string(name));
                rendered.push(']');
                rendered.push_str(": { required: ");
                rendered.push_str(if property_meta.required {
                    "true"
                } else {
                    "false"
                });
                rendered.push_str(", shape: ");
                rendered.push_str(&render_projection_shape(
                    model,
                    property,
                    content_json,
                    true,
                    depth + 1,
                    limits,
                )?);
                rendered.push_str(" },");
            }
            rendered.push_str(" }, additional: ");
            match additional_properties {
                AdditionalProperties::Allowed(None) => rendered.push_str("true"),
                AdditionalProperties::Forbidden => rendered.push_str("false"),
                AdditionalProperties::Allowed(Some(additional))
                | AdditionalProperties::Schema(additional) => {
                    rendered.push_str(&render_projection_shape(
                        model,
                        additional,
                        content_json,
                        true,
                        depth + 1,
                        limits,
                    )?)
                }
            }
            rendered.push_str(" }");
            nullable_shape(rendered, schema.is_nullable())
        }
        SchemaNode::Array { items, .. } => {
            if nested_style_value && !content_json {
                return Err(
                    "a nested array is not representable by this parameter style".to_owned(),
                );
            }
            let items =
                render_projection_shape(model, items, content_json, true, depth + 1, limits)?;
            nullable_shape(
                format!("{{ kind: \"array\", items: {items} }}"),
                schema.is_nullable(),
            )
        }
        SchemaNode::Tuple { .. } => {
            return Err("tuple parameters have no projection descriptor that preserves their exact TypeScript tuple type".to_owned());
        }
        SchemaNode::AllOf { branches, .. } => {
            if branches.is_empty() {
                nullable_shape("{ kind: \"unknown\" }".to_owned(), schema.is_nullable())
            } else if let Some((scalar, values)) = projection_scalar_enum(branches) {
                let nullable = scalar.nullable || schema.is_nullable();
                render_scalar_shape(scalar.ty, Some(&values), nullable)?
            } else {
                let variants = render_projection_variants(
                    model,
                    branches,
                    content_json,
                    nested_style_value,
                    depth + 1,
                    limits,
                )?;
                nullable_shape(
                    format!("{{ kind: \"intersection\", variants: [{variants}] }}"),
                    schema.is_nullable(),
                )
            }
        }
        SchemaNode::OneOf { branches, .. } | SchemaNode::AnyOf { branches, .. } => {
            if branches.is_empty() {
                nullable_shape("{ kind: \"never\" }".to_owned(), schema.is_nullable())
            } else {
                let variants = render_projection_variants(
                    model,
                    branches,
                    content_json,
                    nested_style_value,
                    depth + 1,
                    limits,
                )?;
                nullable_shape(
                    format!("{{ kind: \"union\", variants: [{variants}] }}"),
                    schema.is_nullable(),
                )
            }
        }
        SchemaNode::Any { .. } | SchemaNode::Unknown { .. } => {
            if !content_json {
                return Err("an unconstrained schema has no unique wire-shape inverse".to_owned());
            }
            nullable_shape("{ kind: \"unknown\" }".to_owned(), schema.is_nullable())
        }
        SchemaNode::Never { .. } => {
            nullable_shape("{ kind: \"never\" }".to_owned(), schema.is_nullable())
        }
    };
    Ok(rendered)
}

fn render_projection_variants(
    model: &EmissionModel<'_>,
    branches: &[SchemaNode],
    content_json: bool,
    nested_style_value: bool,
    depth: usize,
    limits: &mut ProjectionLimits,
) -> Result<String, String> {
    branches
        .iter()
        .map(|branch| {
            render_projection_shape(
                model,
                branch,
                content_json,
                nested_style_value,
                depth,
                limits,
            )
        })
        .collect::<Result<Vec<_>, _>>()
        .map(|variants| variants.join(", "))
}

#[derive(Clone, Copy)]
struct ProjectionScalar {
    ty: PrimitiveType,
    nullable: bool,
}

fn projection_scalar_enum(
    branches: &[SchemaNode],
) -> Option<(ProjectionScalar, Vec<serde_json::Value>)> {
    let [first, second] = branches else {
        return None;
    };
    let (scalar, finite) = match (first, second) {
        (SchemaNode::Primitive { ty, meta, .. }, finite)
        | (finite, SchemaNode::Primitive { ty, meta, .. }) => (
            ProjectionScalar {
                ty: *ty,
                nullable: meta.nullable,
            },
            finite,
        ),
        _ => return None,
    };
    let values = projection_finite_union(finite)?;
    Some((scalar, values))
}

fn projection_finite_union(schema: &SchemaNode) -> Option<Vec<serde_json::Value>> {
    match schema {
        SchemaNode::Primitive {
            enum_values,
            const_value,
            ..
        }
        | SchemaNode::Finite {
            enum_values,
            const_value,
            ..
        } => finite_values(enum_values.as_deref(), const_value.as_ref()),
        SchemaNode::OneOf { branches, .. } | SchemaNode::AnyOf { branches, .. } => {
            let mut combined = Vec::new();
            for branch in branches {
                let branch_values = projection_finite_union(branch)?;
                for value in branch_values {
                    if !combined.iter().any(|other| json_equal(other, &value)) {
                        combined.push(value);
                    }
                }
            }
            Some(combined)
        }
        SchemaNode::Ref { .. }
        | SchemaNode::Object { .. }
        | SchemaNode::Array { .. }
        | SchemaNode::Tuple { .. }
        | SchemaNode::AllOf { .. }
        | SchemaNode::Any { .. }
        | SchemaNode::Never { .. }
        | SchemaNode::Unknown { .. } => None,
    }
}

fn render_scalar_shape(
    ty: PrimitiveType,
    values: Option<&[serde_json::Value]>,
    nullable: bool,
) -> Result<String, String> {
    let kind = match ty {
        PrimitiveType::String => "string",
        PrimitiveType::Number => "number",
        PrimitiveType::Integer => "integer",
        PrimitiveType::Boolean => "boolean",
        PrimitiveType::Null => "null",
    };
    let Some(values) = values else {
        return Ok(nullable_shape(format!("{{ kind: \"{kind}\" }}"), nullable));
    };
    for value in values {
        let represented = match (ty, value) {
            (_, serde_json::Value::Null) => nullable || ty == PrimitiveType::Null,
            (PrimitiveType::String, serde_json::Value::String(_))
            | (PrimitiveType::Number | PrimitiveType::Integer, serde_json::Value::Number(_))
            | (PrimitiveType::Boolean, serde_json::Value::Bool(_)) => true,
            _ => false,
        };
        if !represented {
            return Err(format!(
                "enum member {} cannot be represented by the declared {kind} parameter",
                render_ts_value(value)
            ));
        }
    }
    let rendered = values
        .iter()
        .filter(|value| ty == PrimitiveType::Null || !value.is_null())
        .map(render_ts_value)
        .collect::<Vec<_>>()
        .join(", ");
    let shape = format!("{{ kind: \"{kind}\", enum: [{rendered}] }}");
    Ok(
        if ty != PrimitiveType::Null && values.iter().any(serde_json::Value::is_null) {
            nullable_shape(shape, true)
        } else {
            shape
        },
    )
}

fn render_literal_shape(values: &[serde_json::Value]) -> String {
    let values = values
        .iter()
        .map(render_ts_value)
        .collect::<Vec<_>>()
        .join(", ");
    format!("{{ kind: \"literal\", values: [{values}] }}")
}

fn nullable_shape(shape: String, nullable: bool) -> String {
    if nullable {
        format!("{{ kind: \"nullable\", value: {shape} }}")
    } else {
        shape
    }
}

fn render_parameter_groups(
    renderer: &TypesEmitter<'_, '_>,
    operation: &Operation,
) -> Vec<(&'static str, String)> {
    [
        (ParamLocation::Path, "params"),
        (ParamLocation::Query, "query"),
        (ParamLocation::Header, "headers"),
        (ParamLocation::Cookie, "cookies"),
    ]
    .into_iter()
    .filter_map(|(location, name)| {
        let parameters = operation
            .parameters
            .iter()
            .filter(|parameter| parameter.location == location)
            .collect::<Vec<_>>();
        (!parameters.is_empty()).then(|| {
            (
                name,
                renderer.render_parameter_group(&parameters, TypeAxis::Application, 2),
            )
        })
    })
    .collect()
}

fn render_path_template(template: &[Segment]) -> String {
    let segments = template
        .iter()
        .map(|segment| {
            let parts = segment
                .parts
                .iter()
                .map(|part| match part {
                    SegmentPart::Literal(value) => {
                        format!("{{ literal: {} }}", render_ts_string(value))
                    }
                    SegmentPart::Param(value) => {
                        format!("{{ parameter: {} }}", render_ts_string(value))
                    }
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!("[{parts}]")
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!("[{segments}]")
}

fn write_projected_groups(
    output: &mut String,
    model: &EmissionModel<'_>,
    operation: &Operation,
    projected: &[ProjectedParameter],
) {
    let parameter_names = |location: ParamLocation, except: Option<&str>| {
        render_name_list(
            operation
                .parameters
                .iter()
                .filter(|parameter| {
                    parameter.location == location && Some(parameter.name.as_str()) != except
                })
                .map(|parameter| parameter.name.as_str()),
        )
    };
    let query_parameter_names = parameter_names(ParamLocation::Query, None);
    for (location, group_name) in [
        (ParamLocation::Path, "params"),
        (ParamLocation::Query, "query"),
        (ParamLocation::Header, "headers"),
        (ParamLocation::Cookie, "cookies"),
    ] {
        let group = projected
            .iter()
            .filter(|projected| operation.parameters[projected.index].location == location)
            .collect::<Vec<_>>();
        if group.is_empty() {
            continue;
        }
        output.push_str("      ");
        output.push_str(group_name);
        output.push_str(": {\n");
        for projected in group {
            let parameter = &operation.parameters[projected.index];
            output.push_str("        ");
            output.push('[');
            output.push_str(&render_ts_string(&parameter.name));
            output.push(']');
            output.push_str(": projectParameter(projectionContext, {\n");
            output.push_str("          location: ");
            output.push_str(&render_ts_string(parameter_location_name(
                parameter.location,
            )));
            output.push_str(",\n          name: ");
            output.push_str(&render_ts_string(&parameter.name));
            output.push_str(",\n          helper: ");
            // The reserved-expanding cookie serializer differs from the form one only in which characters it leaves raw, and percent-decoding a value does not depend on that, so the kernel reads both with its form-cookie decoder.
            let helper = match projected.plan.resolved.helper {
                HelperId::CookieForm => HelperId::QueryForm,
                helper => helper,
            };
            output.push_str(&render_ts_string(helper.region_id()));
            output.push_str(",\n          required: ");
            output.push_str(if parameter.required { "true" } else { "false" });
            // Every `allowReserved` parameter that cannot be decoded losslessly is rejected before a handler is emitted, and the kernel decodes the path and cookie values that remain the same way whether their reserved characters arrived raw or encoded, so the kernel needs the flag for none of the parameters that get here.
            output.push_str(",\n          allowReserved: false");
            output.push_str(",\n          shape: ");
            output.push_str(&projected.shape);
            if projected.lossless {
                output.push_str(",\n          lossless: ");
                output.push_str(LOSSLESS_REVIVER_BINDING);
            }
            output.push_str(",\n          sourcePointer: { logicalSourceId: ");
            output.push_str(&render_ts_string(&parameter.source.source_id));
            output.push_str(", jsonPointer: ");
            output.push_str(&render_ts_string(parameter.source.display_pointer()));
            output.push_str(" },\n          applicationPath: [");
            output.push_str(&render_ts_string(&parameter.name));
            output.push_str("],\n          queryParameterNames: [");
            output.push_str(&query_parameter_names);
            output.push_str("],\n");
            // Cookies are ambient, so an exploded `style: cookie` object claims only its declared properties, and never one another cookie parameter or a cookie API key owns.
            if projected.plan.resolved.helper == HelperId::CookieStyle {
                output.push_str("          cookieParameterNames: [");
                output.push_str(&parameter_names(
                    ParamLocation::Cookie,
                    Some(&parameter.name),
                ));
                output.push_str("],\n          credentialNames: [");
                output.push_str(&render_name_list(operation_api_key_names(
                    model,
                    operation,
                    ParamLocation::Cookie,
                )));
                output.push_str("],\n");
            }
            output.push_str("        }),\n");
        }
        output.push_str("      },\n");
    }
}

fn parameter_location_name(location: ParamLocation) -> &'static str {
    match location {
        ParamLocation::Path => "path",
        ParamLocation::Query => "query",
        ParamLocation::Header => "header",
        ParamLocation::Cookie => "cookie",
    }
}

fn render_response_type(
    renderer: &TypesEmitter<'_, '_>,
    operation: &Operation,
    response_name: &str,
    projector: &PrimitiveDomainProjector<'_>,
    response_headers: &[Vec<HandlerResponseHeader<'_>>],
) -> String {
    let mut arms = Vec::new();
    for (index, response) in operation.responses.iter().enumerate() {
        let match_key = response_match_literal(&response.status);
        let status = response_status_literal(&response.status);
        let headers = response_headers
            .get(index)
            .map_or_else(String::new, |headers| {
                render_response_headers_member(renderer, headers)
            });
        if response.media_types.is_empty() {
            arms.push(format!(
                "{{ match: {match_key}; status: {status}{headers} }}"
            ));
            continue;
        }
        for media in &response.media_types {
            let body = response_body_type(renderer, media, projector);
            arms.push(format!(
                "{{ match: {match_key}; status: {status}; contentType: {}; body: {body}{headers} }}",
                render_ts_string(&media.full)
            ));
        }
    }

    if arms.is_empty() {
        return format!("export type {response_name} = never;\n");
    }
    let mut output = format!("export type {response_name} =\n");
    let last = arms.len() - 1;
    for (index, arm) in arms.into_iter().enumerate() {
        output.push_str("  | ");
        output.push_str(&arm);
        if index == last {
            output.push_str(";\n");
        } else {
            output.push('\n');
        }
    }
    output
}

/// The TypeScript type a resolver must supply for one declared media entry.
///
/// JSON and supported text entries take the schema's rendered type. Byte-oriented media take the
/// bytes directly, while unsupported media are rejected before this emitter runs.
fn response_body_type(
    renderer: &TypesEmitter<'_, '_>,
    media: &crate::ir::MediaType,
    projector: &PrimitiveDomainProjector<'_>,
) -> String {
    if matches!(response_payload_kind(media, projector), "stream") {
        return "ReadableStream<Uint8Array>".to_owned();
    }
    // The kernel frames a multipart stream's parts under a boundary it chooses, so the resolver returns the parts alone, never bytes it framed.
    if let Ok(Some(part)) = handler_stream_part_of(media, projector) {
        let item = render_positional_part_input(
            renderer,
            PartSender::Handler,
            &part,
            4,
            TypeAxis::Application,
        );
        return format!("AsyncIterable<{item}> | Iterable<{item}>");
    }
    // An OpenAPI 3.2 sequential body is either the items, which the kernel frames, or bytes the resolver already framed.
    if let ResponseMediaKind::Streaming(StreamKind::Sequence(kind)) =
        classify_response_media(media, projector)
        && kind != SequenceKind::Multipart
    {
        let item = renderer.sequence_item_type(
            kind,
            SequenceSide::Sent,
            &media.schema,
            TypePosition::Response,
            response_body_axis(media, projector),
            4,
        );
        return format!("ReadableStream<Uint8Array> | AsyncIterable<{item}> | Iterable<{item}>");
    }
    if response_body_uses_schema(media, projector) {
        renderer.render_type(
            &media.schema,
            TypePosition::Response,
            TypeAxis::Application,
            4,
        )
    } else {
        "Uint8Array".to_owned()
    }
}

/// Whether a request body or one of its parts decodes to bytes (`render_request_body_type`), so a module rendering it names `Uint8Array`.
fn body_decodes_bytes(plan: &BodyPlan) -> bool {
    fn part_decodes_bytes(field: &FormFieldPlan) -> bool {
        match &field.nested {
            Some(NestedPartsPlan::Positional(parts)) => parts_decode_bytes(parts),
            Some(NestedPartsPlan::Named(fields)) => fields.iter().any(part_decodes_bytes),
            None => {
                mixed_part_payloads(field).is_some()
                    || multipart_field_payload(field) == PayloadKind::Binary
            }
        }
    }
    fn parts_decode_bytes(parts: &PositionalPartsPlan) -> bool {
        parts
            .prefix
            .iter()
            .chain(&parts.rest)
            .any(|part| part_decodes_bytes(&part.value))
    }
    match plan {
        BodyPlan::TopLevelBinary { .. } => true,
        BodyPlan::MultipartSequence { part, .. } => part_decodes_bytes(&part.value),
        BodyPlan::PositionalMultipart { parts, .. } => parts_decode_bytes(parts),
        BodyPlan::Multipart { fields, .. } => fields.iter().any(part_decodes_bytes),
        BodyPlan::ContentTypeDiscriminated { arms, .. } => {
            arms.iter().any(|arm| body_decodes_bytes(&arm.plan))
        }
        BodyPlan::Json { .. }
        | BodyPlan::TopLevelText { .. }
        | BodyPlan::TopLevelStream { .. }
        | BodyPlan::Sequence { .. }
        | BodyPlan::FormUrlencoded { .. } => false,
    }
}

/// Whether a resolver supplies some response of this operation as bytes, or as parts of which one is (`response_body_type`), so a module rendering its responses names `Uint8Array`.
fn responses_send_bytes(operation: &Operation, projector: &PrimitiveDomainProjector<'_>) -> bool {
    operation
        .responses
        .iter()
        .flat_map(|response| &response.media_types)
        .any(|media| {
            if matches!(response_payload_kind(media, projector), "stream") {
                return true;
            }
            if let Ok(Some(part)) = handler_stream_part_of(media, projector) {
                return super::client::part_uploads(&part.value);
            }
            if let ResponseMediaKind::Streaming(StreamKind::Sequence(kind)) =
                classify_response_media(media, projector)
                && kind != SequenceKind::Multipart
            {
                return true;
            }
            !response_body_uses_schema(media, projector)
        })
}

/// The TypeScript globals this artifact names for an operation's streams, reserved in its modules so a component of the same name is aliased away from the global instead of shadowing it.
/// A sequential response body is `ReadableStream<Uint8Array> | AsyncIterable<Item> | Iterable<Item>`, a multipart stream's `AsyncIterable<Part> | Iterable<Part>`, whose part may name `NonNullable`, and any other streaming one `ReadableStream<Uint8Array>`; a JSON Lines, JSON text sequence or multipart stream request body reaches the resolver as `AsyncIterable<Item>`, and every other streaming request body gets no handler.
fn handler_stream_globals(
    operation: &Operation,
    projector: &PrimitiveDomainProjector<'_>,
) -> BTreeSet<&'static str> {
    let mut globals = BTreeSet::new();
    for media in operation
        .responses
        .iter()
        .flat_map(|response| &response.media_types)
    {
        let Some(kind) = media_stream_kind(media) else {
            continue;
        };
        globals.extend(match kind {
            StreamKind::Sequence(SequenceKind::Multipart) => {
                ["AsyncIterable", "Iterable"].as_slice()
            }
            StreamKind::Sequence(_) => ["AsyncIterable", "Iterable", "ReadableStream"].as_slice(),
            StreamKind::Sse | StreamKind::Raw => ["ReadableStream"].as_slice(),
        });
        if let Ok(Some(part)) = handler_stream_part_of(media, projector) {
            if part.value.value_type == PartValueType::WithoutNull {
                globals.insert(NULL_EXCLUDING_GENERIC);
            }
            if super::client::excludes_objects(&part.value) {
                globals.insert(OBJECT_EXCLUDING_GENERIC);
            }
        }
    }
    let sequence_body = operation
        .request_body
        .iter()
        .flat_map(|body| &body.media_types)
        .any(|media| {
            matches!(
                media_stream_kind(media),
                Some(StreamKind::Sequence(
                    SequenceKind::JsonLines | SequenceKind::JsonSeq | SequenceKind::Multipart
                ))
            )
        });
    if sequence_body {
        globals.insert("AsyncIterable");
    }
    globals
}

/// The surface a resolver supplies one response body on.
///
/// A JSON writer takes the application form, because `JSON.stringify` writes a converted value back as its wire text. A text-data server-sent event is written field by field as raw text, so each event is supplied in its wire form: a `Date` in its `id` would be refused as a field that is not a string.
fn response_body_axis(
    media: &crate::ir::MediaType,
    projector: &PrimitiveDomainProjector<'_>,
) -> TypeAxis {
    match classify_response_media(media, projector) {
        ResponseMediaKind::Streaming(StreamKind::Sequence(SequenceKind::SseText { .. })) => {
            TypeAxis::Wire
        }
        ResponseMediaKind::Streaming(
            StreamKind::Sse
            | StreamKind::Raw
            | StreamKind::Sequence(
                SequenceKind::JsonLines
                | SequenceKind::JsonSeq
                | SequenceKind::SseJson
                | SequenceKind::Multipart,
            ),
        )
        | ResponseMediaKind::Json
        | ResponseMediaKind::Xml
        | ResponseMediaKind::Multipart
        | ResponseMediaKind::MultipartPositional
        | ResponseMediaKind::MultipartUnnamed
        | ResponseMediaKind::Text
        | ResponseMediaKind::Binary => TypeAxis::Application,
    }
}

fn response_body_uses_schema(
    media: &crate::ir::MediaType,
    projector: &PrimitiveDomainProjector<'_>,
) -> bool {
    !matches!(response_payload_kind(media, projector), "binary" | "stream")
}

/// Whether a response body type this module renders names `SseEvent`: only an OpenAPI 3.2 event stream's items do, since an OpenAPI 3.0/3.1 one is returned as bytes.
fn responses_name_sse_event(
    operation: &Operation,
    projector: &PrimitiveDomainProjector<'_>,
) -> bool {
    operation.responses.iter().any(|response| {
        response
            .media_types
            .iter()
            .any(|media| match classify_response_media(media, projector) {
                ResponseMediaKind::Streaming(kind @ StreamKind::Sequence(_)) => {
                    kind.names_sse_event(false)
                }
                ResponseMediaKind::Streaming(StreamKind::Sse | StreamKind::Raw)
                | ResponseMediaKind::Json
                | ResponseMediaKind::Xml
                | ResponseMediaKind::Multipart
                | ResponseMediaKind::MultipartPositional
                | ResponseMediaKind::MultipartUnnamed
                | ResponseMediaKind::Text
                | ResponseMediaKind::Binary => false,
            })
    })
}

/// How a declared response media is written to the wire.
///
/// The emitter is the only place this is decided. The handler kernel used to re-derive it from the
/// content type at run time, and the two rules disagreed on `text/json` — which this compiler
/// counts as JSON, being the de-facto alias — so a body typed as its declared schema was written
/// out with `String(...)` and reached the wire as `[object Object]`. One source of truth removes
/// the whole class: the kernel is told, never asked.
fn response_payload_kind(
    media: &crate::ir::MediaType,
    projector: &PrimitiveDomainProjector<'_>,
) -> &'static str {
    match classify_response_media(media, projector) {
        ResponseMediaKind::Json => "json",
        ResponseMediaKind::Text => "text",
        // Both OpenAPI 3.0/3.1 streaming families reach the wire the same way here: the resolver returns bytes it has already framed.
        // The client side is where SSE and raw diverge, because that is the side that has to decode them.
        ResponseMediaKind::Streaming(StreamKind::Sse | StreamKind::Raw) => "stream",
        // An OpenAPI 3.2 sequential body is framed by the kernel from the items the resolver returns, so the kernel is told which framing to write.
        ResponseMediaKind::Streaming(StreamKind::Sequence(kind)) => match kind {
            SequenceKind::JsonLines => "json-lines",
            SequenceKind::JsonSeq => "json-seq",
            SequenceKind::SseJson => "sse-json",
            SequenceKind::SseText { .. } => "sse-text",
            // The kernel frames each part the resolver returns, by the part descriptor `response_payload_literal` adds.
            SequenceKind::Multipart => "multipart-stream",
        },
        ResponseMediaKind::Xml
        | ResponseMediaKind::Multipart
        | ResponseMediaKind::MultipartPositional
        | ResponseMediaKind::MultipartUnnamed
        | ResponseMediaKind::Binary => "binary",
    }
}

/// The first response content type an operation writes two different ways, as a refusal: the handler tells the kernel one payload kind per content type, so one of the two would be framed wrongly.
/// OpenAPI 3.2 JSON-data events under one status and text-data events under another, both `text/event-stream`, are the usual case, and a streaming-marked byte body beside a buffered one of the same content type is another.
/// Two multipart streams of one content type conflict as well when their parts are framed by different plans, a 200 and a 206 with different `itemSchema` or `itemEncoding`, so the whole payload each is written as is compared.
fn response_framing_conflict(
    model: &EmissionModel<'_>,
    operation: &Operation,
    projector: &PrimitiveDomainProjector<'_>,
) -> Option<Diagnostic> {
    let mut first = BTreeMap::new();
    // A status Fetch delivers with no body is never framed, so its declared media cannot conflict with a framing that is written.
    for response in operation
        .responses
        .iter()
        .filter(|response| !statically_bodyless(&operation.method, &response.status))
    {
        for media in &response.media_types {
            let kind = response_payload_kind(media, projector);
            let payload = response_payload_literal(model, media, projector);
            let (first_kind, first_payload, first_status) = first
                .entry(media.full.as_str())
                .or_insert_with(|| (kind, payload.clone(), &response.status));
            if *first_payload == payload {
                continue;
            }
            let written = if *first_kind == kind {
                format!(
                    "framed by one part plan under response '{}' and by another",
                    response_status_key(first_status)
                )
            } else {
                format!(
                    "written as '{first_kind}' under response '{}' and as '{kind}'",
                    response_status_key(first_status)
                )
            };
            return Some(warning_diagnostic(
                CODE_CONFLICTING_RESPONSE_FRAMING,
                format!(
                    "response media '{}' is {written} under response '{}', but a handler frames each content type one way, so no handler is emitted",
                    media.full,
                    response_status_key(&response.status)
                ),
                &media.source,
            ));
        }
    }
    None
}

/// A warning for each OpenAPI 3.2 multipart response, on a status that carries a body, streamed by an `itemSchema` that admits no part or only null: its handler is typed to return no part, or a part the kernel refuses, and the kernel refuses a multipart body without one (RFC 2046 §5.1.1), as the client's request side says with OASTS5119.
fn empty_response_stream_diagnostics(
    operation: &Operation,
    projector: &PrimitiveDomainProjector<'_>,
) -> Vec<Diagnostic> {
    operation
        .responses
        .iter()
        .filter(|response| !statically_bodyless(&operation.method, &response.status))
        .flat_map(|response| {
            response
                .media_types
                .iter()
                .map(move |media| (response, media))
        })
        .filter(|(_, media)| media.oas_version >= OasVersion::V3_2)
        .filter_map(|(response, media)| {
            let Ok(Some(part)) = handler_stream_part_of(media, projector) else {
                return None;
            };
            let subject = if matches!(
                projector
                    .resolve_schema(&media.schema)
                    .unwrap_or(&media.schema),
                SchemaNode::Never { .. }
            ) {
                "its item schema admits no part".to_owned()
            } else {
                dead_stream_part(
                    &part.naming,
                    dead_stream_slot(&part, projector)?,
                    "the handler never sends as a part",
                )
            };
            Some(warning_diagnostic(
                CODE_EMPTY_RESPONSE_STREAM,
                format!(
                    "response '{}' media '{}' streams its parts by itemSchema but {subject}, and a multipart body carries at least one part (RFC 2046 §5.1.1), so every response the handler returns under this media fails",
                    response_status_key(&response.status),
                    media.full
                ),
                &media.source,
            ))
        })
        .collect()
}

/// The declared media-to-payload map an operation's handler passes to the kernel, so the kernel
/// never has to classify a content type itself.
fn response_payload_map(
    model: &EmissionModel<'_>,
    operation: &Operation,
    projector: &PrimitiveDomainProjector<'_>,
) -> String {
    let mut seen = BTreeMap::new();
    // Statuses that carry a body decide each content type's framing, which `response_framing_conflict` has already made unique; a status Fetch delivers bodyless only fills in a content type no other status declares.
    let (bodyless, bodied): (Vec<_>, Vec<_>) = operation
        .responses
        .iter()
        .partition(|response| statically_bodyless(&operation.method, &response.status));
    for response in bodied.into_iter().chain(bodyless) {
        for media in &response.media_types {
            seen.entry(media.full.clone())
                .or_insert_with(|| response_payload_literal(model, media, projector));
        }
    }
    let entries = seen
        .into_iter()
        // A computed key, like the other emitted object literals. A bare `__proto__` key in a
        // value position sets the prototype instead of creating an own property; a media type can
        // never spell that today (the parser requires a `/`), so this is consistency rather than a
        // live hole — and consistency is what stops it becoming one.
        .map(|(media, payload)| format!("[{}]: {payload}", render_ts_string(&media)))
        .collect::<Vec<_>>()
        .join(", ");
    format!("{{ {entries} }}")
}

/// The payload the kernel is told one declared response media is written as: its kind, and for an OpenAPI 3.2 multipart stream an object that adds the media the kernel appends its boundary to and the part it frames each item as.
fn response_payload_literal(
    model: &EmissionModel<'_>,
    media: &crate::ir::MediaType,
    projector: &PrimitiveDomainProjector<'_>,
) -> String {
    let Ok(Some(part)) = handler_stream_part_of(media, projector) else {
        return render_ts_string(response_payload_kind(media, projector));
    };
    // The kernel chooses the boundary, so a declared one is dropped here. Only a concrete `multipart/*` key streams by its `itemSchema`, which parses.
    let sent = crate::media::canonical_without_parameter(&media.full, "boundary")
        .expect("a multipart stream media type is well formed");
    let mut output = String::from("{ kind: \"multipart-stream\", media: ");
    output.push_str(&render_ts_string(&sent));
    output.push_str(", part: ");
    write_positional_part(&mut output, model, &part, &[]);
    output.push_str(" }");
    output
}

/// The response body components a handler module names: a multipart stream's through the part it sends, any other schema-typed body's through its schema, and none for bytes, which render as `Uint8Array` or a stream of it, so importing them anyway would leave an unread binding in the consumer's compile.
fn collect_response_body_imports(
    renderer: &TypesEmitter<'_, '_>,
    media: &crate::ir::MediaType,
    projector: &PrimitiveDomainProjector<'_>,
    imports: &mut BTreeMap<String, BTreeSet<String>>,
) {
    if let Ok(Some(part)) = handler_stream_part_of(media, projector) {
        collect_positional_part_import(
            renderer,
            PartSender::Handler,
            &part,
            TypeAxis::Application,
            imports,
        );
    } else if response_body_uses_schema(media, projector) {
        renderer.collect_operation_imports(
            &media.schema,
            TypePosition::Response,
            response_body_axis(media, projector),
            imports,
        );
    }
}

/// The union MSW is told the handler can respond with, which is what turns on its own
/// response-body checking. Deduplicated and ordered by first appearance so the emitted bytes are a
/// function of the document rather than of a hash iteration order.
///
/// An operation whose every declared response is bodyless has no body type at all; that is `null`,
/// the body such a response actually carries, and never `never` — `never` reads as "no response is
/// possible" and sends MSW's own resolver-return inference down its GraphQL branch.
fn response_body_union(
    renderer: &TypesEmitter<'_, '_>,
    operation: &Operation,
    projector: &PrimitiveDomainProjector<'_>,
) -> Option<String> {
    let mut seen = BTreeSet::new();
    let mut ordered = Vec::new();
    for response in &operation.responses {
        for media in &response.media_types {
            let rendered = response_body_type(renderer, media, projector);
            if seen.insert(rendered.clone()) {
                ordered.push(rendered);
            }
        }
    }
    if ordered.is_empty() {
        return None;
    }
    Some(ordered.join(" | "))
}

fn response_match_literal(status: &ResponseStatus) -> String {
    match status {
        ResponseStatus::Exact(value) => value.clone(),
        ResponseStatus::Range(value) => render_ts_string(value),
        ResponseStatus::Default => render_ts_string("default"),
    }
}

fn response_status_literal(status: &ResponseStatus) -> String {
    match status {
        ResponseStatus::Exact(value) => value.clone(),
        ResponseStatus::Range(_) | ResponseStatus::Default => "number".to_owned(),
    }
}

fn no_payload_match_union(operation: &Operation) -> String {
    let matches = operation
        .responses
        .iter()
        .filter(|response| response.media_types.is_empty())
        .map(|response| response_match_literal(&response.status))
        .collect::<Vec<_>>();
    if matches.is_empty() {
        "never".to_owned()
    } else {
        matches.join(" | ")
    }
}

/// The types artifact's event type, which an OpenAPI 3.2 event-stream response body names. A module importing it reserves the name, so a component import is aliased away from it.
const SSE_EVENT_BINDING: &str = "SseEvent";

fn write_sse_event_import(output: &mut String, extension: &str, from_file: &str, types_dir: &str) {
    output.push_str("import type { ");
    output.push_str(SSE_EVENT_BINDING);
    output.push_str(" } from ");
    output.push_str(&render_ts_string(&relative_import(
        from_file,
        &[types_dir, "stream"],
        extension,
    )));
    output.push_str(";\n");
}

fn write_component_imports(
    output: &mut String,
    imports: BTreeMap<String, BTreeSet<String>>,
    aliases: &foldhash::HashMap<String, String>,
    extension: &str,
    from_file: &str,
    types_dir: &str,
) {
    for (file, names) in imports {
        output.push_str("import type { ");
        output.push_str(
            &names
                .into_iter()
                .map(|name| import_clause(name, aliases))
                .collect::<Vec<_>>()
                .join(", "),
        );
        output.push_str(" } from ");
        output.push_str(&render_ts_string(&relative_import(
            from_file,
            &[types_dir, "components", &file],
            extension,
        )));
        output.push_str(";\n");
    }
}

fn default_base_url(operation: &Operation, root_servers: &[ServerEntry]) -> Option<String> {
    let effective_servers = if operation.servers.is_empty() {
        root_servers
    } else {
        &operation.servers
    };
    let server = effective_servers.first()?;
    let mut resolved = server.url.clone();
    for (name, variable) in &server.variables {
        resolved = resolved.replace(&format!("{{{name}}}"), &variable.default);
    }
    if resolved.contains(['{', '}']) {
        return None;
    }
    url::Url::parse(&resolved)
        .is_ok_and(|url| !url.cannot_be_a_base())
        .then_some(resolved)
}

/// How a generated handler matches an operation's HTTP method.
struct MswMethod {
    /// The `http` factory for the method, which is its lowercase name. `None` for a method `http` has no factory for — `QUERY` and every `additionalOperations` key — which the handler matches by passing the method string to MSW's `HttpHandler` instead.
    factory: Option<&'static str>,
    /// The method as the request carries it, as a TypeScript string literal. MSW compares it case-insensitively.
    literal: String,
}

/// Why no generated handler can match an operation's method.
enum UnmockableMethod<'ir> {
    /// Fetch forbids sending the method, so no fetch request can reach a handler.
    FetchForbidden,
    /// The method shares its path item with methods that differ from it only by case, every spelling listed.
    CaseVariant(&'ir [String]),
}

/// The matcher for an operation's method, or why there can be none.
/// A Fetch-forbidden method is reported as such even within a case-only group, since no spelling of it could be sent.
fn msw_method(operation: &Operation) -> Result<MswMethod, UnmockableMethod<'_>> {
    if crate::fetch_method::is_forbidden(&operation.method) {
        return Err(UnmockableMethod::FetchForbidden);
    }
    if let Some(group) = operation.method_kind.case_variants() {
        return Err(UnmockableMethod::CaseVariant(group));
    }
    let factory = match &operation.method_kind {
        MethodKind::Additional(_) => None,
        MethodKind::Fixed(_) => match operation.method.as_str() {
            "delete" => Some("delete"),
            "get" => Some("get"),
            "head" => Some("head"),
            "options" => Some("options"),
            "patch" => Some("patch"),
            "post" => Some("post"),
            "put" => Some("put"),
            _ => None,
        },
    };
    Ok(MswMethod {
        factory,
        literal: render_ts_string(&operation.wire_method()),
    })
}

fn embedded_assets(model: &EmissionModel<'_>, registrar: &mut Registrar<'_>) -> Vec<GeneratedFile> {
    let source = model
        .analyzed
        .ir
        .schemas
        .first()
        .map(|schema| schema.source.clone())
        .unwrap_or_default();
    let mut files = Vec::with_capacity(2);
    for (file_name, source_text) in [
        ("project.ts", MSW_PROJECT_TS),
        ("runtime.ts", MSW_RUNTIME_TS),
    ] {
        // Both assets sit in the msw directory itself, so the project's import of the runtime is a
        // sibling specifier no matter where that directory is.
        let source_text = if file_name == "project.ts" {
            source_text.replace("./msw-runtime.ts", "./runtime.ts")
        } else {
            source_text.to_owned()
        };
        let content =
            rewrite_relative_ts_imports(&source_text, &model.config.emit.import_extension);
        let relative_path = format!("{}/{file_name}", model.dirs.msw);
        registrar.register_path(&relative_path, &source);
        files.push(GeneratedFile {
            relative_path,
            content,
        });
    }
    files
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{
        DateTimeRepresentation, IntegerRepresentation, ResolvedConfig, load_single,
    };
    use crate::diag::{DiagnosticSink, Severity};
    use crate::emit::{
        CODE_IMPORT_ALIAS, CODE_PATH_COLLISION, PARALLEL_EMIT_MIN_ITEMS, emit_artifacts,
        source_digest,
    };
    use crate::inputs::InputRecorder;
    use crate::ir::{PropMeta, SchemaMeta, SchemaRef};
    use crate::loader::load_graph;
    use crate::parse::parse;
    use crate::semantic::analyze;
    use serde_json::json;
    use std::fs;
    use tempfile::TempDir;

    fn generate_with_diagnostics(
        document: &str,
        config: &str,
    ) -> (Vec<GeneratedFile>, Vec<Diagnostic>) {
        let temp = TempDir::new().expect("temp dir");
        fs::write(temp.path().join("openapi.yaml"), document).expect("write document");
        fs::write(temp.path().join("oasts.yaml"), config).expect("write config");
        let mut sink = DiagnosticSink::new();
        let resolved = load_single(None, temp.path()).expect("config loads");
        let graph =
            load_graph(&resolved, &mut InputRecorder::off(), &mut sink).expect("graph loads");
        let source_tuples = graph.source_tuples();
        let ir = parse(&graph, &mut sink).expect("document parses");
        drop(graph);
        let analyzed = analyze(ir, &resolved, &mut sink);
        assert!(!sink.has_errors(), "unexpected diagnostics");
        let client = resolved
            .artifacts
            .client
            .enabled
            .then(|| crate::client_model::build_client_model(&analyzed, &resolved, &mut sink));
        let files = emit_artifacts(
            &analyzed,
            &resolved,
            &source_tuples,
            client.as_ref(),
            &mut InputRecorder::off(),
            &mut sink,
        );
        (files, sink.into_sorted_vec())
    }

    fn generate(document: &str, config: &str) -> Vec<GeneratedFile> {
        let (files, diagnostics) = generate_with_diagnostics(document, config);
        assert!(
            diagnostics.is_empty(),
            "unexpected diagnostics: {diagnostics:#?}"
        );
        files
    }

    fn generate_with_config(
        document: &str,
        configure: impl FnOnce(&mut ResolvedConfig),
    ) -> (Vec<GeneratedFile>, Vec<Diagnostic>) {
        let temp = TempDir::new().expect("temp dir");
        fs::write(temp.path().join("openapi.yaml"), document).expect("write document");
        fs::write(temp.path().join("oasts.yaml"), MSW_CONFIG).expect("write config");
        let mut sink = DiagnosticSink::new();
        let mut resolved = load_single(None, temp.path()).expect("config loads");
        configure(&mut resolved);
        let graph =
            load_graph(&resolved, &mut InputRecorder::off(), &mut sink).expect("graph loads");
        let source_tuples = graph.source_tuples();
        let ir = parse(&graph, &mut sink).expect("document parses");
        drop(graph);
        let analyzed = analyze(ir, &resolved, &mut sink);
        assert!(!sink.has_errors(), "unexpected diagnostics");
        let files = emit_artifacts(
            &analyzed,
            &resolved,
            &source_tuples,
            None,
            &mut InputRecorder::off(),
            &mut sink,
        );
        (files, sink.into_sorted_vec())
    }

    fn generated<'files>(files: &'files [GeneratedFile], path: &str) -> &'files str {
        &files
            .iter()
            .find(|file| file.relative_path == path)
            .expect("missing generated file")
            .content
    }

    const MINIMAL: &str = r#"
openapi: 3.1.0
info:
  title: Minimal
  version: 1.0.0
paths:
  /pets:
    get:
      operationId: listPets
      responses:
        "204":
          description: No pets.
"#;

    const MSW_CONFIG: &str = r#"
schemaVersion: 1
input:
  path: ./openapi.yaml
output: ./generated
artifacts:
  types: true
  msw: true
"#;

    const TYPES_ONLY_CONFIG: &str = r#"
schemaVersion: 1
input:
  path: ./openapi.yaml
output: ./generated
artifacts:
  types: true
"#;

    const CLIENT_AND_MSW_CONFIG: &str = r#"
schemaVersion: 1
input:
  path: ./openapi.yaml
output: ./generated
artifacts:
  types: true
  client: true
  msw: true
client:
  authEnforcement: types
validation:
  engine: off
  unchecked: allow
"#;

    const ERROR_GATE: &str = include_str!("../../../../fixtures/msw-error-gate-3.1/openapi.yaml");
    const ERROR_GATE_FOLD_CONFIG: &str =
        include_str!("../../../../fixtures/msw-error-gate-3.1/oasts.yaml");
    const ERROR_GATE_ALIAS_CONFIG: &str =
        include_str!("../../../../fixtures/msw-error-gate-3.1/oasts-alias.yaml");
    const SHOWCASE: &str = include_str!("../../../../fixtures/msw-showcase-3.1/openapi.yaml");
    const ENUM_PARAMETERS: &str =
        include_str!("../../../../fixtures/msw-enum-parameters-3.1/openapi.yaml");

    /// A document wide enough for the handler loop to cross `PARALLEL_EMIT_MIN_ITEMS`, which no
    /// repository fixture does — so the rayon branch runs rather than the sequential fallback.
    ///
    /// Every path also declares a `trace`, which msw has no handler factory for. Those operations
    /// contribute a warning and no file, so the sink carries one diagnostic per two operations and
    /// a merge that reordered its input would show up as a reordered sink rather than only as
    /// missing bytes.
    fn wide_document(path_count: usize) -> String {
        let mut document =
            String::from("openapi: 3.1.0\ninfo: { title: Wide, version: 1.0.0 }\npaths:\n");
        for index in 0..path_count {
            document.push_str(&format!(
                "  /items{index}/{{id}}:\n    get:\n      operationId: getItem{index}\n      parameters:\n        - {{ name: id, in: path, required: true, schema: {{ type: string }} }}\n      responses:\n        \"200\":\n          description: ok\n          content:\n            application/json:\n              schema: {{ type: object, required: [name], properties: {{ name: {{ type: string }}, size: {{ type: integer }} }} }}\n    trace:\n      operationId: traceItem{index}\n      parameters:\n        - {{ name: id, in: path, required: true, schema: {{ type: string }} }}\n      responses:\n        \"204\": {{ description: ok }}\n"
            ));
        }
        document
    }

    /// Thread-count invariance for the handler loop, asserted on the emitter's own return rather
    /// than on a whole compile: `emit_artifacts` sorts its files by path at the end, so only the
    /// emitter's own result still carries the merge order the parallel branch has to reproduce.
    #[test]
    fn handler_emission_is_identical_at_every_thread_count() {
        let temp = TempDir::new().expect("temp dir");
        fs::write(temp.path().join("openapi.yaml"), wide_document(40)).expect("write document");
        fs::write(temp.path().join("oasts.yaml"), MSW_CONFIG).expect("write config");
        let resolved = load_single(None, temp.path()).expect("config loads");
        let mut prepared = DiagnosticSink::new();
        let graph =
            load_graph(&resolved, &mut InputRecorder::off(), &mut prepared).expect("graph loads");
        let source_tuples = graph.source_tuples();
        let ir = parse(&graph, &mut prepared).expect("document parses");
        drop(graph);
        let analyzed = analyze(ir, &resolved, &mut prepared);
        assert!(!prepared.has_errors(), "{:#?}", prepared.as_slice());
        assert!(
            analyzed.operation_names.len() >= PARALLEL_EMIT_MIN_ITEMS,
            "the document must cross the parallel threshold"
        );

        let emit = || {
            let mut sink = DiagnosticSink::new();
            let mut registrar = Registrar::new(&mut sink);
            let model = EmissionModel::new(
                &analyzed,
                &resolved,
                source_digest(&source_tuples),
                &mut registrar,
            );
            let files = emit_msw_from_model(&model, &mut registrar);
            (files, sink)
        };
        let pooled = |threads: usize| {
            rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .build()
                .expect("rayon pool")
                .install(emit)
        };

        let (expected_files, expected_sink) = pooled(1);
        assert!(!expected_files.is_empty(), "files emitted");
        assert!(!expected_sink.as_slice().is_empty(), "sink exercised");
        for threads in [2, 18] {
            for _ in 0..4 {
                let (files, sink) = pooled(threads);
                assert_eq!(files, expected_files, "thread count {threads}");
                assert_eq!(sink, expected_sink, "thread count {threads}");
            }
        }
    }

    #[test]
    fn msw_artifact_emits_its_local_kernel() {
        let files = generate(MINIMAL, MSW_CONFIG);
        let runtime = files
            .iter()
            .find(|file| file.relative_path == "msw/runtime.ts")
            .expect("the msw kernel is emitted");
        assert!(runtime.content.contains("export class OastsHandlerError"));
        let project = generated(&files, "msw/project.ts");
        assert!(project.contains("export function projectParameter"));
        assert!(project.contains("export type SendableBody<T>"));
        assert!(project.contains("from \"./runtime.js\""));
        let paths = generated(&files, "msw/paths.ts");
        assert!(paths.contains("export type paths = {"));
        assert!(paths.contains("\"/pets\": {\n    get: {\n      parameters: {};"));
        assert!(paths.contains("\"204\": {\n          content: never;"));
    }

    #[test]
    fn the_kernel_is_absent_without_the_artifact() {
        let files = generate(MINIMAL, TYPES_ONLY_CONFIG);
        assert!(
            files
                .iter()
                .all(|file| !file.relative_path.starts_with("msw/"))
        );
    }

    /// The client-disabled entry gate: msw emits nothing once the shared sink already holds an
    /// error, whichever earlier stage put it there.
    ///
    /// The fold config's collision is raised by path allocation, before any emitter runs. The alias
    /// config's is raised by the types emitter and reaches the sink only when that emitter replays
    /// its per-item emissions — so batching any replay past msw would let handlers through here.
    #[test]
    fn an_error_raised_before_msw_suppresses_every_handler() {
        for (config, code) in [
            (ERROR_GATE_FOLD_CONFIG, CODE_PATH_COLLISION),
            (ERROR_GATE_ALIAS_CONFIG, CODE_IMPORT_ALIAS),
        ] {
            let (files, diagnostics) = generate_with_diagnostics(ERROR_GATE, config);
            let raised = diagnostics
                .iter()
                .find(|diagnostic| diagnostic.code == code)
                .expect("the gating diagnostic is raised");
            assert_eq!(raised.severity, Severity::Error, "{code}");
            assert!(
                files
                    .iter()
                    .all(|file| !file.relative_path.starts_with("msw/")),
                "{code} left msw files behind"
            );
            // The suppression is msw's alone: the types artifact this document also asks for is
            // still emitted, so an empty msw set is a decision rather than an empty compile.
            assert!(
                files
                    .iter()
                    .any(|file| file.relative_path.starts_with("types/")),
                "{code} suppressed the types artifact too"
            );
        }
    }

    #[test]
    fn msw_does_not_repeat_response_diagnostics_when_client_is_enabled() {
        let files = generate(MINIMAL, CLIENT_AND_MSW_CONFIG);
        generated(&files, "msw/runtime.ts");
        assert!(
            files
                .iter()
                .any(|file| file.relative_path.starts_with("msw/handlers/"))
        );
    }

    const QUERYSTRINGS: &str = r#"
openapi: 3.2.0
info: { title: Querystrings, version: 1.0.0 }
security:
  - rootKey: []
components:
  securitySchemes:
    rootKey: { type: apiKey, in: query, name: root_key }
    opKey: { type: apiKey, in: query, name: op_key }
    headerKey: { type: apiKey, in: header, name: X-Key }
paths:
  /form:
    get:
      operationId: searchForm
      parameters:
        - name: filter
          in: querystring
          required: true
          content:
            application/x-www-form-urlencoded:
              schema:
                type: object
                required: [term]
                properties:
                  term: { type: string }
                  tags: { type: array, items: { type: string } }
              encoding:
                tags: { explode: false }
      responses: { "204": { description: ok } }
  /keyed:
    get:
      operationId: searchKeyed
      security:
        - opKey: []
          headerKey: []
      parameters:
        - name: filter
          in: querystring
          content:
            application/x-www-form-urlencoded:
              schema: { type: object, properties: { term: { type: string } } }
      responses: { "204": { description: ok } }
  /json:
    get:
      operationId: searchJson
      security: []
      parameters:
        - name: filter
          in: querystring
          content:
            application/json:
              schema: { type: object, properties: { n: { type: integer } }, additionalProperties: false }
      responses: { "204": { description: ok } }
  /text:
    get:
      operationId: searchText
      security: []
      parameters:
        - name: selector
          in: querystring
          required: true
          content:
            text/plain:
              schema: { type: string }
      responses: { "204": { description: ok } }
  /nullable-text:
    get:
      operationId: searchNullableText
      security: []
      parameters:
        - name: selector
          in: querystring
          required: true
          content:
            text/plain:
              schema: { type: [string, "null"] }
      responses: { "204": { description: ok } }
"#;

    #[test]
    fn a_querystring_is_typed_and_projected_by_its_media_type() {
        let files = generate(QUERYSTRINGS, MSW_CONFIG);
        let form = generated(&files, "msw/handlers/searchform.ts");
        assert!(
            form.contains("import { projectQuerystring } from \"../project.js\";\n"),
            "{form}"
        );
        assert!(
            form.contains("  request: StrictRequest<never>;\n  querystring: {\n    term: string;\n    tags?: string[];\n  };\n  cookies: Record<string, string>;\n"),
            "{form}"
        );
        assert!(
            form.contains("    return resolver({\n      request,\n      querystring: projectQuerystring(request, {\n        kind: \"urlencoded\",\n        required: true,\n        sourcePointer: { logicalSourceId: \"workspace/openapi.yaml\", jsonPointer: \"/paths/~1form/get/parameters/0\" },\n        applicationPath: [\"querystring\"],\n        fields: [\n          { name: \"term\", required: true, sourcePointer: { logicalSourceId: \"workspace/openapi.yaml\", jsonPointer: \"/paths/~1form/get/parameters/0/content/application~1x-www-form-urlencoded/schema/properties/term\" }, decoder: \"text\", shape: { kind: \"string\" } },\n          { name: \"tags\", required: false, sourcePointer: { logicalSourceId: \"workspace/openapi.yaml\", jsonPointer: \"/paths/~1form/get/parameters/0/content/application~1x-www-form-urlencoded/schema/properties/tags\" }, decoder: \"style\", helper: \"query-form\", shape: { kind: \"array\", items: { kind: \"string\" } } },\n        ],\n        credentialNames: [\"root_key\"],\n      }),\n      cookies: rawCookies,\n"),
            "{form}"
        );
        assert!(!form.contains("projectionContext"), "{form}");

        let keyed = generated(&files, "msw/handlers/searchkeyed.ts");
        assert!(
            keyed.contains("  querystring: {\n    term?: string;\n  } | undefined;\n"),
            "{keyed}"
        );
        assert!(keyed.contains("        required: false,\n"), "{keyed}");
        assert!(
            keyed.contains("        ],\n        credentialNames: [\"op_key\"],\n      }),\n"),
            "{keyed}"
        );

        let json = generated(&files, "msw/handlers/searchjson.ts");
        assert!(
            json.contains("  querystring: {\n    n?: number;\n  } | undefined;\n"),
            "{json}"
        );
        assert!(
            json.contains("      querystring: projectQuerystring(request, {\n        kind: \"json\",\n        required: false,\n        sourcePointer: { logicalSourceId: \"workspace/openapi.yaml\", jsonPointer: \"/paths/~1json/get/parameters/0\" },\n        applicationPath: [\"querystring\"],\n        shape: { kind: \"object\", properties: {[\"n\"]: { required: false, shape: { kind: \"integer\" } }, }, additional: false },\n      }),\n"),
            "{json}"
        );

        let text = generated(&files, "msw/handlers/searchtext.ts");
        assert!(text.contains("  querystring: string;\n"), "{text}");
        assert!(
            text.contains("        kind: \"text\",\n        required: true,\n        sourcePointer: { logicalSourceId: \"workspace/openapi.yaml\", jsonPointer: \"/paths/~1text/get/parameters/0\" },\n        applicationPath: [\"querystring\"],\n        shape: { kind: \"string\" },\n      }),\n"),
            "{text}"
        );

        // A query string cannot carry a JSON null, so a text value arrives typed without it.
        let nullable = generated(&files, "msw/handlers/searchnullabletext.ts");
        assert!(
            nullable.contains("  querystring: NonNullable<string | null>;\n"),
            "{nullable}"
        );
    }

    #[test]
    fn a_component_named_like_the_null_excluding_generic_is_imported_under_an_alias() {
        let document = r##"
openapi: 3.2.0
info: { title: t, version: "1" }
servers: [{ url: "https://x.test" }]
components:
  schemas:
    NonNullable:
      type: [string, "null"]
      enum: [a, null]
paths:
  /pick:
    get:
      operationId: pick
      parameters:
        - name: choice
          in: querystring
          required: true
          content:
            text/plain:
              schema: { $ref: '#/components/schemas/NonNullable' }
      responses: { "204": { description: ok } }
"##;
        let files = generate(document, MSW_CONFIG);
        for (path, import) in [
            ("types/operations/pick.ts", "../components/nonnullable.js"),
            (
                "msw/handlers/pick.ts",
                "../../types/components/nonnullable.js",
            ),
        ] {
            let module = generated(&files, path);
            assert!(
                module.contains(&format!(
                    "import type {{ NonNullable as NonNullableBody }} from \"{import}\";\n"
                )),
                "{path}: {module}"
            );
            assert!(
                module.contains("  querystring: NonNullable<NonNullableBody>;\n"),
                "{path}: {module}"
            );
        }
    }

    #[test]
    fn a_querystring_without_a_typed_inverse_gets_no_handler() {
        let document = r##"
openapi: 3.2.0
info: { title: Refused querystrings, version: 1.0.0 }
components:
  schemas:
    Node:
      type: object
      properties:
        next: { $ref: '#/components/schemas/Node' }
paths:
  /caller:
    get:
      operationId: callerSerialized
      parameters:
        - name: raw
          in: querystring
          content:
            application/xml:
              schema: { type: string }
      responses: { "204": { description: ok } }
  /scalar-form:
    get:
      operationId: scalarForm
      parameters:
        - name: form
          in: querystring
          content:
            application/x-www-form-urlencoded:
              schema: { type: string }
      responses: { "204": { description: ok } }
  /open-form:
    get:
      operationId: openForm
      parameters:
        - name: form
          in: querystring
          content:
            application/x-www-form-urlencoded:
              schema: {}
      responses: { "204": { description: ok } }
  /json-field:
    get:
      operationId: jsonField
      parameters:
        - name: form
          in: querystring
          content:
            application/x-www-form-urlencoded:
              schema:
                type: object
                properties:
                  meta: { type: object, properties: { a: { type: string } } }
      responses: { "204": { description: ok } }
  /recursive-field:
    get:
      operationId: recursiveField
      parameters:
        - name: form
          in: querystring
          content:
            application/x-www-form-urlencoded:
              schema:
                type: object
                properties:
                  node: { $ref: '#/components/schemas/Node' }
              encoding:
                node: { style: deepObject, explode: true }
      responses: { "204": { description: ok } }
  /recursive-json:
    get:
      operationId: recursiveJson
      parameters:
        - name: filter
          in: querystring
          content:
            application/json:
              schema: { $ref: '#/components/schemas/Node' }
      responses: { "204": { description: ok } }
"##;
        let (files, diagnostics) = generate_with_diagnostics(document, MSW_CONFIG);
        let pointers = |pointer: &str| {
            diagnostics
                .iter()
                .filter(|diagnostic| {
                    diagnostic.code == CODE_PARAMETER_PROJECTION
                        && diagnostic.message.starts_with("querystring parameter '")
                        && diagnostic.json_pointer.as_deref() == Some(pointer)
                })
                .map(|diagnostic| diagnostic.message.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            pointers("/paths/~1caller/get/parameters/0"),
            [
                "querystring parameter 'raw' cannot be projected into its declared type, so no handler is emitted: content media type 'application/xml' is caller-serialized and defines no typed inverse"
            ]
        );
        assert_eq!(
            pointers(
                "/paths/~1scalar-form/get/parameters/0/content/application~1x-www-form-urlencoded"
            ),
            [
                "querystring parameter 'form' cannot be projected into its declared type, so no handler is emitted: querystring media 'application/x-www-form-urlencoded' requires an object schema to correlate encoded fields with declared properties"
            ]
        );
        assert_eq!(
            pointers(
                "/paths/~1open-form/get/parameters/0/content/application~1x-www-form-urlencoded"
            ),
            [
                "querystring parameter 'form' cannot be projected into its declared type, so no handler is emitted: querystring media 'application/x-www-form-urlencoded' declares no schema properties"
            ]
        );
        assert_eq!(
            pointers(
                "/paths/~1json-field/get/parameters/0/content/application~1x-www-form-urlencoded/schema/properties/meta"
            ),
            [
                "querystring parameter 'form' cannot be projected into its declared type, so no handler is emitted: form field 'meta' is JSON content, which this artifact decodes without checking it against its type"
            ]
        );
        assert_eq!(
            pointers(
                "/paths/~1recursive-field/get/parameters/0/content/application~1x-www-form-urlencoded/schema/properties/node"
            ),
            [
                "querystring parameter 'form' cannot be projected into its declared type, so no handler is emitted: form field 'node' cannot be decoded from its serialized value: the parameter schema is recursive"
            ]
        );
        assert_eq!(
            pointers("/paths/~1recursive-json/get/parameters/0"),
            [
                "querystring parameter 'filter' cannot be projected into its declared type, so no handler is emitted: the parameter schema is recursive"
            ]
        );
        assert!(
            files
                .iter()
                .all(|file| !file.relative_path.starts_with("msw/handlers/"))
        );
    }

    /// A form querystring field whose schema admits only objects, arrays or null is decoded from its form text, as on the client, so its operation keeps its handler.
    #[test]
    fn a_form_querystring_field_admitting_only_objects_arrays_or_null_is_decoded_as_text() {
        let document = r##"
openapi: 3.2.0
info: { title: Structured form fields, version: 1.0.0 }
components:
  schemas:
    Obj:
      type: object
      properties:
        a: { type: integer }
paths:
  /search:
    get:
      operationId: search
      parameters:
        - name: q
          in: querystring
          required: true
          content:
            application/x-www-form-urlencoded:
              schema:
                type: object
                properties:
                  both:
                    anyOf:
                      - { type: object, properties: { a: { type: integer } } }
                      - { type: array, items: { type: integer } }
                  maybe:
                    oneOf:
                      - $ref: '#/components/schemas/Obj'
                      - { type: 'null' }
      responses: { "204": { description: ok } }
"##;
        let (files, diagnostics) = generate_with_diagnostics(document, MSW_CONFIG);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let search = generated(&files, "msw/handlers/search.ts");
        assert!(
            search.contains("          { name: \"both\", required: false, sourcePointer: { logicalSourceId: \"workspace/openapi.yaml\", jsonPointer: \"/paths/~1search/get/parameters/0/content/application~1x-www-form-urlencoded/schema/properties/both\" }, decoder: \"text\", shape: { kind: \"union\", variants: [{ kind: \"object\", properties: {[\"a\"]: { required: false, shape: { kind: \"integer\" } }, }, additional: true }, { kind: \"array\", items: { kind: \"integer\" } }] } },\n          { name: \"maybe\", required: false, sourcePointer: { logicalSourceId: \"workspace/openapi.yaml\", jsonPointer: \"/paths/~1search/get/parameters/0/content/application~1x-www-form-urlencoded/schema/properties/maybe\" }, decoder: \"text\", shape: { kind: \"union\", variants: [{ kind: \"object\", properties: {[\"a\"]: { required: false, shape: { kind: \"integer\" } }, }, additional: true }, { kind: \"null\" }] } },\n"),
            "{search}"
        );
    }

    #[test]
    fn a_json_or_text_querystring_beside_a_query_api_key_gets_no_handler() {
        let document = r#"
openapi: 3.2.0
info: { title: Keyed querystrings, version: 1.0.0 }
security:
  - queryKey: []
components:
  securitySchemes:
    queryKey: { type: apiKey, in: query, name: api_key }
    cookieKey: { type: apiKey, in: cookie, name: sid }
paths:
  /json:
    get:
      operationId: keyedJson
      parameters:
        - name: filter
          in: querystring
          content:
            application/json:
              schema: { type: object, properties: { n: { type: integer } } }
      responses: { "204": { description: ok } }
  /text:
    get:
      operationId: keyedText
      parameters:
        - name: selector
          in: querystring
          content:
            text/plain:
              schema: { type: string }
      responses: { "204": { description: ok } }
  /cookie-keyed:
    get:
      operationId: cookieKeyedText
      security:
        - cookieKey: []
      parameters:
        - name: selector
          in: querystring
          content:
            text/plain:
              schema: { type: string }
      responses: { "204": { description: ok } }
"#;
        let (files, diagnostics) = generate_with_diagnostics(document, MSW_CONFIG);
        let refusals = diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == CODE_NONINVERTIBLE_PARAMETER)
            .map(|diagnostic| {
                (
                    diagnostic.json_pointer.as_deref(),
                    diagnostic.message.as_str(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            refusals,
            [
                (
                    Some("/paths/~1json/get/parameters/0"),
                    "querystring parameter 'filter' is not invertible, so no handler is emitted: the client appends query API key 'api_key' to its JSON query string, and nothing marks where that value ends"
                ),
                (
                    Some("/paths/~1text/get/parameters/0"),
                    "querystring parameter 'selector' is not invertible, so no handler is emitted: the client appends query API key 'api_key' to its text query string, and nothing marks where that value ends"
                ),
            ]
        );
        let handlers = files
            .iter()
            .filter(|file| file.relative_path.starts_with("msw/handlers/"))
            .map(|file| file.relative_path.as_str())
            .collect::<Vec<_>>();
        assert_eq!(handlers, ["msw/handlers/cookiekeyedtext.ts"]);
    }

    #[test]
    fn a_querystring_reaching_a_date_time_transform_gets_no_handler() {
        let document = r#"
openapi: 3.2.0
info: { title: Dated querystrings, version: 1.0.0 }
paths:
  /json:
    get:
      operationId: datedJson
      parameters:
        - name: filter
          in: querystring
          content:
            application/json:
              schema: { type: object, properties: { at: { type: string, format: date-time } } }
      responses: { "204": { description: ok } }
  /form:
    get:
      operationId: datedForm
      parameters:
        - name: filter
          in: querystring
          content:
            application/x-www-form-urlencoded:
              schema: { type: object, properties: { at: { type: string, format: date-time } } }
      responses: { "204": { description: ok } }
"#;
        let (files, diagnostics) = generate_with_config(document, |config| {
            config.types.date_time = DateTimeRepresentation::Date;
        });
        let messages = diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == CODE_PARAMETER_PROJECTION)
            .map(|diagnostic| diagnostic.message.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            messages,
            [
                "querystring parameter 'filter' cannot be projected into its declared type, so no handler is emitted: form field 'at' applies a date/time transform this artifact does not reproduce: a handler converts only int64 values, through codecs of its own",
                "querystring parameter 'filter' cannot be projected into its declared type, so no handler is emitted: the application type applies a date/time transform this artifact does not reproduce: a handler converts only int64 values, through codecs of its own",
            ]
        );
        assert!(
            files
                .iter()
                .all(|file| !file.relative_path.starts_with("msw/handlers/"))
        );
    }

    #[test]
    fn a_cookie_style_object_declaring_no_properties_gets_no_handler() {
        let document = r#"
openapi: 3.2.0
info: { title: Cookie maps, version: 1.0.0 }
paths:
  /preferences:
    get:
      operationId: getPreferences
      parameters:
        - name: prefs
          in: cookie
          style: cookie
          schema: { type: object, additionalProperties: { type: string } }
        - name: rgb
          in: cookie
          style: cookie
          schema: { type: object, properties: { R: { type: integer } } }
      responses: { "204": { description: ok } }
"#;
        let (files, diagnostics) = generate_with_diagnostics(document, MSW_CONFIG);
        let refusals = diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == CODE_PARAMETER_PROJECTION)
            .map(|diagnostic| {
                (
                    diagnostic.json_pointer.as_deref(),
                    diagnostic.message.as_str(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            refusals,
            [(
                Some("/paths/~1preferences/get/parameters/0"),
                "parameter 'prefs' with cookie serialization cannot be projected into its declared type, so no handler is emitted: an exploded object reads only the cookies its declared properties name, and this schema declares none"
            )]
        );
        assert!(
            files
                .iter()
                .all(|file| !file.relative_path.starts_with("msw/handlers/"))
        );
    }

    #[test]
    fn only_a_cookie_style_descriptor_names_the_operation_cookie_parameters() {
        const COOKIES: &str = r#"
openapi: 3.2.0
info:
  title: cookies
  version: 1.0.0
components:
  securitySchemes:
    cookieKey: { type: apiKey, in: cookie, name: sid }
    queryKey: { type: apiKey, in: query, name: api_key }
paths:
  /preferences:
    get:
      operationId: getPreferences
      security:
        - cookieKey: []
        - queryKey: []
      parameters:
        - name: theme
          in: cookie
          style: cookie
          schema:
            type: string
        - name: session
          in: cookie
          schema:
            type: string
      responses:
        '204':
          description: ok
"#;
        let files = generate(COOKIES, MSW_CONFIG);
        let handler = generated(&files, "msw/handlers/getpreferences.ts");
        assert!(
            handler.contains("helper: \"cookie-style\",\n          required: false,\n          allowReserved: false,\n          shape: { kind: \"string\" },\n          sourcePointer: { logicalSourceId: \"workspace/openapi.yaml\", jsonPointer: \"/paths/~1preferences/get/parameters/0\" },\n          applicationPath: [\"theme\"],\n          queryParameterNames: [],\n          cookieParameterNames: [\"session\"],\n          credentialNames: [\"sid\"],\n        }),\n"),
            "{handler}"
        );
        assert!(
            handler.contains(
                "applicationPath: [\"session\"],\n          queryParameterNames: [],\n        }),\n"
            ),
            "{handler}"
        );
        assert_eq!(
            handler.matches("cookieParameterNames").count(),
            1,
            "{handler}"
        );
    }

    #[test]
    fn showcase_parameters_are_typed_and_projected_by_declared_location() {
        let files = generate(SHOWCASE, MSW_CONFIG);
        let handler = generated(&files, "msw/handlers/getpetmock.ts");
        // Each group is wrapped so an optional member admits the `undefined` projection stores
        // for a parameter the request omitted; required members are untouched by the wrapper.
        assert!(handler.contains("params: Projected<{\n    petId: number;\n  }>;"));
        assert!(handler.contains("query: Projected<{\n    tags?: string[];"));
        assert!(handler.contains("headers: Projected<{\n    \"X-Request-Id\"?: string;\n  }>;"));
        assert!(handler.contains("helper: \"path-simple\""));
        assert!(handler.contains("helper: \"query-form-explode\""));
        assert!(handler.contains("helper: \"query-deep-object\""));
        assert!(handler.contains("helper: \"header-simple\""));
        assert!(handler.contains("shape: { kind: \"integer\" }"));
        assert!(handler.contains("applicationPath: [\"petId\"]"));
        assert!(handler.contains("queryParameterNames: [\"tags\", \"filter\"]"));

        let report = generated(&files, "msw/handlers/getreportmock.ts");
        assert!(report.contains("helper: \"path-label\""));
        assert!(report.contains("helper: \"query-pipe-delimited\""));
        assert!(report.contains("cookies: Projected<{\n    session?: string;\n  }>;"));
        assert!(report.contains("rawCookies: Record<string, string>;"));
        assert!(report.contains("location: \"cookie\""));
        assert!(report.contains("helper: \"query-form\""));
        assert!(!report.contains("headers: {"));

        let bodyless = generated(&files, "msw/handlers/headhealthmock.ts");
        assert!(!bodyless.contains("params: {"));
        assert!(!bodyless.contains("query: {"));
        assert!(!bodyless.contains("headers: {"));
        assert!(bodyless.contains("cookies: Record<string, string>;"));
        assert!(!bodyless.contains("projectParameter"));
        assert!(!bodyless.contains("Projected"));
        assert!(!bodyless.contains("ProjectionContext"));
        assert!(!bodyless.contains("projectionContext"));
        assert!(!bodyless.contains("pathTemplate"));
    }

    #[test]
    fn cookie_parameters_project_into_a_typed_group_and_keep_raw_cookies() {
        let document = r#"
openapi: 3.1.0
info: { title: Cookies, version: 1.0.0 }
paths:
  /profile:
    get:
      operationId: getProfile
      parameters:
        - name: identity
          in: cookie
          required: true
          schema:
            type: object
            required: [uid]
            properties:
              uid: { type: string }
      responses: { "204": { description: ok } }
"#;
        let files = generate(document, MSW_CONFIG);
        let handler = generated(&files, "msw/handlers/getprofile.ts");
        assert!(handler.contains("cookies: Projected<{\n    identity: {\n      uid: string;"));
        assert!(handler.contains("rawCookies: Record<string, string>;"));
        assert!(handler.contains("location: \"cookie\""));
        assert!(handler.contains("helper: \"query-form\""));
        assert!(handler.contains("cookies: rawCookies"));
        assert!(handler.contains("      cookies: {"));
        assert!(handler.contains("      rawCookies,"));
    }

    #[test]
    fn paths_preserve_openapi_keys_and_share_projected_application_types() {
        let document = r#"
openapi: 3.1.0
info: { title: Paths, version: 1.0.0 }
paths:
  /:
    get:
      responses:
        default:
          description: fallback
          content:
            application/octet-stream:
              schema: { $ref: '#/components/schemas/UnusedBinaryShape' }
  /pets/{petId}:
    parameters:
      - name: petId
        in: path
        required: true
        schema: { type: integer }
    get:
      parameters:
        - name: tags
          in: query
          schema: { type: array, items: { type: string } }
        - name: X-Trace
          in: header
          schema: { $ref: '#/components/schemas/Trace' }
      responses:
        "200":
          description: pet
          content:
            'Application/JSON; Version=2; profile="full"':
              schema: { $ref: '#/components/schemas/Pet' }
        "204": { description: empty }
        "4XX":
          description: problem
          content:
            text/plain:
              schema: { type: string }
    post:
      requestBody:
        required: false
        content:
          application/json:
            schema: { $ref: '#/components/schemas/Pet' }
          multipart/form-data:
            schema:
              type: object
              required: [pet, photo]
              properties:
                pet: { $ref: '#/components/schemas/Pet' }
                photo: { type: string, format: binary }
      responses:
        "201":
          description: created
          content:
            application/json:
              schema: { $ref: '#/components/schemas/Pet' }
components:
  schemas:
    Pet:
      type: object
      required: [id, name]
      properties:
        id: { type: integer }
        name: { type: string }
    Trace: { type: string }
    UnusedBinaryShape:
      type: object
      properties:
        bytes: { type: string }
"#;
        let files = generate(document, MSW_CONFIG);
        let paths = generated(&files, "msw/paths.ts");
        assert!(paths.contains("import type { Pet } from \"../types/components/pet.js\";"));
        assert!(!paths.contains("Trace"));
        assert!(!paths.contains("UnusedBinaryShape"));
        assert!(paths.contains(
            "\"/\": {\n    get: {\n      parameters: {};\n      responses: {\n        \"default\": {\n          content: {\n            \"application/octet-stream\": Uint8Array;"
        ));
        assert!(paths.contains(
            "\"/pets/{petId}\": {\n    get: {\n      parameters: {\n        path: {\n          petId: number;\n        };\n        query: {\n          tags?: string[];\n        };\n      };"
        ));
        assert!(paths.contains(
            "\"200\": {\n          content: {\n            \"application/json;profile=full;version=2\": Pet;"
        ));
        assert!(paths.contains("\"204\": {\n          content: never;"));
        assert!(paths.contains("\"4XX\": {"));
        assert!(paths.contains(
            "post: {\n      parameters: {\n        path: {\n          petId: number;\n        };\n      };\n      requestBody?: {\n        content: {\n          \"application/json\": Pet;\n          \"multipart/form-data\": {\n            pet: Pet;\n            photo: Uint8Array;"
        ));
        assert!(paths.contains("\"201\": {"));
    }

    #[test]
    fn enum_parameter_shapes_preserve_scalar_members_through_aliases_and_arrays() {
        let files = generate(ENUM_PARAMETERS, MSW_CONFIG);
        let handler = generated(&files, "msw/handlers/searchmessages.ts");
        assert!(
            handler.contains("shape: { kind: \"string\", enum: [\"relevance\", \"timestamp\"] }")
        );
        assert!(
            handler.contains("items: { kind: \"string\", enum: [\"user\", \"bot\", \"webhook\"] }")
        );
        assert!(
            handler.contains("items: { kind: \"string\", enum: [\"link\", \"embed\", \"file\"] }")
        );
        assert!(handler.contains("shape: { kind: \"integer\", enum: [10, 25] }"));
        assert!(handler.contains(
            "shape: { kind: \"nullable\", value: { kind: \"string\", enum: [\"active\"] } }"
        ));
        assert!(handler.contains("shape: { kind: \"number\", enum: [0.5, 1] }"));
        assert!(handler.contains("shape: { kind: \"boolean\", enum: [true] }"));
        assert!(handler.contains("shape: { kind: \"null\", enum: [null] }"));
    }

    #[test]
    fn showcase_request_bodies_are_typed_from_their_encoding_plans() {
        let files = generate(SHOWCASE, MSW_CONFIG);

        let json = generated(&files, "msw/handlers/createpetmock.ts");
        assert!(json.contains("body: NewPet;"), "{json}");
        assert!(json.contains("media: \"application/json\", kind: \"json\""));
        assert!(json.contains("const body = await projectRequestBody<NewPet>"));

        let binary = generated(&files, "msw/handlers/uploadphotomock.ts");
        assert!(binary.contains("body: Uint8Array;"), "{binary}");
        assert!(binary.contains("kind: \"binary\""));

        let form = generated(&files, "msw/handlers/submitformmock.ts");
        assert!(
            form.contains("name: string;\n    tags?: string[];"),
            "{form}"
        );
        assert!(form.contains("kind: \"urlencoded\""));
        assert!(form.contains("decoder: \"text\", shape: { kind: \"array\""));

        let multipart = generated(&files, "msw/handlers/uploadmultipartmock.ts");
        assert!(
            multipart.contains("meta: NewPet;\n    file: Uint8Array;"),
            "{multipart}"
        );
        assert!(multipart.contains("payload: \"json\", contentType: { kind: \"fixed\""));
        assert!(multipart.contains("payload: \"binary\""));
        assert!(multipart.contains("filename: true"));

        let bodyless = generated(&files, "msw/handlers/headhealthmock.ts");
        assert!(!bodyless.contains("projectRequestBody"));
        assert!(!bodyless.contains("  body:"));
    }

    #[test]
    fn a_byte_media_multipart_part_reaches_the_handler_as_bytes() {
        let document = r#"
openapi: 3.1.0
info: { title: Uploads, version: 1.0.0 }
paths:
  /upload:
    post:
      operationId: upload
      requestBody:
        required: true
        content:
          multipart/form-data:
            schema:
              type: object
              properties:
                profileImage: {}
                photos: { type: array, items: {} }
                page: {}
            encoding:
              profileImage: { contentType: image/png }
              photos: { contentType: image/png }
              page: { contentType: application/xml }
      responses: { "204": { description: ok } }
"#;
        let files = generate(document, MSW_CONFIG);
        let handler = generated(&files, "msw/handlers/upload.ts");
        // The XML part stays text, so only the byte-media parts become `Uint8Array`.
        assert!(
            handler.contains(
                "  body: {\n    profileImage?: Uint8Array;\n    photos?: Uint8Array[];\n    page?: unknown;\n  };"
            ),
            "{handler}"
        );
        for (name, repeated, payload, media, filename) in [
            ("profileImage", false, "binary", "image/png", true),
            ("photos", true, "binary", "image/png", true),
            ("page", false, "text", "application/xml", false),
        ] {
            let descriptor = format!(
                "{{ name: \"{name}\", required: false, sourcePointer: {{ logicalSourceId: \"workspace/openapi.yaml\", jsonPointer: \"/paths/~1upload/post/requestBody/content/multipart~1form-data/schema/properties/{name}\" }}, repeated: {repeated}, payload: \"{payload}\", contentType: {{ kind: \"fixed\", value: \"{media}\" }}, filename: {filename} }},"
            );
            assert!(handler.contains(&descriptor), "{descriptor}\n{handler}");
        }
    }

    #[test]
    fn a_body_ordered_by_position_reaches_the_handler_as_the_tuple_of_its_parts() {
        // §4.15.4.6 and §4.15.4.7: each part decodes to its value, a byte-media part to its bytes; the headers a part declares are not part of the value.
        let document = r#"
openapi: 3.2.0
info: { title: Parts by position, version: 1.0.0 }
paths:
  /document:
    post:
      operationId: uploadDocument
      requestBody:
        required: true
        content:
          multipart/mixed:
            schema:
              type: array
              prefixItems: [{ $ref: '#/components/schemas/Metadata' }, {}]
            prefixEncoding:
              - contentType: application/json
              - contentType: image/png,image/jpeg
      responses: { "204": { description: ok } }
  /page:
    post:
      operationId: publishPage
      requestBody:
        required: true
        content:
          multipart/related:
            schema:
              type: array
              prefixItems: [{ type: string }]
              items: { type: [string, "null"] }
            prefixEncoding:
              - contentType: text/html
                headers:
                  Content-Location: { required: true, schema: { type: string } }
              - contentType: text/css
            itemEncoding: { contentType: text/css }
      responses: { "204": { description: ok } }
components:
  schemas:
    Metadata: { type: object, properties: { id: { type: integer } } }
"#;
        let files = generate(document, MSW_CONFIG);
        let upload = generated(&files, "msw/handlers/uploaddocument.ts");
        assert!(
            upload.contains("  body: [Metadata, Uint8Array];\n"),
            "{upload}"
        );
        assert!(
            upload
                .contains("import type { Metadata } from \"../../types/components/metadata.js\";"),
            "{upload}"
        );
        assert!(
            upload.contains(r#"kind: "multipart-positional", sourcePointer: { logicalSourceId: "workspace/openapi.yaml", jsonPointer: "/paths/~1document/post/requestBody/content/multipart~1mixed" }, parts: { prefix: [{ naming: { kind: "unnamed" }, payload: "json", contentType: { kind: "fixed", value: "application/json" } }, { naming: { kind: "unnamed" }, payload: "binary", contentType: { kind: "selected", admitted: ["image/png", "image/jpeg"] }, payloads: ["binary", "binary"] }], rest: null, closed: true, required: 2 } },"#),
            "{upload}"
        );
        let page = generated(&files, "msw/handlers/publishpage.ts");
        // The second slot exists only through `prefixEncoding`, so it is optional; a nullable text slot decodes without `null`, parenthesized before its suffix.
        assert!(
            page.contains("  body: [string, (NonNullable<string | null>)?, ...(NonNullable<string | null>)[]];\n"),
            "{page}"
        );
        assert!(
            page.contains(r#"parts: { prefix: [{ naming: { kind: "unnamed" }, payload: "text", contentType: { kind: "fixed", value: "text/html" } }, { naming: { kind: "unnamed" }, payload: "text", contentType: { kind: "fixed", value: "text/css" } }], rest: { naming: { kind: "unnamed" }, payload: "text", contentType: { kind: "fixed", value: "text/css" } }, closed: false, required: 1 } },"#),
            "{page}"
        );
    }

    #[test]
    fn a_part_mixing_text_and_byte_media_reaches_the_handler_as_a_string_or_bytes() {
        // §4.15.4.7's resources: CSS and JavaScript arrive as text and an image as bytes, by the media each part was sent under; a JSON media adds the value its schema types.
        let document = r#"
openapi: 3.2.0
info: { title: Mixed parts, version: 1.0.0 }
paths:
  /page:
    post:
      operationId: publishPage
      requestBody:
        required: true
        content:
          multipart/related:
            schema:
              type: array
              prefixItems: [{ type: string }, { $ref: '#/components/schemas/Anything' }, { $ref: '#/components/schemas/Other' }]
              items: { anyOf: [{ type: string }, {}] }
            prefixEncoding:
              - contentType: text/html
              - contentType: image/png,application/json
              - contentType: image/png,text/plain
            itemEncoding: { contentType: 'text/css,text/javascript,image/*' }
      responses: { "204": { description: ok } }
  /form:
    post:
      operationId: submitForm
      requestBody:
        required: true
        content:
          multipart/form-data:
            schema:
              type: array
              prefixItems:
                - { type: object, properties: { file: {} } }
                - { type: object, properties: { parts: { type: object, properties: { page: {}, notes: { type: array, items: { $ref: '#/components/schemas/Anything' } } } } } }
            prefixEncoding:
              - contentType: text/plain,image/png
              - { contentType: multipart/form-data, encoding: { page: { contentType: 'text/html,application/pdf' }, notes: { contentType: 'application/json,image/png' } } }
      responses: { "204": { description: ok } }
components:
  schemas:
    Anything: { description: Any value }
    Other: { description: Any other value }
"#;
        let files = generate(document, MSW_CONFIG);
        let page = generated(&files, "msw/handlers/publishpage.ts");
        assert!(
            page.contains(
                "  body: [string, Uint8Array | Anything, Uint8Array | string, ...(string | Uint8Array)[]];\n"
            ),
            "{page}"
        );
        assert!(
            page.contains("import type { Anything } from \"../../types/components/anything.js\";"),
            "{page}"
        );
        assert!(!page.contains("components/other.js"), "{page}");
        assert!(
            page.contains(r#"rest: { naming: { kind: "unnamed" }, payload: "text", contentType: { kind: "selected", admitted: ["text/css", "text/javascript", "image/*"] }, payloads: ["text", "text", "binary"] }"#),
            "{page}"
        );
        let form = generated(&files, "msw/handlers/submitform.ts");
        assert!(
            form.contains("  body: [{ file: string | Uint8Array }, { parts: {\n    page?: string | Uint8Array;\n    notes?: (Anything | Uint8Array)[];\n  } }];\n"),
            "{form}"
        );
        assert!(
            form.contains(r#"{ naming: { kind: "named", name: "file" }, payload: "text", contentType: { kind: "selected", admitted: ["text/plain", "image/png"] }, payloads: ["text", "binary"], filename: true }"#),
            "{form}"
        );
    }

    #[test]
    fn a_part_whose_sender_frames_its_multipart_body_is_marked_only_where_the_handler_frames_it() {
        let document = r#"
openapi: 3.2.0
info: { title: t, version: "1" }
paths:
  /digest:
    post:
      operationId: sendDigest
      requestBody:
        required: true
        content:
          multipart/mixed:
            schema: { type: array, prefixItems: [{}, {}] }
            prefixEncoding:
              - contentType: multipart/mixed
              - contentType: text/plain, multipart/mixed
      responses: { "204": { description: ok } }
  /archive:
    post:
      operationId: submitArchive
      requestBody:
        required: true
        content:
          multipart/form-data:
            schema: { type: object, properties: { archive: {} } }
            encoding: { archive: { contentType: multipart/mixed } }
      responses: { "204": { description: ok } }
  /bundle:
    get:
      operationId: getBundle
      responses:
        "200":
          description: ok
          content:
            multipart/mixed:
              itemSchema: {}
              itemEncoding: { contentType: "text/plain, multipart/mixed" }
"#;
        let files = generate(document, MSW_CONFIG);
        // A request part is matched by type and subtype whatever its parameters, so its descriptor says nothing about who chose its boundary.
        let digest = generated(&files, "msw/handlers/senddigest.ts");
        assert!(
            digest.contains("  body: [Uint8Array, string | Uint8Array];\n"),
            "{digest}"
        );
        assert!(
            digest.contains(r#"prefix: [{ naming: { kind: "unnamed" }, payload: "binary", contentType: { kind: "selected", admitted: ["multipart/mixed"] }, payloads: ["binary"] }, { naming: { kind: "unnamed" }, payload: "text", contentType: { kind: "selected", admitted: ["text/plain", "multipart/mixed"] }, payloads: ["text", "binary"] }]"#),
            "{digest}"
        );
        let archive = generated(&files, "msw/handlers/submitarchive.ts");
        assert!(
            archive.contains(r#"payload: "binary", contentType: { kind: "selected", admitted: ["multipart/mixed"] }, payloads: ["binary"], filename: true },"#),
            "{archive}"
        );
        // A part the handler streams in a response still marks the media whose bytes the resolver frames, since the boundary it names must then be checked.
        let bundle = generated(&files, "msw/handlers/getbundle.ts");
        assert!(
            bundle.contains(r#"contentType: { kind: "selected", admitted: ["text/plain", "multipart/mixed"], callerBoundary: [false, true] }"#),
            "{bundle}"
        );
    }

    #[test]
    fn an_array_modelled_form_data_request_reaches_the_handler_as_one_member_objects() {
        let document = r#"
openapi: 3.2.0
info: { title: Form by position, version: 1.0.0 }
paths:
  /form:
    post:
      operationId: submitForm
      requestBody:
        required: true
        content:
          multipart/form-data:
            schema:
              type: array
              prefixItems:
                - { type: object, properties: { meta: { $ref: '#/components/schemas/Metadata' } } }
                - { type: object, properties: { file: {} } }
              items: { type: object, properties: { note: { type: string } } }
            prefixEncoding: [{ contentType: application/json }, { contentType: image/png }]
      responses: { "204": { description: ok } }
  /anything:
    post:
      operationId: submitAnything
      requestBody:
        required: true
        content:
          multipart/form-data:
            schema:
              type: array
              prefixItems: [{ type: object, properties: { "x-meta": { type: string } } }]
              items: {}
      responses: { "204": { description: ok } }
components:
  schemas:
    Metadata: { type: object, properties: { id: { type: integer } } }
"#;
        let files = generate(document, MSW_CONFIG);
        let form = generated(&files, "msw/handlers/submitform.ts");
        assert!(
            form.contains(
                "  body: [{ meta: Metadata }, { file: Uint8Array }, ...{ note: string }[]];\n"
            ),
            "{form}"
        );
        assert!(
            form.contains(r#"parts: { prefix: [{ naming: { kind: "named", name: "meta" }, payload: "json", contentType: { kind: "fixed", value: "application/json" } }, { naming: { kind: "named", name: "file" }, payload: "binary", contentType: { kind: "fixed", value: "image/png" }, filename: true }], rest: { naming: { kind: "named", name: "note" }, payload: "text", contentType: { kind: "fixed", value: "text/plain" } }, closed: false, required: 2 } },"#),
            "{form}"
        );
        assert!(
            form.contains("import type { Metadata } from \"../../types/components/metadata.js\";"),
            "{form}"
        );
        let anything = generated(&files, "msw/handlers/submitanything.ts");
        assert!(
            anything.contains(
                "  body: [{ \"x-meta\": string }, ...{ [name: string]: Uint8Array }[]];\n"
            ),
            "{anything}"
        );
        assert!(
            anything.contains(r#"rest: { naming: { kind: "caller" }, payload: "binary", contentType: { kind: "fixed", value: "application/octet-stream" }, filename: true }, closed: false, required: 1 } },"#),
            "{anything}"
        );
    }

    #[test]
    fn a_nested_multipart_part_reaches_the_handler_as_the_value_of_its_own_parts() {
        // §4.15.4.10 by position, and nested parts of a body decoded by name, one per item of a repeated property.
        let document = r#"
openapi: 3.2.0
info: { title: Nested, version: 1.0.0 }
paths:
  /bundle:
    post:
      operationId: sendBundle
      requestBody:
        required: true
        content:
          multipart/mixed:
            schema:
              type: array
              prefixItems:
                - { type: array, items: { type: integer } }
                - { type: array, prefixItems: [{ type: string }, {}] }
            prefixEncoding:
              - contentType: application/json
              - contentType: multipart/mixed
                prefixEncoding: [{ contentType: text/plain }, { contentType: image/png }]
      responses: { "204": { description: ok } }
  /form:
    post:
      operationId: submitForm
      requestBody:
        required: true
        content:
          multipart/form-data:
            schema:
              type: object
              properties:
                bundles: { type: array, items: { type: array, prefixItems: [{ $ref: '#/components/schemas/Metadata' }] } }
                inner: { type: object, properties: { a: { type: string }, b: { type: object } } }
            encoding:
              bundles: { contentType: multipart/mixed, prefixEncoding: [{ contentType: application/json }] }
              inner: { contentType: multipart/form-data, encoding: { a: { contentType: text/plain }, b: { contentType: application/json } } }
      responses: { "204": { description: ok } }
components:
  schemas:
    Metadata: { type: object, properties: { id: { type: integer } } }
"#;
        let files = generate(document, MSW_CONFIG);
        let bundle = generated(&files, "msw/handlers/sendbundle.ts");
        assert!(
            bundle.contains("  body: [number[], [string, Uint8Array]];\n"),
            "{bundle}"
        );
        assert!(
            bundle.contains(r#"{ naming: { kind: "unnamed" }, payload: "multipart", contentType: { kind: "fixed", value: "multipart/mixed" }, nested: { prefix: [{ naming: { kind: "unnamed" }, payload: "text", contentType: { kind: "fixed", value: "text/plain" } }, { naming: { kind: "unnamed" }, payload: "binary", contentType: { kind: "fixed", value: "image/png" } }], rest: null, closed: true, required: 2 } }], rest: null, closed: true, required: 2 } },"#),
            "{bundle}"
        );
        let form = generated(&files, "msw/handlers/submitform.ts");
        assert!(
            form.contains(
                "  body: {\n    bundles?: [Metadata][];\n    inner?: {\n      a?: string;\n      b?: { [key: string]: unknown };\n    };\n  };\n"
            ),
            "{form}"
        );
        assert!(
            form.contains("import type { Metadata } from \"../../types/components/metadata.js\";"),
            "{form}"
        );
        let pointer = |property: &str| {
            format!(
                "sourcePointer: {{ logicalSourceId: \"workspace/openapi.yaml\", jsonPointer: \"/paths/~1form/post/requestBody/content/multipart~1form-data/schema/properties/{property}\" }}"
            )
        };
        let bundles = format!(
            r#"{{ name: "bundles", required: false, {}, repeated: true, payload: "multipart", contentType: {{ kind: "fixed", value: "multipart/mixed" }}, filename: false, nested: {{ prefix: [{{ naming: {{ kind: "unnamed" }}, payload: "json", contentType: {{ kind: "fixed", value: "application/json" }} }}], rest: null, closed: true, required: 1 }} }},"#,
            pointer("bundles")
        );
        assert!(form.contains(&bundles), "{bundles}\n{form}");
        let inner = format!(
            r#"{{ name: "inner", required: false, {}, repeated: false, payload: "multipart", contentType: {{ kind: "fixed", value: "multipart/form-data" }}, filename: false, nested: [{{ name: "a", required: false, {}, repeated: false, payload: "text", contentType: {{ kind: "fixed", value: "text/plain" }}, filename: false }}, {{ name: "b", required: false, {}, repeated: false, payload: "json", contentType: {{ kind: "fixed", value: "application/json" }}, filename: false }}] }},"#,
            pointer("inner"),
            pointer("inner/properties/a"),
            pointer("inner/properties/b")
        );
        assert!(form.contains(&inner), "{inner}\n{form}");
    }

    #[test]
    fn a_converting_part_of_a_body_ordered_by_position_gets_no_handler() {
        // A binary part arrives as its bytes, so the date its schema could hold is never decoded.
        let document = r#"
openapi: 3.2.0
info: { title: Dated parts, version: 1.0.0 }
paths:
  /dated:
    post:
      operationId: dated
      requestBody:
        required: true
        content:
          multipart/mixed:
            schema:
              type: array
              prefixItems:
                - { anyOf: [{ type: string, format: date-time }, {}] }
                - { type: string, format: date-time }
              items: { type: string, format: date-time }
            prefixEncoding: [{ contentType: image/png }]
      responses: { "204": { description: ok } }
  /nested:
    post:
      operationId: nested
      requestBody:
        required: true
        content:
          multipart/mixed:
            schema:
              type: array
              prefixItems: [{ type: array, prefixItems: [{ type: string }, { type: string, format: date-time }] }]
            prefixEncoding:
              - { contentType: multipart/mixed, prefixEncoding: [{}, {}] }
      responses: { "204": { description: ok } }
  /form:
    post:
      operationId: form
      requestBody:
        required: true
        content:
          multipart/form-data:
            schema:
              type: object
              properties:
                inner: { type: object, properties: { at: { type: string, format: date-time } } }
            encoding:
              inner: { contentType: multipart/form-data, encoding: { at: { contentType: text/plain } } }
      responses: { "204": { description: ok } }
  /plain:
    post:
      operationId: plain
      requestBody:
        required: true
        content:
          multipart/mixed:
            schema: { type: array, prefixItems: [{ anyOf: [{ type: string, format: date-time }, {}] }] }
            prefixEncoding: [{ contentType: image/png }]
      responses: { "204": { description: ok } }
"#;
        let (files, diagnostics) = generate_with_config(document, |config| {
            config.types.date_time = DateTimeRepresentation::Date;
        });
        let mut refusals = diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == CODE_BODY_PROJECTION)
            .map(|diagnostic| {
                (
                    diagnostic.json_pointer.as_deref().unwrap_or_default(),
                    diagnostic.message.as_str(),
                )
            })
            .collect::<Vec<_>>();
        refusals.sort_unstable();
        let reason = "applies a date/time transform this artifact does not reproduce: a handler converts only int64 values, through codecs of its own";
        assert_eq!(
            refusals,
            [
                (
                    "/paths/~1dated/post/requestBody/content/multipart~1mixed/schema/items",
                    format!("request body cannot be projected into its declared type, so no handler is emitted: every multipart part past the prefix {reason}").as_str(),
                ),
                (
                    "/paths/~1dated/post/requestBody/content/multipart~1mixed/schema/prefixItems/1",
                    format!("request body cannot be projected into its declared type, so no handler is emitted: multipart part 1 {reason}").as_str(),
                ),
                (
                    "/paths/~1form/post/requestBody/content/multipart~1form-data/schema/properties/inner",
                    format!("request body cannot be projected into its declared type, so no handler is emitted: multipart field 'inner' {reason}").as_str(),
                ),
                (
                    "/paths/~1nested/post/requestBody/content/multipart~1mixed/schema/prefixItems/0",
                    format!("request body cannot be projected into its declared type, so no handler is emitted: multipart part 0 {reason}").as_str(),
                ),
            ]
        );
        let handlers = files
            .iter()
            .filter_map(|file| file.relative_path.strip_prefix("msw/handlers/"))
            .collect::<Vec<_>>();
        assert_eq!(handlers, ["plain.ts"]);
    }

    #[test]
    fn a_positional_arm_of_a_content_discriminated_body_reaches_the_handler_as_its_tuple() {
        let document = r#"
openapi: 3.2.0
info: { title: Arms, version: 1.0.0 }
paths:
  /upload:
    post:
      operationId: upload
      requestBody:
        required: true
        content:
          application/json:
            schema: { type: object }
          multipart/mixed; boundary=xyz:
            schema: { type: array, prefixItems: [{ type: string }] }
      responses: { "204": { description: ok } }
"#;
        let files = generate(document, MSW_CONFIG);
        let handler = generated(&files, "msw/handlers/upload.ts");
        assert!(
            handler.contains(
                "body: { contentType: \"application/json\"; body: { [key: string]: unknown } } | { contentType: \"multipart/mixed;boundary=xyz\"; body: [string] };"
            ),
            "{handler}"
        );
        assert!(
            handler.contains(
                r#"{ media: "multipart/mixed;boundary=xyz", kind: "multipart-positional", "#
            ),
            "{handler}"
        );
    }

    #[test]
    fn a_multipart_response_decoded_by_position_is_answered_with_bytes() {
        // The client decodes it by position; a handler still answers any multipart response with the bytes it frames itself.
        let document = r#"
openapi: 3.2.0
info: { title: Parts by position, version: 1.0.0 }
paths:
  /document:
    get:
      operationId: readDocument
      responses:
        "200":
          description: ok
          content:
            multipart/mixed:
              schema: { type: array, prefixItems: [{ type: object }, {}] }
              prefixEncoding: [{}, { contentType: image/png }]
"#;
        let files = generate(document, MSW_CONFIG);
        let handler = generated(&files, "msw/handlers/readdocument.ts");
        assert!(
            handler.contains(
                "| { match: 200; status: 200; contentType: \"multipart/mixed\"; body: Uint8Array };"
            ),
            "{handler}"
        );
        assert!(
            handler.contains(
                "const responsePayloads = { [\"multipart/mixed\"]: \"binary\" } as const;"
            ),
            "{handler}"
        );
    }

    #[test]
    fn a_handler_sent_part_header_takes_its_application_type_under_bigint() {
        // The kernel writes a part header with `String()`, which writes a bigint's digits exactly, so an int64 header is the `bigint` it is in the application, not the wire union with `{ rawJSON }` the kernel refuses.
        let document = r#"
openapi: 3.2.0
info: { title: Parts, version: 1.0.0 }
paths:
  /parts:
    get:
      operationId: readParts
      responses:
        "200":
          description: ok
          content:
            multipart/mixed:
              itemSchema: { type: string }
              itemEncoding:
                contentType: text/plain
                headers:
                  X-Idx: { required: true, schema: { type: integer, format: int64 } }
                  X-At: { schema: { type: string, format: date-time } }
"#;
        let (files, diagnostics) = generate_with_config(document, |config| {
            config.types.integer = IntegerRepresentation::Bigint;
            config.types.date_time = crate::config::DateTimeRepresentation::Date;
        });
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let handler = generated(&files, "msw/handlers/readparts.ts");
        let part = "{ body: string; headers: { \"X-Idx\": bigint; \"X-At\"?: string } }";
        assert!(
            handler.contains(&format!(
                "| {{ match: 200; status: 200; contentType: \"multipart/mixed\"; body: AsyncIterable<{part}> | Iterable<{part}> }};"
            )),
            "{handler}"
        );
    }

    #[test]
    fn a_multipart_response_streamed_by_item_schema_frames_each_range_with_its_headers() {
        // OAS 3.2 §4.15.4.9: the resolver returns each range with its Content-Range, and the kernel frames them under a boundary it chooses.
        let document = r#"
openapi: 3.2.0
info: { title: Byte ranges, version: 1.0.0 }
paths:
  /video:
    get:
      operationId: readVideo
      responses:
        "206":
          description: ok
          content:
            multipart/byteranges:
              itemSchema: { $comment: A single range of bytes from a video }
              itemEncoding:
                contentType: video/mp4
                headers:
                  Content-Range: { required: true, schema: { type: string } }
"#;
        let files = generate(document, MSW_CONFIG);
        let handler = generated(&files, "msw/handlers/readvideo.ts");
        assert!(
            handler.contains(
                "| { match: 206; status: 206; contentType: \"multipart/byteranges\"; body: AsyncIterable<{ body: Uint8Array; headers: { \"Content-Range\": string } }> | Iterable<{ body: Uint8Array; headers: { \"Content-Range\": string } }> };"
            ),
            "{handler}"
        );
        assert!(
            handler.contains(
                "const responsePayloads = { [\"multipart/byteranges\"]: { kind: \"multipart-stream\", media: \"multipart/byteranges\", part: { naming: { kind: \"unnamed\" }, payload: \"binary\", contentType: { kind: \"fixed\", value: \"video/mp4\" }, wrapper: true, headers: [{ name: \"Content-Range\", required: true }] } } } as const;"
            ),
            "{handler}"
        );
        assert!(!handler.contains("ReadableStream"), "{handler}");
    }

    #[test]
    fn a_multipart_response_streamed_by_item_schema_takes_each_image_as_bytes() {
        // OAS 3.2 §4.15.4.8 as a response: each image is one part, and a boundary the key declares is the kernel's to choose, so the payload drops it.
        let document = r#"
openapi: 3.2.0
info: { title: Images, version: 1.0.0 }
paths:
  /images:
    get:
      operationId: readImages
      responses:
        "200":
          description: ok
          content:
            "multipart/mixed; boundary=declared":
              itemSchema: { $comment: A single data image from the device }
              itemEncoding: { contentType: image/jpg }
"#;
        let files = generate(document, MSW_CONFIG);
        let handler = generated(&files, "msw/handlers/readimages.ts");
        assert!(
            handler.contains(
                "| { match: 200; status: 200; contentType: \"multipart/mixed;boundary=declared\"; body: AsyncIterable<Uint8Array> | Iterable<Uint8Array> };"
            ),
            "{handler}"
        );
        assert!(
            handler.contains(
                "const responsePayloads = { [\"multipart/mixed;boundary=declared\"]: { kind: \"multipart-stream\", media: \"multipart/mixed\", part: { naming: { kind: \"unnamed\" }, payload: \"binary\", contentType: { kind: \"fixed\", value: \"image/jpg\" }, wrapper: false } } } as const;"
            ),
            "{handler}"
        );
    }

    #[test]
    fn a_streamed_response_part_takes_its_response_type_and_imports_it() {
        // The handler sends the part, so its JSON value is the item schema in the response position: `readOnly` members stay and `writeOnly` ones go.
        let document = r#"
openapi: 3.2.0
info: { title: Events, version: 1.0.0 }
paths:
  /events:
    get:
      operationId: readEvents
      responses:
        "200":
          description: ok
          content:
            multipart/mixed:
              itemSchema:
                type: object
                required: [id, at]
                properties:
                  id: { type: string, readOnly: true }
                  secret: { type: string, writeOnly: true }
                  at: { $ref: '#/components/schemas/Stamp' }
              itemEncoding: { contentType: application/json }
components:
  schemas:
    Stamp: { type: string }
"#;
        let files = generate(document, MSW_CONFIG);
        let handler = generated(&files, "msw/handlers/readevents.ts");
        assert!(
            handler.contains("import type { Stamp } from \"../../types/components/stamp.js\";\n"),
            "{handler}"
        );
        assert!(
            handler.contains(
                "body: AsyncIterable<{\n      id: string;\n      at: Stamp;\n    }> | Iterable<{\n      id: string;\n      at: Stamp;\n    }> };"
            ),
            "{handler}"
        );
        assert!(
            handler.contains(
                "part: { naming: { kind: \"unnamed\" }, payload: \"json\", contentType: { kind: \"fixed\", value: \"application/json\" }, wrapper: false }"
            ),
            "{handler}"
        );
        let paths = generated(&files, "msw/paths.ts");
        assert!(
            paths.contains("import type { Stamp } from \"../types/components/stamp.js\";\n"),
            "{paths}"
        );
    }

    #[test]
    fn a_streamed_form_data_response_part_is_keyed_by_its_name() {
        // OAS 3.2 §4.14.5.3 applied to `itemSchema`: each item is the one-member object its part's name keys.
        let document = r#"
openapi: 3.2.0
info: { title: Uploads, version: 1.0.0 }
paths:
  /photos:
    get:
      operationId: readPhotos
      responses:
        "200":
          description: ok
          content:
            multipart/form-data:
              itemSchema:
                type: object
                required: [photo]
                properties:
                  photo: {}
              itemEncoding: { contentType: image/png }
"#;
        let files = generate(document, MSW_CONFIG);
        let handler = generated(&files, "msw/handlers/readphotos.ts");
        assert!(
            handler.contains(
                "body: AsyncIterable<{ photo: Uint8Array }> | Iterable<{ photo: Uint8Array }> };"
            ),
            "{handler}"
        );
        assert!(
            handler.contains(
                "part: { naming: { kind: \"named\", name: \"photo\" }, payload: \"binary\", contentType: { kind: \"fixed\", value: \"image/png\" }, wrapper: false, filename: true }"
            ),
            "{handler}"
        );
    }

    #[test]
    fn a_nullable_streamed_response_part_is_typed_without_null() {
        // The part the kernel frames is planned as a sent part is, which drops `null`, and a component named after the global is imported under another name.
        let document = r#"
openapi: 3.2.0
info: { title: Items, version: 1.0.0 }
paths:
  /items:
    get:
      operationId: readItems
      responses:
        "200":
          description: ok
          content:
            multipart/mixed:
              itemSchema: { $ref: '#/components/schemas/NonNullable' }
components:
  schemas:
    NonNullable: { type: [object, "null"], properties: { id: { type: string } } }
"#;
        let files = generate(document, MSW_CONFIG);
        let handler = generated(&files, "msw/handlers/readitems.ts");
        assert!(
            handler.contains(
                "import type { NonNullable as NonNullableBody } from \"../../types/components/nonnullable.js\";\n"
            ),
            "{handler}"
        );
        assert!(
            handler.contains(
                "body: AsyncIterable<NonNullable<NonNullableBody>> | Iterable<NonNullable<NonNullableBody>> };"
            ),
            "{handler}"
        );
    }

    #[test]
    fn a_streamed_response_part_the_kernel_cannot_frame_refuses_the_handler() {
        // A part nesting a multipart body of its own has no handler, while a JSON part reaching an int64 transform is encoded through the handler's own codec.
        let document = r#"
openapi: 3.2.0
info: { title: Unframed, version: 1.0.0 }
paths:
  /nested:
    get:
      operationId: readNested
      responses:
        "200":
          description: ok
          content:
            multipart/mixed:
              itemSchema: { type: array, prefixItems: [{ type: string }] }
              itemEncoding:
                contentType: multipart/mixed
                prefixEncoding: [{ contentType: text/plain }]
  /counts:
    get:
      operationId: readCounts
      responses:
        "200":
          description: ok
          content:
            multipart/mixed:
              itemSchema: { type: object, properties: { n: { type: integer, format: int64 } } }
              itemEncoding: { contentType: application/json }
  /texts:
    get:
      operationId: readTexts
      responses:
        "200":
          description: ok
          content:
            multipart/mixed:
              itemSchema: { type: integer, format: int64 }
              itemEncoding: { contentType: text/plain }
"#;
        let (files, diagnostics) = generate_with_config(document, |config| {
            config.types.integer = IntegerRepresentation::Bigint;
        });
        assert_eq!(
            diagnostics
                .iter()
                .map(|diagnostic| (
                    diagnostic.code,
                    diagnostic.message.as_str(),
                    diagnostic.json_pointer.as_deref()
                ))
                .collect::<Vec<_>>(),
            [(
                "OASTS6204",
                "response body cannot be encoded from its declared type, so no handler is emitted: response '200' media 'multipart/mixed' is streamed by its itemSchema, but each part carries a multipart body of its own, which a handler does not frame",
                Some("/paths/~1nested/get/responses/200/content/multipart~1mixed"),
            )]
        );
        assert!(
            files
                .iter()
                .all(|file| file.relative_path != "msw/handlers/readnested.ts")
        );
        let counts = generated(&files, "msw/handlers/readcounts.ts");
        assert!(
            counts.contains("  const responseEncoders: ResponseEncoders = { [\"200\"]: { [\"multipart/mixed\"]: encodeReadCountsResponsePart0 } };\n"),
            "{counts}"
        );
        assert!(
            generated(&files, "msw/transform/readcounts.ts").contains("    ...(value.n === undefined ? {} : { n: encodeInt64(value.n, P0, pushPath(path, \"n\")) }),\n"),
            "{counts}"
        );
        // A text part is written as its string form, which a `bigint` has.
        let texts = generated(&files, "msw/handlers/readtexts.ts");
        assert!(
            texts.contains("body: AsyncIterable<bigint> | Iterable<bigint> };"),
            "{texts}"
        );
    }

    #[test]
    fn a_streamed_text_part_reaching_a_date_transform_refuses_the_handler() {
        // The kernel writes a text part with `String`, which gives a `Date` no RFC 3339 form, while `JSON.stringify` writes a JSON part's `Date` as its ISO string.
        let document = r#"
openapi: 3.2.0
info: { title: Stamps, version: 1.0.0 }
paths:
  /texts:
    get:
      operationId: readTexts
      responses:
        "200":
          description: ok
          content:
            multipart/mixed:
              itemSchema: { type: string, format: date-time }
              itemEncoding: { contentType: text/plain }
  /either:
    get:
      operationId: readEither
      responses:
        "200":
          description: ok
          content:
            multipart/mixed:
              itemSchema: { type: string, format: date-time }
              itemEncoding: { contentType: "application/json, text/plain" }
  /form:
    get:
      operationId: readForm
      responses:
        "200":
          description: ok
          content:
            multipart/form-data:
              itemSchema: { type: object, properties: { at: { type: string, format: date-time } } }
  /stamps:
    get:
      operationId: readStamps
      responses:
        "200":
          description: ok
          content:
            multipart/mixed:
              itemSchema: { type: string, format: date-time }
              itemEncoding: { contentType: application/json }
"#;
        let (files, diagnostics) = generate_with_config(document, |config| {
            config.types.date_time = DateTimeRepresentation::Date;
        });
        let refusal = |media: &str| {
            format!(
                "response body cannot be encoded from its declared type, so no handler is emitted: response '200' media '{media}' applies a date/time transform this artifact does not reproduce: the kernel writes each text part from its value as a string"
            )
        };
        assert_eq!(
            diagnostics
                .iter()
                .map(|diagnostic| (
                    diagnostic.code,
                    diagnostic.message.clone(),
                    diagnostic.json_pointer.as_deref()
                ))
                .collect::<Vec<_>>(),
            [
                (
                    "OASTS6204",
                    refusal("multipart/form-data"),
                    Some("/paths/~1form/get/responses/200/content/multipart~1form-data"),
                ),
                (
                    "OASTS6204",
                    refusal("multipart/mixed"),
                    Some("/paths/~1either/get/responses/200/content/multipart~1mixed"),
                ),
                (
                    "OASTS6204",
                    refusal("multipart/mixed"),
                    Some("/paths/~1texts/get/responses/200/content/multipart~1mixed"),
                ),
            ]
        );
        assert!(files.iter().all(|file| {
            !matches!(
                file.relative_path.as_str(),
                "msw/handlers/readtexts.ts"
                    | "msw/handlers/readeither.ts"
                    | "msw/handlers/readform.ts"
            )
        }));
        let stamps = generated(&files, "msw/handlers/readstamps.ts");
        assert!(
            stamps.contains("body: AsyncIterable<Date> | Iterable<Date> };"),
            "{stamps}"
        );
    }

    #[test]
    fn multipart_streams_of_one_content_type_conflict_unless_their_parts_are_framed_alike() {
        let document = r#"
openapi: 3.2.0
info: { title: Framing, version: 1.0.0 }
paths:
  /ranges:
    get:
      operationId: readRanges
      responses:
        "200":
          description: whole images
          content:
            multipart/mixed:
              itemSchema: {}
              itemEncoding: { contentType: image/png }
        "206":
          description: partial images
          content:
            multipart/mixed:
              itemSchema: {}
              itemEncoding: { contentType: image/jpeg }
  /buffered:
    get:
      operationId: readBuffered
      responses:
        "200":
          description: buffered
          content:
            multipart/mixed:
              schema: { type: array, prefixItems: [{}] }
        "206":
          description: streamed
          content:
            multipart/mixed:
              itemSchema: {}
              itemEncoding: { contentType: image/png }
  /alike:
    get:
      operationId: readAlike
      responses:
        "200":
          description: whole images
          content:
            multipart/mixed:
              itemSchema: {}
              itemEncoding: { contentType: image/png }
        "206":
          description: partial images
          content:
            multipart/mixed:
              itemSchema: {}
              itemEncoding: { contentType: image/png }
"#;
        let (files, diagnostics) = generate_with_diagnostics(document, MSW_CONFIG);
        assert_eq!(
            diagnostics
                .iter()
                .map(|diagnostic| (
                    diagnostic.code,
                    diagnostic.message.as_str(),
                    diagnostic.json_pointer.as_deref()
                ))
                .collect::<Vec<_>>(),
            [
                (
                    "OASTS6209",
                    "response media 'multipart/mixed' is framed by one part plan under response '200' and by another under response '206', but a handler frames each content type one way, so no handler is emitted",
                    Some("/paths/~1ranges/get/responses/206/content/multipart~1mixed"),
                ),
                (
                    "OASTS6209",
                    "response media 'multipart/mixed' is written as 'binary' under response '200' and as 'multipart-stream' under response '206', but a handler frames each content type one way, so no handler is emitted",
                    Some("/paths/~1buffered/get/responses/206/content/multipart~1mixed"),
                ),
            ]
        );
        assert!(files.iter().all(|file| {
            file.relative_path != "msw/handlers/readranges.ts"
                && file.relative_path != "msw/handlers/readbuffered.ts"
        }));
        let alike = generated(&files, "msw/handlers/readalike.ts");
        assert!(
            alike.contains(
                "const responsePayloads = { [\"multipart/mixed\"]: { kind: \"multipart-stream\", media: \"multipart/mixed\", part: { naming: { kind: \"unnamed\" }, payload: \"binary\", contentType: { kind: \"fixed\", value: \"image/png\" }, wrapper: false } } } as const;"
            ),
            "{alike}"
        );
    }

    #[test]
    fn a_multipart_request_streamed_by_item_schema_reaches_the_handler_part_by_part() {
        // OAS 3.2 §4.15.4.8 as a request: the kernel decodes each image as the resolver iterates the body.
        let document = r#"
openapi: 3.2.0
info: { title: Images, version: 1.0.0 }
paths:
  /images:
    post:
      operationId: sendImages
      requestBody:
        required: true
        content:
          multipart/mixed:
            itemSchema: { $comment: A single data image from the device }
            itemEncoding: { contentType: image/jpg }
      responses:
        "204": { description: ok }
"#;
        let files = generate(document, MSW_CONFIG);
        let handler = generated(&files, "msw/handlers/sendimages.ts");
        assert!(
            handler.contains("  body: AsyncIterable<Uint8Array>;\n"),
            "{handler}"
        );
        assert!(
            handler.contains(
                "{ media: \"multipart/mixed\", kind: \"multipart-stream\", sourcePointer: { logicalSourceId: \"workspace/openapi.yaml\", jsonPointer: \"/paths/~1images/post/requestBody/content/multipart~1mixed\" }, part: { naming: { kind: \"unnamed\" }, payload: \"binary\", contentType: { kind: \"fixed\", value: \"image/jpg\" } }, limit: 67108864 },"
            ),
            "{handler}"
        );
        assert!(
            handler.contains("projectRequestBody<AsyncIterable<Uint8Array>>(request, requestBody)"),
            "{handler}"
        );
    }

    #[test]
    fn a_streamed_form_data_request_reaches_the_handler_keyed_by_each_part_name() {
        // OAS 3.2 §4.14.5.3: each part's Content-Disposition name is its item's property, or the member name of an item that names no part of its own; the item schema is no object of named fields, so nothing warns that the handler projects none.
        let document = r#"
openapi: 3.2.0
info: { title: Notes, version: 1.0.0 }
paths:
  /notes:
    post:
      operationId: sendNotes
      requestBody:
        required: true
        content:
          multipart/form-data:
            itemSchema: { type: object, properties: { note: { type: string } } }
      responses:
        "204": { description: ok }
  /any:
    post:
      operationId: sendAny
      requestBody:
        required: true
        content:
          multipart/form-data:
            itemSchema: {}
      responses:
        "204": { description: ok }
"#;
        let (files, diagnostics) = generate_with_diagnostics(document, MSW_CONFIG);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let notes = generated(&files, "msw/handlers/sendnotes.ts");
        assert!(
            notes.contains("  body: AsyncIterable<{ note: string }>;\n"),
            "{notes}"
        );
        assert!(
            notes.contains(
                "{ media: \"multipart/form-data\", kind: \"multipart-stream\", sourcePointer: { logicalSourceId: \"workspace/openapi.yaml\", jsonPointer: \"/paths/~1notes/post/requestBody/content/multipart~1form-data\" }, part: { naming: { kind: \"named\", name: \"note\" }, payload: \"text\", contentType: { kind: \"fixed\", value: \"text/plain\" } }, limit: 67108864 },"
            ),
            "{notes}"
        );
        let any = generated(&files, "msw/handlers/sendany.ts");
        assert!(
            any.contains("  body: AsyncIterable<{ [name: string]: Uint8Array }>;\n"),
            "{any}"
        );
        assert!(
            any.contains(
                "part: { naming: { kind: \"caller\" }, payload: \"binary\", contentType: { kind: \"fixed\", value: \"application/octet-stream\" }, filename: true }, limit: 67108864 },"
            ),
            "{any}"
        );
    }

    #[test]
    fn a_streamed_request_part_carries_its_headers_and_its_byte_bound() {
        // OAS 3.2 §4.15.4.9 as a request: a part's declared headers reach the resolver as their text, and a byte part's `maxLength` bounds each part body (§4.14.3.2).
        let document = r#"
openapi: 3.2.0
info: { title: Ranges, version: 1.0.0 }
paths:
  /video:
    put:
      operationId: sendVideo
      requestBody:
        required: true
        content:
          multipart/byteranges:
            itemSchema: { maxLength: 10 }
            itemEncoding:
              contentType: video/mp4
              headers:
                Content-Range: { required: true, schema: { type: string } }
                X-Part-Id: { schema: { type: integer } }
      responses:
        "204": { description: ok }
  /records:
    post:
      operationId: sendRecords
      requestBody:
        required: true
        content:
          multipart/mixed:
            itemSchema: { $ref: '#/components/schemas/Record' }
            itemEncoding: { contentType: application/json }
      responses:
        "204": { description: ok }
  /notes:
    post:
      operationId: sendNotes
      requestBody:
        required: true
        content:
          multipart/mixed:
            itemSchema: { type: string, maxLength: 5 }
            itemEncoding: { contentType: text/plain }
      responses:
        "204": { description: ok }
components:
  schemas:
    Record: { type: object, properties: { id: { type: string } } }
"#;
        let files = generate(document, MSW_CONFIG);
        let video = generated(&files, "msw/handlers/sendvideo.ts");
        assert!(
            video.contains(
                "  body: AsyncIterable<{ body: Uint8Array; headers: { \"Content-Range\": string; \"X-Part-Id\"?: string } }>;\n"
            ),
            "{video}"
        );
        assert!(
            video.contains(
                "part: { naming: { kind: \"unnamed\" }, payload: \"binary\", contentType: { kind: \"fixed\", value: \"video/mp4\" }, headers: [{ name: \"Content-Range\", required: true }, { name: \"X-Part-Id\", required: false }] }, limit: 10 },"
            ),
            "{video}"
        );
        let records = generated(&files, "msw/handlers/sendrecords.ts");
        assert!(
            records.contains(
                "import type { Record as RecordBody } from \"../../types/components/record.js\";\n"
            ),
            "{records}"
        );
        assert!(
            records.contains("  body: AsyncIterable<RecordBody>;\n"),
            "{records}"
        );
        assert!(
            records.contains(
                "part: { naming: { kind: \"unnamed\" }, payload: \"json\", contentType: { kind: \"fixed\", value: \"application/json\" } }, limit: 67108864 },"
            ),
            "{records}"
        );
        // A text part's `maxLength` counts characters, not bytes, so it keeps the default bound.
        let notes = generated(&files, "msw/handlers/sendnotes.ts");
        assert!(
            notes.contains(
                "part: { naming: { kind: \"unnamed\" }, payload: \"text\", contentType: { kind: \"fixed\", value: \"text/plain\" } }, limit: 67108864 },"
            ),
            "{notes}"
        );
    }

    #[test]
    fn a_streamed_request_part_is_bounded_by_the_smallest_max_length_among_its_all_of_branches() {
        // Every `allOf` branch applies to the part, so the smallest `maxLength` anywhere among them bounds its bytes, not the first one found, and one above the 64 MiB default still overrides it.
        let document = r#"
openapi: 3.2.0
info: { title: Clips, version: 1.0.0 }
paths:
  /smallest:
    post:
      operationId: sendSmallest
      requestBody:
        required: true
        content:
          multipart/mixed:
            itemSchema:
              maxLength: 100
              allOf:
                - $ref: '#/components/schemas/Clip'
                - maxLength: 50
            itemEncoding: { contentType: video/mp4 }
      responses:
        "204": { description: ok }
  /nested:
    post:
      operationId: sendNested
      requestBody:
        required: true
        content:
          multipart/mixed:
            itemSchema:
              allOf:
                - maxLength: 40
                - allOf: [{ maxLength: 90 }, { maxLength: 30 }]
            itemEncoding: { contentType: video/mp4 }
      responses:
        "204": { description: ok }
  /above:
    post:
      operationId: sendAbove
      requestBody:
        required: true
        content:
          multipart/mixed:
            itemSchema:
              allOf: [{ maxLength: 100000000 }, { maxLength: 90000000 }]
            itemEncoding: { contentType: video/mp4 }
      responses:
        "204": { description: ok }
components:
  schemas:
    Clip: { maxLength: 70 }
"#;
        let files = generate(document, MSW_CONFIG);
        for (handler, limit) in [
            ("sendsmallest", "50"),
            ("sendnested", "30"),
            ("sendabove", "90000000"),
        ] {
            let content = generated(&files, &format!("msw/handlers/{handler}.ts"));
            assert!(
                content.contains(&format!(
                    "part: {{ naming: {{ kind: \"unnamed\" }}, payload: \"binary\", contentType: {{ kind: \"fixed\", value: \"video/mp4\" }} }}, limit: {limit} }},"
                )),
                "{content}"
            );
        }
    }

    #[test]
    fn a_streamed_multipart_response_whose_item_schema_admits_no_part_warns_that_its_handler_always_fails()
     {
        // RFC 2046 §5.1.1: a multipart body carries at least one part, and a handler typed to return no part has none to send; a statically bodyless status frames no body, and a JSON Lines body may carry no item, so neither is reported.
        // An item admitting only null is refused under every media, JSON included; a typeless `const: null` item is sent as bytes, and a nullable one as its string.
        // An item admitting no value without being `false`, such as `allOf: [false]`, leaves the handler no part to send either.
        let document = r#"
openapi: 3.2.0
info: { title: Parts, version: 1.0.0 }
paths:
  /parts:
    get:
      operationId: readParts
      responses:
        "200":
          description: ok
          content:
            multipart/mixed:
              itemSchema: false
        "206":
          description: partial
          content:
            multipart/byteranges:
              itemSchema: { $ref: '#/components/schemas/Nothing' }
        "204":
          description: none
          content:
            multipart/related:
              itemSchema: false
  /texts:
    get:
      operationId: readTexts
      responses:
        "200":
          description: ok
          content:
            multipart/mixed:
              itemSchema: { type: string }
  /nullText:
    get:
      operationId: readNullText
      responses:
        "200":
          description: ok
          content:
            multipart/mixed:
              itemSchema: { type: "null" }
  /nullJson:
    get:
      operationId: readNullJson
      responses:
        "200":
          description: ok
          content:
            multipart/mixed:
              itemSchema: { type: "null" }
              itemEncoding: { contentType: application/json }
  /constNull:
    get:
      operationId: readConstNull
      responses:
        "200":
          description: ok
          content:
            multipart/mixed:
              itemSchema: { const: null }
  /nullable:
    get:
      operationId: readNullable
      responses:
        "200":
          description: ok
          content:
            multipart/mixed:
              itemSchema: { type: [string, "null"] }
  /namedNull:
    get:
      operationId: readNamedNull
      responses:
        "200":
          description: ok
          content:
            multipart/form-data:
              itemSchema: { type: object, properties: { note: { type: "null" } } }
  /namedNothing:
    get:
      operationId: readNamedNothing
      responses:
        "200":
          description: ok
          content:
            multipart/form-data:
              itemSchema: { type: object, properties: { note: { allOf: [false] } } }
  /nothing:
    get:
      operationId: readNothing
      responses:
        "200":
          description: ok
          content:
            multipart/mixed:
              itemSchema: { allOf: [false] }
  /lines:
    get:
      operationId: readLines
      responses:
        "200":
          description: ok
          content:
            application/jsonl:
              itemSchema: false
components:
  schemas:
    Nothing: false
"#;
        let (files, diagnostics) = generate_with_diagnostics(document, MSW_CONFIG);
        assert_eq!(
            diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.code == CODE_EMPTY_RESPONSE_STREAM)
                .map(|diagnostic| (
                    diagnostic.severity,
                    diagnostic.message.as_str(),
                    diagnostic.json_pointer.as_deref()
                ))
                .collect::<Vec<_>>(),
            [
                (
                    Severity::Warning,
                    "response '200' media 'multipart/form-data' streams its parts by itemSchema but the part 'note' its items carry admits no value, and a multipart body carries at least one part (RFC 2046 §5.1.1), so every response the handler returns under this media fails",
                    Some("/paths/~1namedNothing/get/responses/200/content/multipart~1form-data"),
                ),
                (
                    Severity::Warning,
                    "response '200' media 'multipart/form-data' streams its parts by itemSchema but the part 'note' its items carry admits only null, which the handler never sends as a part, and a multipart body carries at least one part (RFC 2046 §5.1.1), so every response the handler returns under this media fails",
                    Some("/paths/~1namedNull/get/responses/200/content/multipart~1form-data"),
                ),
                (
                    Severity::Warning,
                    "response '200' media 'multipart/mixed' streams its parts by itemSchema but its item schema admits no part, and a multipart body carries at least one part (RFC 2046 §5.1.1), so every response the handler returns under this media fails",
                    Some("/paths/~1parts/get/responses/200/content/multipart~1mixed"),
                ),
                (
                    Severity::Warning,
                    "response '200' media 'multipart/mixed' streams its parts by itemSchema but its item schema admits no value, and a multipart body carries at least one part (RFC 2046 §5.1.1), so every response the handler returns under this media fails",
                    Some("/paths/~1nothing/get/responses/200/content/multipart~1mixed"),
                ),
                (
                    Severity::Warning,
                    "response '200' media 'multipart/mixed' streams its parts by itemSchema but its item schema admits only null, which the handler never sends as a part, and a multipart body carries at least one part (RFC 2046 §5.1.1), so every response the handler returns under this media fails",
                    Some("/paths/~1nullJson/get/responses/200/content/multipart~1mixed"),
                ),
                (
                    Severity::Warning,
                    "response '200' media 'multipart/mixed' streams its parts by itemSchema but its item schema admits only null, which the handler never sends as a part, and a multipart body carries at least one part (RFC 2046 §5.1.1), so every response the handler returns under this media fails",
                    Some("/paths/~1nullText/get/responses/200/content/multipart~1mixed"),
                ),
                (
                    Severity::Warning,
                    "response '206' media 'multipart/byteranges' streams its parts by itemSchema but its item schema admits no part, and a multipart body carries at least one part (RFC 2046 §5.1.1), so every response the handler returns under this media fails",
                    Some("/paths/~1parts/get/responses/206/content/multipart~1byteranges"),
                ),
            ]
        );
        // The handler is still emitted, typed to return no part.
        let parts = generated(&files, "msw/handlers/readparts.ts");
        assert!(
            parts.contains("  | { match: 200; status: 200; contentType: \"multipart/mixed\"; body: AsyncIterable<never> | Iterable<never> }\n"),
            "{parts}"
        );
        assert!(
            files
                .iter()
                .any(|file| file.relative_path == "msw/handlers/readtexts.ts")
        );
    }

    #[test]
    fn a_multipart_stream_reserves_the_iterable_globals_it_names() {
        // Both directions name `AsyncIterable`, and a response also `Iterable`, so components of those names are imported under other names.
        let document = r#"
openapi: 3.2.0
info: { title: Globals, version: 1.0.0 }
paths:
  /items:
    get:
      operationId: readItems
      responses:
        "200":
          description: ok
          content:
            multipart/mixed:
              itemSchema: { $ref: '#/components/schemas/Iterable' }
    post:
      operationId: sendItems
      requestBody:
        required: true
        content:
          multipart/mixed:
            itemSchema: { $ref: '#/components/schemas/AsyncIterable' }
      responses:
        "204": { description: ok }
components:
  schemas:
    Iterable: { type: object, properties: { id: { type: string } } }
    AsyncIterable: { type: object, properties: { id: { type: string } } }
"#;
        let files = generate(document, MSW_CONFIG);
        let read = generated(&files, "msw/handlers/readitems.ts");
        assert!(
            read.contains(
                "import type { Iterable as IterableBody } from \"../../types/components/iterable.js\";\n"
            ),
            "{read}"
        );
        assert!(
            read.contains("body: AsyncIterable<IterableBody> | Iterable<IterableBody> };"),
            "{read}"
        );
        let send = generated(&files, "msw/handlers/senditems.ts");
        assert!(
            send.contains(
                "import type { AsyncIterable as AsyncIterableBody } from \"../../types/components/asynciterable.js\";\n"
            ),
            "{send}"
        );
        assert!(
            send.contains("  body: AsyncIterable<AsyncIterableBody>;\n"),
            "{send}"
        );
        let paths = generated(&files, "msw/paths.ts");
        assert!(
            paths.contains("AsyncIterable<IterableBody> | Iterable<IterableBody>;"),
            "{paths}"
        );
    }

    #[test]
    fn a_streamed_request_part_reaching_a_transform_refuses_the_handler() {
        let document = r#"
openapi: 3.2.0
info: { title: Stamps, version: 1.0.0 }
paths:
  /stamps:
    post:
      operationId: sendStamps
      requestBody:
        required: true
        content:
          multipart/mixed:
            itemSchema: { type: string, format: date-time }
            itemEncoding: { contentType: text/plain }
      responses:
        "204": { description: ok }
"#;
        let (files, diagnostics) = generate_with_config(document, |config| {
            config.types.date_time = DateTimeRepresentation::Date;
        });
        assert_eq!(
            diagnostics
                .iter()
                .map(|diagnostic| (diagnostic.code, diagnostic.message.as_str()))
                .collect::<Vec<_>>(),
            [(
                "OASTS6204",
                "request body cannot be projected into its declared type, so no handler is emitted: every multipart part of the stream applies a date/time transform this artifact does not reproduce: a handler converts only int64 values, through codecs of its own",
            )]
        );
        assert!(
            files
                .iter()
                .all(|file| file.relative_path != "msw/handlers/sendstamps.ts")
        );
    }

    #[test]
    fn an_openapi_3_1_multipart_body_stays_bytes_in_both_directions() {
        // `itemSchema` is OpenAPI 3.2's, so a 3.1 multipart body is the bytes alone, as before.
        let document = r#"
openapi: 3.1.0
info: { title: Images, version: 1.0.0 }
paths:
  /images:
    post:
      operationId: sendImages
      requestBody:
        required: true
        content:
          multipart/mixed:
            schema: { type: string, format: binary }
      responses:
        "200":
          description: ok
          content:
            multipart/form-data:
              schema: { type: object, properties: { photo: { type: string, format: binary } } }
"#;
        let files = generate(document, MSW_CONFIG);
        let handler = generated(&files, "msw/handlers/sendimages.ts");
        assert!(handler.contains("  body: Uint8Array;\n"), "{handler}");
        assert!(
            handler.contains(
                "| { match: 200; status: 200; contentType: \"multipart/form-data\"; body: Uint8Array };"
            ),
            "{handler}"
        );
        assert!(
            handler.contains(
                "const responsePayloads = { [\"multipart/form-data\"]: \"binary\" } as const;"
            ),
            "{handler}"
        );
        assert!(
            handler.contains("{ media: \"multipart/mixed\", kind: \"binary\", sourcePointer: "),
            "{handler}"
        );
        assert!(!handler.contains("AsyncIterable"), "{handler}");
    }

    #[test]
    fn text_ranges_and_multiple_request_media_keep_the_sent_media_arm() {
        let document = r#"
openapi: 3.1.0
info: { title: Body media, version: 1.0.0 }
paths:
  /text:
    post:
      operationId: sendText
      requestBody:
        required: false
        content:
          text/xml: { schema: { type: string } }
      responses: { "204": { description: ok } }
  /mixed:
    post:
      operationId: sendMixed
      requestBody:
        required: true
        content:
          multipart/mixed: { schema: { type: object } }
      responses: { "204": { description: ok } }
  /multiple:
    post:
      operationId: sendMultiple
      requestBody:
        content:
          application/json: { schema: { $ref: '#/components/schemas/Value' } }
          text/plain: { schema: { type: string } }
      responses: { "204": { description: ok } }
  /range:
    post:
      operationId: sendRange
      requestBody:
        content:
          'application/*': { schema: { type: string } }
      responses: { "204": { description: ok } }
  /unknown:
    post:
      operationId: sendUnknown
      requestBody:
        content:
          application/json: {}
      responses: { "204": { description: ok } }
components:
  schemas:
    Value: { type: object, properties: { name: { type: string } } }
"#;
        let files = generate(document, MSW_CONFIG);

        let text = generated(&files, "msw/handlers/sendtext.ts");
        assert!(text.contains("body: string | undefined;"), "{text}");
        assert!(text.contains("required: false"));
        assert!(text.contains("kind: \"text\""));

        let mixed = generated(&files, "msw/handlers/sendmixed.ts");
        assert!(mixed.contains("body: Uint8Array;"), "{mixed}");
        assert!(mixed.contains("kind: \"binary\""));

        let multiple = generated(&files, "msw/handlers/sendmultiple.ts");
        assert!(multiple.contains(
            "body: { contentType: \"application/json\"; body: Value } | { contentType: \"text/plain\"; body: string } | undefined;"
        ), "{multiple}");
        assert!(multiple.contains("discriminated: true"));

        let range = generated(&files, "msw/handlers/sendrange.ts");
        assert!(
            range.contains("body: { contentType: string; body: Uint8Array }"),
            "{range}"
        );

        let unknown = generated(&files, "msw/handlers/sendunknown.ts");
        assert!(unknown.contains("body: unknown | undefined;"), "{unknown}");
    }

    #[test]
    fn structured_body_descriptors_preserve_field_styles_and_part_policies() {
        let document = r#"
openapi: 3.1.0
info: { title: Structured bodies, version: 1.0.0 }
paths:
  /form:
    post:
      operationId: sendForm
      requestBody:
        content:
          application/x-www-form-urlencoded:
            schema:
              type: object
              required: [exploded, joined, spaced, piped, deep, json, text]
              properties:
                exploded: { type: string }
                joined: { type: array, items: { type: string } }
                spaced: { type: array, items: { type: string } }
                piped: { type: array, items: { type: string } }
                deep: { type: object, properties: { name: { type: string } } }
                json: { type: object, properties: { active: { type: boolean } } }
                text: { type: string }
            encoding:
              exploded: { style: form, explode: true }
              joined: { style: form, explode: false }
              spaced: { style: spaceDelimited, explode: false }
              piped: { style: pipeDelimited, explode: false }
              deep: { style: deepObject, explode: true }
              json: { contentType: application/json }
              text: { contentType: text/plain }
      responses: { "204": { description: ok } }
  /multipart:
    post:
      operationId: sendMultipart
      requestBody:
        content:
          multipart/form-data:
            schema:
              type: object
              required: [styledText, styledJson, styledBinary, selected, files, referencedFiles]
              properties:
                styledText: { type: string }
                styledJson: { type: object, properties: { active: { type: boolean } } }
                styledBinary: { type: string, format: binary }
                selected: { type: string }
                files: { type: array, items: { type: string, format: binary } }
                referencedFiles: { $ref: '#/components/schemas/BinaryFiles' }
            encoding:
              styledText: { style: form }
              styledJson: { style: form }
              styledBinary: { style: form }
              selected: { contentType: 'application/json, text/plain' }
      responses: { "204": { description: ok } }
components:
  schemas:
    BinaryFiles:
      type: array
      items: { type: string, format: binary }
"#;
        let files = generate(document, MSW_CONFIG);

        let form = generated(&files, "msw/handlers/sendform.ts");
        for helper in [
            "query-form-explode",
            "query-form",
            "query-space-delimited",
            "query-pipe-delimited",
            "query-deep-object-extended",
        ] {
            assert!(form.contains(&format!("helper: \"{helper}\"")), "{form}");
        }
        assert!(form.contains("name: \"json\""));
        assert!(form.contains("decoder: \"json\""));
        assert!(form.contains("name: \"text\""));
        assert!(form.contains("decoder: \"text\""));

        let multipart = generated(&files, "msw/handlers/sendmultipart.ts");
        assert!(multipart.contains("styledText: string;"), "{multipart}");
        assert!(multipart.contains("styledBinary: Uint8Array;"));
        assert!(multipart.contains("files: Uint8Array[];"));
        assert!(multipart.contains("referencedFiles: Uint8Array[];"));
        assert!(multipart.contains("contentType: { kind: \"none\" }"));
        assert!(multipart.contains(
            "contentType: { kind: \"selected\", admitted: [\"application/json\", \"text/plain\"] }, payloads: [\"json\", \"text\"]"
        ), "{multipart}");
        assert!(multipart.contains("repeated: true"));
    }

    #[test]
    fn noninvertible_form_bodies_report_diagnostics_without_handlers() {
        let document = r#"
openapi: 3.1.0
info: { title: Noninvertible forms, version: 1.0.0 }
paths:
  /reserved:
    post:
      operationId: sendReserved
      requestBody:
        content:
          application/x-www-form-urlencoded:
            schema:
              type: object
              properties: { value: { type: string } }
            encoding:
              value: { style: form, allowReserved: true }
      responses: { "204": { description: ok } }
  /selected:
    post:
      operationId: sendSelected
      requestBody:
        content:
          application/x-www-form-urlencoded:
            schema:
              type: object
              properties: { value: { type: string } }
            encoding:
              value: { contentType: 'text/plain, text/csv' }
      responses: { "204": { description: ok } }
"#;
        let (files, diagnostics) = generate_with_diagnostics(document, MSW_CONFIG);
        let projection = diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == CODE_BODY_PROJECTION)
            .collect::<Vec<_>>();
        assert_eq!(projection.len(), 2, "{projection:#?}");
        assert!(
            projection
                .iter()
                .any(|diagnostic| diagnostic.message.contains("reserved delimiters"))
        );
        assert!(
            projection
                .iter()
                .any(|diagnostic| diagnostic.message.contains("not represented on the wire"))
        );
        assert!(files.iter().all(|file| {
            file.relative_path != "msw/handlers/sendreserved.ts"
                && file.relative_path != "msw/handlers/sendselected.ts"
        }));
    }

    #[test]
    fn missing_and_unprojectable_body_shapes_report_diagnostics() {
        let document = r#"
openapi: 3.1.0
info: { title: Invalid body shapes, version: 1.0.0 }
paths:
  /empty:
    post:
      operationId: sendEmpty
      requestBody: { content: {} }
      responses: { "204": { description: ok } }
  /shape:
    post:
      operationId: sendShape
      requestBody:
        content:
          application/x-www-form-urlencoded:
            schema:
              type: object
              properties: { value: {} }
            encoding:
              value: { contentType: text/plain }
      responses: { "204": { description: ok } }
  /scalar-form:
    post:
      operationId: sendScalarForm
      requestBody:
        content:
          application/x-www-form-urlencoded:
            schema: { type: string }
      responses: { "204": { description: ok } }
  /scalar-multipart:
    post:
      operationId: sendScalarMultipart
      requestBody:
        content:
          multipart/form-data:
            schema: { type: string }
      responses: { "204": { description: ok } }
"#;
        let (files, diagnostics) = generate_with_diagnostics(document, MSW_CONFIG);
        let projection = diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == CODE_BODY_PROJECTION)
            .collect::<Vec<_>>();
        assert_eq!(projection.len(), 4, "{projection:#?}");
        assert!(
            projection
                .iter()
                .any(|diagnostic| { diagnostic.message.contains("declares no usable media type") })
        );
        assert!(
            projection
                .iter()
                .any(|diagnostic| { diagnostic.message.contains("cannot be decoded") }),
            "{projection:#?}"
        );
        assert_eq!(
            projection
                .iter()
                .filter(|diagnostic| diagnostic.message.contains("requires an object schema"))
                .count(),
            2,
            "{projection:#?}"
        );
        assert!(files.iter().all(|file| {
            file.relative_path != "msw/handlers/sendempty.ts"
                && file.relative_path != "msw/handlers/sendshape.ts"
                && file.relative_path != "msw/handlers/sendscalarform.ts"
                && file.relative_path != "msw/handlers/sendscalarmultipart.ts"
        }));
    }

    #[test]
    fn composed_form_body_projects_without_oasts1509() {
        let document = r#"
openapi: 3.1.0
info: { title: Composed form, version: 1.0.0 }
paths:
  /threads:
    post:
      operationId: createThread
      requestBody:
        required: true
        content:
          application/x-www-form-urlencoded:
            schema:
              anyOf:
                - $ref: '#/components/schemas/Forum'
                - $ref: '#/components/schemas/Text'
      responses: { "204": { description: ok } }
components:
  schemas:
    Forum:
      type: object
      required: [name]
      properties:
        name: { type: string }
        applied_tags: { type: array, items: { type: string } }
    Text:
      type: object
      required: [name]
      properties:
        name: { type: string }
        invitable: { type: boolean }
"#;
        let (files, diagnostics) = generate_with_diagnostics(document, MSW_CONFIG);

        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let handler = generated(&files, "msw/handlers/createthread.ts");
        assert!(handler.contains("name: \"name\""));
        assert!(handler.contains("name: \"applied_tags\""));
        assert!(handler.contains("name: \"invitable\""));
    }

    /// A Media Type Object may omit `schema`, and a document that does is valid. The handler has
    /// nothing to project, but that is a reason to emit an empty projection — not to refuse the
    /// operation and, with it, every other handler in the document.
    #[test]
    fn a_form_body_without_a_schema_still_gets_a_handler() {
        let document = r#"
openapi: 3.1.0
info: { title: Unconstrained form, version: 1.0.0 }
paths:
  /form:
    post:
      operationId: sendForm
      requestBody:
        content:
          application/x-www-form-urlencoded: {}
      responses: { "204": { description: ok } }
"#;
        let (files, diagnostics) = generate_with_diagnostics(document, MSW_CONFIG);
        assert_eq!(diagnostics.len(), 1, "{diagnostics:#?}");
        assert_eq!(diagnostics[0].code, CODE_UNCONSTRAINED_FORM_BODY);
        assert_eq!(diagnostics[0].severity, Severity::Warning);
        // The message is a plain string on purpose: a format argument that builds a value only on
        // failure never executes on a passing run, and the coverage gate reads that as a miss.
        assert!(
            files
                .iter()
                .any(|file| file.relative_path == "msw/handlers/sendform.ts"),
            "no handler emitted for the unconstrained form body"
        );
    }

    #[test]
    fn transformed_request_bodies_report_diagnostics_without_placeholder_types() {
        let document = r#"
openapi: 3.1.0
info: { title: Transformed bodies, version: 1.0.0 }
paths:
  /json:
    post:
      operationId: sendJsonDate
      requestBody:
        content:
          application/json: { schema: { type: string, format: date-time } }
      responses: { "204": { description: ok } }
  /form:
    post:
      operationId: sendFormDate
      requestBody:
        content:
          application/x-www-form-urlencoded:
            schema:
              type: object
              properties: { at: { type: string, format: date-time } }
      responses: { "204": { description: ok } }
  /multipart:
    post:
      operationId: sendMultipartDate
      requestBody:
        content:
          multipart/form-data:
            schema:
              type: object
              properties: { at: { type: string, format: date-time } }
      responses: { "204": { description: ok } }
"#;
        let (files, diagnostics) = generate_with_config(document, |config| {
            config.types.date_time = DateTimeRepresentation::Date;
        });
        let projection = diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == CODE_BODY_PROJECTION)
            .collect::<Vec<_>>();
        assert_eq!(projection.len(), 3, "{projection:#?}");
        assert!(
            projection
                .iter()
                .all(|diagnostic| diagnostic.message.contains("date/time transform"))
        );
        assert!(
            files
                .iter()
                .all(|file| { !file.relative_path.starts_with("msw/handlers/send") })
        );
    }

    #[test]
    fn int64_request_bodies_decode_through_the_handler_codecs_and_projection_shapes() {
        let document = r#"
openapi: 3.1.0
info: { title: Int64 bodies, version: 1.0.0 }
paths:
  /json:
    post:
      operationId: sendJsonInt64
      requestBody:
        content:
          application/json: { schema: { type: integer, format: int64 } }
      responses: { "204": { description: ok } }
  /form:
    post:
      operationId: sendFormInt64
      requestBody:
        content:
          application/x-www-form-urlencoded:
            schema:
              type: object
              properties: { id: { type: integer, format: int64 } }
      responses: { "204": { description: ok } }
  /multipart:
    post:
      operationId: sendMultipartInt64
      requestBody:
        content:
          multipart/form-data:
            schema:
              type: object
              properties: { id: { type: integer, format: int64 } }
      responses: { "204": { description: ok } }
"#;
        let (files, diagnostics) = generate_with_config(document, |config| {
            config.types.integer = IntegerRepresentation::Bigint;
        });
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let json = generated(&files, "msw/handlers/sendjsonint64.ts");
        assert!(
            json.contains(", json: { lossless: $losslessInt64Reviver, revive: reviveSendJsonInt64Body0, decode: decodeSendJsonInt64Body0 } },\n"),
            "{json}"
        );
        assert!(
            json.contains("import { losslessInt64Reviver as $losslessInt64Reviver } from \"../../client/transform/runtime.js\";\n"),
            "{json}"
        );
        assert!(
            json.contains("import { decodeSendJsonInt64Body0, reviveSendJsonInt64Body0 } from \"../transform/sendjsonint64.js\";\n"),
            "{json}"
        );
        let codecs = generated(&files, "msw/transform/sendjsonint64.ts");
        assert!(
            codecs.contains("export function decodeSendJsonInt64Body0(value: number | bigint | { readonly rawJSON: string }, path: ApplicationPath = []): bigint {\n  return guarded(() => (decodeInt64(value, P0, path)), \"response\", P1);\n}\n"),
            "{codecs}"
        );
        assert!(
            codecs.contains("export function reviveSendJsonInt64Body0(_value: number | bigint | { readonly rawJSON: string }, lossless: unknown, path: ApplicationPath = []): number | bigint | { readonly rawJSON: string } {\n  return guarded(() => (withLosslessJson(lossless, () => (losslessInt64(path)))), \"response\", P2);\n}\n"),
            "{codecs}"
        );
        assert!(
            generated(&files, "msw/handlers/sendformint64.ts")
                .contains(", decoder: \"text\", shape: { kind: \"int64\" } },\n")
        );
        assert!(
            generated(&files, "msw/handlers/sendmultipartint64.ts")
                .contains(", payload: \"text\", scalar: \"int64\", contentType: { kind: \"fixed\", value: \"text/plain\" }, filename: false },\n")
        );
    }

    #[test]
    fn request_items_and_json_parts_decode_through_the_handler_codecs() {
        // A part whose payload the kernel reads as JSON gets a codec, by an explicit JSON media or an object's default one, and a part read as text keeps its scalar.
        let document = r#"
openapi: 3.2.0
info: { title: Parts, version: 1.0.0 }
paths:
  /items:
    post:
      operationId: sendItems
      requestBody:
        content:
          application/jsonl:
            itemSchema:
              type: object
              properties: { n: { type: integer, format: int64 } }
      responses: { "204": { description: ok } }
  /parts:
    post:
      operationId: sendParts
      requestBody:
        content:
          multipart/form-data:
            schema:
              type: object
              properties:
                counter:
                  type: object
                  properties: { n: { type: integer, format: int64 } }
                styled: { type: integer, format: int64 }
                listed: { type: integer, format: int64 }
            encoding:
              styled: { style: form, explode: true }
              listed: { contentType: "application/json, text/plain" }
      responses: { "204": { description: ok } }
"#;
        let (files, diagnostics) = generate_with_config(document, |config| {
            config.types.integer = IntegerRepresentation::Bigint;
        });
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let items = generated(&files, "msw/handlers/senditems.ts");
        assert!(
            items.contains("kind: \"json-lines\", sourcePointer: { logicalSourceId: \"workspace/openapi.yaml\", jsonPointer: \"/paths/~1items/post/requestBody/content/application~1jsonl\" }, json: { lossless: $losslessInt64Reviver, revive: reviveSendItemsBodyItem0, decode: decodeSendItemsBodyItem0 } },\n"),
            "{items}"
        );
        let parts = generated(&files, "msw/handlers/sendparts.ts");
        let field = |name: &str| {
            parts
                .lines()
                .find(|line| line.contains(&format!("{{ name: \"{name}\"")))
                .expect("every part has a descriptor line")
                .to_owned()
        };
        assert!(
            field("counter").contains(", json: { lossless: $losslessInt64Reviver, revive: reviveSendPartsBodyPart0, decode: decodeSendPartsBodyPart0 }")
        );
        assert!(
            field("listed").contains(", json: { lossless: $losslessInt64Reviver, revive: reviveSendPartsBodyPart1, decode: decodeSendPartsBodyPart1 }")
        );
        let styled = field("styled");
        assert!(styled.contains(", payload: \"text\", scalar: \"int64\", contentType: { kind: \"none\" }, filename: false },"));
        assert!(!styled.contains("json: {"));
    }

    #[test]
    fn a_tuple_whose_prefix_and_rest_differ_in_type_is_refused_in_either_direction() {
        let mixed = "{ type: array, prefixItems: [{ type: integer, format: int64 }], items: { type: number } }";
        let same = "{ type: array, prefixItems: [{ type: integer, format: int64 }], items: { type: integer, format: int64 } }";
        let closed = "{ type: array, prefixItems: [{ type: integer, format: int64 }, { type: string }], items: false }";
        let operation = |id: &str, request: &str, response: &str| {
            format!(
                "  /{id}:\n    post:\n      operationId: {id}\n      requestBody:\n        content:\n          application/json:\n            schema: {request}\n      responses:\n        \"200\":\n          description: ok\n          content:\n            application/json:\n              schema: {response}\n"
            )
        };
        let document = [
            "openapi: 3.1.0\ninfo: { title: Tuples, version: 1.0.0 }\npaths:\n".to_owned(),
            operation("mixedRequest", mixed, same),
            operation("mixedResponse", same, mixed),
            operation("sameRest", same, same),
            operation("closedTuple", closed, closed),
        ]
        .concat();
        let (files, diagnostics) = generate_with_config(&document, |config| {
            config.types.integer = IntegerRepresentation::Bigint;
        });
        let refused = diagnostics
            .iter()
            .map(|diagnostic| {
                (
                    diagnostic.code,
                    diagnostic.json_pointer.as_deref(),
                    diagnostic.message.as_str(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            refused,
            [
                (
                    CODE_BODY_PROJECTION,
                    Some("/paths/~1mixedRequest/post/requestBody/content/application~1json"),
                    "request body cannot be projected into its declared type, so no handler is emitted: the application type applies an int64 transform inside a tuple whose prefix and rest items differ in type, and a handler's codec does not type the rest it slices off the tuple",
                ),
                (
                    CODE_BODY_PROJECTION,
                    Some("/paths/~1mixedResponse/post/responses/200/content/application~1json"),
                    "response body cannot be encoded from its declared type, so no handler is emitted: the application type applies an int64 transform inside a tuple whose prefix and rest items differ in type, and a handler's codec does not type the rest it slices off the tuple",
                ),
            ]
        );
        for handler in ["samerest", "closedtuple"] {
            generated(&files, &format!("msw/handlers/{handler}.ts"));
        }
        assert!(
            files
                .iter()
                .all(|file| !file.relative_path.starts_with("msw/handlers/mixed"))
        );
    }

    #[test]
    fn a_urlencoded_json_field_decodes_through_a_handler_codec_and_a_text_field_by_its_digits() {
        let document = r#"
openapi: 3.1.0
info: { title: Form, version: 1.0.0 }
paths:
  /form:
    post:
      operationId: sendForm
      requestBody:
        content:
          application/x-www-form-urlencoded:
            schema:
              type: object
              properties:
                meta:
                  type: object
                  properties:
                    n: { type: integer, format: int64 }
                    x: { type: number }
                plain:
                  type: object
                  properties: { x: { type: number } }
                id: { type: integer, format: int64 }
            encoding:
              meta: { contentType: application/json }
              plain: { contentType: application/json }
      responses: { "204": { description: ok } }
"#;
        let (files, diagnostics) = generate_with_config(document, |config| {
            config.types.integer = IntegerRepresentation::Bigint;
        });
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let handler = generated(&files, "msw/handlers/sendform.ts");
        let field = |name: &str| {
            handler
                .lines()
                .find(|line| line.contains(&format!("{{ name: \"{name}\"")))
                .expect("every field has a descriptor line")
                .to_owned()
        };
        assert!(field("meta").ends_with("decoder: \"json\", json: { lossless: $losslessInt64Reviver, revive: reviveSendFormBodyPart0, decode: decodeSendFormBodyPart0 } },"));
        assert!(field("plain").ends_with("decoder: \"json\" },"));
        assert!(field("id").contains("decoder: \"text\", shape: { kind: \"int64\" }"));
        let codecs = generated(&files, "msw/transform/sendform.ts");
        assert!(codecs.contains("export function decodeSendFormBodyPart0("));
        assert!(!codecs.contains("BodyPart1"));
    }

    #[test]
    fn a_handler_codec_module_aliases_a_component_codec_named_like_its_own_codec() {
        // `SendBody0` is the component, and `decodeSendBody0` is also the codec the `send` handler emits for its body; a component named `Int64` takes the name of a kernel codec instead.
        let document = r#"
openapi: 3.1.0
info: { title: Names, version: 1.0.0 }
paths:
  /kernel:
    post:
      operationId: sendKernel
      requestBody:
        content:
          application/json:
            schema: { $ref: '#/components/schemas/Int64' }
      responses: { "204": { description: ok } }
  /sibling:
    post:
      operationId: send
      requestBody:
        content:
          application/json:
            schema: { $ref: '#/components/schemas/SendBody0' }
      responses: { "204": { description: ok } }
components:
  schemas:
    Int64:
      type: object
      properties: { n: { type: integer, format: int64 } }
    SendBody0:
      type: object
      properties: { n: { type: integer, format: int64 } }
"#;
        let (files, _) = generate_with_config(document, |config| {
            config.types.integer = IntegerRepresentation::Bigint;
        });
        let send = generated(&files, "msw/transform/send.ts");
        assert!(
            send.contains("import { decodeSendBody0 as decodeSendBody0Body, reviveSendBody0 as reviveSendBody0Body } from \"../../client/transform/components/sendbody0.js\";\n"),
            "{send}"
        );
        assert!(
            send.contains("export function decodeSendBody0(value: SendBody0Wire, path: ApplicationPath = []): SendBody0 {\n  return guarded(() => (decodeSendBody0Body(value, path)), \"response\", P0);\n}\n"),
            "{send}"
        );
        let kernel = generated(&files, "msw/transform/sendkernel.ts");
        assert!(
            kernel.contains("import { decodeInt64, reviveInt64 } from \"../../client/transform/components/int64.js\";\n"),
            "{kernel}"
        );
        assert!(
            kernel.contains(
                "import { guarded, withLosslessJson } from \"../../client/transform/runtime.js\";\n"
            ),
            "{kernel}"
        );
    }

    #[test]
    fn a_request_reaching_a_date_transform_beside_an_int64_is_refused_by_its_date_transform() {
        let document = r#"
openapi: 3.1.0
info: { title: Mixed, version: 1.0.0 }
paths:
  /json:
    post:
      operationId: sendMixed
      requestBody:
        content:
          application/json:
            schema:
              type: object
              properties:
                id: { type: integer, format: int64 }
                at: { type: string, format: date-time }
      responses: { "204": { description: ok } }
"#;
        let (files, diagnostics) = generate_with_config(document, |config| {
            config.types.integer = IntegerRepresentation::Bigint;
            config.types.date_time = DateTimeRepresentation::Date;
        });
        assert_eq!(
            diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.code == CODE_BODY_PROJECTION)
                .map(|diagnostic| diagnostic.message.as_str())
                .collect::<Vec<_>>(),
            [
                "request body cannot be projected into its declared type, so no handler is emitted: the application type applies a date/time transform this artifact does not reproduce: a handler converts only int64 values, through codecs of its own"
            ]
        );
        assert!(
            files
                .iter()
                .all(|file| !file.relative_path.starts_with("msw/handlers/sendmixed"))
        );
    }

    #[test]
    fn a_request_union_whose_object_branch_converts_is_refused_and_a_scalar_one_decodes() {
        let document = r#"
openapi: 3.1.0
info: { title: Unions, version: 1.0.0 }
paths:
  /object:
    post:
      operationId: sendObjectUnion
      requestBody:
        content:
          application/json:
            schema:
              anyOf:
                - { type: integer, format: int64 }
                - $ref: '#/components/schemas/Entry'
      responses: { "204": { description: ok } }
  /scalar:
    post:
      operationId: sendScalarUnion
      requestBody:
        content:
          application/json:
            schema:
              anyOf:
                - { type: integer, format: int64 }
                - { type: string }
      responses: { "204": { description: ok } }
components:
  schemas:
    Entry:
      type: object
      properties: { id: { type: integer, format: int64 } }
"#;
        let (files, diagnostics) = generate_with_config(document, |config| {
            config.types.integer = IntegerRepresentation::Bigint;
        });
        assert_eq!(
            diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.code == CODE_BODY_PROJECTION)
                .map(|diagnostic| (
                    diagnostic.message.as_str(),
                    diagnostic.json_pointer.as_deref()
                ))
                .collect::<Vec<_>>(),
            [(
                "request body cannot be projected into its declared type, so no handler is emitted: the application type applies an int64 transform through a union whose object branch converts as well, and a handler's codec does not type the value such a union passes through unconverted",
                Some("/paths/~1object/post/requestBody/content/application~1json"),
            )]
        );
        assert!(files.iter().all(
            |file| file.relative_path != "msw/handlers/sendobjectunion.ts"
                && file.relative_path != "msw/transform/sendobjectunion.ts"
        ));
        assert!(
            generated(&files, "msw/transform/sendscalarunion.ts").contains("  return guarded(() => (typeof value === \"number\" || typeof value === \"bigint\" || isRawJsonValue(value) ? decodeInt64(value, P0, path) : value), \"response\", P1);\n")
        );
    }

    #[test]
    fn each_streamed_json_item_and_event_data_encodes_through_its_own_handler_codec() {
        let document = r#"
openapi: 3.2.0
info: { title: Streams, version: 1.0.0 }
paths:
  /entries:
    get:
      operationId: watchEntries
      responses:
        "200":
          description: ok
          content:
            application/jsonl:
              itemSchema: { $ref: '#/components/schemas/Entry' }
            application/json-seq:
              itemSchema: { $ref: '#/components/schemas/Entry' }
            text/event-stream:
              itemSchema:
                type: object
                required: [data]
                properties:
                  data:
                    contentMediaType: application/json
                    contentSchema: { $ref: '#/components/schemas/Entry' }
components:
  schemas:
    Entry:
      type: object
      properties: { id: { type: integer, format: int64 } }
"#;
        let (files, diagnostics) = generate_with_config(document, |config| {
            config.types.integer = IntegerRepresentation::Bigint;
        });
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let handler = generated(&files, "msw/handlers/watchentries.ts");
        assert!(
            handler.contains("  const responseEncoders: ResponseEncoders = { [\"200\"]: { [\"application/jsonl\"]: encodeWatchEntriesResponseItem0, [\"application/json-seq\"]: encodeWatchEntriesResponseItem1, [\"text/event-stream\"]: encodeWatchEntriesResponseEvent0 } };\n"),
            "{handler}"
        );
        let codecs = generated(&files, "msw/transform/watchentries.ts");
        assert!(
            codecs.contains("export function encodeWatchEntriesResponseEvent0(value: Entry, path: ApplicationPath = []): EntryWire {\n  return guarded(() => (encodeEntry(value, path)), \"request\", P2);\n}\n"),
            "{codecs}"
        );
    }

    #[test]
    fn a_text_event_response_writes_an_int64_id_but_refuses_an_int64_data_field() {
        // The kernel writes a text event's fields itself, with `String` for a typed `id`, so only an int64 in `data`, `event` or `retry` lacks a form it writes as the client reads it back.
        let document = r#"
openapi: 3.2.0
info: { title: Events, version: 1.0.0 }
paths:
  /pings:
    get:
      operationId: watchPings
      responses:
        "200":
          description: ok
          content:
            text/event-stream:
              itemSchema:
                type: object
                required: [data]
                properties:
                  data: { type: integer, format: int64 }
  /ids:
    get:
      operationId: watchIds
      responses:
        "200":
          description: ok
          content:
            text/event-stream:
              itemSchema:
                type: object
                required: [data]
                properties:
                  data: { type: string }
                  id: { type: integer, format: int64 }
"#;
        let (files, diagnostics) = generate_with_config(document, |config| {
            config.types.integer = IntegerRepresentation::Bigint;
        });
        assert_eq!(
            diagnostics
                .iter()
                .map(|diagnostic| (
                    diagnostic.code,
                    diagnostic.message.as_str(),
                    diagnostic.json_pointer.as_deref()
                ))
                .collect::<Vec<_>>(),
            [(
                "OASTS6204",
                "response body cannot be encoded from its declared type, so no handler is emitted: response '200' media 'text/event-stream' applies an int64 transform to an event's data, event or retry field, which the kernel writes as a string or a safe integer number rather than a bigint",
                Some("/paths/~1pings/get/responses/200/content/text~1event-stream"),
            )]
        );
        assert!(
            files
                .iter()
                .all(|file| file.relative_path != "msw/handlers/watchpings.ts")
        );
        let ids = generated(&files, "msw/handlers/watchids.ts");
        assert!(
            ids.contains(
                "  const responsePayloads = { [\"text/event-stream\"]: \"sse-text\" } as const;\n"
            ),
            "{ids}"
        );
        assert!(!ids.contains("responseEncoders"), "{ids}");
    }

    #[test]
    fn int64_json_responses_encode_through_the_handler_codecs() {
        let document = r#"
openapi: 3.1.0
info: { title: Int64 response, version: 1.0.0 }
paths:
  /value:
    get:
      operationId: getValue
      responses:
        "200":
          description: ok
          content:
            application/json:
              schema:
                type: object
                properties: { id: { type: integer, format: int64 } }
  /date:
    get:
      operationId: getDate
      responses:
        "200":
          description: ok
          content:
            application/json:
              schema:
                type: object
                properties: { at: { type: string, format: date-time } }
"#;
        let (files, diagnostics) = generate_with_config(document, |config| {
            config.types.integer = IntegerRepresentation::Bigint;
            config.types.date_time = DateTimeRepresentation::Date;
        });
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let value = generated(&files, "msw/handlers/getvalue.ts");
        assert!(
            value.contains("  const responseEncoders: ResponseEncoders = { [\"200\"]: { [\"application/json\"]: encodeGetValueResponse0 } };\n"),
            "{value}"
        );
        assert!(
            value.contains("respondWith(response.status, contentType, body, responsePayloads, responseEncoders, response.match);"),
            "{value}"
        );
        // A response reaching only a date/time transform is written by `JSON.stringify` as before, with no encoder.
        let date = generated(&files, "msw/handlers/getdate.ts");
        assert!(!date.contains("responseEncoders"), "{date}");
        assert!(
            files
                .iter()
                .all(|file| file.relative_path != "msw/transform/getdate.ts")
        );
    }

    #[test]
    fn invalid_internal_body_plans_fail_with_diagnostics() {
        let temp = TempDir::new().expect("temp dir");
        fs::write(temp.path().join("openapi.yaml"), MINIMAL).expect("write document");
        fs::write(temp.path().join("oasts.yaml"), MSW_CONFIG).expect("write config");
        let mut sink = DiagnosticSink::new();
        let resolved = load_single(None, temp.path()).expect("config loads");
        let graph =
            load_graph(&resolved, &mut InputRecorder::off(), &mut sink).expect("graph loads");
        let ir = parse(&graph, &mut sink).expect("document parses");
        drop(graph);
        let analyzed = analyze(ir, &resolved, &mut sink);
        let mut registrar = Registrar::new(&mut sink);
        let model = EmissionModel::new(&analyzed, &resolved, "digest".to_owned(), &mut registrar);
        let source = SourceRef::default();
        let string_schema = SchemaNode::Primitive {
            ty: PrimitiveType::String,
            format: None,
            enum_values: None,
            const_value: None,
            meta: SchemaMeta::default(),
        };
        let wrapper = crate::client_model::FieldWrapperPlan {
            wrapped: false,
            content_type_literal: true,
            filename: false,
        };
        let style_field = FormFieldPlan {
            name: "value".to_owned(),
            required: true,
            schema: string_schema.clone(),
            serialization: FieldSerializationPlan::Style {
                style: ParamStyle::Simple,
                explode: false,
                allow_reserved: false,
                encoding_source: source.clone(),
            },
            wrapper,
            position: PartPosition::ByName,
            nested: None,
            value_type: crate::client_model::PartValueType::Schema,
            scalar: None,
            scalar_literals: Vec::new(),
            decoded: crate::client_model::PartDecodedType::Schema,
            source: source.clone(),
        };
        let binary_field = FormFieldPlan {
            name: "binary".to_owned(),
            required: true,
            schema: string_schema.clone(),
            serialization: FieldSerializationPlan::Content {
                media: crate::client_model::PartMediaPlan {
                    values: vec!["application/octet-stream".to_owned()],
                    payloads: vec![PayloadKind::Binary],
                    all_concrete: true,
                    binary_upload: true,
                    declared: true,
                    caller_boundary: Vec::new(),
                },
                encoding_source: None,
                json_aliases: Vec::new(),
                text_arms: crate::client_model::TextArmValue::Schema,
            },
            wrapper,
            position: PartPosition::ByName,
            nested: None,
            value_type: crate::client_model::PartValueType::Schema,
            scalar: None,
            scalar_literals: Vec::new(),
            decoded: crate::client_model::PartDecodedType::Schema,
            source: source.clone(),
        };
        let empty_field = FormFieldPlan {
            name: "empty".to_owned(),
            required: false,
            schema: string_schema,
            serialization: FieldSerializationPlan::Content {
                media: crate::client_model::PartMediaPlan {
                    values: Vec::new(),
                    payloads: Vec::new(),
                    all_concrete: true,
                    binary_upload: false,
                    declared: true,
                    caller_boundary: Vec::new(),
                },
                encoding_source: None,
                json_aliases: Vec::new(),
                text_arms: crate::client_model::TextArmValue::Schema,
            },
            wrapper,
            position: PartPosition::ByName,
            nested: None,
            value_type: crate::client_model::PartValueType::Schema,
            scalar: None,
            scalar_literals: Vec::new(),
            decoded: crate::client_model::PartDecodedType::Schema,
            source: source.clone(),
        };

        let unsupported = BodyPlan::FormUrlencoded {
            media: "application/x-www-form-urlencoded".to_owned(),
            fields: vec![style_field.clone(), binary_field.clone()],
            source: source.clone(),
        };
        let mut diagnostics = Vec::new();
        inspect_body_projection(&model, &unsupported, &mut diagnostics);
        assert_eq!(diagnostics.len(), 2);

        let mut output = String::new();
        assert!(write_urlencoded_field_descriptor(&mut output, &model, &style_field, &[]).is_err());
        output.clear();
        assert!(
            write_urlencoded_field_descriptor(&mut output, &model, &binary_field, &[]).is_err()
        );
        output.clear();
        assert!(write_urlencoded_field_descriptor(&mut output, &model, &empty_field, &[]).is_err());
        output.clear();
        assert!(write_multipart_field_descriptor(&mut output, &model, &empty_field, &[]).is_err());

        let nested = BodyPlan::ContentTypeDiscriminated {
            arms: vec![crate::client_model::BodyPlanArm {
                media: "application/*".to_owned(),
                plan: BodyPlan::ContentTypeDiscriminated {
                    arms: Vec::new(),
                    all_concrete: false,
                },
                source: source.clone(),
            }],
            all_concrete: false,
        };
        assert!(render_request_body_descriptor(&model, &nested, true, &source, &[]).is_err());

        let cycle_ref = SchemaNode::Ref {
            target: SchemaRef {
                source_id: "cycle".to_owned(),
                json_pointer: "/Cycle".to_owned(),
            },
            meta: SchemaMeta::default(),
        };
        let mut visited = BTreeSet::from([("cycle".to_owned(), "/Cycle".to_owned())]);
        assert!(!schema_is_array(&model, &cycle_ref, &mut visited));
    }

    /// The handler descriptor and body type repeat an array field by name, one part per element, and never a positional part, which carries the whole array.
    #[test]
    fn only_a_by_name_array_field_repeats() {
        let temp = TempDir::new().expect("temp dir");
        fs::write(temp.path().join("openapi.yaml"), MINIMAL).expect("write document");
        fs::write(temp.path().join("oasts.yaml"), MSW_CONFIG).expect("write config");
        let mut sink = DiagnosticSink::new();
        let resolved = load_single(None, temp.path()).expect("config loads");
        let graph =
            load_graph(&resolved, &mut InputRecorder::off(), &mut sink).expect("graph loads");
        let ir = parse(&graph, &mut sink).expect("document parses");
        drop(graph);
        let analyzed = analyze(ir, &resolved, &mut sink);
        let mut registrar = Registrar::new(&mut sink);
        let model = EmissionModel::new(&analyzed, &resolved, "digest".to_owned(), &mut registrar);
        let tags = FormFieldPlan {
            name: "tags".to_owned(),
            required: true,
            schema: SchemaNode::Array {
                items: Box::new(SchemaNode::Primitive {
                    ty: PrimitiveType::String,
                    format: None,
                    enum_values: None,
                    const_value: None,
                    meta: SchemaMeta::default(),
                }),
                finite: None,
                meta: SchemaMeta::default(),
            },
            serialization: FieldSerializationPlan::Style {
                style: ParamStyle::Form,
                explode: true,
                allow_reserved: false,
                encoding_source: SourceRef::default(),
            },
            wrapper: crate::client_model::FieldWrapperPlan {
                wrapped: false,
                content_type_literal: true,
                filename: false,
            },
            position: PartPosition::ByName,
            nested: None,
            value_type: crate::client_model::PartValueType::Schema,
            scalar: None,
            scalar_literals: Vec::new(),
            decoded: crate::client_model::PartDecodedType::Schema,
            source: SourceRef::default(),
        };
        let positional = FormFieldPlan {
            position: PartPosition::ByPosition,
            ..tags.clone()
        };
        let not_array = FormFieldPlan {
            schema: SchemaNode::Any {
                meta: SchemaMeta::default(),
            },
            ..tags.clone()
        };
        assert!(field_repeats(&model, &tags));
        assert!(!field_repeats(&model, &positional));
        assert!(!field_repeats(&model, &not_array));
    }

    #[test]
    fn every_serialization_helper_has_a_projection_name() {
        let names = HelperId::ALL.map(HelperId::region_id);
        assert_eq!(names.len(), 21);
        assert_eq!(names.into_iter().collect::<BTreeSet<_>>().len(), 21);
        assert_eq!(parameter_location_name(ParamLocation::Cookie), "cookie");
        for (style, expected) in [
            (ParamStyle::Form, "form"),
            (ParamStyle::Simple, "simple"),
            (ParamStyle::Label, "label"),
            (ParamStyle::Matrix, "matrix"),
            (ParamStyle::SpaceDelimited, "spaceDelimited"),
            (ParamStyle::PipeDelimited, "pipeDelimited"),
            (ParamStyle::DeepObject, "deepObject"),
            (ParamStyle::Cookie, "cookie"),
        ] {
            assert_eq!(parameter_style_name(style), expected);
        }
    }

    #[test]
    fn projection_shape_renderer_covers_every_schema_node_and_container_edge() {
        let temp = TempDir::new().expect("temp dir");
        let document = format!(
            "{MINIMAL}\ncomponents:\n  schemas:\n    Value:\n      type: string\n    Values:\n      type: array\n      items:\n        type: string\n"
        );
        fs::write(temp.path().join("openapi.yaml"), document).expect("write document");
        fs::write(temp.path().join("oasts.yaml"), MSW_CONFIG).expect("write config");
        let mut sink = DiagnosticSink::new();
        let resolved = load_single(None, temp.path()).expect("config loads");
        let graph =
            load_graph(&resolved, &mut InputRecorder::off(), &mut sink).expect("graph loads");
        let ir = parse(&graph, &mut sink).expect("document parses");
        drop(graph);
        let analyzed = analyze(ir, &resolved, &mut sink);
        assert_eq!(default_base_url(&analyzed.ir.operations[0], &[]), None);
        let value_source = analyzed.ir.schemas[0].source.clone();
        let values_source = analyzed.ir.schemas[1].source.clone();
        let mut registrar = Registrar::new(&mut sink);
        let model = EmissionModel::new(&analyzed, &resolved, "digest".to_owned(), &mut registrar);

        let primitive = |ty, nullable| SchemaNode::Primitive {
            ty,
            format: None,
            enum_values: None,
            const_value: None,
            meta: SchemaMeta {
                nullable,
                ..SchemaMeta::default()
            },
        };
        let render = |schema: &SchemaNode, content_json, nested_style_value| {
            render_projection_shape(
                &model,
                schema,
                content_json,
                nested_style_value,
                0,
                &mut ProjectionLimits::new(),
            )
        };

        for (ty, expected) in [
            (PrimitiveType::String, "string"),
            (PrimitiveType::Number, "number"),
            (PrimitiveType::Integer, "integer"),
            (PrimitiveType::Boolean, "boolean"),
            (PrimitiveType::Null, "null"),
        ] {
            assert!(
                render(&primitive(ty, false), false, false)
                    .unwrap()
                    .contains(expected)
            );
        }
        assert!(
            render(&primitive(PrimitiveType::String, true), false, false)
                .unwrap()
                .contains("nullable")
        );

        let finite_primitive = SchemaNode::Primitive {
            ty: PrimitiveType::String,
            format: None,
            enum_values: Some(vec![json!("a"), json!("b")]),
            const_value: None,
            meta: SchemaMeta::default(),
        };
        assert!(
            render(&finite_primitive, false, false)
                .unwrap()
                .contains("kind: \"string\", enum: [\"a\", \"b\"]")
        );
        assert_eq!(
            projection_finite_union(&finite_primitive),
            Some(vec![json!("a"), json!("b")])
        );
        // A value two branches share joins the union once, in first-seen order.
        let overlapping = SchemaNode::OneOf {
            branches: vec![
                finite_primitive.clone(),
                SchemaNode::Primitive {
                    ty: PrimitiveType::String,
                    format: None,
                    enum_values: Some(vec![json!("b"), json!("c")]),
                    const_value: None,
                    meta: SchemaMeta::default(),
                },
            ],
            discriminator: None,
            meta: SchemaMeta::default(),
        };
        assert_eq!(
            projection_finite_union(&overlapping),
            Some(vec![json!("a"), json!("b"), json!("c")])
        );
        assert!(render_scalar_shape(PrimitiveType::String, Some(&[json!(1)]), false).is_err());
        let finite = SchemaNode::Finite {
            enum_values: Some(vec![json!(1), json!(true)]),
            const_value: None,
            meta: SchemaMeta {
                nullable: true,
                ..SchemaMeta::default()
            },
        };
        assert!(render(&finite, true, false).unwrap().contains("nullable"));
        let unconstrained_finite = SchemaNode::Finite {
            enum_values: None,
            const_value: None,
            meta: SchemaMeta::default(),
        };
        assert!(
            render(&unconstrained_finite, true, false)
                .unwrap()
                .contains("unknown")
        );
        assert!(render(&unconstrained_finite, false, false).is_err());

        let properties = vec![
            (
                "required".to_owned(),
                primitive(PrimitiveType::String, false),
                PropMeta {
                    required: true,
                    read_only: false,
                    write_only: false,
                },
            ),
            (
                "optional".to_owned(),
                primitive(PrimitiveType::Boolean, false),
                PropMeta {
                    required: false,
                    read_only: false,
                    write_only: false,
                },
            ),
            (
                "readOnly".to_owned(),
                primitive(PrimitiveType::String, false),
                PropMeta {
                    required: false,
                    read_only: true,
                    write_only: false,
                },
            ),
        ];
        for additional in [
            AdditionalProperties::Allowed(None),
            AdditionalProperties::Forbidden,
            AdditionalProperties::Allowed(Some(Box::new(primitive(PrimitiveType::Number, false)))),
            AdditionalProperties::Schema(Box::new(primitive(PrimitiveType::Integer, false))),
        ] {
            let object = SchemaNode::Object {
                properties: properties.clone(),
                additional_properties: additional,
                dependent_required: Vec::new(),
                finite: None,
                extra_required: Vec::new(),
                meta: SchemaMeta::default(),
            };
            let rendered = render(&object, true, false).unwrap();
            assert!(rendered.contains("required: true"));
            assert!(rendered.contains("required: false"));
            assert!(!rendered.contains("readOnly"));
        }

        let failing_additional = SchemaNode::Object {
            properties: Vec::new(),
            additional_properties: AdditionalProperties::Schema(Box::new(SchemaNode::Array {
                items: Box::new(primitive(PrimitiveType::String, false)),
                finite: None,
                meta: SchemaMeta::default(),
            })),
            dependent_required: Vec::new(),
            finite: None,
            extra_required: Vec::new(),
            meta: SchemaMeta::default(),
        };
        assert!(render(&failing_additional, false, false).is_err());

        let array = SchemaNode::Array {
            items: Box::new(primitive(PrimitiveType::String, false)),
            finite: None,
            meta: SchemaMeta::default(),
        };
        assert!(render(&array, true, false).unwrap().contains("array"));
        assert!(render(&array, false, true).is_err());

        let all_empty = SchemaNode::AllOf {
            branches: Vec::new(),
            meta: SchemaMeta::default(),
        };
        assert!(render(&all_empty, true, false).unwrap().contains("unknown"));
        let all = SchemaNode::AllOf {
            branches: vec![
                primitive(PrimitiveType::String, false),
                primitive(PrimitiveType::String, false),
            ],
            meta: SchemaMeta::default(),
        };
        assert!(render(&all, true, false).unwrap().contains("intersection"));
        let one = SchemaNode::OneOf {
            branches: vec![
                primitive(PrimitiveType::String, false),
                primitive(PrimitiveType::Number, false),
            ],
            discriminator: None,
            meta: SchemaMeta::default(),
        };
        assert!(render(&one, true, false).unwrap().contains("union"));
        let any_empty = SchemaNode::AnyOf {
            branches: Vec::new(),
            discriminator: None,
            meta: SchemaMeta {
                nullable: true,
                ..SchemaMeta::default()
            },
        };
        let rendered = render(&any_empty, true, false).unwrap();
        assert!(rendered.contains("never"));
        assert!(rendered.contains("nullable"));
        assert!(
            render(
                &SchemaNode::Any {
                    meta: SchemaMeta::default()
                },
                true,
                false
            )
            .unwrap()
            .contains("unknown")
        );
        let unknown = SchemaNode::Unknown {
            reason: "test".to_owned(),
            meta: SchemaMeta::default(),
        };
        assert!(render(&unknown, true, false).unwrap().contains("unknown"));
        assert_eq!(projection_finite_union(&unknown), None);
        assert!(projection_scalar_enum(&[unknown.clone(), unknown.clone()]).is_none());
        assert!(
            render(
                &SchemaNode::Never {
                    meta: SchemaMeta {
                        nullable: true,
                        ..SchemaMeta::default()
                    }
                },
                true,
                false
            )
            .unwrap()
            .contains("nullable")
        );
        let missing_ref = SchemaNode::Ref {
            target: SchemaRef {
                source_id: "missing".to_owned(),
                json_pointer: "/components/schemas/Missing".to_owned(),
            },
            meta: SchemaMeta::default(),
        };
        assert!(render(&missing_ref, true, false).is_err());
        let nullable_ref = SchemaNode::Ref {
            target: SchemaRef {
                source_id: value_source.source_id,
                json_pointer: value_source.json_pointer,
            },
            meta: SchemaMeta {
                nullable: true,
                ..SchemaMeta::default()
            },
        };
        assert!(
            render(&nullable_ref, true, false)
                .unwrap()
                .contains("nullable")
        );
        let failing_ref = SchemaNode::Ref {
            target: SchemaRef {
                source_id: values_source.source_id,
                json_pointer: values_source.json_pointer,
            },
            meta: SchemaMeta::default(),
        };
        assert!(render(&failing_ref, false, true).is_err());
        let failing_union = SchemaNode::OneOf {
            branches: vec![array.clone()],
            discriminator: None,
            meta: SchemaMeta::default(),
        };
        assert!(render(&failing_union, false, true).is_err());
        let failing_intersection = SchemaNode::AllOf {
            branches: vec![array],
            meta: SchemaMeta::default(),
        };
        assert!(render(&failing_intersection, false, true).is_err());

        let mut deep = primitive(PrimitiveType::String, false);
        for _ in 0..=MAX_PARAMETER_SHAPE_DEPTH {
            deep = SchemaNode::Array {
                items: Box::new(deep),
                finite: None,
                meta: SchemaMeta::default(),
            };
        }
        assert!(render(&deep, true, false).is_err());
    }

    #[test]
    fn caller_serialized_content_reports_oasts1508_and_omits_the_handler() {
        let document = r#"
openapi: 3.1.0
info: { title: Opaque parameter, version: 1.0.0 }
paths:
  /value:
    get:
      operationId: getValue
      parameters:
        - name: X-Value
          in: header
          content:
            application/xml:
              schema: { type: object }
      responses: { "204": { description: ok } }
"#;
        let (files, diagnostics) = generate_with_diagnostics(document, MSW_CONFIG);
        let diagnostic = diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == CODE_PARAMETER_PROJECTION)
            .expect("opaque content is not invertible");
        assert!(diagnostic.message.contains("X-Value"));
        assert!(diagnostic.message.contains("simple"));
        assert!(diagnostic.message.contains("application/xml"));
        assert!(
            files
                .iter()
                .all(|file| file.relative_path != "msw/handlers/getvalue.ts")
        );
    }

    #[test]
    fn unsupported_parameter_shapes_report_oasts1508_without_a_placeholder_handler() {
        let document = r#"
openapi: 3.1.0
info: { title: Unsupported projections, version: 1.0.0 }
paths:
  /value:
    get:
      operationId: getValue
      parameters:
        - name: tuple
          in: query
          schema:
            type: array
            prefixItems: [{ type: string }]
            items: false
        - name: nested
          in: query
          style: form
          explode: false
          schema:
            type: object
            properties:
              child: { type: object }
        - name: unconstrained
          in: header
          schema: true
      responses: { "204": { description: ok } }
"#;
        let (files, diagnostics) = generate_with_diagnostics(document, MSW_CONFIG);
        let projection = diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == CODE_PARAMETER_PROJECTION)
            .collect::<Vec<_>>();
        assert_eq!(projection.len(), 3, "{projection:#?}");
        assert!(
            projection
                .iter()
                .any(|diagnostic| diagnostic.message.contains("tuple"))
        );
        assert!(
            projection
                .iter()
                .any(|diagnostic| diagnostic.message.contains("nested"))
        );
        assert!(
            projection
                .iter()
                .any(|diagnostic| diagnostic.message.contains("unconstrained"))
        );
        assert!(
            files
                .iter()
                .all(|file| file.relative_path != "msw/handlers/getvalue.ts")
        );
    }

    #[test]
    fn exploded_label_collections_report_oasts1510_without_a_handler() {
        let document = r#"
openapi: 3.1.0
info: { title: Label boundaries, version: 1.0.0 }
paths:
  /values/{items}/{fields}:
    get:
      operationId: getValues
      parameters:
        - name: items
          in: path
          required: true
          style: label
          explode: true
          schema: { type: array, items: { type: string } }
        - name: fields
          in: path
          required: true
          style: label
          explode: true
          schema:
            type: object
            additionalProperties: { type: string }
      responses: { "204": { description: ok } }
"#;
        let (files, diagnostics) = generate_with_diagnostics(document, MSW_CONFIG);
        let projection = diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == CODE_NONINVERTIBLE_PARAMETER)
            .collect::<Vec<_>>();
        assert_eq!(projection.len(), 2, "{projection:#?}");
        assert!(
            projection
                .iter()
                .any(|diagnostic| diagnostic.message.contains("items"))
        );
        assert!(
            projection
                .iter()
                .any(|diagnostic| diagnostic.message.contains("fields"))
        );
        assert!(
            projection
                .iter()
                .all(|diagnostic| diagnostic.message.contains("label"))
        );
        assert!(
            files
                .iter()
                .all(|file| file.relative_path != "msw/handlers/getvalues.ts")
        );
    }

    #[test]
    fn reserved_query_values_report_oasts1510_without_a_handler() {
        let document = r#"
openapi: 3.1.0
info: { title: Query boundaries, version: 1.0.0 }
paths:
  /values:
    get:
      operationId: getValues
      parameters:
        - name: items
          in: query
          style: form
          explode: false
          allowReserved: true
          schema: { type: array, items: { type: string } }
        - name: filter
          in: query
          style: form
          allowReserved: true
          schema: { type: string }
      responses: { "204": { description: ok } }
"#;
        let (files, diagnostics) = generate_with_diagnostics(document, MSW_CONFIG);
        let projection = diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == CODE_NONINVERTIBLE_PARAMETER)
            .collect::<Vec<_>>();
        assert_eq!(projection.len(), 2, "{projection:#?}");
        assert!(
            projection
                .iter()
                .any(|diagnostic| diagnostic.message.contains("items"))
        );
        assert!(
            projection
                .iter()
                .any(|diagnostic| diagnostic.message.contains("filter"))
        );
        assert!(projection.iter().all(|diagnostic| {
            diagnostic.message.contains("form") && diagnostic.message.contains("allowReserved")
        }));
        assert!(
            files
                .iter()
                .all(|file| file.relative_path != "msw/handlers/getvalues.ts")
        );
    }

    #[test]
    fn reserved_3_2_path_values_lose_a_handler_only_for_collections() {
        let document = r#"
openapi: 3.2.0
info: { title: Reserved values, version: 1.0.0 }
paths:
  /scalars/{id}:
    get:
      operationId: getScalars
      parameters:
        - { name: id, in: path, required: true, allowReserved: true, schema: { type: string } }
        - { name: session, in: cookie, allowReserved: true, schema: { type: string } }
      responses: { "204": { description: ok } }
  /matrix/{key}/{flag}:
    get:
      operationId: getMatrix
      parameters:
        - { name: key, in: path, required: true, style: matrix, allowReserved: true, schema: { type: string } }
        - { name: flag, in: path, required: true, style: matrix, explode: true, allowReserved: true, schema: { type: string } }
      responses: { "204": { description: ok } }
  /pair/{left};{right}:
    get:
      operationId: getPair
      parameters:
        - { name: left, in: path, required: true, schema: { type: string } }
        - { name: right, in: path, required: true, allowReserved: true, schema: { type: string } }
      responses: { "204": { description: ok } }
  /lists/{ids}:
    get:
      operationId: getLists
      parameters:
        - name: ids
          in: path
          required: true
          allowReserved: true
          schema: { type: array, items: { type: string } }
      responses: { "204": { description: ok } }
  /prefs:
    get:
      operationId: getPrefs
      parameters:
        - name: prefs
          in: cookie
          allowReserved: true
          schema: { type: object, additionalProperties: { type: string } }
      responses: { "204": { description: ok } }
"#;
        let (files, diagnostics) = generate_with_diagnostics(document, MSW_CONFIG);
        let rejected = diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == CODE_NONINVERTIBLE_PARAMETER)
            .map(|diagnostic| diagnostic.message.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            rejected,
            [
                "parameter 'flag' with matrix serialization is not invertible, so no handler is emitted: allowReserved=true permits reserved delimiters inside the wire value",
                "parameter 'ids' with simple serialization is not invertible, so no handler is emitted: allowReserved=true permits reserved delimiters inside the wire value",
                "parameter 'right' with simple serialization is not invertible, so no handler is emitted: allowReserved=true permits reserved delimiters inside the wire value",
            ]
        );
        let paths = files
            .iter()
            .map(|file| file.relative_path.as_str())
            .collect::<Vec<_>>();
        assert!(!paths.contains(&"msw/handlers/getlists.ts"), "{paths:?}");
        assert!(!paths.contains(&"msw/handlers/getpair.ts"), "{paths:?}");
        // A cookie collection ignores allowReserved, so it reaches the wire, and the handler, exactly as without it.
        assert!(paths.contains(&"msw/handlers/getprefs.ts"), "{paths:?}");
        // The kernel's cookie decoder is named after the form serializer whichever one the client uses.
        let handler = generated(&files, "msw/handlers/getscalars.ts");
        assert!(
            handler.contains("name: \"session\",\n          helper: \"query-form\","),
            "{handler}"
        );
    }

    #[test]
    fn transformed_recursive_and_patterned_parameters_are_generation_diagnostics() {
        let date_document = r#"
openapi: 3.1.0
info: { title: Date, version: 1.0.0 }
paths:
  /value:
    get:
      operationId: getValue
      parameters:
        - name: at
          in: query
          schema: { type: string, format: date-time }
      responses: { "204": { description: ok } }
"#;
        let (_, diagnostics) = generate_with_config(date_document, |config| {
            config.types.date_time = DateTimeRepresentation::Date;
        });
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.code == CODE_PARAMETER_PROJECTION
                && diagnostic.message.contains("date/time transform")
        }));

        let structural = r#"
openapi: 3.1.0
info: { title: Structural, version: 1.0.0 }
paths:
  /value:
    get:
      operationId: getValue
      parameters:
        - name: recursive
          in: header
          content:
            application/json:
              schema: { $ref: '#/components/schemas/Node' }
        - name: patterned
          in: header
          content:
            application/json:
              schema:
                type: object
                patternProperties:
                  '^x': { type: string }
      responses: { "204": { description: ok } }
components:
  schemas:
    Node:
      type: object
      properties:
        next: { $ref: '#/components/schemas/Node' }
"#;
        let (_, diagnostics) = generate_with_diagnostics(structural, MSW_CONFIG);
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.code == CODE_PARAMETER_PROJECTION && diagnostic.message.contains("recursive")
        }));
        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.code == CODE_PARAMETER_PROJECTION
                && diagnostic.message.contains("patternProperties")
        }));
    }

    #[test]
    fn int64_parameters_project_by_their_digits_and_json_ones_parse_losslessly() {
        let document = r#"
openapi: 3.2.0
info: { title: Int64 parameter, version: 1.0.0 }
paths:
  /value:
    get:
      operationId: getValue
      parameters:
        - name: id
          in: query
          schema: { type: integer, format: int64 }
        - name: filter
          in: query
          content:
            application/json:
              schema:
                type: object
                properties: { n: { type: integer, format: int64 }, ratio: { type: number } }
      responses: { "204": { description: ok } }
  /search:
    get:
      operationId: search
      parameters:
        - name: q
          in: querystring
          content:
            application/json:
              schema:
                type: object
                properties: { n: { type: integer, format: int64 } }
      responses: { "204": { description: ok } }
"#;
        let (files, diagnostics) = generate_with_config(document, |config| {
            config.types.integer = IntegerRepresentation::Bigint;
        });
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let value = generated(&files, "msw/handlers/getvalue.ts");
        // A text parameter is read from its digits alone; only the JSON one is parsed a second time.
        assert!(
            value.contains("          allowReserved: false,\n          shape: { kind: \"int64\" },\n          sourcePointer: "),
            "{value}"
        );
        assert!(
            value.contains("          shape: { kind: \"object\", properties: {[\"n\"]: { required: false, shape: { kind: \"int64\" } },[\"ratio\"]: { required: false, shape: { kind: \"number\" } }, }, additional: true },\n          lossless: $losslessInt64Reviver,\n"),
            "{value}"
        );
        assert_eq!(
            value.matches("lossless: $losslessInt64Reviver").count(),
            1,
            "{value}"
        );
        let search = generated(&files, "msw/handlers/search.ts");
        assert!(
            search.contains("        shape: { kind: \"object\", properties: {[\"n\"]: { required: false, shape: { kind: \"int64\" } }, }, additional: true },\n        lossless: $losslessInt64Reviver,\n"),
            "{search}"
        );
    }

    #[test]
    fn the_response_body_union_names_every_declared_media_type() {
        // This union is what MSW is told the handler may respond with, and supplying it is the only
        // thing that turns on MSW's own response-body checking. A placeholder here would typecheck
        // and silently check nothing.
        let files = generate(SHOWCASE, MSW_CONFIG);
        let handler = generated(&files, "msw/handlers/getpetmock.ts");
        assert!(
            handler.contains("type GetPetMockResponseBody = SendableBody<Pet | string | Problem>;"),
            "{handler}"
        );
    }

    #[test]
    fn the_payload_map_names_every_declared_media_and_its_wire_form() {
        // The kernel is told how each declared media is written rather than classifying it, so the
        // compiler and the runtime cannot disagree. A structured-suffix type is the case that
        // proves it: a runtime rule keyed on `contentType === "application/json"` writes this one
        // out with String(...) and puts [object Object] on the wire.
        let files = generate(UNCONSTRAINED, MSW_CONFIG);
        let handler = generated(&files, "msw/handlers/getproblemjson.ts");
        assert!(
            handler.contains(
                r#"const responsePayloads = { ["application/problem+json"]: "json" } as const;"#
            ),
            "{handler}"
        );
        assert!(
            handler.contains("respondWith(response.status, contentType, body, responsePayloads)"),
            "{handler}"
        );

        let showcase = generate(SHOWCASE, MSW_CONFIG);
        let report = generated(&showcase, "msw/handlers/getreportmock.ts");
        assert!(
            report.contains(r#"{ ["application/octet-stream"]: "binary" }"#),
            "{report}"
        );
        let pet = generated(&showcase, "msw/handlers/getpetmock.ts");
        assert!(
            pet.contains(r#"{ ["application/json"]: "json", ["text/plain"]: "text" }"#),
            "{pet}"
        );
    }

    #[test]
    fn a_schema_that_expands_past_the_node_budget_is_refused() {
        // Depth alone does not bound the descriptor: a `$ref` is inlined wherever it is named, and
        // the cycle guard is popped on the way out, so a schema shared between siblings expands
        // once per sibling. Eight-way branching over ten levels used to emit tens of megabytes from
        // a few kilobytes of input, and hang the compiler before the depth limit ever tripped.
        let mut document = String::from(
            "openapi: 3.1.0\ninfo:\n  title: fanout\n  version: 1.0.0\nservers:\n  - url: https://api.test\npaths:\n  /a:\n    get:\n      operationId: getA\n      parameters:\n        - name: p\n          in: query\n          required: false\n          schema:\n            $ref: \"#/components/schemas/S0\"\n      responses:\n        \"204\":\n          description: ok\ncomponents:\n  schemas:\n",
        );
        const LEVELS: usize = 8;
        for level in 0..LEVELS {
            document.push_str(&format!("    S{level}:\n      oneOf:\n"));
            for _ in 0..8 {
                document.push_str(&format!(
                    "        - $ref: \"#/components/schemas/S{}\"\n",
                    level + 1
                ));
            }
        }
        document.push_str(&format!("    S{LEVELS}:\n      type: string\n"));

        let (files, diagnostics) = generate_with_diagnostics(&document, MSW_CONFIG);
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == CODE_PARAMETER_PROJECTION
                    && diagnostic.message.contains("projection nodes")),
            "{diagnostics:?}"
        );
        // The operation is refused, not emitted at whatever size it reached.
        assert!(
            files
                .iter()
                .all(|file| file.relative_path != "msw/handlers/geta.ts"),
            "a handler was emitted for a schema that blew the budget"
        );
    }

    #[test]
    fn a_bodyless_operation_declares_a_null_response_body() {
        // Not `never`: `never` reads as "no response is possible" and sends MSW's own
        // resolver-return inference down its GraphQL branch. `null` is the body such a response
        // actually carries.
        let files = generate(SHOWCASE, MSW_CONFIG);
        let handler = generated(&files, "msw/handlers/headhealthmock.ts");
        assert!(
            handler.contains("type HeadHealthMockResponseBody = null;"),
            "{handler}"
        );
        assert!(!handler.contains("SendableBody"), "{handler}");
    }

    const UNCONSTRAINED: &str =
        include_str!("../../../../fixtures/msw-unconstrained-body-3.1/openapi.yaml");

    #[test]
    fn every_body_union_is_clamped_in_the_type_system() {
        let files = generate(UNCONSTRAINED, MSW_CONFIG);
        for base in ["getunconstrained", "getbooleantrue"] {
            let handler = generated(&files, &format!("msw/handlers/{base}.ts"));
            assert!(
                handler.contains("ResponseBody = SendableBody<unknown>;"),
                "{base}: {handler}"
            );
            assert!(
                handler.contains("type SendableBody"),
                "{base} must import the type it names: {handler}"
            );
            assert!(!handler.contains("DefaultBodyType"), "{base}: {handler}");
        }
    }

    #[test]
    fn a_component_alias_of_unknown_is_clamped_without_inspecting_its_name() {
        let files = generate(UNCONSTRAINED, MSW_CONFIG);
        let handler = generated(&files, "msw/handlers/getaliased.ts");
        assert!(
            handler.contains("type GetAliasedResponseBody = SendableBody<OpenBody>;"),
            "{handler}"
        );
        assert!(
            handler.contains("contentType: \"application/json\"; body: OpenBody"),
            "{handler}"
        );
    }

    #[test]
    fn an_open_entry_remains_visible_inside_a_mixed_body_union() {
        let files = generate(UNCONSTRAINED, MSW_CONFIG);
        let handler = generated(&files, "msw/handlers/getmixed.ts");
        assert!(
            handler.contains("type GetMixedResponseBody = SendableBody<Thing | unknown>;"),
            "{handler}"
        );
    }

    #[test]
    fn a_binary_response_body_is_bytes_rather_than_its_structural_type() {
        // `type: string, format: binary` renders as `string` in the documentation types, but a
        // handler writes the wire body, and the wire body is bytes. The split follows the client's
        // own response-media classification so the two artifacts agree about one document.
        let files = generate(SHOWCASE, MSW_CONFIG);
        let handler = generated(&files, "msw/handlers/getreportmock.ts");
        assert!(
            handler.contains(
                "{ match: 200; status: 200; contentType: \"application/octet-stream\"; body: Uint8Array }"
            ),
            "{handler}"
        );
        assert!(
            handler.contains("type GetReportMockResponseBody = SendableBody<Uint8Array>;"),
            "{handler}"
        );
    }

    #[test]
    fn operation_handlers_correlate_status_media_and_each_entry_schema() {
        let files = generate(SHOWCASE, MSW_CONFIG);
        let handler = generated(&files, "msw/handlers/getpetmock.ts");
        assert!(handler.contains(
            "export type GetPetMockResponse =\n  | { match: 200; status: 200; contentType: \"application/json\"; body: Pet }\n  | { match: 200; status: 200; contentType: \"text/plain\"; body: string }\n  | { match: 204; status: 204 }\n  | { match: \"4XX\"; status: number; contentType: \"application/json\"; body: Problem }\n  | { match: \"default\"; status: number; contentType: \"application/json\"; body: Problem };"
        ));
        assert!(handler.contains("response: T & NoPayloadGuard<T, 204>"));
        assert!(handler.contains("const pathPattern = \"/pets/*\";"));
        assert!(handler.contains("const ownsBody = Object.hasOwn(response, \"body\");"));
        assert!(handler.contains("contentType === null && (ownsContentType || ownsBody)"));

        let binary = generated(&files, "msw/handlers/getreportmock.ts");
        assert!(binary.contains("contentType: \"application/octet-stream\"; body: Uint8Array"));
        assert_eq!(
            files
                .iter()
                .filter(|file| file.relative_path.starts_with("msw/handlers/"))
                .count(),
            7
        );
    }

    #[test]
    fn canonical_full_media_types_keep_distinct_schema_arms() {
        let document = r#"
openapi: 3.1.0
info: { title: Media, version: 1.0.0 }
paths:
  /media:
    get:
      operationId: readMedia
      responses:
        "200":
          description: variants
          content:
            'application/json; version=2; profile="full"':
              schema: { type: integer }
            text/plain:
              schema: { type: string }
        "204":
          description: absent content map
        "205":
          description: empty content map
          content: {}
"#;
        let files = generate(document, MSW_CONFIG);
        let handler = generated(&files, "msw/handlers/readmedia.ts");
        assert!(
            handler
                .contains("contentType: \"application/json;profile=full;version=2\"; body: number")
        );
        assert!(handler.contains("contentType: \"text/plain\"; body: string"));
        assert!(handler.contains("{ match: 204; status: 204 }"));
        assert!(handler.contains("{ match: 205; status: 205 }"));
    }

    #[test]
    fn component_imports_are_deduplicated_and_aliased_away_from_runtime_bindings() {
        let document = r#"
openapi: 3.1.0
info: { title: Aliases, version: 1.0.0 }
paths:
  /value:
    get:
      operationId: getValue
      responses:
        "200":
          description: first
          content:
            application/json:
              schema: { $ref: '#/components/schemas/HttpResponseType' }
            application/problem+json:
              schema: { $ref: '#/components/schemas/HttpResponseType' }
            application/vnd.api+json:
              schema: { $ref: '#/components/schemas/GetValueResponseBody' }
components:
  schemas:
    HttpResponseType:
      type: object
      required: [ok]
      properties:
        ok: { type: boolean }
    GetValueResponseBody:
      type: object
      required: [value]
      properties:
        value: { type: string }
"#;
        let files = generate(document, MSW_CONFIG);
        let handler = generated(&files, "msw/handlers/getvalue.ts");
        assert_eq!(
            handler
                .matches("import type { HttpResponseType as HttpResponseTypeBody }")
                .count(),
            1
        );
        assert_eq!(handler.matches("body: HttpResponseTypeBody").count(), 2);
        assert!(handler.contains("body: GetValueResponseBody"));
        // The private marker moved aside because an imported component already binds the compact
        // name. It still holds the real union, deduplicated: the two JSON-decoding arms share one
        // body type and collapse to a single member.
        assert!(
            handler.contains(
                "type GetValueResponseBodyValue = SendableBody<HttpResponseTypeBody | GetValueResponseBody>;"
            ),
            "{handler}"
        );
    }

    #[test]
    fn effective_server_precedence_and_default_substitution_control_option_requiredness() {
        let document = r#"
openapi: 3.1.0
info: { title: Servers, version: 1.0.0 }
servers:
  - url: https://root.test/{version}
    variables:
      version: { default: v1 }
paths:
  /path:
    servers:
      - url: https://path.test/{stage}
        variables:
          stage: { default: beta }
    get:
      operationId: fromPath
      responses: { "204": { description: ok } }
    post:
      operationId: fromOperation
      servers:
        - url: /relative/{version}
          variables:
            version: { default: v2 }
      responses: { "204": { description: ok } }
  /root:
    get:
      operationId: fromRoot
      responses: { "204": { description: ok } }
  /unresolved:
    get:
      operationId: unresolvedServer
      servers:
        - url: https://{host}/{missing}
          variables:
            host: { default: api.test }
      responses: { "204": { description: ok } }
"#;
        let files = generate(document, MSW_CONFIG);
        let from_path = generated(&files, "msw/handlers/frompath.ts");
        assert!(from_path.contains("options?: { baseUrl?: string }"));
        assert!(from_path.contains("options?.baseUrl ?? \"https://path.test/beta\""));
        let from_operation = generated(&files, "msw/handlers/fromoperation.ts");
        assert!(from_operation.contains("options: { baseUrl: string }"));
        assert!(from_operation.contains("const resolvedBaseUrl = options.baseUrl;"));
        let from_root = generated(&files, "msw/handlers/fromroot.ts");
        assert!(from_root.contains("options?.baseUrl ?? \"https://root.test/v1\""));
        let unresolved = generated(&files, "msw/handlers/unresolvedserver.ts");
        assert!(unresolved.contains("options: { baseUrl: string }"));
    }

    #[test]
    fn a_document_without_an_effective_server_requires_base_url() {
        let document = r#"
openapi: 3.1.0
info: { title: No server, version: 1.0.0 }
servers: []
paths:
  /value:
    get:
      operationId: getValue
      responses: { "204": { description: ok } }
"#;
        let files = generate(document, MSW_CONFIG);
        let handler = generated(&files, "msw/handlers/getvalue.ts");
        assert!(handler.contains("options: { baseUrl: string }"));
    }

    #[test]
    fn an_operation_without_responses_still_emits_a_callable_factory() {
        let document = r#"
openapi: 3.1.0
info: { title: No responses, version: 1.0.0 }
paths:
  /value:
    get:
      operationId: getValue
"#;
        let files = generate(document, MSW_CONFIG);
        let handler = generated(&files, "msw/handlers/getvalue.ts");
        assert!(handler.contains("export type GetValueResponse = never;"));
    }

    #[test]
    fn an_operation_without_an_allocated_file_is_skipped() {
        let temp = TempDir::new().expect("temp dir");
        fs::write(temp.path().join("openapi.yaml"), MINIMAL).expect("write document");
        fs::write(temp.path().join("oasts.yaml"), MSW_CONFIG).expect("write config");
        let mut sink = DiagnosticSink::new();
        let resolved = load_single(None, temp.path()).expect("config loads");
        let graph =
            load_graph(&resolved, &mut InputRecorder::off(), &mut sink).expect("graph loads");
        let ir = parse(&graph, &mut sink).expect("document parses");
        drop(graph);
        let analyzed = analyze(ir, &resolved, &mut sink);
        let mut registrar = Registrar::new(&mut sink);
        let mut model =
            EmissionModel::new(&analyzed, &resolved, "digest".to_owned(), &mut registrar);
        model.operation_files[0] = None;
        let files = emit_msw_from_model(&model, &mut registrar);
        assert!(
            files
                .iter()
                .all(|file| !file.relative_path.starts_with("msw/handlers/"))
        );
    }

    #[test]
    fn every_msw_http_method_maps_to_its_factory_or_its_template_handler_method() {
        let document = r#"
openapi: 3.1.0
info: { title: Methods, version: 1.0.0 }
paths:
  /methods:
    delete: { operationId: deleteCall, responses: { "204": { description: ok } } }
    get: { operationId: getCall, responses: { "204": { description: ok } } }
    head: { operationId: headCall, responses: { "204": { description: ok } } }
    options: { operationId: optionsCall, responses: { "204": { description: ok } } }
    patch: { operationId: patchCall, responses: { "204": { description: ok } } }
    post: { operationId: postCall, responses: { "204": { description: ok } } }
    put: { operationId: putCall, responses: { "204": { description: ok } } }
  /methods/{id}:
    parameters:
      - { name: id, in: path, required: true, schema: { type: string } }
    delete: { operationId: deleteOne, responses: { "204": { description: ok } } }
    get: { operationId: getOne, responses: { "204": { description: ok } } }
    head: { operationId: headOne, responses: { "204": { description: ok } } }
    options: { operationId: optionsOne, responses: { "204": { description: ok } } }
    patch: { operationId: patchOne, responses: { "204": { description: ok } } }
    post: { operationId: postOne, responses: { "204": { description: ok } } }
    put: { operationId: putOne, responses: { "204": { description: ok } } }
"#;
        let files = generate(document, MSW_CONFIG);
        for method in ["delete", "get", "head", "options", "patch", "post", "put"] {
            let literal = generated(&files, &format!("msw/handlers/{method}call.ts"));
            assert!(literal.contains(&format!("return http.{method}<")));
            let parameterised = generated(&files, &format!("msw/handlers/{method}one.ts"));
            let upper = method.to_ascii_uppercase();
            assert!(
                parameterised.contains(&format!(
                    ">(\"{upper}\", resolvedBaseUrl, pathPattern, pathTemplate, "
                )),
                "{parameterised}"
            );
            assert!(!parameterised.contains("return http."));
        }
    }

    /// The names a handler module's `msw`, `../runtime` and `../project` imports bind, read off its source.
    fn helper_bindings(handler: &str) -> BTreeSet<String> {
        let mut bindings = BTreeSet::new();
        for line in handler.lines().filter(|line| {
            line.starts_with("import ")
                && [
                    " from \"msw\";",
                    " from \"../runtime.js\";",
                    " from \"../project.js\";",
                ]
                .iter()
                .any(|source| line.ends_with(source))
        }) {
            let (_, list) = line.split_once('{').expect("named imports");
            let (list, _) = list.split_once('}').expect("named imports end");
            for specifier in list.split(',') {
                let specifier = specifier.trim().trim_start_matches("type ");
                let binding = specifier
                    .split_once(" as ")
                    .map_or(specifier, |(_, alias)| alias);
                bindings.insert(binding.to_owned());
            }
        }
        bindings
    }

    #[test]
    fn handler_modules_bind_only_the_listed_helper_names() {
        let document = r#"
openapi: 3.2.0
info: { title: Bindings, version: 1.0.0 }
servers: [{ url: https://api.example.test }]
paths:
  /pets/{id}:
    parameters:
      - { name: id, in: path, required: true, schema: { type: string } }
      - { name: limit, in: query, schema: { type: integer } }
    put:
      operationId: renamePet
      requestBody:
        required: true
        content:
          application/json:
            schema: { type: object, properties: { name: { type: string } } }
      responses:
        "200":
          description: ok
          content:
            application/json:
              schema: { type: object, properties: { name: { type: string } } }
  /pets:
    get: { operationId: listPets, responses: { "204": { description: ok } } }
    query: { operationId: searchPets, responses: { "204": { description: ok } } }
  /search:
    get:
      operationId: findPets
      parameters:
        - { name: q, in: querystring, content: { text/plain: { schema: { type: string } } } }
      responses: { "204": { description: ok } }
"#;
        let (files, diagnostics) = generate_with_diagnostics(document, MSW_CONFIG);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        let bound = ["renamepet", "listpets", "searchpets", "findpets"]
            .into_iter()
            .flat_map(|file| helper_bindings(generated(&files, &format!("msw/handlers/{file}.ts"))))
            .collect::<BTreeSet<_>>();
        assert_eq!(
            bound,
            BTreeSet::from(HANDLER_MODULE_IMPORTS.map(str::to_owned))
        );
    }

    #[test]
    fn the_spelled_out_helper_specifiers_bind_the_listed_names() {
        assert_eq!(
            METHOD_HANDLER_IMPORT,
            format!("methodHandler as {METHOD_HANDLER_BINDING}")
        );
        assert_eq!(
            PATH_TEMPLATE_HANDLER_IMPORT,
            format!("pathTemplateHandler as {PATH_TEMPLATE_HANDLER_BINDING}")
        );
    }

    #[test]
    fn no_imported_binding_has_the_shape_of_a_name_a_handler_module_declares() {
        for binding in HANDLER_MODULE_IMPORTS {
            assert!(
                !["Handler", "Response", "ResolverInput"]
                    .iter()
                    .any(|suffix| binding.ends_with(suffix))
                    && !binding.contains("ResponseBody"),
                "{binding}"
            );
        }
    }

    #[test]
    fn operations_named_after_an_imported_helper_keep_their_handler_names() {
        let document = r#"
openapi: 3.2.0
info: { title: Shadowing, version: 1.0.0 }
servers: [{ url: https://api.example.test }]
paths:
  /search:
    query: { operationId: method, responses: { "204": { description: ok } } }
  /pets/{id}:
    parameters:
      - { name: id, in: path, required: true, schema: { type: string } }
    get: { operationId: pathTemplate, responses: { "204": { description: ok } } }
  /status:
    get: { operationId: http, responses: { "204": { description: ok } } }
"#;
        let (files, diagnostics) = generate_with_diagnostics(document, MSW_CONFIG);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        let method = generated(&files, "msw/handlers/method.ts");
        assert!(
            method.contains("import { methodHandler as matchMethod } from \"../project.js\";\n")
        );
        assert!(method.contains("export function methodHandler(\n"));
        assert!(
            method.contains("  return matchMethod<never, never, MethodResponseBody>(\"QUERY\", ")
        );
        let path_template = generated(&files, "msw/handlers/pathtemplate.ts");
        assert!(path_template.contains("import { pathTemplateHandler as matchPathTemplate, "));
        assert!(path_template.contains("export function pathTemplateHandler(\n"));
        assert!(path_template.contains("  return matchPathTemplate<Record<string, string>, never, PathTemplateResponseBody>(\"GET\", "));
        let http = generated(&files, "msw/handlers/http.ts");
        assert!(http.contains("import type { AsyncResponseResolverReturnType, HttpHandler as HttpHandlerType, HttpResponse as HttpResponseType, StrictRequest } from \"msw\";\n"));
        assert!(http.contains("export type HttpResponse =\n"));
        assert!(http.contains("  ) => HttpResponseType<HttpResponseBody>;\n"));
        assert!(http.contains("): HttpHandlerType {\n"));
    }

    #[test]
    fn query_and_additional_methods_match_through_http_handler_with_their_wire_spelling() {
        let document = r#"
openapi: 3.2.0
info: { title: Methods, version: 1.0.0 }
paths:
  /search:
    query: { operationId: searchCall, responses: { "204": { description: ok } } }
    additionalOperations:
      X-PURGE: { operationId: purgeCall, responses: { "204": { description: ok } } }
  /search/{id}:
    parameters:
      - { name: id, in: path, required: true, schema: { type: string } }
    query: { operationId: searchOne, responses: { "204": { description: ok } } }
    additionalOperations:
      copy: { operationId: copyOne, responses: { "204": { description: ok } } }
"#;
        let (files, diagnostics) = generate_with_diagnostics(document, MSW_CONFIG);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        for (file, file_stem, method) in [
            ("searchcall", "SearchCall", "QUERY"),
            ("purgecall", "PurgeCall", "X-PURGE"),
        ] {
            let handler = generated(&files, &format!("msw/handlers/{file}.ts"));
            assert!(
                handler.contains(&format!(
                    "  return matchMethod<never, never, {file_stem}ResponseBody>(\"{method}\", `${{resolvedBaseUrl}}${{pathPattern}}`, "
                )),
                "{handler}"
            );
            assert!(
                handler.contains("import { methodHandler as matchMethod } from \"../project.js\";"),
                "{handler}"
            );
            assert!(!handler.contains("import { http }"), "{handler}");
        }
        for (file, method) in [("searchone", "QUERY"), ("copyone", "copy")] {
            let handler = generated(&files, &format!("msw/handlers/{file}.ts"));
            assert!(
                handler.contains(&format!(
                    ">(\"{method}\", resolvedBaseUrl, pathPattern, pathTemplate, "
                )),
                "{handler}"
            );
            assert!(!handler.contains("methodHandler"), "{handler}");
        }
        let paths = generated(&files, "msw/paths.ts");
        assert!(paths.contains("\n    query: {\n"), "{paths}");
        assert!(paths.contains("\n    \"X-PURGE\": {\n"), "{paths}");
        assert!(paths.contains("\n    copy: {\n"), "{paths}");
    }

    #[test]
    fn an_unmappable_method_reports_oasts1507_and_does_not_stop_other_handlers() {
        let document = r#"
openapi: 3.1.0
info: { title: Trace, version: 1.0.0 }
paths:
  /calls:
    trace: { operationId: traceCall, responses: { "204": { description: ok } } }
    get: { operationId: getCall, responses: { "204": { description: ok } } }
"#;
        let (files, diagnostics) = generate_with_diagnostics(document, MSW_CONFIG);
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == CODE_UNMATCHABLE_METHOD)
        );
        assert!(
            files
                .iter()
                .all(|file| file.relative_path != "msw/handlers/tracecall.ts")
        );
        generated(&files, "msw/handlers/getcall.ts");
    }

    #[test]
    fn fetch_forbidden_and_case_only_methods_get_no_handler_and_a_warning_each() {
        let document = r#"
openapi: 3.2.0
info: { title: Unmockable, version: 1.0.0 }
servers: [{ url: https://api.example.test }]
paths:
  /calls:
    get: { operationId: getCall, responses: { "204": { description: ok } } }
    additionalOperations:
      CONNECT: { operationId: connectCall, responses: { "204": { description: ok } } }
      Track: { operationId: trackCall, responses: { "204": { description: ok } } }
      LOCK: { operationId: lockUpper, responses: { "204": { description: ok } } }
      lock: { operationId: lockLower, responses: { "204": { description: ok } } }
      connect: { operationId: connectLower, responses: { "204": { description: ok } } }
      UNLOCK: { operationId: unlockCall, responses: { "204": { description: ok } } }
"#;
        let (files, diagnostics) = generate_with_diagnostics(document, MSW_CONFIG);
        // `CONNECT` and `connect` differ only by case too, but no spelling of a method Fetch forbids could be sent, so that is what each reports.
        let base = "/paths/~1calls/additionalOperations";
        assert_eq!(
            diagnostics
                .iter()
                .map(|diagnostic| (
                    diagnostic.code,
                    diagnostic.severity,
                    diagnostic.json_pointer.as_deref().unwrap_or_default(),
                    diagnostic.message.as_str()
                ))
                .collect::<Vec<_>>(),
            [
                (
                    "OASTS6202",
                    Severity::Warning,
                    format!("{base}/CONNECT").as_str(),
                    "HTTP method 'CONNECT' gets no MSW handler: Fetch forbids sending it, so no fetch request can reach one"
                ),
                (
                    "OASTS6202",
                    Severity::Warning,
                    format!("{base}/Track").as_str(),
                    "HTTP method 'Track' gets no MSW handler: Fetch forbids sending it, so no fetch request can reach one"
                ),
                (
                    "OASTS6202",
                    Severity::Warning,
                    format!("{base}/connect").as_str(),
                    "HTTP method 'connect' gets no MSW handler: Fetch forbids sending it, so no fetch request can reach one"
                ),
                (
                    "OASTS6208",
                    Severity::Warning,
                    format!("{base}/LOCK").as_str(),
                    "HTTP method 'LOCK' gets no MSW handler: its methods 'LOCK', 'lock' differ only by case, and MSW matches methods case-insensitively, so no handler could tell them apart"
                ),
                (
                    "OASTS6208",
                    Severity::Warning,
                    format!("{base}/lock").as_str(),
                    "HTTP method 'lock' gets no MSW handler: its methods 'LOCK', 'lock' differ only by case, and MSW matches methods case-insensitively, so no handler could tell them apart"
                ),
            ]
        );
        let handlers = files
            .iter()
            .filter_map(|file| file.relative_path.strip_prefix("msw/handlers/"))
            .collect::<Vec<_>>();
        assert_eq!(handlers, ["getcall.ts", "unlockcall.ts"]);
    }

    #[test]
    fn a_fixed_method_beside_a_key_spelled_like_it_gets_no_handler_either() {
        let document = r#"
openapi: 3.2.0
info: { title: Unmockable, version: 1.0.0 }
servers: [{ url: https://api.example.test }]
paths:
  /drafts:
    get: { operationId: getDraft, responses: { "204": { description: ok } } }
    patch: { operationId: patchDraft, responses: { "204": { description: ok } } }
    trace: { operationId: traceDraft, responses: { "204": { description: ok } } }
    additionalOperations:
      patch: { operationId: patchDraftLower, responses: { "204": { description: ok } } }
      trace: { operationId: traceDraftLower, responses: { "204": { description: ok } } }
  /notes:
    patch: { operationId: patchNote, responses: { "204": { description: ok } } }
"#;
        let (files, diagnostics) = generate_with_diagnostics(document, MSW_CONFIG);
        let base = "/paths/~1drafts";
        assert_eq!(
            diagnostics
                .iter()
                .map(|diagnostic| (
                    diagnostic.code,
                    diagnostic.json_pointer.as_deref().unwrap_or_default(),
                    diagnostic.message.as_str()
                ))
                .collect::<Vec<_>>(),
            [
                (
                    "OASTS6202",
                    format!("{base}/trace").as_str(),
                    "HTTP method 'TRACE' gets no MSW handler: Fetch forbids sending it, so no fetch request can reach one"
                ),
                (
                    "OASTS6202",
                    format!("{base}/additionalOperations/trace").as_str(),
                    "HTTP method 'trace' gets no MSW handler: Fetch forbids sending it, so no fetch request can reach one"
                ),
                (
                    "OASTS6208",
                    format!("{base}/patch").as_str(),
                    "HTTP method 'PATCH' gets no MSW handler: its methods 'PATCH', 'patch' differ only by case, and MSW matches methods case-insensitively, so no handler could tell them apart"
                ),
                (
                    "OASTS6208",
                    format!("{base}/additionalOperations/patch").as_str(),
                    "HTTP method 'patch' gets no MSW handler: its methods 'PATCH', 'patch' differ only by case, and MSW matches methods case-insensitively, so no handler could tell them apart"
                ),
            ]
        );
        let handlers = files
            .iter()
            .filter_map(|file| file.relative_path.strip_prefix("msw/handlers/"))
            .collect::<Vec<_>>();
        // A fixed `patch` with no key spelled like it keeps its handler.
        assert_eq!(handlers, ["getdraft.ts", "patchnote.ts"]);
        // The paths type keeps both: the key spelled like the fixed field is keyed apart from it.
        let paths = generated(&files, "msw/paths.ts");
        for key in [
            "\n    patch: {\n",
            "\n    trace: {\n",
            "\n    \"additionalOperations/patch\": {\n",
            "\n    \"additionalOperations/trace\": {\n",
        ] {
            assert!(paths.contains(key), "{key}: {paths}");
        }
    }

    #[test]
    fn a_path_literal_with_matcher_syntax_still_gets_a_handler() {
        // A literal `*` used to cost the operation its handler. It is escaped now.
        let document = r#"
openapi: 3.1.0
info: { title: Paths, version: 1.0.0 }
paths:
  /bad*path:
    get: { operationId: badPath, responses: { "204": { description: ok } } }
"#;
        let (files, diagnostics) = generate_with_diagnostics(document, MSW_CONFIG);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        let handler = generated(&files, "msw/handlers/badpath.ts");
        assert!(
            handler.contains(r#"const pathPattern = "/bad\\*path";"#),
            "{handler}"
        );
    }

    #[test]
    fn only_a_parameterised_path_matches_through_the_template_handler() {
        let document = r#"
openapi: 3.1.0
info: { title: Paths, version: 1.0.0 }
paths:
  /pets/{petId}:
    post:
      operationId: renamePet
      parameters:
        - { name: petId, in: path, required: true, schema: { type: string } }
      requestBody:
        required: true
        content:
          text/plain: { schema: { type: string } }
      responses: { "204": { description: ok } }
  /pets:
    get: { operationId: listPets, responses: { "204": { description: ok } } }
"#;
        let files = generate(document, MSW_CONFIG);
        let parameterised = generated(&files, "msw/handlers/renamepet.ts");
        assert!(parameterised.contains("import { pathTemplateHandler as matchPathTemplate, "));
        assert!(parameterised.contains("return matchPathTemplate<"));
        assert!(parameterised.contains("({ request, params, cookies: rawCookies }) => {"));
        assert!(parameterised.contains("      pathParameters: params,\n"));
        assert!(!parameterised.contains("baseUrl: resolvedBaseUrl"));
        assert!(!parameterised.contains("import { http }"));
        assert!(!parameterised.contains("return undefined;"));

        let literal = generated(&files, "msw/handlers/listpets.ts");
        assert!(literal.contains("import { http } from \"msw\";"));
        assert!(!literal.contains("pathTemplateHandler"));
        assert!(!literal.contains("pathTemplate"));
    }

    fn literal(text: &str) -> Segment {
        Segment {
            parts: vec![SegmentPart::Literal(text.to_owned())],
        }
    }

    fn param(name: &str) -> Segment {
        Segment {
            parts: vec![SegmentPart::Param(name.to_owned())],
        }
    }

    fn pattern_of(segments: &[Segment]) -> String {
        path_pattern(segments)
    }

    #[test]
    fn a_parameter_becomes_an_unnamed_wildcard() {
        // The wire name plays no part, so a hyphenated or digit-leading one needs no re-spelling.
        assert_eq!(pattern_of(&[literal("pets"), param("petId")]), "/pets/*");
        assert_eq!(
            pattern_of(&[literal("pets"), param("pet-id"), literal("photo")]),
            "/pets/*/photo"
        );
        assert_eq!(pattern_of(&[param("1id"), param("a.b")]), "/*/*");
    }

    #[test]
    fn the_root_path_is_the_base_url_itself() {
        // Measured: `https://a.test/v1` matches `/v1` and `/v1/`; `https://a.test/v1/` does not
        // match `/v1`.
        assert_eq!(pattern_of(&[]), "");
    }

    #[test]
    fn a_mixed_segment_concatenates_its_parts() {
        // A segment is not always one whole part: `/v{version}.json` is literal, param, literal,
        // and `/{owner}-{repo}` puts two parameters in one segment.
        let segment = Segment {
            parts: vec![
                SegmentPart::Literal("v".to_owned()),
                SegmentPart::Param("version".to_owned()),
                SegmentPart::Literal(".json".to_owned()),
            ],
        };
        let pair = Segment {
            parts: vec![
                SegmentPart::Param("owner".to_owned()),
                SegmentPart::Literal("-".to_owned()),
                SegmentPart::Param("repo".to_owned()),
            ],
        };
        assert_eq!(
            pattern_of(&[segment, pair, literal("issues")]),
            "/v*.json/*-*/issues"
        );
    }

    #[test]
    fn matcher_syntax_in_a_literal_is_escaped() {
        // Raw, `:` starts a parameter, `*` is the wildcard and `[` before a wildcard never matches.
        assert_eq!(pattern_of(&[literal("pet:search")]), "/pet\\:search");
        assert_eq!(pattern_of(&[literal("a*b")]), "/a\\*b");
        assert_eq!(
            pattern_of(&[Segment {
                parts: vec![
                    SegmentPart::Literal("a[".to_owned()),
                    SegmentPart::Param("p".to_owned()),
                ],
            }]),
            "/a\\[*"
        );
        assert_eq!(pattern_of(&[literal("a+(b)%")]), "/a\\+\\(b\\)\\%");
        // Unreserved marks, letters and digits stay as they are.
        assert_eq!(pattern_of(&[literal("a-b.c_d~e9")]), "/a-b.c_d~e9");
    }

    #[test]
    fn a_character_the_url_parser_encodes_is_written_percent_encoded() {
        // After a non-empty wildcard only the uppercase percent form matches; a raw or escaped
        // space, `é` or `{` does not. `?` and `#` would end the path inside a URL string.
        assert_eq!(pattern_of(&[literal("a?b#c")]), "/a%3Fb%23c");
        assert_eq!(pattern_of(&[literal("a\\b c")]), "/a%5Cb%20c");
        assert_eq!(
            pattern_of(&[literal("\u{e9}{}^`\"<>")]),
            "/%C3%A9%7B%7D%5E%60%22%3C%3E"
        );
        assert_eq!(pattern_of(&[literal("\u{7f}\u{1}")]), "/%7F%01");
    }

    #[test]
    fn no_trailing_slash_is_ever_emitted() {
        // A pattern ending in a slash does not match a request without one; a bare pattern matches
        // both spellings.
        for rendered in [
            pattern_of(&[]),
            pattern_of(&[literal("pets")]),
            pattern_of(&[literal("pets"), param("petId")]),
        ] {
            assert!(!rendered.ends_with('/'), "{rendered} ends with a slash");
        }
    }

    #[test]
    fn the_kernel_never_imports_the_client_runtime() {
        let files = generate(MINIMAL, MSW_CONFIG);
        let runtime = files
            .iter()
            .find(|file| file.relative_path == "msw/runtime.ts")
            .expect("the msw kernel is emitted");
        // The whole point of the local kernel: a consumer may enable msw without the client, so an
        // import reaching outside the msw directory would emit a module that does not exist.
        for line in runtime.content.lines() {
            let trimmed = line.trim_start();
            if trimmed.starts_with("import ") || trimmed.starts_with("export ") {
                assert!(
                    !trimmed.contains("../"),
                    "the msw kernel reached outside its own directory: {line}"
                );
            }
        }
    }

    // --- streaming media --------------------------------------------------------------------------

    const STREAMING_REQUEST: &str = r#"
openapi: 3.1.0
info:
  title: Streaming
  version: 1.0.0
paths:
  /publish:
    post:
      operationId: publishTicks
      requestBody:
        required: true
        content:
          text/event-stream:
            schema:
              type: string
      responses:
        "204":
          description: Accepted.
  /notes:
    post:
      operationId: createNote
      requestBody:
        required: true
        content:
          application/json:
            schema:
              type: string
      responses:
        "204":
          description: Accepted.
"#;

    #[test]
    fn a_streaming_request_body_warns_and_costs_only_its_own_handler() {
        let (files, diagnostics) = generate_with_diagnostics(STREAMING_REQUEST, MSW_CONFIG);
        let streaming = diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "OASTS6206")
            .expect("the streaming operation is reported");
        // Severity is the rule here, not a detail: `pipeline` discards every generated file as soon
        // as any error is raised, so an error would make one streaming operation refuse the whole
        // document's handlers.
        assert_eq!(streaming.severity, crate::diag::Severity::Warning);
        assert!(
            streaming.message.contains("text/event-stream"),
            "{}",
            streaming.message
        );
        assert!(
            !files
                .iter()
                .any(|file| file.relative_path == "msw/handlers/publishticks.ts"),
            "a streaming request body has no buffered value a handler could project"
        );
        // The sibling operation is what proves the warning cost nothing beyond its own handler.
        generated(&files, "msw/handlers/createnote.ts");
    }

    #[test]
    fn a_streaming_response_is_written_as_bytes_the_resolver_has_already_framed() {
        let document = r#"
openapi: 3.1.0
info:
  title: Streaming
  version: 1.0.0
paths:
  /ticks:
    get:
      operationId: watchTicks
      responses:
        "200":
          description: A stream of ticks.
          content:
            text/event-stream:
              schema:
                $ref: '#/components/schemas/Tick'
        "503":
          description: Raw bytes.
          content:
            application/octet-stream:
              x-oasts-streaming: true
components:
  schemas:
    Tick:
      type: object
      required:
        - seq
      properties:
        seq:
          type: integer
"#;
        let files = generate(document, MSW_CONFIG);
        let handler = generated(&files, "msw/handlers/watchticks.ts");
        // Both families are one kind on this side: the resolver hands back bytes it framed itself.
        // SSE and raw only diverge on the client, which is the side that has to decode them.
        assert!(
            handler
                .contains("contentType: \"text/event-stream\"; body: ReadableStream<Uint8Array>"),
            "{handler}"
        );
        assert!(
            handler.contains(
                "contentType: \"application/octet-stream\"; body: ReadableStream<Uint8Array>"
            ),
            "{handler}"
        );
        // The declared schema never reaches the emitted body type for a byte-oriented response, so
        // importing its component leaves an unread binding — an error in a consumer compiling
        // generated code with `noUnusedLocals`.
        assert!(!handler.contains("import type { Tick }"), "{handler}");
    }

    /// A multipart response is the other byte-oriented shape: the resolver hands back the encoded
    /// bytes, so the part schemas' components are named nowhere in the emitted module.
    #[test]
    fn a_multipart_response_handler_imports_no_part_components() {
        let document = r#"openapi: 3.1.0
info:
  title: multipart response
  version: 1.0.0
paths:
  /bundle:
    get:
      operationId: readBundle
      responses:
        "200":
          description: Bundle parts.
          content:
            multipart/form-data:
              schema:
                type: object
                additionalProperties: false
                required:
                  - manifest
                properties:
                  manifest:
                    $ref: '#/components/schemas/Manifest'
components:
  schemas:
    Manifest:
      type: object
      required:
        - name
      properties:
        name:
          type: string
"#;
        let files = generate(document, MSW_CONFIG);
        let handler = generated(&files, "msw/handlers/readbundle.ts");
        assert!(handler.contains("body: Uint8Array"), "{handler}");
        assert!(!handler.contains("import type { Manifest }"), "{handler}");
    }

    #[test]
    fn a_streaming_media_has_neither_a_request_descriptor_nor_a_projected_type() {
        // Both sites below are unreachable through a document: `inspect_body_projection` recurses
        // into discriminated arms and refuses the operation before either one runs. They are
        // defence in depth against a future caller that renders a plan without inspecting it first,
        // so they are exercised the only way they can be — by calling them.
        let temp = TempDir::new().expect("temp dir");
        fs::write(temp.path().join("openapi.yaml"), MINIMAL).expect("write document");
        fs::write(temp.path().join("oasts.yaml"), MSW_CONFIG).expect("write config");
        let mut sink = DiagnosticSink::new();
        let resolved = load_single(None, temp.path()).expect("config loads");
        let graph =
            load_graph(&resolved, &mut InputRecorder::off(), &mut sink).expect("graph loads");
        let ir = parse(&graph, &mut sink).expect("document parses");
        drop(graph);
        let analyzed = analyze(ir, &resolved, &mut sink);
        let mut registrar = Registrar::new(&mut sink);
        let model = EmissionModel::new(&analyzed, &resolved, "digest".to_owned(), &mut registrar);
        let source = SourceRef::default();
        let stream = BodyPlan::TopLevelStream {
            media: "text/event-stream".to_owned(),
            items: None,
            source: source.clone(),
        };

        let nested = BodyPlan::ContentTypeDiscriminated {
            arms: vec![crate::client_model::BodyPlanArm {
                media: "text/event-stream".to_owned(),
                plan: stream.clone(),
                source: source.clone(),
            }],
            all_concrete: true,
        };
        let (_source, reason) = render_request_body_descriptor(&model, &nested, true, &source, &[])
            .expect_err("a streaming arm has no descriptor");
        assert!(reason.contains("streaming request body"), "{reason}");

        let renderer = TypesEmitter::new(&model);
        // `never`, not `unknown`: nothing can be written for a value that was never buffered.
        assert_eq!(
            render_request_body_type(&renderer, &model, &stream, 2),
            "never"
        );
    }

    const SEQUENTIAL_RESPONSES: &str = r#"
openapi: 3.2.0
info:
  title: t
  version: '1'
paths:
  /feed:
    get:
      operationId: watchFeed
      responses:
        '200':
          description: streamed
          content:
            application/jsonl:
              itemSchema:
                type: string
            application/json-seq:
              itemSchema:
                type: integer
  /ticks:
    get:
      operationId: watchTicks
      responses:
        '200':
          description: streamed
          content:
            text/event-stream:
              itemSchema:
                type: object
                properties:
                  data:
                    type: string
                    contentMediaType: application/json
                    contentSchema:
                      type: boolean
  /messages:
    get:
      operationId: watchMessages
      responses:
        '200':
          description: streamed
          content:
            text/event-stream: {}
"#;

    #[test]
    fn a_sequential_response_is_items_the_kernel_frames_or_bytes_the_resolver_framed() {
        let files = generate(SEQUENTIAL_RESPONSES, MSW_CONFIG);
        let feed = generated(&files, "msw/handlers/watchfeed.ts");
        assert!(
            feed.contains("  | { match: 200; status: 200; contentType: \"application/jsonl\"; body: ReadableStream<Uint8Array> | AsyncIterable<string> | Iterable<string> }\n"),
            "{feed}"
        );
        assert!(
            feed.contains("  | { match: 200; status: 200; contentType: \"application/json-seq\"; body: ReadableStream<Uint8Array> | AsyncIterable<number> | Iterable<number> };\n"),
            "{feed}"
        );
        assert!(
            feed.contains("const responsePayloads = { [\"application/json-seq\"]: \"json-seq\", [\"application/jsonl\"]: \"json-lines\" } as const;"),
            "{feed}"
        );
        // Only an event item names `SseEvent`, so only those modules import it.
        assert!(!feed.contains("SseEvent"), "{feed}");
        let ticks = generated(&files, "msw/handlers/watchticks.ts");
        assert!(
            ticks.contains("body: ReadableStream<Uint8Array> | AsyncIterable<SseEvent<boolean>> | Iterable<SseEvent<boolean>> };"),
            "{ticks}"
        );
        assert!(
            ticks.contains(
                "const responsePayloads = { [\"text/event-stream\"]: \"sse-json\" } as const;"
            ),
            "{ticks}"
        );
        assert!(
            ticks.contains("import type { SseEvent } from \"../../types/stream.js\";\n"),
            "{ticks}"
        );
        let messages = generated(&files, "msw/handlers/watchmessages.ts");
        assert!(
            messages.contains("body: ReadableStream<Uint8Array> | AsyncIterable<SseEvent<string>> | Iterable<SseEvent<string>> };"),
            "{messages}"
        );
        assert!(
            messages.contains(
                "const responsePayloads = { [\"text/event-stream\"]: \"sse-text\" } as const;"
            ),
            "{messages}"
        );
        let paths = generated(&files, "msw/paths.ts");
        assert!(
            paths.contains("import type { SseEvent } from \"../types/stream.js\";\n"),
            "{paths}"
        );
    }

    #[test]
    fn a_text_data_event_with_an_id_its_schema_types_is_supplied_with_that_id() {
        let document = r#"
openapi: 3.2.0
info:
  title: t
  version: '1'
paths:
  /counters:
    get:
      operationId: watchCounters
      responses:
        '200':
          description: streamed
          content:
            text/event-stream:
              itemSchema:
                type: object
                required: [data]
                properties:
                  data:
                    type: string
                  id:
                    type: integer
"#;
        let (files, diagnostics) = generate_with_config(document, |_| {});
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let counters = generated(&files, "msw/handlers/watchcounters.ts");
        assert!(
            counters.contains("AsyncIterable<({\n      data: string;\n      id?: number;\n    }) & { data: string; event?: string; id?: string | number | boolean | bigint; retry?: number }> | Iterable<({\n      data: string;\n      id?: number;\n    }) & { data: string; event?: string; id?: string | number | boolean | bigint; retry?: number }> }"),
            "{counters}"
        );
    }

    #[test]
    fn a_text_data_event_is_supplied_in_the_wire_form_the_kernel_writes_unconverted() {
        let document = r#"
openapi: 3.2.0
info:
  title: t
  version: '1'
components:
  schemas:
    Stamp:
      type: object
      required: [data]
      properties:
        data:
          type: string
        id:
          type: string
          format: date-time
paths:
  /stamps:
    get:
      operationId: watchStamps
      responses:
        '200':
          description: streamed
          content:
            text/event-stream:
              itemSchema:
                $ref: '#/components/schemas/Stamp'
"#;
        let (files, diagnostics) = generate_with_config(document, |config| {
            config.types.date_time = DateTimeRepresentation::Date;
        });
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        // The wire twin the handler names is declared by the types artifact it imports from.
        let stamp = generated(&files, "types/components/stamp.ts");
        assert!(stamp.contains("export interface StampWire {\n"), "{stamp}");
        let stamps = generated(&files, "msw/handlers/watchstamps.ts");
        assert!(
            stamps.contains("body: ReadableStream<Uint8Array> | AsyncIterable<(StampWire) & { data: string; event?: string; id?: string; retry?: number }> | Iterable<(StampWire) & { data: string; event?: string; id?: string; retry?: number }> }"),
            "{stamps}"
        );
        assert!(
            stamps
                .contains("import type { StampWire } from \"../../types/components/stamp.js\";\n"),
            "{stamps}"
        );
        let paths = generated(&files, "msw/paths.ts");
        assert!(
            paths.contains("\"text/event-stream\": ReadableStream<Uint8Array> | AsyncIterable<(StampWire) & { data: string; event?: string; id?: string; retry?: number }> | Iterable<(StampWire) & { data: string; event?: string; id?: string; retry?: number }>;\n"),
            "{paths}"
        );
        assert!(
            paths.contains("import type { StampWire } from \"../types/components/stamp.js\";\n"),
            "{paths}"
        );
    }

    #[test]
    fn one_content_type_framed_two_ways_across_statuses_gets_no_handler() {
        let document = r#"
openapi: 3.2.0
info:
  title: t
  version: '1'
paths:
  /ticks:
    get:
      operationId: watchTicks
      responses:
        '200':
          description: JSON-data events
          content:
            text/event-stream:
              itemSchema:
                type: object
                properties:
                  data:
                    type: string
                    contentMediaType: application/json
                    contentSchema:
                      type: boolean
        '202':
          description: text-data events
          content:
            text/event-stream: {}
  /messages:
    get:
      operationId: watchMessages
      responses:
        '200':
          description: text-data events
          content:
            text/event-stream: {}
        '202':
          description: text-data events again
          content:
            text/event-stream: {}
  /beats:
    get:
      operationId: watchBeats
      responses:
        '200':
          description: JSON-data events
          content:
            text/event-stream:
              itemSchema:
                type: object
                properties:
                  data:
                    type: string
                    contentMediaType: application/json
                    contentSchema:
                      type: boolean
        '204':
          description: delivered without a body
          content:
            text/event-stream: {}
"#;
        let (files, diagnostics) = generate_with_diagnostics(document, MSW_CONFIG);
        assert_eq!(
            diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.code != "OASTS5204")
                .map(|diagnostic| (
                    diagnostic.code,
                    diagnostic.message.as_str(),
                    diagnostic.json_pointer.as_deref()
                ))
                .collect::<Vec<_>>(),
            [(
                "OASTS6209",
                "response media 'text/event-stream' is written as 'sse-json' under response '200' and as 'sse-text' under response '202', but a handler frames each content type one way, so no handler is emitted",
                Some("/paths/~1ticks/get/responses/202/content/text~1event-stream"),
            )]
        );
        assert!(
            files
                .iter()
                .all(|file| file.relative_path != "msw/handlers/watchticks.ts")
        );
        // A 204 is delivered without a body, so its declared media never conflicts, and the status that carries a body decides the framing.
        let beats = generated(&files, "msw/handlers/watchbeats.ts");
        assert!(
            beats.contains(
                "const responsePayloads = { [\"text/event-stream\"]: \"sse-json\" } as const;"
            ),
            "{beats}"
        );
        // The same framing under two statuses is one payload kind, so that operation keeps its handler.
        let messages = generated(&files, "msw/handlers/watchmessages.ts");
        assert!(
            messages.contains(
                "const responsePayloads = { [\"text/event-stream\"]: \"sse-text\" } as const;"
            ),
            "{messages}"
        );
    }

    #[test]
    fn a_json_sequence_request_body_reaches_the_resolver_as_decoded_items_and_an_event_stream_does_not()
     {
        let document = r#"
openapi: 3.2.0
info:
  title: t
  version: '1'
paths:
  /records:
    post:
      operationId: putRecords
      requestBody:
        required: true
        content:
          application/json-seq:
            itemSchema:
              type: integer
      responses:
        '204':
          description: stored
  /publish:
    post:
      operationId: publishTicks
      requestBody:
        required: true
        content:
          text/event-stream: {}
      responses:
        '204':
          description: accepted
"#;
        let (files, diagnostics) = generate_with_diagnostics(document, MSW_CONFIG);
        let records = generated(&files, "msw/handlers/putrecords.ts");
        assert!(
            records.contains("  body: AsyncIterable<number>;\n"),
            "{records}"
        );
        assert!(
            records
                .contains("{ media: \"application/json-seq\", kind: \"json-seq\", sourcePointer: "),
            "{records}"
        );
        assert!(
            records.contains(
                "const body = await projectRequestBody<AsyncIterable<number>>(request, requestBody);"
            ),
            "{records}"
        );
        assert!(
            !files
                .iter()
                .any(|file| file.relative_path == "msw/handlers/publishticks.ts"),
            "an event-stream request body gets no handler"
        );
        let streaming = diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == "OASTS6206")
            .map(|diagnostic| diagnostic.message.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            streaming,
            [
                "operation streams media 'text/event-stream', which has no buffered value a handler could project, so no handler is emitted"
            ]
        );
    }

    #[test]
    fn a_component_named_like_the_event_type_is_aliased_where_a_module_imports_that_type() {
        let document = r#"
openapi: 3.2.0
info:
  title: t
  version: '1'
components:
  schemas:
    SseEvent:
      type: object
      properties:
        n:
          type: integer
paths:
  /ticks:
    get:
      operationId: watchTicks
      responses:
        '200':
          description: streamed
          content:
            text/event-stream:
              itemSchema:
                type: object
                properties:
                  data:
                    type: string
                    contentMediaType: application/json
                    contentSchema:
                      $ref: '#/components/schemas/SseEvent'
"#;
        let files = generate(document, MSW_CONFIG);
        for (path, stream) in [
            ("msw/handlers/watchticks.ts", "../../types/stream.js"),
            ("msw/paths.ts", "../types/stream.js"),
        ] {
            let module = generated(&files, path);
            assert!(
                module.contains(&format!("import type {{ SseEvent }} from \"{stream}\";\n")),
                "{module}"
            );
            assert!(
                module.contains("SseEvent as "),
                "the component import is aliased away from the event type: {module}"
            );
        }
    }

    #[test]
    fn a_json_sequence_request_body_whose_items_convert_gets_no_handler() {
        let document = r#"
openapi: 3.2.0
info:
  title: t
  version: '1'
paths:
  /records:
    post:
      operationId: putRecords
      requestBody:
        required: true
        content:
          application/jsonl:
            itemSchema:
              type: string
              format: date-time
      responses:
        '204':
          description: stored
"#;
        let (files, diagnostics) = generate_with_config(document, |config| {
            config.types.date_time = crate::config::DateTimeRepresentation::Date;
        });
        assert!(
            !files
                .iter()
                .any(|file| file.relative_path == "msw/handlers/putrecords.ts")
        );
        let refused = diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == CODE_BODY_PROJECTION)
            .expect("the converting items are refused");
        assert!(
            refused
                .message
                .contains("each item's application type applies"),
            "{refused:?}"
        );
    }

    /// One multipart field descriptor of the `/upload` request body, as `write_multipart_field_descriptor` writes it, with `content` its members from `payload` on.
    fn scalar_part_field(name: &str, repeated: bool, content: &str) -> String {
        format!(
            "{{ name: \"{name}\", required: false, sourcePointer: {{ logicalSourceId: \"workspace/openapi.yaml\", jsonPointer: \"/paths/~1upload/post/requestBody/content/multipart~1form-data/schema/properties/{name}\" }}, repeated: {repeated}, {content} }},"
        )
    }

    #[test]
    fn a_listed_part_admitting_a_scalar_and_an_object_decodes_its_text_as_that_scalar_and_streams_by_media()
     {
        let document = r#"
openapi: 3.2.0
info: { title: Listed by-value parts, version: 1.0.0 }
paths:
  /send:
    post:
      operationId: sendParts
      requestBody:
        required: true
        content:
          multipart/form-data:
            schema:
              type: object
              properties:
                texts: { anyOf: [{ type: integer }, { $ref: '#/components/schemas/Obj' }] }
            encoding:
              texts: { contentType: "text/plain, text/csv" }
      responses: { "204": { description: ok } }
  /stream:
    get:
      operationId: streamParts
      responses:
        "200":
          description: ok
          content:
            multipart/mixed:
              itemSchema: { anyOf: [{ type: boolean }, { $ref: '#/components/schemas/Exclude' }] }
              itemEncoding: { contentType: "text/plain, application/json" }
components:
  schemas:
    Obj: { type: object, properties: { a: { type: integer } } }
    Exclude: { type: object, properties: { b: { type: string } } }
"#;
        let files = generate(document, MSW_CONFIG);
        let send = generated(&files, "msw/handlers/sendparts.ts");
        for expected in [
            "{ name: \"texts\", required: false, sourcePointer: { logicalSourceId: \"workspace/openapi.yaml\", jsonPointer: \"/paths/~1send/post/requestBody/content/multipart~1form-data/schema/properties/texts\" }, repeated: false, payload: \"text\", scalar: \"number\", contentType: { kind: \"selected\", admitted: [\"text/plain\", \"text/csv\", \"application/json\"] }, payloads: [\"text\", \"text\", \"json\"], filename: false },",
            "    texts?: number | Obj;\n",
        ] {
            assert!(send.contains(expected), "{expected}\n{send}");
        }
        // The handler names the media of each item it streams, a text media taking only a value with a text form.
        let stream = generated(&files, "msw/handlers/streamparts.ts");
        for expected in [
            "import type { Exclude as ExcludeBody } from \"../../types/components/exclude.js\";",
            "type StreamPartsResponseBody = SendableBody<AsyncIterable<{ body: Exclude<boolean | ExcludeBody, object>; contentType: \"text/plain\" } | { body: boolean | ExcludeBody; contentType: \"application/json\" }> | Iterable<{ body: Exclude<boolean | ExcludeBody, object>; contentType: \"text/plain\" } | { body: boolean | ExcludeBody; contentType: \"application/json\" }>>;",
            "part: { naming: { kind: \"unnamed\" }, payload: \"text\", contentType: { kind: \"selected\", admitted: [\"text/plain\", \"application/json\"] }, payloads: [\"text\", \"json\"], wrapper: true }",
        ] {
            assert!(stream.contains(expected), "{expected}\n{stream}");
        }
    }

    #[test]
    fn a_part_admitting_only_objects_declared_as_text_is_decoded_as_json_under_that_text_and_streamed_as_json()
     {
        let document = r#"
openapi: 3.2.0
info: { title: Object parts declared as text, version: 1.0.0 }
paths:
  /send:
    post:
      operationId: sendParts
      requestBody:
        required: true
        content:
          multipart/form-data:
            schema:
              type: object
              properties:
                meta: { $ref: '#/components/schemas/Obj' }
                left: { $ref: '#/components/schemas/Obj' }
                plain: { $ref: '#/components/schemas/Obj' }
            encoding:
              meta: { contentType: text/plain }
              left: { contentType: "text/plain, application/json, application/xml" }
      responses: { "204": { description: ok } }
  /stream:
    get:
      operationId: streamParts
      responses:
        "200":
          description: ok
          content:
            multipart/mixed:
              itemSchema: { $ref: '#/components/schemas/Obj' }
              itemEncoding: { contentType: text/plain }
components:
  schemas:
    Obj: { type: object, properties: { a: { type: integer } } }
"#;
        let files = generate(document, MSW_CONFIG);
        let send = generated(&files, "msw/handlers/sendparts.ts");
        let pointer = |name: &str| {
            format!(
                "sourcePointer: {{ logicalSourceId: \"workspace/openapi.yaml\", jsonPointer: \"/paths/~1send/post/requestBody/content/multipart~1form-data/schema/properties/{name}\" }}"
            )
        };
        for expected in [
            format!(
                "{{ name: \"meta\", required: false, {}, repeated: false, payload: \"json\", contentType: {{ kind: \"selected\", admitted: [\"application/json\", \"text/plain\"] }}, payloads: [\"json\", \"json\"], filename: false }},",
                pointer("meta")
            ),
            format!(
                "{{ name: \"left\", required: false, {}, repeated: false, payload: \"json\", contentType: {{ kind: \"selected\", admitted: [\"application/json\", \"application/xml\", \"text/plain\"] }}, payloads: [\"json\", \"json\", \"json\"], filename: false }},",
                pointer("left")
            ),
            format!(
                "{{ name: \"plain\", required: false, {}, repeated: false, payload: \"json\", contentType: {{ kind: \"fixed\", value: \"application/json\" }}, filename: false }},",
                pointer("plain")
            ),
            "    meta?: Obj;\n    left?: Obj;\n    plain?: Obj;\n".to_owned(),
        ] {
            assert!(send.contains(&expected), "{expected}\n{send}");
        }
        // The handler sends the part as the client decodes it, as JSON, and never under the text media its value has no form for.
        let stream = generated(&files, "msw/handlers/streamparts.ts");
        for expected in [
            "type StreamPartsResponseBody = SendableBody<AsyncIterable<Obj> | Iterable<Obj>>;",
            "part: { naming: { kind: \"unnamed\" }, payload: \"json\", contentType: { kind: \"fixed\", value: \"application/json\" }, wrapper: false }",
        ] {
            assert!(stream.contains(expected), "{expected}\n{stream}");
        }
    }

    /// The expectations `file` does not contain, so that a failure lists every descriptor that differs and leaves out the ones that agree.
    fn missing_from<'expected>(file: &str, expected: &'expected [String]) -> Vec<&'expected str> {
        expected
            .iter()
            .map(String::as_str)
            .filter(|expected| !file.contains(expected))
            .collect()
    }

    /// An OpenAPI 3.1 typeless `enum` or `const` part named by its property carries the media and the scalar of the JSON types of its values on the client's request and response descriptors and on the handler's request descriptor, with the literals a closed set of strings spells as a number, and is typed by its values where it used to be a file.
    /// A part admitting nothing but `null` is still sent as the caller's bytes.
    #[test]
    fn an_openapi_3_1_typeless_enum_part_carries_the_scalar_of_its_values_on_its_client_and_handler_descriptors()
     {
        let document = r#"
openapi: 3.1.0
info: { title: Typeless literal parts, version: 1.0.0 }
paths:
  /upload:
    post:
      operationId: upload
      requestBody:
        required: true
        content:
          multipart/form-data: &parts
            schema:
              type: object
              properties:
                numbers: { enum: [1, 2] }
                flag: { const: true }
                words: { enum: [a, b] }
                mixed: { enum: [1, a] }
                spelled: { enum: [1, "5"] }
                nullableNumbers: { enum: [1, null] }
                nullOnly: { const: null }
                objects: { enum: [{ a: 1 }] }
                scalarObject: { enum: [1, { a: 1 }] }
      responses:
        "200":
          description: ok
          content:
            multipart/form-data: *parts
"#;
        let (files, diagnostics) = generate_with_diagnostics(document, CLIENT_AND_MSW_CONFIG);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let text = "contentType: { kind: \"fixed\", value: \"text/plain\" }, filename: false";
        let by_value = "contentType: { kind: \"by-value\", text: \"text/plain\", json: \"application/json\" }, filename: false";
        let bytes = "payload: \"binary\", contentType: { kind: \"fixed\", value: \"application/octet-stream\" }, filename: true";
        let json_part = "payload: \"json\", contentType: { kind: \"fixed\", value: \"application/json\" }, filename: false";
        let sent = |name: &str, content: &str| {
            format!(
                "    {{ name: \"{name}\", required: false, repeated: false, wrapper: false, {content} }},\n"
            )
        };
        let client = generated(&files, "client/operations/upload.ts");
        let sent_text = format!("payload: \"text\", {text}");
        assert_eq!(
            missing_from(
                client,
                &[
                    sent("numbers", &sent_text),
                    sent("flag", &sent_text),
                    sent("words", &sent_text),
                    sent("mixed", &sent_text),
                    sent("spelled", &sent_text),
                    sent("nullableNumbers", &sent_text),
                    sent("nullOnly", bytes),
                    sent("objects", json_part),
                    sent("scalarObject", &format!("payload: \"text\", {by_value}")),
                    "export type UploadInput = {\n  body: {\n    numbers?: 1 | 2;\n    flag?: true;\n    words?: \"a\" | \"b\";\n    mixed?: 1 | \"a\";\n    spelled?: 1 | \"5\";\n    nullableNumbers?: 1 | null;\n    nullOnly?: Blob | File;\n    objects?: {\"a\":1};\n    scalarObject?: 1 | {\"a\":1};\n  };\n};\n".to_owned(),
                    "plan: { parts: [{ name: \"numbers\", payload: \"text\", scalar: \"number\", repeated: false }, { name: \"flag\", payload: \"text\", scalar: \"boolean\", repeated: false }, { name: \"words\", payload: \"text\", repeated: false }, { name: \"mixed\", payload: \"text\", scalar: \"number|string\", repeated: false }, { name: \"spelled\", payload: \"text\", scalar: \"number|string\", literals: [\"5\"], repeated: false }, { name: \"nullableNumbers\", payload: \"text\", scalar: \"number\", repeated: false }, { name: \"nullOnly\", payload: \"text\", scalar: \"never\", repeated: false }, { name: \"objects\", payload: \"json\", repeated: false }, { name: \"scalarObject\", payload: \"selected\", admitted: [\"text/plain\", \"application/json\"], payloads: [\"text\", \"json\"], scalar: \"number\", repeated: false }]".to_owned(),
                ]
            ),
            Vec::<&str>::new(),
            "{client}"
        );
        let handler = generated(&files, "msw/handlers/upload.ts");
        let decoded = |name: &str, content: &str| scalar_part_field(name, false, content);
        assert_eq!(
            missing_from(
                handler,
                &[
                    decoded(
                        "numbers",
                        &format!("payload: \"text\", scalar: \"number\", {text}")
                    ),
                    decoded(
                        "flag",
                        &format!("payload: \"text\", scalar: \"boolean\", {text}")
                    ),
                    decoded("words", &format!("payload: \"text\", {text}")),
                    decoded(
                        "mixed",
                        &format!("payload: \"text\", scalar: \"number|string\", {text}")
                    ),
                    decoded(
                        "spelled",
                        &format!(
                            "payload: \"text\", scalar: \"number|string\", literals: [\"5\"], {text}"
                        )
                    ),
                    decoded(
                        "nullableNumbers",
                        &format!("payload: \"text\", scalar: \"number\", {text}")
                    ),
                    decoded("nullOnly", bytes),
                    decoded("objects", json_part),
                    decoded(
                        "scalarObject",
                        &format!("payload: \"text\", scalar: \"number\", {by_value}")
                    ),
                    "  body: {\n    numbers?: 1 | 2;\n    flag?: true;\n    words?: \"a\" | \"b\";\n    mixed?: 1 | \"a\";\n    spelled?: 1 | \"5\";\n    nullableNumbers?: NonNullable<1 | null>;\n    nullOnly?: Uint8Array;\n    objects?: {\"a\":1};\n    scalarObject?: 1 | {\"a\":1};\n  };\n  cookies".to_owned(),
                ]
            ),
            Vec::<&str>::new(),
            "{handler}"
        );
    }

    /// An OpenAPI 3.2 typeless `enum` or `const` part sent by position or streamed by `itemSchema` carries the media and the scalar of the JSON types of its values on every descriptor: a number set beside `null` is text decoded without `null`, and a set listing a number and an object declared `text/plain, image/png` also admits `application/json`.
    /// A part admitting nothing but `null` is still sent as the caller's bytes.
    #[test]
    fn an_openapi_3_2_typeless_enum_part_by_position_or_streamed_carries_the_scalar_of_its_values()
    {
        let document = r#"
openapi: 3.2.0
info: { title: Typeless literal parts, version: 1.0.0 }
paths:
  /positional:
    post:
      operationId: positional
      requestBody:
        required: true
        content:
          multipart/mixed: &positional
            schema:
              type: array
              prefixItems: [{ enum: [1, "5"] }, { enum: [1, { a: 1 }] }, { const: null }]
              items: false
            prefixEncoding: [{}, { contentType: "text/plain, image/png" }, {}]
      responses:
        "200":
          description: ok
          content:
            multipart/mixed: *positional
  /stream:
    post:
      operationId: stream
      requestBody:
        required: true
        content:
          multipart/mixed: &stream
            itemSchema: { enum: [1, null] }
      responses:
        "200":
          description: ok
          content:
            multipart/mixed: *stream
"#;
        let (files, diagnostics) = generate_with_diagnostics(document, CLIENT_AND_MSW_CONFIG);
        let unnamed = "naming: { kind: \"unnamed\" }";
        let text = "contentType: { kind: \"fixed\", value: \"text/plain\" }";
        let listed = "contentType: { kind: \"selected\", admitted: [\"text/plain\", \"image/png\", \"application/json\"] }, payloads: [\"text\", \"text\", \"json\"]";
        let bytes = "payload: \"binary\", contentType: { kind: \"fixed\", value: \"application/octet-stream\" }";
        let positional = generated(&files, "client/operations/positional.ts");
        assert_eq!(
            missing_from(
                positional,
                &[
                    format!("      {{ {unnamed}, payload: \"text\", {text}, wrapper: false }},\n"),
                    format!("      {{ {unnamed}, payload: \"text\", {listed}, wrapper: true }},\n"),
                    format!("      {{ {unnamed}, {bytes}, wrapper: false }},\n"),
                    format!(
                        "plan: {{ prefix: [{{ {unnamed}, payload: \"text\", scalar: \"number|string\", literals: [\"5\"] }}, {{ {unnamed}, payload: \"selected\", admitted: [\"text/plain\", \"image/png\", \"application/json\"], payloads: [\"text\", \"text\", \"json\"], scalar: \"number\" }}, {{ {unnamed}, payload: \"text\", scalar: \"never\" }}], rest: null, required: 3 }}"
                    ),
                ]
            ),
            Vec::<&str>::new(),
            "{positional}"
        );
        let positional_handler = generated(&files, "msw/handlers/positional.ts");
        assert_eq!(
            missing_from(
                positional_handler,
                &[format!(
                    "parts: {{ prefix: [{{ {unnamed}, payload: \"text\", scalar: \"number|string\", literals: [\"5\"], {text} }}, {{ {unnamed}, payload: \"text\", scalar: \"number\", {listed} }}, {{ {unnamed}, {bytes} }}], rest: null, closed: true, required: 3 }} }},"
                )]
            ),
            Vec::<&str>::new(),
            "{positional_handler}"
        );
        let stream = generated(&files, "client/operations/stream.ts");
        assert_eq!(
            missing_from(
                stream,
                &[
                    format!(
                        "body: multipartStreamBody(\"multipart/mixed\", {{ {unnamed}, payload: \"text\", {text}, wrapper: false }}, encodeMultipartStream),"
                    ),
                    format!(
                        "plan: {{ slot: {{ {unnamed}, payload: \"text\", scalar: \"number\" }}, limit: 67108864 }}"
                    ),
                ]
            ),
            Vec::<&str>::new(),
            "{stream}"
        );
        let stream_handler = generated(&files, "msw/handlers/stream.ts");
        assert_eq!(
            missing_from(
                stream_handler,
                &[
                    "body: AsyncIterable<NonNullable<1 | null>> | Iterable<NonNullable<1 | null>> };".to_owned(),
                    format!(
                        "part: {{ {unnamed}, payload: \"text\", {text}, wrapper: false }} }} }} as const;"
                    ),
                    format!(
                        "part: {{ {unnamed}, payload: \"text\", scalar: \"number\", {text} }}, limit: 67108864 }},"
                    ),
                ]
            ),
            Vec::<&str>::new(),
            "{stream_handler}"
        );
        assert_eq!(
            diagnostics
                .iter()
                .map(|diagnostic| diagnostic.code)
                .collect::<Vec<_>>(),
            ["OASTS5122", "OASTS5209"],
            "{diagnostics:#?}"
        );
    }

    /// An OpenAPI 3.1 typeless set listing a value of every JSON type, named by its property, admits only the values it lists, so it carries the descriptors of the same set without `null` on the client's request and response and on the handler's request, with no `contentType`, under `text/plain`, under `image/png` and under `text/plain, image/png`: sent by its value with the scalar of its text forms where it used to be plain text, and typed by its values under `image/png` where it used to be a file.
    /// The handler's text-only decode under `image/png` drops the `null` the set lists, and a `{}` part declared `image/png`, which constrains nothing, stays an upload.
    #[test]
    fn an_openapi_3_1_typeless_set_listing_every_json_type_carries_the_descriptors_of_the_same_set_without_null()
     {
        let document = r#"
openapi: 3.1.0
info: { title: Every type parts, version: 1.0.0 }
paths:
  /upload:
    post:
      operationId: upload
      requestBody:
        required: true
        content:
          multipart/form-data: &parts
            schema:
              type: object
              properties:
                anyPng: {}
                everyNone: { enum: [null, true, 1, x, [], {}] }
                twinNone: { enum: [true, 1, x, [], {}] }
                everyText: { enum: [null, true, 1, x, [], {}] }
                twinText: { enum: [true, 1, x, [], {}] }
                everyPng: { enum: [null, true, 1, x, [], {}] }
                twinPng: { enum: [true, 1, x, [], {}] }
                everyListed: { enum: [null, true, 1, x, [], {}] }
                twinListed: { enum: [true, 1, x, [], {}] }
            encoding:
              anyPng: { contentType: image/png }
              everyText: { contentType: text/plain }
              twinText: { contentType: text/plain }
              everyPng: { contentType: image/png }
              twinPng: { contentType: image/png }
              everyListed: { contentType: "text/plain, image/png" }
              twinListed: { contentType: "text/plain, image/png" }
      responses:
        "200":
          description: ok
          content:
            multipart/form-data: *parts
"#;
        let (files, diagnostics) = generate_with_diagnostics(document, CLIENT_AND_MSW_CONFIG);
        assert_eq!(
            diagnostics
                .iter()
                .map(|diagnostic| (diagnostic.code, diagnostic.json_pointer.as_deref()))
                .collect::<Vec<_>>(),
            std::iter::once((
                "OASTS2201",
                Some("/paths/~1upload/post/responses/200/content/multipart~1form-data/encoding")
            ))
            .chain(
                ["everyListed", "everyText", "twinListed", "twinText"]
                    .map(|name| format!(
                        "/paths/~1upload/post/requestBody/content/multipart~1form-data/encoding/{name}"
                    ))
                    .iter()
                    .map(|pointer| ("OASTS5122", Some(pointer.as_str())))
                    .collect::<Vec<_>>()
            )
            .collect::<Vec<_>>(),
            "{diagnostics:#?}"
        );
        let by_value =
            "contentType: { kind: \"by-value\", text: \"text/plain\", json: \"application/json\" }";
        let png = "contentType: { kind: \"fixed\", value: \"image/png\" }";
        let listed = "contentType: { kind: \"selected\", admitted: [\"text/plain\", \"image/png\", \"application/json\"] }, payloads: [\"text\", \"text\", \"json\"]";
        let upload = format!("payload: \"binary\", {png}, filename: true");
        let client = generated(&files, "client/operations/upload.ts");
        let sent = |name: &str, wrapper: bool, content: &str| {
            format!(
                "    {{ name: \"{name}\", required: false, repeated: false, wrapper: {wrapper}, {content} }},\n"
            )
        };
        let sent_by_value = format!("payload: \"text\", {by_value}, filename: false");
        let sent_png = format!("payload: \"text\", {png}, filename: false");
        let sent_listed = format!("payload: \"text\", {listed}, filename: false");
        let decoded_selected = |name: &str, admitted: &str, payloads: &str| {
            format!(
                "{{ name: \"{name}\", payload: \"selected\", admitted: [{admitted}], payloads: [{payloads}], scalar: \"number|boolean|string\", repeated: false }}"
            )
        };
        // Before OpenAPI 3.2 a response part's Encoding Object is not read, so every set decodes as one with no `contentType`.
        let decoded = [
            "everyNone",
            "twinNone",
            "everyText",
            "twinText",
            "everyPng",
            "twinPng",
            "everyListed",
            "twinListed",
        ]
        .map(|name| {
            decoded_selected(
                name,
                "\"text/plain\", \"application/json\"",
                "\"text\", \"json\"",
            )
        })
        .join(", ");
        assert_eq!(
            missing_from(
                client,
                &[
                    sent("anyPng", false, &upload),
                    sent("everyNone", false, &sent_by_value),
                    sent("twinNone", false, &sent_by_value),
                    sent("everyText", false, &sent_by_value),
                    sent("twinText", false, &sent_by_value),
                    sent("everyPng", false, &sent_png),
                    sent("twinPng", false, &sent_png),
                    sent("everyListed", true, &sent_listed),
                    sent("twinListed", true, &sent_listed),
                    "export type UploadInput = {\n  body: {\n    anyPng?: Blob | File;\n    everyNone?: null | true | 1 | \"x\" | [] | {};\n    twinNone?: true | 1 | \"x\" | [] | {};\n    everyText?: null | true | 1 | \"x\" | [] | {};\n    twinText?: true | 1 | \"x\" | [] | {};\n    everyPng?: null | true | 1 | \"x\" | [] | {};\n    twinPng?: true | 1 | \"x\" | [] | {};\n    everyListed?: { body: Exclude<null | true | 1 | \"x\" | [] | {}, object>; contentType: \"text/plain\" | \"image/png\" } | { body: null | true | 1 | \"x\" | [] | {}; contentType: \"application/json\" };\n    twinListed?: { body: Exclude<true | 1 | \"x\" | [] | {}, object>; contentType: \"text/plain\" | \"image/png\" } | { body: true | 1 | \"x\" | [] | {}; contentType: \"application/json\" };\n  };\n};\n".to_owned(),
                    format!(
                        "plan: {{ parts: [{{ name: \"anyPng\", payload: \"wire\", repeated: false }}, {decoded}], additional: {{ payload: \"wire\", repeated: false }} }}"
                    ),
                ]
            ),
            Vec::<&str>::new(),
            "{client}"
        );
        let handler = generated(&files, "msw/handlers/upload.ts");
        let received = |name: &str, content: &str| scalar_part_field(name, false, content);
        let received_by_value = format!(
            "payload: \"text\", scalar: \"number|boolean|string\", {by_value}, filename: false"
        );
        let received_listed = format!(
            "payload: \"text\", scalar: \"number|boolean|string\", {listed}, filename: false"
        );
        assert_eq!(
            missing_from(
                handler,
                &[
                    received("anyPng", &upload),
                    received("everyNone", &received_by_value),
                    received("twinNone", &received_by_value),
                    received("everyText", &received_by_value),
                    received("twinText", &received_by_value),
                    received("everyPng", &sent_png),
                    received("twinPng", &sent_png),
                    received("everyListed", &received_listed),
                    received("twinListed", &received_listed),
                    "  body: {\n    anyPng?: Uint8Array;\n    everyNone?: null | true | 1 | \"x\" | [] | {};\n    twinNone?: true | 1 | \"x\" | [] | {};\n    everyText?: null | true | 1 | \"x\" | [] | {};\n    twinText?: true | 1 | \"x\" | [] | {};\n    everyPng?: NonNullable<null | true | 1 | \"x\" | [] | {}>;\n    twinPng?: true | 1 | \"x\" | [] | {};\n    everyListed?: null | true | 1 | \"x\" | [] | {};\n    twinListed?: true | 1 | \"x\" | [] | {};\n  };\n  cookies".to_owned(),
                ]
            ),
            Vec::<&str>::new(),
            "{handler}"
        );
    }

    /// An OpenAPI 3.2 typeless set listing a value of every JSON type, sent by position or streamed by `itemSchema`, carries the descriptors of the same set without `null` on the client's request and response and on the handler's request, with no `contentType`, under `text/plain`, under `image/png` and under `text/plain, image/png`, and is typed by its values where it used to be a string or a file.
    /// A text-only decode under `image/png` drops the `null` the set lists, and a `{}` part declared `image/png` stays an upload.
    #[test]
    fn an_openapi_3_2_typeless_set_listing_every_json_type_by_position_or_streamed_carries_the_descriptors_of_the_same_set_without_null()
     {
        let document = r#"
openapi: 3.2.0
info: { title: Every type parts, version: 1.0.0 }
paths:
  /positional:
    post:
      operationId: positional
      requestBody:
        required: true
        content:
          multipart/mixed: &positional
            schema:
              type: array
              prefixItems:
                - { enum: [null, true, 1, x, [], {}] }
                - { enum: [true, 1, x, [], {}] }
                - { enum: [null, true, 1, x, [], {}] }
                - { enum: [true, 1, x, [], {}] }
                - { enum: [null, true, 1, x, [], {}] }
                - { enum: [true, 1, x, [], {}] }
                - { enum: [null, true, 1, x, [], {}] }
                - { enum: [true, 1, x, [], {}] }
                - {}
              items: false
            prefixEncoding:
              - {}
              - {}
              - { contentType: text/plain }
              - { contentType: text/plain }
              - { contentType: image/png }
              - { contentType: image/png }
              - { contentType: "text/plain, image/png" }
              - { contentType: "text/plain, image/png" }
              - { contentType: image/png }
      responses:
        "200":
          description: ok
          content:
            multipart/mixed: *positional
  /stream:
    post:
      operationId: stream
      requestBody:
        required: true
        content:
          multipart/mixed: &stream
            itemSchema: { enum: [null, true, 1, x, [], {}] }
      responses:
        "200":
          description: ok
          content:
            multipart/mixed: *stream
  /twin-stream:
    post:
      operationId: twinStream
      requestBody:
        required: true
        content:
          multipart/mixed: &twinStream
            itemSchema: { enum: [true, 1, x, [], {}] }
      responses:
        "200":
          description: ok
          content:
            multipart/mixed: *twinStream
"#;
        let (files, diagnostics) = generate_with_diagnostics(document, CLIENT_AND_MSW_CONFIG);
        assert_eq!(
            diagnostics
                .iter()
                .map(|diagnostic| (diagnostic.code, diagnostic.json_pointer.as_deref()))
                .collect::<Vec<_>>(),
            [2, 3, 6, 7]
                .map(|index| format!(
                    "/paths/~1positional/post/requestBody/content/multipart~1mixed/prefixEncoding/{index}"
                ))
                .iter()
                .map(|pointer| ("OASTS5122", Some(pointer.as_str())))
                .collect::<Vec<_>>(),
            "{diagnostics:#?}"
        );
        let unnamed = "naming: { kind: \"unnamed\" }";
        let by_value =
            "contentType: { kind: \"by-value\", text: \"text/plain\", json: \"application/json\" }";
        let png = "contentType: { kind: \"fixed\", value: \"image/png\" }";
        let listed = "contentType: { kind: \"selected\", admitted: [\"text/plain\", \"image/png\", \"application/json\"] }, payloads: [\"text\", \"text\", \"json\"]";
        let scalar = "scalar: \"number|boolean|string\"";
        let every = "null | true | 1 | \"x\" | [] | {}";
        let twin = "true | 1 | \"x\" | [] | {}";
        let sent_by_value =
            format!("      {{ {unnamed}, payload: \"text\", {by_value}, wrapper: false }},\n");
        let sent_png =
            format!("      {{ {unnamed}, payload: \"text\", {png}, wrapper: false }},\n");
        let sent_listed =
            format!("      {{ {unnamed}, payload: \"text\", {listed}, wrapper: true }},\n");
        let decoded_selected = format!(
            "{{ {unnamed}, payload: \"selected\", admitted: [\"text/plain\", \"application/json\"], payloads: [\"text\", \"json\"], {scalar} }}"
        );
        let decoded_listed = format!(
            "{{ {unnamed}, payload: \"selected\", admitted: [\"text/plain\", \"image/png\", \"application/json\"], payloads: [\"text\", \"text\", \"json\"], {scalar} }}"
        );
        let decoded_png = format!("{{ {unnamed}, payload: \"text\" }}");
        let positional = generated(&files, "client/operations/positional.ts");
        assert_eq!(
            missing_from(
                positional,
                &[
                    format!(
                        "    prefix: [\n{sent_by_value}{sent_by_value}{sent_by_value}{sent_by_value}{sent_png}{sent_png}{sent_listed}{sent_listed}      {{ {unnamed}, payload: \"binary\", {png}, wrapper: false }},\n"
                    ),
                    format!(
                        "  body: [NonNullable<{every}>, {twin}, NonNullable<{every}>, {twin}, NonNullable<{every}>, {twin}, {{ body: Exclude<NonNullable<{every}>, object>; contentType: \"text/plain\" | \"image/png\" }} | {{ body: NonNullable<{every}>; contentType: \"application/json\" }}, {{ body: Exclude<{twin}, object>; contentType: \"text/plain\" | \"image/png\" }} | {{ body: {twin}; contentType: \"application/json\" }}, Blob | File];\n"
                    ),
                    format!(
                        "plan: {{ prefix: [{decoded_selected}, {decoded_selected}, {decoded_selected}, {decoded_selected}, {decoded_png}, {decoded_png}, {decoded_listed}, {decoded_listed}, {{ {unnamed}, payload: \"binary\" }}], rest: null, required: 9 }}"
                    ),
                    format!(
                        "data: [{every}, {twin}, {every}, {twin}, NonNullable<{every}>, {twin}, {every}, {twin}, Uint8Array]; meta"
                    ),
                ]
            ),
            Vec::<&str>::new(),
            "{positional}"
        );
        let received_by_value = format!("{{ {unnamed}, payload: \"text\", {scalar}, {by_value} }}");
        let received_png = format!("{{ {unnamed}, payload: \"text\", {png} }}");
        let received_listed = format!("{{ {unnamed}, payload: \"text\", {scalar}, {listed} }}");
        let positional_handler = generated(&files, "msw/handlers/positional.ts");
        assert_eq!(
            missing_from(
                positional_handler,
                &[
                    format!(
                        "parts: {{ prefix: [{received_by_value}, {received_by_value}, {received_by_value}, {received_by_value}, {received_png}, {received_png}, {received_listed}, {received_listed}, {{ {unnamed}, payload: \"binary\", {png} }}], rest: null, closed: true, required: 9 }} }},"
                    ),
                    format!(
                        "  body: [{every}, {twin}, {every}, {twin}, NonNullable<{every}>, {twin}, {every}, {twin}, Uint8Array];\n"
                    ),
                ]
            ),
            Vec::<&str>::new(),
            "{positional_handler}"
        );
        for (operation, item) in [
            ("stream", format!("NonNullable<{every}>")),
            ("twinstream", twin.to_owned()),
        ] {
            let stream = generated(&files, &format!("client/operations/{operation}.ts"));
            assert_eq!(
                missing_from(
                    stream,
                    &[
                        format!("  body: AsyncIterable<{item}> | Iterable<{item}>;\n"),
                        format!(
                            "body: multipartStreamBody(\"multipart/mixed\", {{ {unnamed}, payload: \"text\", {by_value}, wrapper: false }}, encodeMultipartStream),"
                        ),
                        format!("plan: {{ slot: {decoded_selected}, limit: 67108864 }}"),
                    ]
                ),
                Vec::<&str>::new(),
                "{stream}"
            );
            let stream_handler = generated(&files, &format!("msw/handlers/{operation}.ts"));
            assert_eq!(
                missing_from(
                    stream_handler,
                    &[format!("part: {received_by_value}, limit: 67108864 }},")]
                ),
                Vec::<&str>::new(),
                "{stream_handler}"
            );
        }
    }

    /// A typeless `enum` of strings carrying `contentEncoding` is the already-encoded string a `type: string` one is, so the client sends it and the handler decodes it under `application/octet-stream` as a text payload, by name in OpenAPI 3.1 and by position and streamed in 3.2, where it used to be `text/plain`.
    /// A typeless number set carrying `contentEncoding` stays `text/plain` with its scalar, as a typed integer does.
    #[test]
    fn a_typeless_string_set_with_content_encoding_carries_the_encoded_string_media_of_its_typed_twin()
     {
        let by_name = r#"
openapi: 3.1.0
info: { title: Encoded typeless parts, version: 1.0.0 }
paths:
  /upload:
    post:
      operationId: upload
      requestBody:
        required: true
        content:
          multipart/form-data:
            schema:
              type: object
              properties:
                typelessString: { enum: [aGk=], contentEncoding: base64 }
                typedString: { type: string, enum: [aGk=], contentEncoding: base64 }
                typelessNumber: { enum: [1, 2], contentEncoding: base64 }
                typedInteger: { type: integer, enum: [1, 2], contentEncoding: base64 }
      responses: { "204": { description: ok } }
"#;
        let encoded = "payload: \"text\", contentType: { kind: \"fixed\", value: \"application/octet-stream\" }";
        let text = "contentType: { kind: \"fixed\", value: \"text/plain\" }";
        let (files, diagnostics) = generate_with_diagnostics(by_name, CLIENT_AND_MSW_CONFIG);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let sent = |name: &str, content: &str| {
            format!(
                "    {{ name: \"{name}\", required: false, repeated: false, wrapper: false, {content}, filename: false }},\n"
            )
        };
        let client = generated(&files, "client/operations/upload.ts");
        let sent_text = format!("payload: \"text\", {text}");
        assert_eq!(
            missing_from(
                client,
                &[
                    sent("typelessString", encoded),
                    sent("typedString", encoded),
                    sent("typelessNumber", &sent_text),
                    sent("typedInteger", &sent_text),
                ]
            ),
            Vec::<&str>::new(),
            "{client}"
        );
        let handler = generated(&files, "msw/handlers/upload.ts");
        let received_encoded = format!("{encoded}, filename: false");
        let received_number =
            format!("payload: \"text\", scalar: \"number\", {text}, filename: false");
        assert_eq!(
            missing_from(
                handler,
                &[
                    scalar_part_field("typelessString", false, &received_encoded),
                    scalar_part_field("typedString", false, &received_encoded),
                    scalar_part_field("typelessNumber", false, &received_number),
                    scalar_part_field("typedInteger", false, &received_number),
                ]
            ),
            Vec::<&str>::new(),
            "{handler}"
        );
        let by_position = r#"
openapi: 3.2.0
info: { title: Encoded typeless parts, version: 1.0.0 }
paths:
  /positional:
    post:
      operationId: positional
      requestBody:
        required: true
        content:
          multipart/mixed:
            schema:
              type: array
              prefixItems:
                - { enum: [aGk=], contentEncoding: base64 }
                - { type: string, enum: [aGk=], contentEncoding: base64 }
                - { enum: [1, 2], contentEncoding: base64 }
                - { type: integer, enum: [1, 2], contentEncoding: base64 }
              items: false
      responses: { "204": { description: ok } }
  /stream:
    post:
      operationId: stream
      requestBody:
        required: true
        content:
          multipart/mixed:
            itemSchema: { enum: [aGk=], contentEncoding: base64 }
      responses: { "204": { description: ok } }
  /typed-stream:
    post:
      operationId: typedStream
      requestBody:
        required: true
        content:
          multipart/mixed:
            itemSchema: { type: string, enum: [aGk=], contentEncoding: base64 }
      responses: { "204": { description: ok } }
"#;
        let (files, diagnostics) = generate_with_diagnostics(by_position, CLIENT_AND_MSW_CONFIG);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let unnamed = "naming: { kind: \"unnamed\" }";
        let positional = generated(&files, "client/operations/positional.ts");
        let sent_encoded = format!("      {{ {unnamed}, {encoded}, wrapper: false }},\n");
        let sent_number =
            format!("      {{ {unnamed}, payload: \"text\", {text}, wrapper: false }},\n");
        assert_eq!(
            missing_from(
                positional,
                &[format!(
                    "    prefix: [\n{sent_encoded}{sent_encoded}{sent_number}{sent_number}    ],\n"
                )]
            ),
            Vec::<&str>::new(),
            "{positional}"
        );
        let received_encoded = format!("{{ {unnamed}, {encoded} }}");
        let received_number =
            format!("{{ {unnamed}, payload: \"text\", scalar: \"number\", {text} }}");
        let positional_handler = generated(&files, "msw/handlers/positional.ts");
        assert_eq!(
            missing_from(
                positional_handler,
                &[format!(
                    "parts: {{ prefix: [{received_encoded}, {received_encoded}, {received_number}, {received_number}], rest: null, closed: true, required: 4 }} }},"
                )]
            ),
            Vec::<&str>::new(),
            "{positional_handler}"
        );
        for operation in ["stream", "typedstream"] {
            let stream = generated(&files, &format!("client/operations/{operation}.ts"));
            assert_eq!(
                missing_from(
                    stream,
                    &[format!(
                        "body: multipartStreamBody(\"multipart/mixed\", {{ {unnamed}, {encoded}, wrapper: false }}, encodeMultipartStream),"
                    )]
                ),
                Vec::<&str>::new(),
                "{stream}"
            );
            let stream_handler = generated(&files, &format!("msw/handlers/{operation}.ts"));
            assert_eq!(
                missing_from(
                    stream_handler,
                    &[format!("part: {received_encoded}, limit: 67108864 }},")]
                ),
                Vec::<&str>::new(),
                "{stream_handler}"
            );
        }
    }

    /// A typeless `enum` listing only objects is planned as a typed part admitting only objects or arrays, under every media it declares: sent and decoded as JSON.
    /// A `text/plain` it declares alone is reported and sent as `application/json`, and one listed beside another media type is reported and dropped.
    #[test]
    fn a_typeless_enum_part_listing_only_objects_is_planned_as_a_typed_object_part_under_every_declared_media()
     {
        let document = r#"
openapi: 3.2.0
info: { title: Typeless enum parts, version: 1.0.0 }
paths:
  /send:
    post:
      operationId: sendParts
      requestBody:
        required: true
        content:
          multipart/form-data:
            schema:
              type: object
              properties:
                choice: { $ref: '#/components/schemas/Choice' }
                text: { $ref: '#/components/schemas/Choice' }
                listed: { $ref: '#/components/schemas/Choice' }
                union: { $ref: '#/components/schemas/Union' }
                unionText: { $ref: '#/components/schemas/Union' }
                unionListed: { $ref: '#/components/schemas/Union' }
            encoding:
              choice: { contentType: image/png }
              text: { contentType: text/plain }
              listed: { contentType: "text/plain, image/png" }
              union: { contentType: image/png }
              unionText: { contentType: text/plain }
              unionListed: { contentType: "text/plain, image/png" }
      responses: { "204": { description: ok } }
  /upload:
    post:
      operationId: uploadParts
      requestBody:
        required: true
        content:
          multipart/mixed:
            itemSchema: { $ref: '#/components/schemas/Choice' }
            itemEncoding: { contentType: image/png }
      responses: { "204": { description: ok } }
  /upload-text:
    post:
      operationId: uploadText
      requestBody:
        required: true
        content:
          multipart/mixed:
            itemSchema: { $ref: '#/components/schemas/Choice' }
            itemEncoding: { contentType: text/plain }
      responses: { "204": { description: ok } }
  /stream:
    get:
      operationId: streamParts
      responses:
        "200":
          description: ok
          content:
            multipart/mixed:
              itemSchema: { $ref: '#/components/schemas/Choice' }
              itemEncoding: { contentType: image/png }
  /stream-text:
    get:
      operationId: streamText
      responses:
        "200":
          description: ok
          content:
            multipart/mixed:
              itemSchema: { $ref: '#/components/schemas/Choice' }
              itemEncoding: { contentType: text/plain }
components:
  schemas:
    Choice: { enum: [{ a: 1 }, { a: 2 }] }
    Obj: { type: object, properties: { a: { type: integer } } }
    Union: { anyOf: [{ $ref: '#/components/schemas/Obj' }, { type: array, items: { type: integer } }] }
"#;
        let (files, diagnostics) = generate_with_diagnostics(document, CLIENT_AND_MSW_CONFIG);
        let dropped = |label: &str| {
            (
                "OASTS5122",
                format!(
                    "multipart request part {label} lists \"text/plain\" in its contentType, but its schema admits only objects or arrays, which have no text form, so that media type is dropped"
                ),
            )
        };
        let sent_as_json = |label: &str| {
            (
                "OASTS5122",
                format!(
                    "multipart request part {label} declares contentType \"text/plain\", but its schema admits only objects or arrays, which have no text form, so the part is sent as application/json instead"
                ),
            )
        };
        assert_eq!(
            diagnostics
                .iter()
                .map(|diagnostic| (diagnostic.code, diagnostic.message.clone()))
                .collect::<Vec<_>>(),
            [
                (
                    "OASTS5114",
                    "multipart response part streamed by itemSchema declares contentType \"text/plain\", but its schema admits no string, so the part decodes as json instead".to_owned()
                ),
                dropped("'listed'"),
                sent_as_json("'text'"),
                dropped("'unionListed'"),
                sent_as_json("'unionText'"),
                sent_as_json("streamed by itemSchema"),
            ],
            "{diagnostics:#?}"
        );
        let sender = generated(&files, "client/operations/sendparts.ts");
        let sent = |name: &str, media: &str| {
            format!(
                "    {{ name: \"{name}\", required: false, repeated: false, wrapper: false, payload: \"json\", contentType: {{ kind: \"fixed\", value: \"{media}\" }}, filename: false }},\n"
            )
        };
        for expected in [
            sent("choice", "image/png"),
            sent("text", "application/json"),
            sent("listed", "image/png"),
            sent("union", "image/png"),
            sent("unionText", "application/json"),
            sent("unionListed", "image/png"),
        ] {
            assert!(sender.contains(&expected), "{expected}\n{sender}");
        }
        let decoder = generated(&files, "msw/handlers/sendparts.ts");
        let decoded = |name: &str, content_type: &str| {
            format!(
                "{{ name: \"{name}\", required: false, sourcePointer: {{ logicalSourceId: \"workspace/openapi.yaml\", jsonPointer: \"/paths/~1send/post/requestBody/content/multipart~1form-data/schema/properties/{name}\" }}, repeated: false, payload: \"json\", contentType: {content_type}, filename: false }},"
            )
        };
        let fixed_png = "{ kind: \"fixed\", value: \"image/png\" }";
        let json_or_text = "{ kind: \"selected\", admitted: [\"application/json\", \"text/plain\"] }, payloads: [\"json\", \"json\"]";
        let png_or_text = "{ kind: \"selected\", admitted: [\"image/png\", \"text/plain\"] }, payloads: [\"json\", \"json\"]";
        for expected in [
            decoded("choice", fixed_png),
            decoded("text", json_or_text),
            decoded("listed", png_or_text),
            decoded("union", fixed_png),
            decoded("unionText", json_or_text),
            decoded("unionListed", png_or_text),
        ] {
            assert!(decoder.contains(&expected), "{expected}\n{decoder}");
        }
        for (operation, media, admitted) in [
            (
                "uploadparts",
                "image/png",
                "{ kind: \"fixed\", value: \"image/png\" }",
            ),
            ("uploadtext", "application/json", json_or_text),
        ] {
            let upload = generated(&files, &format!("client/operations/{operation}.ts"));
            let expected = format!(
                "body: multipartStreamBody(\"multipart/mixed\", {{ naming: {{ kind: \"unnamed\" }}, payload: \"json\", contentType: {{ kind: \"fixed\", value: \"{media}\" }}, wrapper: false }}, encodeMultipartStream),"
            );
            assert!(upload.contains(&expected), "{expected}\n{upload}");
            let upload_decoder = generated(&files, &format!("msw/handlers/{operation}.ts"));
            let expected = format!(
                "part: {{ naming: {{ kind: \"unnamed\" }}, payload: \"json\", contentType: {admitted} }}, limit: 67108864 }},"
            );
            assert!(
                upload_decoder.contains(&expected),
                "{expected}\n{upload_decoder}"
            );
        }
        for (operation, media) in [
            ("streamparts", "image/png"),
            ("streamtext", "application/json"),
        ] {
            let stream = generated(&files, &format!("msw/handlers/{operation}.ts"));
            let expected = format!(
                "part: {{ naming: {{ kind: \"unnamed\" }}, payload: \"json\", contentType: {{ kind: \"fixed\", value: \"{media}\" }}, wrapper: false }} }} }} as const;"
            );
            assert!(stream.contains(&expected), "{expected}\n{stream}");
            let reader = generated(&files, &format!("client/operations/{operation}.ts"));
            let expected = "plan: { slot: { naming: { kind: \"unnamed\" }, payload: \"json\" }, limit: 67108864 }";
            assert!(reader.contains(expected), "{expected}\n{reader}");
        }
    }

    #[test]
    fn a_part_admitting_a_scalar_and_an_object_is_decoded_and_streamed_by_its_value() {
        let document = r#"
openapi: 3.2.0
info: { title: By-value parts, version: 1.0.0 }
paths:
  /send:
    post:
      operationId: sendParts
      requestBody:
        required: true
        content:
          multipart/form-data:
            schema:
              type: object
              properties:
                mixed: { anyOf: [{ type: integer }, { $ref: '#/components/schemas/Obj' }] }
                csv: { anyOf: [{ type: boolean }, { type: array, items: { type: integer } }] }
                list: { type: array, items: { anyOf: [{ type: integer }, { $ref: '#/components/schemas/Obj' }] } }
            encoding:
              csv: { contentType: text/csv }
      responses: { "204": { description: ok } }
  /stream:
    get:
      operationId: streamParts
      responses:
        "200":
          description: ok
          content:
            multipart/mixed:
              itemSchema: { anyOf: [{ type: integer }, { $ref: '#/components/schemas/Obj' }] }
components:
  schemas:
    Obj: { type: object, properties: { a: { type: integer } } }
"#;
        let files = generate(document, MSW_CONFIG);
        let send = generated(&files, "msw/handlers/sendparts.ts");
        let pointer = |name: &str| {
            format!(
                "sourcePointer: {{ logicalSourceId: \"workspace/openapi.yaml\", jsonPointer: \"/paths/~1send/post/requestBody/content/multipart~1form-data/schema/properties/{name}\" }}"
            )
        };
        let by_value = |text: &str| {
            format!(
                "contentType: {{ kind: \"by-value\", text: \"{text}\", json: \"application/json\" }}"
            )
        };
        for expected in [
            format!("{{ name: \"mixed\", required: false, {}, repeated: false, payload: \"text\", scalar: \"number\", {}, filename: false }},", pointer("mixed"), by_value("text/plain")),
            format!("{{ name: \"csv\", required: false, {}, repeated: false, payload: \"text\", scalar: \"boolean\", {}, filename: false }},", pointer("csv"), by_value("text/csv")),
            format!("{{ name: \"list\", required: false, {}, repeated: true, payload: \"text\", scalar: \"number\", {}, filename: false }},", pointer("list"), by_value("text/plain")),
            "    mixed?: number | Obj;\n    csv?: boolean | number[];\n    list?: (number | Obj)[];\n".to_owned(),
        ] {
            assert!(send.contains(&expected), "{expected}\n{send}");
        }
        let stream = generated(&files, "msw/handlers/streamparts.ts");
        for expected in [
            "type StreamPartsResponseBody = SendableBody<AsyncIterable<number | Obj> | Iterable<number | Obj>>;",
            "part: { naming: { kind: \"unnamed\" }, payload: \"text\", contentType: { kind: \"by-value\", text: \"text/plain\", json: \"application/json\" }, wrapper: false }",
        ] {
            assert!(stream.contains(expected), "{expected}\n{stream}");
        }
    }

    #[test]
    fn scalar_part_kinds_name_the_scalars_a_request_part_admits() {
        let document = r#"
openapi: 3.1.0
info: { title: Scalar parts, version: 1.0.0 }
paths:
  /upload:
    post:
      operationId: upload
      requestBody:
        required: true
        content:
          multipart/form-data:
            schema:
              type: object
              properties:
                count: { type: integer }
                ratio: { type: number }
                flag: { type: boolean }
                referenced: { $ref: '#/components/schemas/Count' }
                conjoined: { allOf: [{ type: number }, { type: integer }] }
                level: { type: integer, enum: [1, 2] }
                "on": { type: boolean, const: true }
                maybe: { type: [integer, "null"] }
                either: { type: [number, boolean] }
                oneOfEither: { oneOf: [{ type: integer }, { type: boolean }] }
                counts: { type: array, items: { type: integer } }
                label: { type: string }
                mixed: { type: [integer, string] }
                meta: { type: object, properties: { a: { type: integer } } }
                file: { type: string, format: binary }
                picked: { type: integer }
                json: { type: integer }
                styled: { type: boolean }
            encoding:
              picked: { contentType: 'application/json, text/plain' }
              json: { contentType: application/json }
              styled: { style: form, contentType: application/json }
              file: { contentType: image/png }
      responses: { "204": { description: ok } }
components:
  schemas:
    Count: { type: integer }
"#;
        let files = generate(document, MSW_CONFIG);
        let handler = generated(&files, "msw/handlers/upload.ts");
        let text = "contentType: { kind: \"fixed\", value: \"text/plain\" }, filename: false";
        for (name, repeated, content) in [
            ("count", false, format!("payload: \"text\", scalar: \"number\", {text}")),
            ("ratio", false, format!("payload: \"text\", scalar: \"number\", {text}")),
            ("flag", false, format!("payload: \"text\", scalar: \"boolean\", {text}")),
            ("conjoined", false, format!("payload: \"text\", scalar: \"number\", {text}")),
            ("level", false, format!("payload: \"text\", scalar: \"number\", {text}")),
            ("on", false, format!("payload: \"text\", scalar: \"boolean\", {text}")),
            ("maybe", false, format!("payload: \"text\", scalar: \"number\", {text}")),
            ("either", false, format!("payload: \"text\", scalar: \"number|boolean\", {text}")),
            ("oneOfEither", false, format!("payload: \"text\", scalar: \"number|boolean\", {text}")),
            ("counts", true, format!("payload: \"text\", scalar: \"number\", {text}")),
            ("label", false, format!("payload: \"text\", {text}")),
            ("mixed", false, format!("payload: \"text\", {text}")),
            ("meta", false, "payload: \"json\", contentType: { kind: \"fixed\", value: \"application/json\" }, filename: false".to_owned()),
            ("file", false, "payload: \"binary\", contentType: { kind: \"fixed\", value: \"image/png\" }, filename: true".to_owned()),
            ("picked", false, "payload: \"json\", scalar: \"number\", contentType: { kind: \"selected\", admitted: [\"application/json\", \"text/plain\"] }, payloads: [\"json\", \"text\"], filename: false".to_owned()),
            ("json", false, "payload: \"json\", contentType: { kind: \"fixed\", value: \"application/json\" }, filename: false".to_owned()),
            ("styled", false, "payload: \"text\", scalar: \"boolean\", contentType: { kind: \"none\" }, filename: false".to_owned()),
        ] {
            let descriptor = scalar_part_field(name, repeated, &content);
            assert!(handler.contains(&descriptor), "{descriptor}\n{handler}");
        }
        // A `$ref` part is described from the reference site.
        assert!(
            handler.contains("/schema/properties/referenced\" }, repeated: false, payload: \"text\", scalar: \"number\", contentType: { kind: \"fixed\", value: \"text/plain\" }, filename: false },"),
            "{handler}"
        );
        // A converted part still has its schema's type, without `null`, which a text part never decodes to.
        assert!(
            handler.contains("    count?: number;\n    ratio?: number;\n    flag?: boolean;\n"),
            "{handler}"
        );
        assert!(
            handler.contains(
                "    maybe?: NonNullable<number | null>;\n    either?: number | boolean;\n"
            ),
            "{handler}"
        );
    }

    #[test]
    fn scalar_part_kinds_follow_openapi_3_0_nullable_on_a_request_part() {
        let document = r#"
openapi: 3.0.3
info: { title: Scalar parts, version: 1.0.0 }
paths:
  /upload:
    post:
      operationId: upload
      requestBody:
        required: true
        content:
          multipart/form-data:
            schema:
              type: object
              properties:
                maybe: { type: number, nullable: true }
                file: { type: string, format: binary }
      responses: { "204": { description: ok } }
"#;
        let files = generate(document, MSW_CONFIG);
        let handler = generated(&files, "msw/handlers/upload.ts");
        for (name, content) in [
            (
                "maybe",
                "payload: \"text\", scalar: \"number\", contentType: { kind: \"fixed\", value: \"text/plain\" }, filename: false",
            ),
            (
                "file",
                "payload: \"binary\", contentType: { kind: \"fixed\", value: \"application/octet-stream\" }, filename: true",
            ),
        ] {
            let descriptor = scalar_part_field(name, false, content);
            assert!(handler.contains(&descriptor), "{descriptor}\n{handler}");
        }
    }

    #[test]
    fn scalar_part_kinds_reach_openapi_3_2_request_parts_by_position_and_streamed_but_not_streamed_responses()
     {
        let document = r#"
openapi: 3.2.0
info: { title: Scalar parts, version: 1.0.0 }
paths:
  /upload:
    post:
      operationId: upload
      requestBody:
        required: true
        content:
          multipart/mixed:
            schema:
              type: array
              prefixItems: [{ type: integer }, { type: string }]
              items: { type: boolean }
      responses: { "204": { description: ok } }
  /stream:
    post:
      operationId: stream
      requestBody:
        required: true
        content:
          multipart/mixed:
            itemSchema: { type: number }
            itemEncoding:
              headers:
                X-Id: { schema: { type: string } }
      responses:
        "200":
          description: ok
          content:
            multipart/mixed:
              itemSchema: { type: boolean }
              itemEncoding:
                headers:
                  X-Id: { schema: { type: string } }
"#;
        let (files, diagnostics) = generate_with_diagnostics(document, MSW_CONFIG);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let upload = generated(&files, "msw/handlers/upload.ts");
        assert!(
            upload.contains(
                "parts: { prefix: [{ naming: { kind: \"unnamed\" }, payload: \"text\", scalar: \"number\", contentType: { kind: \"fixed\", value: \"text/plain\" } }, { naming: { kind: \"unnamed\" }, payload: \"text\", contentType: { kind: \"fixed\", value: \"text/plain\" } }], rest: { naming: { kind: \"unnamed\" }, payload: \"text\", scalar: \"boolean\", contentType: { kind: \"fixed\", value: \"text/plain\" } }, closed: false, required: 2 } },"
            ),
            "{upload}"
        );
        let stream = generated(&files, "msw/handlers/stream.ts");
        assert!(
            stream.contains(
                "part: { naming: { kind: \"unnamed\" }, payload: \"text\", scalar: \"number\", contentType: { kind: \"fixed\", value: \"text/plain\" }, headers: [{ name: \"X-Id\", required: false }] }, limit: 67108864 },"
            ),
            "{stream}"
        );
        // The kernel frames each part of the streamed response from the same descriptor the client sends a part by, which names no scalar, since a part is written from its value whatever its kind.
        assert!(
            stream.contains(
                "const responsePayloads = { [\"multipart/mixed\"]: { kind: \"multipart-stream\", media: \"multipart/mixed\", part: { naming: { kind: \"unnamed\" }, payload: \"text\", contentType: { kind: \"fixed\", value: \"text/plain\" }, wrapper: true, headers: [{ name: \"X-Id\", required: false }] } } } as const;"
            ),
            "{stream}"
        );
    }

    #[test]
    fn scalar_part_kinds_reach_the_parts_of_an_openapi_3_2_nested_part() {
        let document = r#"
openapi: 3.2.0
info: { title: Scalar parts, version: 1.0.0 }
paths:
  /nest:
    post:
      operationId: nest
      requestBody:
        required: true
        content:
          multipart/form-data: &nest
            schema:
              type: object
              properties:
                inner:
                  type: object
                  properties:
                    count: { type: integer }
                    flag: { type: boolean }
                innerPos:
                  type: array
                  prefixItems: [{ type: integer }]
            encoding:
              inner:
                contentType: multipart/form-data
                encoding:
                  count: { contentType: text/plain }
              innerPos:
                contentType: multipart/mixed
                prefixEncoding: [{ contentType: text/plain }]
      responses:
        "200":
          description: ok
          content:
            multipart/form-data: *nest
"#;
        let files = generate(document, MSW_CONFIG);
        let handler = generated(&files, "msw/handlers/nest.ts");
        let pointer = "/paths/~1nest/post/requestBody/content/multipart~1form-data/schema/properties/inner/properties";
        assert!(
            handler.contains(&format!(
                "nested: [{{ name: \"count\", required: false, sourcePointer: {{ logicalSourceId: \"workspace/openapi.yaml\", jsonPointer: \"{pointer}/count\" }}, repeated: false, payload: \"text\", scalar: \"number\", contentType: {{ kind: \"fixed\", value: \"text/plain\" }}, filename: false }}, {{ name: \"flag\", required: false, sourcePointer: {{ logicalSourceId: \"workspace/openapi.yaml\", jsonPointer: \"{pointer}/flag\" }}, repeated: false, payload: \"text\", scalar: \"boolean\", contentType: {{ kind: \"fixed\", value: \"text/plain\" }}, filename: false }}]"
            )),
            "{handler}"
        );
        assert!(
            handler.contains("nested: { prefix: [{ naming: { kind: \"unnamed\" }, payload: \"text\", scalar: \"number\", contentType: { kind: \"fixed\", value: \"text/plain\" } }], rest: null, closed: true, required: 1 }"),
            "{handler}"
        );
    }

    /// A request part admitting a number beside only a closed set of strings names the kind and the literals that spell a number or `null`, which the decoder keeps as strings, while one beside an open string keeps its plain text.
    #[test]
    fn closed_string_parts_name_their_scalar_and_literals_on_a_named_request_part() {
        let document = r#"
openapi: 3.1.0
info: { title: Closed string parts, version: 1.0.0 }
paths:
  /upload:
    post:
      operationId: upload
      requestBody:
        required: true
        content:
          multipart/form-data:
            schema:
              type: object
              properties:
                word: { anyOf: [{ type: number }, { type: string, enum: [auto] }] }
                spelled: { anyOf: [{ type: number }, { type: string, enum: ["5", auto, "true"] }] }
                open: { anyOf: [{ type: number }, { type: string }] }
      responses: { "204": { description: ok } }
"#;
        let files = generate(document, MSW_CONFIG);
        let handler = generated(&files, "msw/handlers/upload.ts");
        let text = "contentType: { kind: \"fixed\", value: \"text/plain\" }, filename: false";
        for (name, content) in [
            (
                "word",
                format!("payload: \"text\", scalar: \"number|string\", {text}"),
            ),
            (
                "spelled",
                format!("payload: \"text\", scalar: \"number|string\", literals: [\"5\"], {text}"),
            ),
            ("open", format!("payload: \"text\", {text}")),
        ] {
            let descriptor = scalar_part_field(name, false, &content);
            assert!(handler.contains(&descriptor), "{descriptor}\n{handler}");
        }
    }

    #[test]
    fn closed_string_parts_reach_openapi_3_2_request_parts_by_position_and_streamed() {
        let document = r#"
openapi: 3.2.0
info: { title: Closed string parts, version: 1.0.0 }
paths:
  /upload:
    post:
      operationId: upload
      requestBody:
        required: true
        content:
          multipart/mixed:
            schema:
              type: array
              prefixItems: [{ $ref: '#/components/schemas/Level' }]
              items: false
      responses: { "204": { description: ok } }
  /stream:
    post:
      operationId: stream
      requestBody:
        required: true
        content:
          multipart/mixed:
            itemSchema: { $ref: '#/components/schemas/Level' }
      responses: { "204": { description: ok } }
components:
  schemas:
    Level: { anyOf: [{ type: number }, { type: string, enum: ["5", auto] }] }
"#;
        let (files, diagnostics) = generate_with_diagnostics(document, MSW_CONFIG);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let upload = generated(&files, "msw/handlers/upload.ts");
        assert!(
            upload.contains(
                "parts: { prefix: [{ naming: { kind: \"unnamed\" }, payload: \"text\", scalar: \"number|string\", literals: [\"5\"], contentType: { kind: \"fixed\", value: \"text/plain\" } }], rest: null, closed: true, required: 1 } },"
            ),
            "{upload}"
        );
        let stream = generated(&files, "msw/handlers/stream.ts");
        assert!(
            stream.contains(
                "part: { naming: { kind: \"unnamed\" }, payload: \"text\", scalar: \"number|string\", literals: [\"5\"], contentType: { kind: \"fixed\", value: \"text/plain\" } }, limit: 67108864 },"
            ),
            "{stream}"
        );
    }

    #[test]
    fn closed_string_parts_reach_the_parts_of_an_openapi_3_2_nested_part() {
        let document = r#"
openapi: 3.2.0
info: { title: Closed string parts, version: 1.0.0 }
paths:
  /nest:
    post:
      operationId: nest
      requestBody:
        required: true
        content:
          multipart/form-data:
            schema:
              type: object
              properties:
                inner:
                  type: object
                  properties:
                    level: { anyOf: [{ type: boolean }, { type: string, enum: ["true", "null", off] }] }
            encoding:
              inner:
                contentType: multipart/form-data
                encoding:
                  level: { contentType: text/plain }
      responses: { "204": { description: ok } }
"#;
        let files = generate(document, MSW_CONFIG);
        let handler = generated(&files, "msw/handlers/nest.ts");
        assert!(
            handler.contains("nested: [{ name: \"level\", required: false, sourcePointer: { logicalSourceId: \"workspace/openapi.yaml\", jsonPointer: \"/paths/~1nest/post/requestBody/content/multipart~1form-data/schema/properties/inner/properties/level\" }, repeated: false, payload: \"text\", scalar: \"boolean|string\", literals: [\"null\", \"true\"], contentType: { kind: \"fixed\", value: \"text/plain\" }, filename: false }]"),
            "{handler}"
        );
    }

    /// An OpenAPI 3.2 document whose request bodies carry text parts admitting `null`, by name, by position, streamed and nested, and a response streaming null-only parts.
    const NULLABLE_TEXT_PARTS: &str = r#"
openapi: 3.2.0
info: { title: Nullable text parts, version: 1.0.0 }
paths:
  /named:
    post:
      operationId: named
      requestBody:
        required: true
        content:
          multipart/form-data:
            schema:
              type: object
              properties:
                label: { type: [string, "null"] }
                level: { type: [integer, "null"] }
                gone: { type: "null" }
                nothing: false
                tags: { type: array, items: { type: [string, "null"] } }
                meta: { type: [object, "null"], properties: { a: { type: integer } } }
                picked: { type: [string, "null"] }
                either: { type: "null" }
                styled: { type: [boolean, "null"] }
            encoding:
              picked: { contentType: 'application/json, text/plain' }
              either: { contentType: 'application/json, text/plain' }
              styled: { style: form }
      responses: { "204": { description: ok } }
  /ordered:
    post:
      operationId: ordered
      requestBody:
        required: true
        content:
          multipart/mixed:
            schema:
              type: array
              prefixItems: [{ type: "null" }, { type: [string, "null"] }]
              items: { type: [integer, "null"] }
      responses: { "204": { description: ok } }
  /streamed:
    post:
      operationId: streamed
      requestBody:
        required: true
        content:
          multipart/mixed:
            itemSchema: { type: [string, "null"] }
      responses:
        "200":
          description: ok
          content:
            multipart/mixed:
              itemSchema: { type: "null" }
  /nested:
    post:
      operationId: nested
      requestBody:
        required: true
        content:
          multipart/form-data:
            schema:
              type: object
              properties:
                inner:
                  type: object
                  properties:
                    note: { type: [string, "null"] }
            encoding:
              inner:
                contentType: multipart/form-data
                encoding:
                  note: { contentType: text/plain }
      responses: { "204": { description: ok } }
"#;

    #[test]
    fn a_text_request_part_never_reaches_the_handler_as_null_in_any_shape() {
        let (files, diagnostics) = generate_with_diagnostics(NULLABLE_TEXT_PARTS, MSW_CONFIG);
        // The handler of `streamed` can send no part of its response, whose item admits only null.
        assert_eq!(
            diagnostics
                .iter()
                .map(|diagnostic| (diagnostic.code, diagnostic.json_pointer.as_deref()))
                .collect::<Vec<_>>(),
            [(
                CODE_EMPTY_RESPONSE_STREAM,
                Some("/paths/~1streamed/post/responses/200/content/multipart~1mixed")
            )]
        );
        let named = generated(&files, "msw/handlers/named.ts");
        // A nullable text part, styled or not, and each item of a repeated one decode without `null`; a part admitting only null or nothing converts no text; a JSON part, and a part listing a JSON media, keep `null`, which JSON parses.
        let named_body = "    label?: NonNullable<string | null>;\n    level?: NonNullable<number | null>;\n    gone?: NonNullable<null>;\n    nothing?: never;\n    tags?: NonNullable<string | null>[];\n    meta?: {\n      a?: number;\n    } | null;\n    picked?: string | null;\n    either?: null;\n    styled?: NonNullable<boolean | null>;\n";
        assert!(
            named.contains(&format!("  body: {{\n{named_body}  }};\n")),
            "{named}"
        );
        let field = |name: &str, content: &str| {
            format!(
                "{{ name: \"{name}\", required: false, sourcePointer: {{ logicalSourceId: \"workspace/openapi.yaml\", jsonPointer: \"/paths/~1named/post/requestBody/content/multipart~1form-data/schema/properties/{name}\" }}, repeated: false, {content} }},"
            )
        };
        for (name, content) in [
            (
                "label",
                "payload: \"text\", contentType: { kind: \"fixed\", value: \"text/plain\" }, filename: false",
            ),
            (
                "gone",
                "payload: \"text\", scalar: \"never\", contentType: { kind: \"fixed\", value: \"text/plain\" }, filename: false",
            ),
            (
                "nothing",
                "payload: \"text\", scalar: \"never\", contentType: { kind: \"fixed\", value: \"text/plain\" }, filename: false",
            ),
            (
                "either",
                "payload: \"json\", scalar: \"never\", contentType: { kind: \"selected\", admitted: [\"application/json\", \"text/plain\"] }, payloads: [\"json\", \"text\"], filename: false",
            ),
        ] {
            let descriptor = field(name, content);
            assert!(named.contains(&descriptor), "{descriptor}\n{named}");
        }
        let ordered_body =
            "[NonNullable<null>, NonNullable<string | null>, ...(NonNullable<number | null>)[]]";
        let ordered = generated(&files, "msw/handlers/ordered.ts");
        assert!(
            ordered.contains(&format!("  body: {ordered_body};\n")),
            "{ordered}"
        );
        assert!(
            ordered.contains("parts: { prefix: [{ naming: { kind: \"unnamed\" }, payload: \"text\", scalar: \"never\", contentType: { kind: \"fixed\", value: \"text/plain\" } }, { naming: { kind: \"unnamed\" }, payload: \"text\", contentType: { kind: \"fixed\", value: \"text/plain\" } }], rest: { naming: { kind: \"unnamed\" }, payload: \"text\", scalar: \"number\", contentType: { kind: \"fixed\", value: \"text/plain\" } }, closed: false, required: 2 }"),
            "{ordered}"
        );
        let streamed = generated(&files, "msw/handlers/streamed.ts");
        assert!(
            streamed.contains("  body: AsyncIterable<NonNullable<string | null>>;\n"),
            "{streamed}"
        );
        // A part the handler streams is written from its value, so its descriptor names no scalar, and what it sends keeps the type the send side gives it.
        assert!(
            streamed.contains("part: { naming: { kind: \"unnamed\" }, payload: \"text\", contentType: { kind: \"fixed\", value: \"text/plain\" }, wrapper: false } } } as const;"),
            "{streamed}"
        );
        assert!(
            streamed.contains(
                "body: AsyncIterable<NonNullable<null>> | Iterable<NonNullable<null>> };"
            ),
            "{streamed}"
        );
        let nested = generated(&files, "msw/handlers/nested.ts");
        assert!(
            nested.contains("    inner?: {\n      note?: NonNullable<string | null>;\n"),
            "{nested}"
        );
        let paths = generated(&files, "msw/paths.ts");
        for expected in [
            format!(
                "\"multipart/form-data\": {{\n{}",
                named_body
                    .replace("\n    ", "\n            ")
                    .replacen("    ", "            ", 1)
            ),
            format!("\"multipart/mixed\": {ordered_body};\n"),
            "\"multipart/mixed\": AsyncIterable<NonNullable<string | null>>;\n".to_owned(),
        ] {
            assert!(paths.contains(&expected), "{expected}\n{paths}");
        }
    }

    #[test]
    fn a_component_named_like_the_null_excluding_generic_is_aliased_where_a_request_part_drops_null()
     {
        let document = r#"
openapi: 3.2.0
info: { title: Shadowed generic, version: 1.0.0 }
paths:
  /pick:
    post:
      operationId: pick
      requestBody:
        required: true
        content:
          multipart/form-data:
            schema:
              type: object
              properties:
                choice: { $ref: '#/components/schemas/NonNullable' }
      responses: { "204": { description: ok } }
components:
  schemas:
    NonNullable: { type: [string, "null"], enum: [a, null] }
"#;
        let files = generate(document, MSW_CONFIG);
        let handler = generated(&files, "msw/handlers/pick.ts");
        let paths = generated(&files, "msw/paths.ts");
        for (module, import) in [
            (
                &handler,
                "import type { NonNullable as NonNullableBody } from \"../../types/components/nonnullable.js\";\n",
            ),
            (
                &paths,
                "import type { NonNullable as NonNullableBody } from \"../types/components/nonnullable.js\";\n",
            ),
        ] {
            assert!(module.contains(import), "{module}");
            assert!(
                module.contains("choice?: NonNullable<NonNullableBody>;\n"),
                "{module}"
            );
        }
    }

    #[test]
    fn a_repeated_text_request_part_whose_array_is_a_component_drops_null_through_the_component() {
        // The item type is read through the component the module imports, never inlined from inside it.
        let document = r#"
openapi: 3.1.0
info: { title: Repeated components, version: 1.0.0 }
paths:
  /upload:
    post:
      operationId: upload
      requestBody:
        required: true
        content:
          multipart/form-data:
            schema:
              type: object
              properties:
                refs: { $ref: '#/components/schemas/Refs' }
                tags: { $ref: '#/components/schemas/Tags' }
                notes: { $ref: '#/components/schemas/Notes' }
                counts: { $ref: '#/components/schemas/Counts' }
      responses: { "204": { description: ok } }
components:
  schemas:
    Item: { type: [string, "null"] }
    Refs: { type: array, items: { $ref: '#/components/schemas/Item' } }
    Tags: { type: array, items: { type: [string, "null"] } }
    # `Notes` and `Counts` admit `null` beside their arrays, and `null` has no index signature.
    Notes: { type: [array, "null"], items: { type: [string, "null"] } }
    Counts: { type: [array, "null"], items: { type: [integer, "null"] } }
"#;
        let files = generate(document, MSW_CONFIG);
        for (path, components) in [
            ("msw/handlers/upload.ts", "../../types/components"),
            ("msw/paths.ts", "../types/components"),
        ] {
            let module = generated(&files, path);
            assert!(
                module.contains("refs?: NonNullable<NonNullable<Refs>[number]>[];\n")
                    && module.contains("tags?: NonNullable<NonNullable<Tags>[number]>[];\n")
                    && module.contains("notes?: NonNullable<NonNullable<Notes>[number]>[];\n")
                    && module.contains("counts?: NonNullable<NonNullable<Counts>[number]>[];\n"),
                "{module}"
            );
            assert!(
                module.contains(&format!("import type {{ Counts }} from \"{components}/counts.js\";\nimport type {{ Notes }} from \"{components}/notes.js\";\nimport type {{ Refs }} from \"{components}/refs.js\";\nimport type {{ Tags }} from \"{components}/tags.js\";\n")),
                "{module}"
            );
            assert!(!module.contains("Item"), "{module}");
        }
    }

    const RESPONSE_HEADERS: &str =
        include_str!("../../../../fixtures/msw-response-headers-3.1/openapi.yaml");

    fn generate_response_headers(document: &str) -> Vec<GeneratedFile> {
        let (files, diagnostics) = generate_with_config(document, |config| {
            config.types.integer = IntegerRepresentation::Bigint;
            config.types.date_time = DateTimeRepresentation::Date;
        });
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        files
    }

    #[test]
    fn a_response_arm_types_each_declared_header_by_the_way_the_client_reads_it_back() {
        // An int64 takes its bigint because `String` writes its digits, a date-time its wire text because a `Date` written by `String` is not one, a nullable scalar no `null`, and JSON content its schema's application type.
        let files = generate_response_headers(RESPONSE_HEADERS);
        let report = generated(&files, "msw/handlers/getreport.ts");
        assert!(
            report.contains(concat!(
                "export type GetReportResponse =\n",
                "  | { match: 200; status: 200; contentType: \"application/json\"; body: Report; headers: { \"X-Rate-Limit\": number; \"X-Next\"?: NonNullable<string | null>; \"X-Tags\"?: readonly string[]; \"X-Total\"?: bigint; \"X-Generated-At\"?: string; \"X-Signature\"?: string; \"X-Meta\"?: Meta } }\n",
                "  | { match: \"4XX\"; status: number; contentType: \"application/json\"; body: Problem; headers?: { \"X-Reason\"?: string } };\n",
            )),
            "{report}"
        );
        assert!(
            report.contains("import type { Meta } from \"../../types/components/meta.js\";\n"),
            "{report}"
        );
        let deleted = generated(&files, "msw/handlers/deletereport.ts");
        assert!(
            deleted.contains("export type DeleteReportResponse =\n  | { match: 204; status: 204; headers: { \"X-Request-Id\": string } };\n"),
            "{deleted}"
        );
    }

    #[test]
    fn a_handler_hands_the_kernel_each_response_s_header_descriptors_and_the_resolver_s_headers() {
        let files = generate_response_headers(RESPONSE_HEADERS);
        let report = generated(&files, "msw/handlers/getreport.ts");
        assert!(
            report.contains("  const responseHeaders = { [\"200\"]: [{ name: \"X-Rate-Limit\", required: true, kind: \"text\" }, { name: \"X-Next\", required: false, kind: \"text\" }, { name: \"X-Tags\", required: false, kind: \"list\" }, { name: \"X-Total\", required: false, kind: \"text\" }, { name: \"X-Generated-At\", required: false, kind: \"text\" }, { name: \"X-Signature\", required: false, kind: \"text\" }, { name: \"X-Meta\", required: false, kind: \"json\", encode: encodeGetReportResponseHeader0 }], [\"4XX\"]: [{ name: \"X-Reason\", required: false, kind: \"text\" }] } as const;\n"),
            "{report}"
        );
        assert!(
            report.contains("        const headers =\n          Object.hasOwn(response, \"headers\") && \"headers\" in response ? response.headers : undefined;\n        return respondWith(response.status, contentType, body, responsePayloads, undefined, response.match, responseHeaders, headers);\n"),
            "{report}"
        );
        assert!(
            report.contains(
                "import { encodeGetReportResponseHeader0 } from \"../transform/getreport.js\";\n"
            ),
            "{report}"
        );
        assert!(!report.contains("responseEncoders"), "{report}");
        let codecs = generated(&files, "msw/transform/getreport.ts");
        assert!(
            codecs.contains("export function encodeGetReportResponseHeader0(value: Meta, path: ApplicationPath = []): MetaWire {\n"),
            "{codecs}"
        );
    }

    #[test]
    fn an_operation_without_a_header_to_write_keeps_the_header_less_handler() {
        let files = generate_response_headers(RESPONSE_HEADERS);
        let health = generated(&files, "msw/handlers/gethealth.ts");
        assert!(
            health.contains("export type GetHealthResponse =\n  | { match: 204; status: 204 };\n"),
            "{health}"
        );
        assert!(
            health.contains(
                "              : null;\n        return respondWith(response.status, contentType, body, responsePayloads);\n"
            ),
            "{health}"
        );
        assert!(!health.contains("responseHeaders"), "{health}");
    }

    const LEFT_OUT_HEADERS: &str = r#"
openapi: 3.1.0
info: { title: Left-out headers, version: 1.0.0 }
paths:
  /left-out:
    get:
      operationId: leftOut
      responses:
        "200":
          description: ok
          headers:
            "": { schema: { type: string } }
            X Spaced: { schema: { type: string } }
            Content-Length: { schema: { type: integer } }
            content-encoding: { schema: { type: string } }
            Transfer-Encoding: { schema: { type: string } }
            X-Never: { schema: false }
            X-Null: { schema: { type: "null" } }
            X-Object: { schema: { type: object, properties: { a: { type: string } } } }
            X-Rows: { schema: { type: array, items: { type: object } } }
            X-Grid: { schema: { type: array, items: { type: array, items: { type: number } } } }
            X-Labels: { content: { application/json: { schema: { type: string } } } }
            X-Kept: { schema: { type: string } }
          content:
            application/json:
              schema: { type: object, properties: { n: { type: integer, format: int64 } } }
  /nothing-left:
    get:
      operationId: nothingLeft
      responses:
        "204":
          description: ok
          headers:
            Content-Length: { schema: { type: integer } }
"#;

    #[test]
    fn a_header_the_kernel_cannot_or_must_not_write_is_left_out_and_raw_text_covers_what_no_reading_does()
     {
        // A name `Headers` refuses, the framing headers the kernel owns, and a header that admits nothing but `null` get no member and no descriptor; an object, a list of objects and a list of lists have no text reading, so the resolver writes their text.
        let files = generate_response_headers(LEFT_OUT_HEADERS);
        let left = generated(&files, "msw/handlers/leftout.ts");
        assert!(
            left.contains("; headers?: { \"X-Object\"?: string; \"X-Rows\"?: string; \"X-Grid\"?: string; \"X-Labels\"?: string; \"X-Kept\"?: string } }"),
            "{left}"
        );
        assert!(
            left.contains("  const responseHeaders = { [\"200\"]: [{ name: \"X-Object\", required: false, kind: \"text\" }, { name: \"X-Rows\", required: false, kind: \"text\" }, { name: \"X-Grid\", required: false, kind: \"text\" }, { name: \"X-Labels\", required: false, kind: \"json\" }, { name: \"X-Kept\", required: false, kind: \"text\" }] } as const;\n"),
            "{left}"
        );
        assert!(
            left.contains("return respondWith(response.status, contentType, body, responsePayloads, responseEncoders, response.match, responseHeaders, headers);"),
            "{left}"
        );
        let nothing = generated(&files, "msw/handlers/nothingleft.ts");
        assert!(
            nothing.contains("  | { match: 204; status: 204 };\n")
                && nothing.contains(
                    "return respondWith(response.status, contentType, body, responsePayloads);"
                )
                && !nothing.contains("responseHeaders"),
            "{nothing}"
        );
    }

    #[test]
    fn a_json_header_converts_its_int64_only_under_the_bigint_representation() {
        let files = generate(RESPONSE_HEADERS, MSW_CONFIG);
        let report = generated(&files, "msw/handlers/getreport.ts");
        assert!(
            report.contains("{ name: \"X-Meta\", required: false, kind: \"json\" }")
                && report.contains("\"X-Total\"?: number;")
                && report.contains("\"X-Generated-At\"?: string;"),
            "{report}"
        );
        assert!(
            files
                .iter()
                .all(|file| !file.relative_path.starts_with("msw/transform/")),
            "no handler codec without the bigint representation"
        );
    }

    #[test]
    fn a_json_header_whose_codec_cannot_type_its_tuple_refuses_the_operation() {
        let document = r#"
openapi: 3.1.0
info: { title: Tuple header, version: 1.0.0 }
paths:
  /tuple:
    get:
      operationId: tupleHeader
      responses:
        "204":
          description: ok
          headers:
            X-Pair:
              content:
                application/json:
                  schema: { type: array, prefixItems: [{ type: integer, format: int64 }], items: { type: number } }
"#;
        let (files, diagnostics) = generate_with_config(document, |config| {
            config.types.integer = IntegerRepresentation::Bigint;
        });
        let refused = diagnostics
            .iter()
            .map(|diagnostic| {
                (
                    diagnostic.code,
                    diagnostic.json_pointer.as_deref(),
                    diagnostic.message.as_str(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            refused,
            [(
                CODE_BODY_PROJECTION,
                Some("/paths/~1tuple/get/responses/204/headers/X-Pair"),
                "response header cannot be encoded from its declared type, so no handler is emitted: the application type applies an int64 transform inside a tuple whose prefix and rest items differ in type, and a handler's codec does not type the rest it slices off the tuple",
            )]
        );
        assert!(
            files
                .iter()
                .all(|file| file.relative_path != "msw/handlers/tupleheader.ts")
        );
    }

    #[test]
    fn a_required_header_the_handler_never_writes_is_named_and_an_optional_one_is_not() {
        // The client still requires each of these, so every mocked response under that status fails its validation; an optional one left out the same way costs nothing.
        let document = r#"
openapi: 3.1.0
info: { title: Unwritten headers, version: 1.0.0 }
paths:
  /unwritten:
    get:
      operationId: unwritten
      responses:
        "200":
          description: ok
          headers:
            X Spaced: { required: true, schema: { type: string } }
            Content-Length: { required: true, schema: { type: integer } }
            X-Null: { required: true, schema: { type: "null" } }
            Transfer-Encoding: { schema: { type: string } }
            X-Optional-Null: { schema: { type: "null" } }
            X-Json-Null: { required: true, content: { application/json: { schema: { type: "null" } } } }
"#;
        let (files, diagnostics) = generate_with_config(document, |_| {});
        let warned = diagnostics
            .iter()
            .map(|diagnostic| {
                (
                    diagnostic.code,
                    diagnostic.severity,
                    diagnostic.json_pointer.as_deref(),
                    diagnostic.message.as_str(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            warned,
            [
                (
                    CODE_UNWRITABLE_REQUIRED_HEADER,
                    Severity::Warning,
                    Some("/paths/~1unwritten/get/responses/200/headers/Content-Length"),
                    "response '200' requires header 'Content-Length', which the handler never writes because it frames the response body, which the kernel and Fetch write themselves, so a client validating responses refuses every response the handler returns under it; the handler is still emitted",
                ),
                (
                    CODE_UNWRITABLE_REQUIRED_HEADER,
                    Severity::Warning,
                    Some("/paths/~1unwritten/get/responses/200/headers/X Spaced"),
                    "response '200' requires header 'X Spaced', which the handler never writes because its name is not an HTTP field name token (RFC 9110 §5.6.2), so a client validating responses refuses every response the handler returns under it; the handler is still emitted",
                ),
                (
                    CODE_UNWRITABLE_REQUIRED_HEADER,
                    Severity::Warning,
                    Some("/paths/~1unwritten/get/responses/200/headers/X-Null"),
                    "response '200' requires header 'X-Null', which the handler never writes because its schema admits no value but null, which no header text reads as, so a client validating responses refuses every response the handler returns under it; the handler is still emitted",
                ),
            ]
        );
        // A JSON header's `null` is the JSON text `null`, which the client parses back, so it stays.
        let handler = generated(&files, "msw/handlers/unwritten.ts");
        assert!(
            handler.contains("  | { match: 200; status: 200; headers: { \"X-Json-Null\": null } };\n")
                && handler.contains("  const responseHeaders = { [\"200\"]: [{ name: \"X-Json-Null\", required: true, kind: \"json\" }] } as const;\n"),
            "{handler}"
        );
    }

    #[test]
    fn a_header_type_drops_null_only_where_its_schema_admits_it() {
        let document = r#"
openapi: 3.1.0
info: { title: Nullable headers, version: 1.0.0 }
paths:
  /nullable:
    get:
      operationId: nullable
      responses:
        "204":
          description: ok
          headers:
            X-Count: { schema: { type: integer } }
            X-Maybe: { schema: { type: [integer, "null"] } }
            X-Words: { schema: { type: array, items: { type: [string, "null"] } } }
            X-Mixed: { schema: { type: array, items: { type: [string, number] } } }
            X-Refs: { schema: { $ref: '#/components/schemas/Refs' } }
components:
  schemas:
    Refs: { type: array, items: { type: number } }
"#;
        let files = generate(document, MSW_CONFIG);
        let handler = generated(&files, "msw/handlers/nullable.ts");
        assert!(
            handler.contains("  | { match: 204; status: 204; headers?: { \"X-Count\"?: number; \"X-Maybe\"?: NonNullable<number | null>; \"X-Words\"?: readonly NonNullable<string | null>[]; \"X-Mixed\"?: readonly (string | number)[]; \"X-Refs\"?: readonly NonNullable<Refs>[number][] } };\n"),
            "{handler}"
        );
    }
}
